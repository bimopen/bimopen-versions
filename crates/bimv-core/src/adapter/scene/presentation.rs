// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

pub const MAX_PRESENTATION_BYTES: usize = 16 * 1024;
pub const MAX_TOTAL_PRESENTATION_BYTES: usize = 16 * 1024 * 1024;
const MAX_PROPERTY_COUNT: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneCoverageDetails {
    pub omissions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneObjectDetails {
    /// Canonical lowercase hex element identity shared by its mesh parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_key: Option<String>,
    pub category: String,
    pub name: String,
    pub type_name: Option<String>,
    pub properties: Vec<SceneProperty>,
    pub material: Option<SceneMaterial>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneProperty {
    pub name: String,
    pub value: String,
}

/// One material for this mesh. The wire object carries its base RGBA color.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneMaterial {
    pub name: Option<String>,
    pub roughness: f32,
    pub metallic: f32,
}

/// Presentation fields supplied by the same adapter that generated the mesh.
pub trait ScenePresentation {
    /// Use grouped scene wire framing with an element key for every mesh.
    fn groups_meshes_by_element(&self) -> bool {
        false
    }

    fn coverage(&self) -> &SceneCoverageDetails;
    fn object_details(&self, object_key: &[u8]) -> Result<&SceneObjectDetails>;
}

impl SceneCoverageDetails {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.omissions.len() > MAX_PROPERTY_COUNT {
            return Err(Error::Limit("scene coverage omission count"));
        }
        for omission in &self.omissions {
            text(omission, 512, false)?;
        }
        Ok(())
    }
}

impl SceneObjectDetails {
    pub(crate) fn validate(&self, grouped: bool) -> Result<()> {
        if self.element_key.is_some() != grouped {
            return Err(Error::Invalid(
                "scene element key does not match the wire version".into(),
            ));
        }
        if let Some(key) = &self.element_key
            && (key.is_empty()
                || key.len() > 256
                || !key.len().is_multiple_of(2)
                || !key
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
        {
            return Err(Error::Invalid("invalid scene element key".into()));
        }
        text(&self.category, 256, false)?;
        text(&self.name, 512, false)?;
        if let Some(name) = &self.type_name {
            text(name, 512, false)?;
        }
        if self.properties.len() > MAX_PROPERTY_COUNT {
            return Err(Error::Limit("scene object property count"));
        }
        for property in &self.properties {
            text(&property.name, 256, false)?;
            text(&property.value, 1024, true)?;
        }
        if let Some(material) = &self.material {
            if let Some(name) = &material.name {
                text(name, 256, false)?;
            }
            if ![material.roughness, material.metallic]
                .iter()
                .all(|value| (0.0..=1.0).contains(value))
            {
                return Err(Error::Invalid("invalid scene material factors".into()));
            }
        }
        Ok(())
    }
}

fn text(value: &str, max_bytes: usize, allow_empty: bool) -> Result<()> {
    if value.len() > max_bytes {
        return Err(Error::Limit("scene presentation text bytes"));
    }
    if (!allow_empty && value.trim().is_empty()) || value.chars().any(char::is_control) {
        return Err(Error::Invalid("invalid scene presentation text".into()));
    }
    Ok(())
}
