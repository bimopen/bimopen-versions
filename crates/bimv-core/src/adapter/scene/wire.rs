// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded streaming wire encoding for read-only scene delivery.

use super::{
    GeometryCoverage, MAX_PRESENTATION_BYTES, MAX_TOTAL_PRESENTATION_BYTES, SceneDescriptor,
    SceneLimits, SceneObjectRef, ScenePresentation, SceneProvider, SceneSink, SceneWork,
    stream_checked_scene,
};
use crate::adapter::OperationContext;
use crate::{ContentId, Error, ProjectId, Result};
use std::io::Write;

pub const SCENE_WIRE_MAGIC: [u8; 4] = *b"GBSC";
pub const SCENE_WIRE_VERSION: u16 = 1;
pub const SCENE_WIRE_PRESENTATION_VERSION: u16 = 2;
pub const SCENE_WIRE_GROUPED_VERSION: u16 = 3;
pub const MAX_DESCRIPTOR_BYTES: usize = 64 * 1024;
mod read;
pub use read::verify_scene;
const HEADER_BYTES: usize = 6;
const FRAME_HEADER_BYTES: usize = 5;
const OBJECT_METADATA_BYTES: usize = 20;
const COMPLETE_PAYLOAD_BYTES: usize = 32;
const FRAME_DESCRIPTOR: u8 = 1;
const FRAME_OBJECT: u8 = 2;
const FRAME_COMPLETE: u8 = 3;
const FRAME_COVERAGE_DETAILS: u8 = 4;
const FRAME_OBJECT_DETAILS: u8 = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneWireReport {
    pub scene: SceneWork,
    pub wire_bytes: usize,
}

/// Writes descriptor and mesh frames as the adapter streams them. A consumer
/// must discard the stream unless the terminal completion frame is present.
pub fn write_scene<P: SceneProvider + ?Sized, W: Write>(
    provider: &P,
    project: ProjectId,
    revision: ContentId,
    writer: W,
    limits: SceneLimits,
    cx: &mut OperationContext<'_>,
) -> Result<(SceneDescriptor, SceneWireReport)> {
    write(provider, project, revision, writer, limits, None, cx)
}

/// Write coverage and clickable object descriptions with wire version 2 or 3.
pub fn write_scene_with_presentation<P: SceneProvider + ?Sized, W: Write>(
    provider: &P,
    project: ProjectId,
    revision: ContentId,
    writer: W,
    limits: SceneLimits,
    presentation: &dyn ScenePresentation,
    cx: &mut OperationContext<'_>,
) -> Result<(SceneDescriptor, SceneWireReport)> {
    write(
        provider,
        project,
        revision,
        writer,
        limits,
        Some(presentation),
        cx,
    )
}

fn write<P: SceneProvider + ?Sized, W: Write>(
    provider: &P,
    project: ProjectId,
    revision: ContentId,
    writer: W,
    limits: SceneLimits,
    presentation: Option<&dyn ScenePresentation>,
    cx: &mut OperationContext<'_>,
) -> Result<(SceneDescriptor, SceneWireReport)> {
    let scope = cx.scope();
    let descriptor_result = provider.describe_scene(project, revision, cx);
    if !cx.same_scope(&scope) {
        return Err(Error::Invalid(
            "scene descriptor callback replaced its context".into(),
        ));
    }
    let descriptor = descriptor_result?;
    if descriptor.project != project || descriptor.revision != revision {
        return Err(Error::Invalid(
            "scene descriptor names another revision".into(),
        ));
    }
    let mut sink = SceneWireSink::start(writer, limits, &descriptor, presentation, cx)?;
    sink = stream_checked_scene(provider, &descriptor, limits, sink, cx)?;
    let report = sink.complete(cx)?;
    Ok((descriptor, report))
}

struct SceneWireSink<'a, W> {
    writer: W,
    limits: SceneLimits,
    bytes: usize,
    work: SceneWork,
    presentation: Option<&'a dyn ScenePresentation>,
    presentation_remaining: usize,
    grouped: bool,
}

impl<'a, W: Write> SceneWireSink<'a, W> {
    fn start(
        mut writer: W,
        limits: SceneLimits,
        descriptor: &SceneDescriptor,
        presentation: Option<&'a dyn ScenePresentation>,
        cx: &mut OperationContext<'_>,
    ) -> Result<Self> {
        descriptor.validate(limits, cx)?;
        let json = serde_json::to_vec(descriptor)
            .map_err(|error| Error::Invalid(format!("scene descriptor encoding: {error}")))?;
        if json.len() > MAX_DESCRIPTOR_BYTES {
            return Err(Error::Limit("scene descriptor wire bytes"));
        }
        let len =
            u32::try_from(json.len()).map_err(|_| Error::Limit("scene descriptor wire bytes"))?;
        let bytes = HEADER_BYTES + FRAME_HEADER_BYTES + json.len();
        if bytes > limits.max_scene_bytes {
            return Err(Error::Limit("scene wire bytes"));
        }
        cx.charge_output(bytes)?;
        let grouped = presentation.is_some_and(ScenePresentation::groups_meshes_by_element);
        let version = match (grouped, presentation.is_some()) {
            (true, _) => SCENE_WIRE_GROUPED_VERSION,
            (false, true) => SCENE_WIRE_PRESENTATION_VERSION,
            (false, false) => SCENE_WIRE_VERSION,
        };
        writer
            .write_all(&SCENE_WIRE_MAGIC)
            .and_then(|()| writer.write_all(&version.to_be_bytes()))
            .and_then(|()| writer.write_all(&[FRAME_DESCRIPTOR]))
            .and_then(|()| writer.write_all(&len.to_be_bytes()))
            .and_then(|()| writer.write_all(&json))
            .map_err(|error| Error::Storage(error.to_string()))?;
        let mut sink = Self {
            writer,
            limits,
            bytes,
            work: SceneWork::default(),
            presentation,
            presentation_remaining: MAX_TOTAL_PRESENTATION_BYTES,
            grouped,
        };
        if let Some(presentation) = presentation {
            let coverage = presentation.coverage();
            coverage.validate()?;
            if descriptor.geometry_coverage != GeometryCoverage::Complete
                && coverage.omissions.is_empty()
            {
                return Err(Error::Invalid(
                    "incomplete scene needs a coverage explanation".into(),
                ));
            }
            sink.write_presentation(FRAME_COVERAGE_DETAILS, coverage, cx)?;
        }
        Ok(sink)
    }

    fn write_presentation(
        &mut self,
        kind: u8,
        value: &impl serde::Serialize,
        cx: &mut OperationContext<'_>,
    ) -> Result<()> {
        let payload = serde_json::to_vec(value)
            .map_err(|error| Error::Invalid(format!("scene presentation encoding: {error}")))?;
        let size = FRAME_HEADER_BYTES + payload.len();
        if payload.len() > MAX_PRESENTATION_BYTES
            || size > self.limits.max_scene_bytes.saturating_sub(self.bytes)
        {
            return Err(Error::Limit("scene presentation frame bytes"));
        }
        self.presentation_remaining = self
            .presentation_remaining
            .checked_sub(payload.len())
            .ok_or(Error::Limit("total scene presentation bytes"))?;
        cx.charge_output(size)?;
        cx.charge_work(size)?;
        self.write_raw(&[kind])?;
        self.write_raw(&(payload.len() as u32).to_be_bytes())?;
        self.write_raw(&payload)
    }

    fn write_raw(&mut self, data: &[u8]) -> Result<()> {
        self.writer
            .write_all(data)
            .map_err(|error| Error::Storage(error.to_string()))?;
        self.bytes = self
            .bytes
            .checked_add(data.len())
            .ok_or(Error::Limit("scene wire bytes"))?;
        Ok(())
    }

    fn write_geometry(&mut self, object: SceneObjectRef<'_>) -> Result<()> {
        let mut buffer = [0_u8; 64 * 1024];
        let mut used = 0;
        for value in object.vertices.iter().flatten() {
            buffer[used..used + 4].copy_from_slice(&value.to_le_bytes());
            used += 4;
            if used == buffer.len() {
                self.write_raw(&buffer)?;
                used = 0;
            }
        }
        for index in object.indices {
            buffer[used..used + 4].copy_from_slice(&index.to_le_bytes());
            used += 4;
            if used == buffer.len() {
                self.write_raw(&buffer)?;
                used = 0;
            }
        }
        if used > 0 {
            self.write_raw(&buffer[..used])?;
        }
        Ok(())
    }

    fn complete(mut self, cx: &mut OperationContext<'_>) -> Result<SceneWireReport> {
        let footer_bytes = FRAME_HEADER_BYTES + COMPLETE_PAYLOAD_BYTES;
        let final_bytes = self
            .bytes
            .checked_add(footer_bytes)
            .filter(|&bytes| bytes <= self.limits.max_scene_bytes)
            .ok_or(Error::Limit("scene wire bytes"))?;
        cx.charge_output(footer_bytes)?;
        let mut footer = [0_u8; FRAME_HEADER_BYTES + COMPLETE_PAYLOAD_BYTES];
        footer[0] = FRAME_COMPLETE;
        footer[1..FRAME_HEADER_BYTES]
            .copy_from_slice(&(COMPLETE_PAYLOAD_BYTES as u32).to_be_bytes());
        for (i, counter) in [
            self.work.objects,
            self.work.vertices,
            self.work.indices,
            self.work.bytes,
        ]
        .into_iter()
        .enumerate()
        {
            let start = FRAME_HEADER_BYTES + i * 8;
            footer[start..start + 8].copy_from_slice(
                &u64::try_from(counter)
                    .map_err(|_| Error::Limit("scene completion counter"))?
                    .to_be_bytes(),
            );
        }
        self.write_raw(&footer)?;
        debug_assert_eq!(self.bytes, final_bytes);
        self.writer
            .flush()
            .map_err(|error| Error::Storage(error.to_string()))?;
        Ok(SceneWireReport {
            scene: self.work,
            wire_bytes: self.bytes,
        })
    }
}

impl<W: Write> SceneSink for SceneWireSink<'_, W> {
    fn object(&mut self, object: SceneObjectRef<'_>, cx: &mut OperationContext<'_>) -> Result<()> {
        if let Some(presentation) = self.presentation {
            let details = presentation.object_details(object.object_key)?;
            details.validate(self.grouped)?;
            self.write_presentation(FRAME_OBJECT_DETAILS, details, cx)?;
        }
        let key_len = u32::try_from(object.object_key.len())
            .map_err(|_| Error::Limit("scene key wire bytes"))?;
        let label_len = u32::try_from(object.label.len())
            .map_err(|_| Error::Limit("scene label wire bytes"))?;
        let vertices =
            u32::try_from(object.vertices.len()).map_err(|_| Error::Limit("scene vertices"))?;
        let indices =
            u32::try_from(object.indices.len()).map_err(|_| Error::Limit("scene indices"))?;
        let geometry_bytes = object
            .vertices
            .len()
            .checked_mul(12)
            .and_then(|bytes| bytes.checked_add(object.indices.len().checked_mul(4)?))
            .ok_or(Error::Limit("scene object bytes"))?;
        let payload = OBJECT_METADATA_BYTES
            .checked_add(object.object_key.len())
            .and_then(|bytes| bytes.checked_add(object.label.len()))
            .and_then(|bytes| bytes.checked_add(geometry_bytes))
            .ok_or(Error::Limit("scene object frame"))?;
        let payload_len = u32::try_from(payload).map_err(|_| Error::Limit("scene object frame"))?;
        let frame_bytes = FRAME_HEADER_BYTES + payload;
        let next_bytes = self
            .bytes
            .checked_add(frame_bytes)
            .filter(|&bytes| bytes <= self.limits.max_scene_bytes)
            .ok_or(Error::Limit("scene wire bytes"))?;
        cx.charge_output(FRAME_HEADER_BYTES + 16)?;
        let mut metadata = [0_u8; OBJECT_METADATA_BYTES];
        metadata[0..4].copy_from_slice(&key_len.to_be_bytes());
        metadata[4..8].copy_from_slice(&label_len.to_be_bytes());
        metadata[8..12].copy_from_slice(&vertices.to_be_bytes());
        metadata[12..16].copy_from_slice(&indices.to_be_bytes());
        metadata[16..20].copy_from_slice(&object.color_rgba);
        self.write_raw(&[FRAME_OBJECT])?;
        self.write_raw(&payload_len.to_be_bytes())?;
        self.write_raw(&metadata)?;
        self.write_raw(object.object_key)?;
        self.write_raw(object.label.as_bytes())?;
        self.write_geometry(object)?;
        if self.bytes != next_bytes {
            return Err(Error::Invalid("scene wire byte counter mismatch".into()));
        }
        self.work.objects += 1;
        self.work.vertices += object.vertices.len();
        self.work.indices += object.indices.len();
        self.work.bytes += object.object_key.len() + object.label.len() + geometry_bytes + 4;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::scene::{
        Bounds3, GeometryCoverage, IdentityCoverage, SCENE_PROTOCOL_VERSION, SceneProvider,
    };
    use crate::adapter::{Clock, NeverCancelled, OperationLimits};
    use std::{io, time::Duration};

    struct ZeroClock;
    impl Clock for ZeroClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }
    }
    struct Provider {
        fail: bool,
        wrong_revision: bool,
    }
    impl SceneProvider for Provider {
        fn describe_scene(
            &self,
            project: ProjectId,
            revision: ContentId,
            _: &mut OperationContext<'_>,
        ) -> Result<SceneDescriptor> {
            Ok(SceneDescriptor {
                protocol_version: SCENE_PROTOCOL_VERSION,
                project,
                revision: if self.wrong_revision {
                    ContentId::hash(b"wrong")
                } else {
                    revision
                },
                adapter_declaration: ContentId::hash(b"adapter"),
                scene_id: ContentId::hash(b"scene"),
                generator_id: "fixture".into(),
                generator_version: "1".into(),
                coordinate_system: "world".into(),
                units: "m".into(),
                geometry_scope: "whole model".into(),
                bounds: Bounds3 {
                    min: [0.0; 3],
                    max: [1.0; 3],
                },
                object_count: 1,
                identity_coverage: IdentityCoverage::Permanent,
                geometry_coverage: GeometryCoverage::Complete,
            })
        }
        fn stream_scene(
            &self,
            _: &SceneDescriptor,
            sink: &mut dyn SceneSink,
            cx: &mut OperationContext<'_>,
        ) -> Result<()> {
            sink.object(
                SceneObjectRef {
                    object_key: b"wall-1",
                    label: "Exterior wall",
                    color_rgba: [120, 140, 160, 255],
                    vertices: &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    indices: &[0, 1, 2],
                },
                cx,
            )?;
            if self.fail {
                return Err(Error::Invalid("fixture failure".into()));
            }
            Ok(())
        }
    }
    fn context(output: usize) -> OperationContext<'static> {
        static CLOCK: ZeroClock = ZeroClock;
        static CANCEL: NeverCancelled = NeverCancelled;
        OperationContext::new(
            OperationLimits {
                max_output_bytes: output,
                ..OperationLimits::default()
            },
            &CLOCK,
            &CANCEL,
        )
        .unwrap()
    }
    fn limits() -> SceneLimits {
        SceneLimits {
            max_scene_bytes: 4096,
            ..SceneLimits::default()
        }
    }
    fn has_terminal_complete_frame(bytes: &[u8]) -> bool {
        if bytes.get(..4) != Some(&SCENE_WIRE_MAGIC) || bytes.len() < HEADER_BYTES {
            return false;
        }
        let mut offset = HEADER_BYTES;
        while offset + FRAME_HEADER_BYTES <= bytes.len() {
            let kind = bytes[offset];
            let len = u32::from_be_bytes(
                bytes[offset + 1..offset + FRAME_HEADER_BYTES]
                    .try_into()
                    .unwrap(),
            ) as usize;
            offset += FRAME_HEADER_BYTES;
            let Some(end) = offset.checked_add(len) else {
                return false;
            };
            if end > bytes.len() {
                return false;
            }
            if kind == FRAME_COMPLETE {
                return end == bytes.len();
            }
            offset = end;
        }
        false
    }

    #[test]
    fn stream_encodes_exact_descriptor_mesh_and_completion_counters() {
        let project = ProjectId::from_bytes([7; 16]);
        let revision = ContentId::hash(b"revision");
        let mut bytes = Vec::new();
        let (descriptor, report) = write_scene(
            &Provider {
                fail: false,
                wrong_revision: false,
            },
            project,
            revision,
            &mut bytes,
            limits(),
            &mut context(4096),
        )
        .unwrap();
        assert_eq!(&bytes[..4], &SCENE_WIRE_MAGIC);
        assert_eq!(
            u16::from_be_bytes(bytes[4..6].try_into().unwrap()),
            SCENE_WIRE_VERSION
        );
        assert_eq!(bytes[6], FRAME_DESCRIPTOR);
        let len = u32::from_be_bytes(bytes[7..11].try_into().unwrap()) as usize;
        let decoded: serde_json::Value = serde_json::from_slice(&bytes[11..11 + len]).unwrap();
        assert_eq!(decoded, serde_json::to_value(&descriptor).unwrap());
        let object_offset = 11 + len;
        assert_eq!(bytes[object_offset], FRAME_OBJECT);
        let object_len = u32::from_be_bytes(
            bytes[object_offset + 1..object_offset + 5]
                .try_into()
                .unwrap(),
        ) as usize;
        let metadata = object_offset + FRAME_HEADER_BYTES;
        let key_len =
            u32::from_be_bytes(bytes[metadata..metadata + 4].try_into().unwrap()) as usize;
        let label_len =
            u32::from_be_bytes(bytes[metadata + 4..metadata + 8].try_into().unwrap()) as usize;
        assert_eq!(
            u32::from_be_bytes(bytes[metadata + 8..metadata + 12].try_into().unwrap()),
            3
        );
        assert_eq!(
            u32::from_be_bytes(bytes[metadata + 12..metadata + 16].try_into().unwrap()),
            3
        );
        assert_eq!(&bytes[metadata + 16..metadata + 20], &[120, 140, 160, 255]);
        let key_start = metadata + OBJECT_METADATA_BYTES;
        assert_eq!(&bytes[key_start..key_start + key_len], b"wall-1");
        let label_start = key_start + key_len;
        assert_eq!(
            &bytes[label_start..label_start + label_len],
            b"Exterior wall"
        );
        let geometry_start = label_start + label_len;
        assert_eq!(
            f32::from_le_bytes(
                bytes[geometry_start..geometry_start + 4]
                    .try_into()
                    .unwrap()
            ),
            0.0
        );
        assert_eq!(
            object_offset + FRAME_HEADER_BYTES + object_len,
            bytes.len() - FRAME_HEADER_BYTES - COMPLETE_PAYLOAD_BYTES
        );
        let footer = bytes.len() - FRAME_HEADER_BYTES - COMPLETE_PAYLOAD_BYTES;
        assert_eq!(bytes[footer], FRAME_COMPLETE);
        assert_eq!(
            u64::from_be_bytes(bytes[footer + 5..footer + 13].try_into().unwrap()),
            1
        );
        assert_eq!(
            u64::from_be_bytes(bytes[footer + 13..footer + 21].try_into().unwrap()),
            3
        );
        assert_eq!(report.scene.objects, 1);
        assert_eq!(report.wire_bytes, bytes.len());
        assert!(has_terminal_complete_frame(&bytes));
        assert_eq!(
            verify_scene(&bytes, limits(), &mut context(4096)).unwrap(),
            (descriptor, report),
        );
        for prefix in 0..bytes.len() {
            assert!(verify_scene(&bytes[..prefix], limits(), &mut context(4096)).is_err());
        }
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        assert!(verify_scene(&bytes, limits(), &mut context(4096)).is_err());
        bytes[last] ^= 1;
        bytes[footer - 4..footer].copy_from_slice(&3_u32.to_le_bytes());
        assert!(verify_scene(&bytes, limits(), &mut context(4096)).is_err());
    }

    #[test]
    fn failed_provider_wrong_revision_and_limits_do_not_complete_stream() {
        let project = ProjectId::from_bytes([7; 16]);
        let revision = ContentId::hash(b"revision");
        let mut bytes = Vec::new();
        assert!(
            write_scene(
                &Provider {
                    fail: true,
                    wrong_revision: false
                },
                project,
                revision,
                &mut bytes,
                limits(),
                &mut context(4096)
            )
            .is_err()
        );
        assert!(!has_terminal_complete_frame(&bytes));
        bytes.clear();
        assert!(
            write_scene(
                &Provider {
                    fail: false,
                    wrong_revision: true
                },
                project,
                revision,
                &mut bytes,
                limits(),
                &mut context(4096)
            )
            .is_err()
        );
        assert!(bytes.is_empty());
        assert!(
            write_scene(
                &Provider {
                    fail: false,
                    wrong_revision: false
                },
                project,
                revision,
                Vec::new(),
                SceneLimits {
                    max_scene_bytes: 64,
                    ..limits()
                },
                &mut context(4096)
            )
            .is_err()
        );
    }

    #[test]
    fn presentation_frames_are_verified_and_cannot_be_omitted() {
        use crate::adapter::scene::{
            SceneCoverageDetails, SceneMaterial, SceneObjectDetails, SceneProperty,
        };

        struct Presentation(SceneCoverageDetails, SceneObjectDetails);
        impl ScenePresentation for Presentation {
            fn groups_meshes_by_element(&self) -> bool {
                self.1.element_key.is_some()
            }

            fn coverage(&self) -> &SceneCoverageDetails {
                &self.0
            }

            fn object_details(&self, key: &[u8]) -> Result<&SceneObjectDetails> {
                assert_eq!(key, b"wall-1");
                Ok(&self.1)
            }
        }
        let mut presentation = Presentation(
            SceneCoverageDetails {
                omissions: vec!["Annotations are outside this view.".into()],
            },
            SceneObjectDetails {
                element_key: None,
                category: "Walls".into(),
                name: "Exterior wall".into(),
                type_name: Some("Brick cavity wall".into()),
                properties: vec![SceneProperty {
                    name: "Height".into(),
                    value: "3 m".into(),
                }],
                material: Some(SceneMaterial {
                    name: Some("Brick".into()),
                    roughness: 0.8,
                    metallic: 0.0,
                }),
            },
        );
        let provider = Provider {
            fail: false,
            wrong_revision: false,
        };
        let project = ProjectId::from_bytes([7; 16]);
        let revision = ContentId::hash(b"revision");
        let mut bytes = Vec::new();
        let expected = write_scene_with_presentation(
            &provider,
            project,
            revision,
            &mut bytes,
            limits(),
            &presentation,
            &mut context(4096),
        )
        .unwrap();
        assert_eq!(&bytes[4..6], &SCENE_WIRE_PRESENTATION_VERSION.to_be_bytes());
        assert_eq!(
            verify_scene(&bytes, limits(), &mut context(4096)).unwrap(),
            expected
        );
        let descriptor_len = u32::from_be_bytes(bytes[7..11].try_into().unwrap()) as usize;
        let coverage = HEADER_BYTES + FRAME_HEADER_BYTES + descriptor_len;
        bytes[coverage] = FRAME_OBJECT;
        assert!(verify_scene(&bytes, limits(), &mut context(4096)).is_err());

        presentation.1.element_key = Some("0102".into());
        let mut grouped = Vec::new();
        let grouped_report = write_scene_with_presentation(
            &provider,
            project,
            revision,
            &mut grouped,
            limits(),
            &presentation,
            &mut context(4096),
        )
        .unwrap();
        assert_eq!(&grouped[4..6], &SCENE_WIRE_GROUPED_VERSION.to_be_bytes());
        assert_eq!(
            verify_scene(&grouped, limits(), &mut context(4096)).unwrap(),
            grouped_report
        );
        grouped[4..6].copy_from_slice(&SCENE_WIRE_PRESENTATION_VERSION.to_be_bytes());
        assert!(verify_scene(&grouped, limits(), &mut context(4096)).is_err());

        presentation.1.material.as_mut().unwrap().metallic = 1.1;
        let mut invalid = Vec::new();
        assert!(
            write_scene_with_presentation(
                &provider,
                project,
                revision,
                &mut invalid,
                limits(),
                &presentation,
                &mut context(4096),
            )
            .is_err()
        );
        assert!(!has_terminal_complete_frame(&invalid));
    }

    struct FailsAfter(usize);
    impl Write for FailsAfter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0 == 0 {
                return Err(io::Error::other("disconnected"));
            }
            let count = bytes.len().min(self.0);
            self.0 -= count;
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn disconnected_receiver_stops_stream() {
        let project = ProjectId::from_bytes([7; 16]);
        let revision = ContentId::hash(b"revision");
        assert!(
            write_scene(
                &Provider {
                    fail: false,
                    wrong_revision: false
                },
                project,
                revision,
                FailsAfter(32),
                limits(),
                &mut context(4096)
            )
            .is_err()
        );
    }
}
