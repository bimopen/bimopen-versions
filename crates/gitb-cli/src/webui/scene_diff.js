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
        return {
          ...target,
          bounds: {
            min: base.bounds.min.map((value, i) => Math.min(value, target.bounds.min[i])),
            max: base.bounds.max.map((value, i) => Math.max(value, target.bounds.max[i])),
          },
        };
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

  window.GitBSceneDiff = { createDiff, styles };
})();
