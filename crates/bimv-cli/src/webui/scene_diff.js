// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
(() => {
  "use strict";
  const styles = {
    added: { label: "Added", rgba: [75, 226, 130, 255] },
    modified: { label: "Modified", rgba: [255, 215, 72, 255] },
    removed: { label: "Removed", rgba: [255, 103, 105, 255] },
    unchanged: { label: "Unchanged", rgba: [157, 167, 181, 82] },
    unknown: { label: "Coverage unknown", rgba: [157, 167, 181, 82] },
  };

  function keyString(bytes) {
    // One code unit per byte keeps arbitrary adapter keys distinct.
    return String.fromCharCode(...bytes);
  }

  function checkPair(base, target) {
    if (base.identity_coverage !== "permanent" || target.identity_coverage !== "permanent") {
      throw new Error("These scenes do not provide permanent element identities for comparison. Open either revision to inspect it separately.");
    }
    if (base.adapter_declaration !== target.adapter_declaration || !base.adapter_declaration) {
      throw new Error("These revisions use different adapter declarations. Element identities cannot be matched safely.");
    }
    for (const field of ["coordinate_system", "units", "geometry_scope", "generator_id", "generator_version"]) {
      if (!base[field] || base[field] !== target[field]) {
        throw new Error("The scenes need the same coordinate system, units, view scope and generator version. Export both revisions with the same settings.");
      }
    }
    if (![base, target].every((scene) => ["partial", "complete"].includes(scene.geometry_coverage))) {
      throw new Error("Both revisions need mesh geometry to compare in 3D.");
    }
    return base.geometry_coverage === "complete" && target.geometry_coverage === "complete";
  }

  function sameArray(a, b) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (a[i] !== b[i]) return false;
    }
    return true;
  }

  function sameDescription(a, b) {
    if (!a || !b) return a === b;
    if (a.name !== b.name || a.category !== b.category || (a.type_name ?? null) !== (b.type_name ?? null) ||
        (a.material?.name ?? null) !== (b.material?.name ?? null) || a.material?.roughness !== b.material?.roughness ||
        a.material?.metallic !== b.material?.metallic || a.properties.length !== b.properties.length) return false;
    return a.properties.every((field, index) =>
      field.name === b.properties[index].name && field.value === b.properties[index].value);
  }

  function samePresentation(base, target) {
    return base.label === target.label && sameDescription(base.details, target.details) &&
      sameArray(base.color, target.color);
  }

  function compareArray(a, b) {
    if (a.length !== b.length) return a.length - b.length;
    for (let i = 0; i < a.length; i += 1) {
      if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
    }
    return 0;
  }

  function compareGeometry(a, b) {
    return compareArray(a.positions, b.positions) || compareArray(a.indices, b.indices);
  }

  function presentationKey(mesh) {
    const details = mesh.details;
    const material = details.material;
    return JSON.stringify([mesh.label, Array.from(mesh.color), details.name,
      details.category, details.type_name ?? null, material?.name ?? null,
      material?.roughness ?? null, material?.metallic ?? null,
      details.properties.map(({ name, value }) => [name, value])]);
  }

  function compareElement(before, after) {
    if (before.length !== after.length) return { geometryChanged: true, presentationChanged: true };

    const sameGeometry = (mesh, i) => compareGeometry(mesh, after[i]) === 0;
    if (before.length === 1) {
      if (!sameGeometry(before[0], 0)) return { geometryChanged: true, presentationChanged: true };
      const presentationChanged = !samePresentation(before[0], after[0]) &&
        presentationKey(before[0]) !== presentationKey(after[0]);
      return { geometryChanged: false, presentationChanged };
    }
    // In-order exact matches need no sorting or serialized presentation keys.
    // Reordered parts still use the multiset comparison below.
    if (before.every((mesh, i) => sameGeometry(mesh, i) && samePresentation(mesh, after[i]))) {
      return { geometryChanged: false, presentationChanged: false };
    }

    function ordered(parts) {
      return parts.map((mesh) => ({ mesh, description: presentationKey(mesh) }))
        .sort((a, b) => compareGeometry(a.mesh, b.mesh) ||
          (a.description < b.description ? -1 : Number(a.description > b.description)));
    }
    const base = ordered(before);
    const target = ordered(after);
    let presentationChanged = false;
    for (let i = 0; i < base.length; i += 1) {
      if (compareGeometry(base[i].mesh, target[i].mesh)) {
        return { geometryChanged: true, presentationChanged: true };
      }
      presentationChanged ||= base[i].description !== target[i].description;
    }
    return { geometryChanged: false, presentationChanged };
  }

  function createDiff(emit) {
    const baseObjects = new Map();
    const seen = new Set();
    const counts = { added: 0, modified: 0, removed: 0, unchanged: 0, unknown: 0 };
    let complete = false;
    function output(mesh, kind, previousDetails, previousMesh) {
      counts[kind] += 1;
      emit(mesh, kind, previousDetails, previousMesh);
    }
    return {
      counts,
      base(mesh) {
        const key = keyString(mesh.key);
        if (baseObjects.has(key)) throw new Error("The base scene contains a repeated element identity.");
        baseObjects.set(key, mesh);
      },
      pair(base, target) {
        complete = checkPair(base, target);
        return joinedBounds(base, target);
      },
      target(mesh) {
        const key = keyString(mesh.key);
        if (seen.has(key)) throw new Error("The target scene contains a repeated element identity.");
        seen.add(key);
        const before = baseObjects.get(key);
        baseObjects.delete(key);
        if (before) {
          const geometryChanged = !sameArray(before.positions, mesh.positions) || !sameArray(before.indices, mesh.indices);
          if (geometryChanged) output(mesh, "modified", before.details, before);
          else if (!samePresentation(before, mesh)) output(mesh, "modified", before.details);
          else output(mesh, "unchanged");
        } else {
          output(mesh, complete ? "added" : "unknown");
        }
      },
      finish() {
        for (const mesh of baseObjects.values()) output(mesh, complete ? "removed" : "unknown");
        baseObjects.clear();
        seen.clear();
      },
    };
  }

  function comparePartialElement(before, after) {
    if (before.length === 1 && after.length === 1) {
      const prior = before[0];
      const next = after[0];
      if (!sameArray(prior.key, next.key)) return { kind: "unknown" };
      if (compareGeometry(prior, next)) return { kind: "modified", before, moved: before };
      if (!samePresentation(prior, next) &&
          presentationKey(prior) !== presentationKey(next)) return { kind: "modified", before };
      return { kind: "unchanged" };
    }
    const single = before.length === 1 ? before[0] : null;
    const byKey = single ? null : new Map(before.map((mesh) => [keyString(mesh.key), mesh]));
    const singleKey = single ? keyString(single.key) : null;
    let matched = 0;
    let priorChanged;
    const moved = [];
    for (const mesh of after) {
      const key = keyString(mesh.key);
      const prior = single ? (key === singleKey ? single : null) : byKey.get(key);
      if (!prior) continue;
      matched += 1;
      if (compareGeometry(prior, mesh)) {
        moved.push(prior);
        priorChanged ??= prior;
      } else if (!samePresentation(prior, mesh) &&
          presentationKey(prior) !== presentationKey(mesh)) {
        priorChanged ??= prior;
      }
    }
    if (priorChanged) return { kind: "modified", before: [priorChanged], moved };
    return { kind: matched === before.length && matched === after.length ? "unchanged" : "unknown" };
  }

  function createGroupedDiff(emit) {
    const base = new Map();
    const target = new Map();
    const counts = { added: 0, modified: 0, removed: 0, unchanged: 0, unknown: 0 };
    let complete = false;

    function collect(groups) {
      const keys = new Set();
      return (mesh) => {
        const meshKey = keyString(mesh.key);
        if (keys.has(meshKey)) throw new Error("The scene contains a repeated mesh identity.");
        keys.add(meshKey);
        const element = mesh.details.element_key;
        if (!groups.has(element)) groups.set(element, []);
        groups.get(element).push(mesh);
      };
    }

    function output(parts, kind, before, ghost, pause) {
      counts[kind] += 1;
      return emit(parts, kind, before?.[0].details, ghost, pause);
    }

    return {
      counts,
      base: collect(base),
      target: collect(target),
      pair(before, after) {
        complete = checkPair(before, after);
        return joinedBounds(before, after);
      },
      async finish(signal) {
        const sliceMs = 8;
        let deadline = performance.now() + sliceMs;
        async function yieldToBrowser() {
          await new Promise((resume) => setTimeout(resume, 0));
          signal.throwIfAborted();
          deadline = performance.now() + sliceMs;
        }

        function pause() {
          if (performance.now() >= deadline) return yieldToBrowser();
        }

        signal.throwIfAborted();
        try {
          for (const [element, parts] of target) {
            target.delete(element);
            const before = base.get(element);
            base.delete(element);
            let upload;
            if (!before) {
              upload = output(parts, complete ? "added" : "unknown", undefined, undefined, pause);
            } else if (!complete) {
              const comparison = comparePartialElement(before, parts);
              upload = output(parts, comparison.kind, comparison.before, comparison.moved, pause);
            } else {
              const { geometryChanged, presentationChanged } = compareElement(before, parts);
              if (geometryChanged || presentationChanged) {
                upload = output(parts, "modified", before, geometryChanged ? before : undefined, pause);
              } else {
                upload = output(parts, "unchanged", undefined, undefined, pause);
              }
            }
            const pending = upload ?? pause();
            if (pending) await pending;
          }
          for (const [element, parts] of base) {
            base.delete(element);
            const pending = output(parts, complete ? "removed" : "unknown", undefined, undefined, pause) ?? pause();
            if (pending) await pending;
          }
        } finally {
          target.clear();
          base.clear();
        }
      },
    };
  }

  function joinedBounds(base, target) {
    return {
      ...target,
      bounds: {
        min: base.bounds.min.map((value, i) => Math.min(value, target.bounds.min[i])),
        max: base.bounds.max.map((value, i) => Math.max(value, target.bounds.max[i])),
      },
    };
  }

  window.BimvSceneDiff = { createDiff, createGroupedDiff, styles };
})();
