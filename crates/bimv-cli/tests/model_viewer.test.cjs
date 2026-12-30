// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const source = ["scene_diff.js", "model_viewer.js"]
  .map((file) => readFileSync(path.join(__dirname, "../src/webui", file), "utf8")).join("\n");

function frame(kind, bytes) {
  const header = Buffer.alloc(5);
  header[0] = kind;
  header.writeUInt32BE(bytes.length, 1);
  return Buffer.concat([header, bytes]);
}

function triangleScene(revision, present = false, vertices = 3) {
  const descriptor = Buffer.from(JSON.stringify({
    protocol_version: 1, project: "project", revision, object_count: 1,
    bounds: { min: [0, 0, 0], max: [1, 1, 0] },
    geometry_coverage: present ? "partial" : "complete", identity_coverage: "none", units: "m",
  }));
  const triangle = Buffer.alloc(20 + 1 + 4 + vertices * 12 + 12);
  for (const [index, value] of [1, 4, vertices, 3].entries()) triangle.writeUInt32BE(value, index * 4);
  triangle.fill(255, 16, 20);
  triangle.write("kwall", 20);
  triangle.writeFloatLE(1, 25 + 12);
  triangle.writeFloatLE(1, 25 + 28);
  triangle.writeUInt32LE(1, triangle.length - 8);
  triangle.writeUInt32LE(2, triangle.length - 4);
  const footer = Buffer.alloc(32);
  for (const [index, value] of [1n, BigInt(vertices), 3n, BigInt(triangle.length - 16)].entries()) footer.writeBigUInt64BE(value, index * 8);
  const description = present ? [
    frame(4, Buffer.from(JSON.stringify({ omissions: ["Roof omitted"] }))),
    frame(5, Buffer.from(JSON.stringify({
      category: "Walls", name: "South wall", type_name: "Brick",
      material: null, properties: [{ name: "Height", value: "3 m" }],
    }))),
  ] : [];
  return [
    Buffer.concat([Buffer.from([71, 66, 83, 67, 0, present ? 2 : 1]), frame(1, descriptor), ...description, frame(2, triangle)]),
    frame(3, footer),
  ];
}

const pendingFrames = new Set();

function browser({ clock = performance, defer = setTimeout, cancel = clearTimeout } = {}) {
  const frames = new Map();
  let nextFrame = 0;
  function flushFrame() {
    pendingFrames.delete(flushFrame);
    const callbacks = [...frames.values()];
    frames.clear();
    for (const callback of callbacks) callback(clock.now());
  }
  const nodes = new Map();
  const requests = [];
  const pickedPixels = [];
  const camera = new Map();
  const uploads = [];
  const ranges = [];
  let pixelId = 0;
  let draws = 0;
  let released = 0;
  let contextRequests = 0;
  const passes = [];
  const graphics = new Proxy({
    NO_ERROR: 0,
    FRAMEBUFFER_COMPLETE: 1,
    getError: () => 0,
    checkFramebufferStatus: () => 1,
    getShaderParameter: () => true,
    getProgramParameter: () => true,
    getAttribLocation: () => 0,
    getUniformLocation: (_, name) => name,
    getContextAttributes: () => ({ stencil: true }),
    uniform1i: (name, value) => camera.set(name, value),
    uniform1f: (name, value) => camera.set(name, value),
    uniform2f: (name, ...values) => camera.set(name, values),
    viewport: (...bounds) => camera.set("viewport", bounds),
    readPixels: (_, __, ___, ____, _____, ______, pixel) => {
      pixel[0] = pixelId;
      pickedPixels.push(camera.get("viewport"));
    },
    bufferSubData: (_, offset, values) => uploads.push({ offset, values: values.slice() }),
    drawElements: (_, count, __, offset) => {
      draws += 1;
      ranges.push({ pass: camera.get("drawPass"), count, offset });
      passes.push([camera.get("drawPass"), camera.get("clipMode"), camera.get("surfaceFilter")]);
    },
    drawArrays: () => { passes.push([camera.get("drawPass"), camera.get("clipMode"), camera.get("surfaceFilter"), camera.get("dashed")]); },
    deleteProgram: () => { released += 1; },
  }, {
    get: (target, key) => target[key] ?? (() => ({})),
  });
  graphics.isContextLost = () => false;
  function node(selector) {
    if (!nodes.has(selector)) {
      const listeners = new Map();
      nodes.set(selector, {
        addEventListener: (event, handler) => listeners.set(event, handler),
        fire(event, fields) {
          listeners.get(event)?.(fields);
          flushFrame();
        },
        children: [], attributes: new Map(),
        append(...items) { this.children.push(...items); },
        replaceChildren(...items) { this.children = items; this.textContent = ""; },
        setAttribute(name, value) { this.attributes.set(name, value); },
        setPointerCapture() {},
        querySelectorAll: () => [],
        getBoundingClientRect: () => ({ left: 30, top: 50, width: 400, height: 300 }),
        querySelector: node, getContext: () => { contextRequests += 1; return graphics; }, clientWidth: 400, clientHeight: 300,
        classList: { remove() {}, toggle() {} }, value: "", dataset: {}, style: {},
      });
    }
    return nodes.get(selector);
  }
  const window = {};
  let next = 0;
  vm.runInNewContext(source, {
    AbortController, TextDecoder, window, performance: clock, setTimeout: defer, clearTimeout: cancel,
    requestAnimationFrame(callback) {
      const id = ++nextFrame;
      frames.set(id, callback);
      pendingFrames.add(flushFrame);
      return id;
    },
    cancelAnimationFrame: (id) => frames.delete(id),
    document: { querySelector: node, createElement: (tag) => node(`${tag}-${next++}`), createTextNode: (text) => text },
    ResizeObserver: class { observe() {} },
    fetch: (url, { signal }) => new Promise((resolve) => requests.push({ signal, resolve, url })),
  });
  return {
    viewer: window.BimvModelViewer.mount({ token: "fixture" }), requests, node,
    draws: () => draws, released: () => released, contextRequests: () => contextRequests,
    pickPixel: (id) => { pixelId = id; }, pickedPixels, camera, passes, uploads, ranges,
  };
}

async function tick() {
  await new Promise((resolve) => setImmediate(resolve));
  for (const flush of [...pendingFrames]) flush();
}

function firstCategory(node) {
  return node("#model-object-results").children[0].children[0];
}

test("batched uploads preserve colors, rebased indices and selection across a large mesh", async () => {
  const { viewer, requests, node, draws, uploads, ranges, pickPixel } = browser();
  const vertexCounts = [3, 3, 8193, 3, 3];
  const descriptor = Buffer.from(JSON.stringify({
    protocol_version: 1, project: "project", revision: "batch", object_count: vertexCounts.length,
    bounds: { min: [0, 0, 0], max: [1, 1, 1] }, geometry_coverage: "complete", units: "m",
  }));
  let logicalBytes = 0;
  const meshes = vertexCounts.map((count, index) => {
    const key = Buffer.from(String(index));
    const label = Buffer.from(`Mesh ${index}`);
    const mesh = Buffer.alloc(20 + key.length + label.length + count * 12 + 12);
    [key.length, label.length, count, 3].forEach((value, i) => mesh.writeUInt32BE(value, i * 4));
    mesh.set([index, 20, 40, 255], 16);
    mesh.set(key, 20);
    mesh.set(label, 20 + key.length);
    mesh.writeUInt32LE(1, mesh.length - 8);
    mesh.writeUInt32LE(2, mesh.length - 4);
    logicalBytes += mesh.length - 16;
    return frame(2, mesh);
  });
  const footer = Buffer.alloc(32);
  [5, 8205, 15, logicalBytes].forEach((value, index) => footer.writeBigUInt64BE(BigInt(value), index * 8));
  let finish;
  viewer.selectRevision("project", "batch", "main");
  viewer.setActive(true);
  requests[0].resolve({ ok: true, body: new ReadableStream({
    start(controller) {
      controller.enqueue(Buffer.from([71, 66, 83, 67, 0, 1]));
      controller.enqueue(frame(1, descriptor));
      for (const mesh of meshes) controller.enqueue(mesh);
      finish = () => {
        controller.enqueue(frame(3, footer));
        controller.close();
      };
    },
  }) });
  await tick();
  assert.equal(draws(), 0);
  finish();
  await tick();
  assert.equal(draws(), 1);
  assert.equal(node("#model-scene-status").textContent, "Complete scene");

  const indices = uploads.filter(({ values }) => values.constructor.name === "Uint32Array");
  assert.deepEqual(indices.map(({ offset, values }) => [offset, Array.from(values)]), [
    [0, [0, 1, 2, 3, 4, 5]],
    [24, [6, 7, 8]],
    [36, [8199, 8200, 8201, 8202, 8203, 8204]],
  ]);
  const colors = uploads.filter(({ values }) => values.constructor.name === "Uint8Array");
  assert.deepEqual(colors.map(({ offset, values }) => [offset, values.length, values[0]]),
    [[0, 24, 0], [24, 32768, 2], [32792, 4, 2], [32796, 24, 3]]);
  assert.equal(colors[0].values[12], 1);
  assert.equal(colors[3].values[12], 4);

  const pointer = { pointerId: 1, isPrimary: true, button: 0, clientX: 50, clientY: 80 };
  pickPixel(4);
  node("#model-canvas").fire("pointerdown", pointer);
  node("#model-canvas").fire("pointerup", pointer);
  assert.equal(node("#model-selection").textContent, "Selected: Mesh 3");
  assert.ok(ranges.some(({ pass, count, offset }) => pass === 2 && count === 3 && offset === 36));
});

test("the viewer decodes split frames from offset views and rejects trailing data", async () => {
  for (const trailing of [false, true]) {
    const { viewer, requests, draws } = browser();
    const revision = "split-stream";
    viewer.selectRevision("project", revision, "main");
    viewer.setActive(true);
    const bytes = Buffer.concat(triangleScene(revision, true));
    requests[0].resolve({ ok: true, body: new ReadableStream({
      start(controller) {
        for (let offset = 0; offset < bytes.length;) {
          const length = offset === 0 ? 13 : Math.min(7, bytes.length - offset);
          const storage = new Uint8Array(length + 4);
          storage.set(bytes.subarray(offset, offset + length), 3);
          controller.enqueue(storage.subarray(3, 3 + length));
          offset += length;
        }
        if (trailing) controller.enqueue(new Uint8Array([0]));
        controller.close();
      },
    }) });
    await tick();
    assert.equal(draws(), trailing ? 0 : 1);
  }
});

test("a stale stream cannot draw or replace the active scene", async () => {
  const { viewer, requests, node, draws, released } = browser();
  const [firstFrame] = triangleScene("first");
  let stopFirst;
  const waiting = new Promise((_, reject) => { stopFirst = reject; });
  let firstRead = true;
  viewer.selectRevision("project", "first", "main");
  viewer.setActive(true);
  requests[0].resolve({ ok: true, body: { getReader: () => ({
    read: () => {
      if (!firstRead) return waiting;
      firstRead = false;
      return Promise.resolve({ value: firstFrame });
    },
  }) } });
  await tick();
  assert.equal(draws(), 0);

  viewer.selectRevision("project", "second", "design");
  assert.equal(requests[0].signal.aborted, true);
  assert.match(requests[1].url, /revision=second$/);
  const body = new ReadableStream({
    start(controller) {
      for (const bytes of triangleScene("second")) controller.enqueue(bytes);
      controller.close();
    },
  });
  requests[1].resolve({ ok: true, body });
  await tick();
  assert.equal(draws(), 1);
  assert.equal(node("#model-scene-status").textContent, "Complete scene");

  stopFirst(new TypeError("Stream closed"));
  await tick();
  assert.equal(released(), 1);
  assert.equal(node("#model-scene-status").textContent, "Complete scene");

  viewer.setActive(false);
  assert.equal(released(), 1);
  viewer.selectRevision("project", "third", "design");
  assert.equal(released(), 2);
  assert.equal(node("#model-object-search").disabled, true);
});

test("leaving the viewer aborts a pending request and ignores its late response", async () => {
  const { viewer, requests, node } = browser();
  viewer.selectRevision("project", "first", "main");
  viewer.setActive(true);
  viewer.setActive(false);
  assert.equal(requests[0].signal.aborted, true);
  requests[0].resolve({ ok: false, status: 503, text: async () => "Unavailable" });
  await tick();
  assert.equal(node("#model-scene-status").textContent, "Waiting");
  viewer.setActive(true);
  assert.equal(requests.length, 2);
});

test("reopening the same verified small scene reuses its buffers, camera and selection", async () => {
  const { viewer, requests, node, draws, released, camera } = browser();
  viewer.selectRevision("project", "saved", "main");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("saved", [[7, "Wall", 0, "3 m"]]));
  await tick();

  const orientation = node("#model-orientation");
  orientation.value = "left";
  orientation.fire("change");
  node("#model-section").fire("click");
  firstCategory(node).children[1].children[0].fire("click");
  const yaw = camera.get("yaw");
  const drawn = draws();

  viewer.setActive(false);
  assert.equal(draws(), drawn);
  assert.equal(released(), 0);
  viewer.selectRevision("project", "saved", "other branch");
  viewer.setActive(true);
  assert.equal(requests.length, 1);
  await tick();
  assert.ok(draws() > drawn);
  assert.equal(camera.get("yaw"), yaw);
  assert.equal(node("#model-section").attributes.get("aria-pressed"), "true");
  assert.equal(node("#model-selection").textContent, "Selected: Wall");

  viewer.setActive(false);
  let preventions = 0;
  node("#model-canvas").fire("webglcontextlost", { preventDefault() { preventions += 1; } });
  assert.equal(preventions, 1);
  assert.ok(released() > 0);
  viewer.setActive(true);
  assert.equal(requests.length, 1);
  node("#model-canvas").fire("webglcontextrestored");
  assert.equal(requests.length, 2);
  assert.match(requests[1].url, /revision=saved$/);
});

test("leaving during the decoding of a large mesh discards it before GPU upload", async () => {
  let now = 0;
  const deferred = [];
  const { viewer, requests, draws, uploads, released } = browser({
    clock: { now: () => (now += 5) },
    defer: (resume) => deferred.push(resume),
  });
  viewer.selectRevision("project", "large", "main");
  viewer.setActive(true);
  requests[0].resolve({ ok: true, body: new ReadableStream({
    start(controller) {
      for (const bytes of triangleScene("large", false, 120_000)) controller.enqueue(bytes);
      controller.close();
    },
  }) });
  await tick();
  assert.equal(deferred.length, 1);
  deferred.shift()();
  await tick();
  assert.equal(deferred.length, 1);
  assert.equal(uploads.length, 0);
  viewer.setActive(false);
  assert.equal(requests[0].signal.aborted, true);
  deferred.shift()();
  await tick();
  assert.equal(uploads.length, 0);
  assert.equal(draws(), 0);
  assert.equal(released(), 1);
});

test("hiding a scene above the retention budget releases its buffers", async () => {
  const { viewer, requests, node, released } = browser({ clock: { now: () => 0 } });
  viewer.selectRevision("project", "large", "main");
  viewer.setActive(true);
  requests[0].resolve({ ok: true, body: new ReadableStream({
    start(controller) {
      for (const bytes of triangleScene("large", false, 350000)) controller.enqueue(bytes);
      controller.close();
    },
  }) });
  await tick();
  assert.equal(node("#model-scene-status").textContent, "Complete scene");

  viewer.setActive(false);
  assert.equal(released(), 1);
  viewer.setActive(true);
  assert.equal(requests.length, 2);
});

test("missing and foreign revision scenes never initialize WebGL", async () => {
  for (const scene of [
    { ok: false, status: 503, text: async () => "No saved scene." },
    comparisonScene("foreign", [[1, "Foreign wall", 0, "3 m"]]),
  ]) {
    const { viewer, requests, node, contextRequests } = browser();
    viewer.selectRevision("project", "saved", "main");
    viewer.setActive(true);
    assert.equal(contextRequests(), 0);
    requests[0].resolve(scene);
    await tick();
    assert.equal(contextRequests(), 0);
    assert.equal(node("#model-scene-status").textContent, "Unavailable");
  }
});

test("click selects the visible object, background clears it, and drag reverses both axes", async () => {
  const { viewer, requests, node, pickPixel, pickedPixels, camera } = browser();
  viewer.selectRevision("project", "current", "main");
  viewer.setActive(true);
  requests[0].resolve({ ok: true, body: new ReadableStream({
    start(controller) {
      for (const bytes of triangleScene("current")) controller.enqueue(bytes);
      controller.close();
    },
  }) });
  await tick();

  const send = (type, x, y, overrides = {}) => node("#model-canvas").fire(type, {
    pointerId: 1, isPrimary: true, button: 0, clientX: x, clientY: y, preventDefault() {}, ...overrides,
  });
  const selection = node("#model-selection");
  const before = [camera.get("yaw"), camera.get("pitch")];
  pickPixel(1);
  send("pointerdown", 50, 80);
  send("pointermove", 51, 81);
  send("pointerup", 51, 81);
  assert.equal(selection.textContent, "Selected: wall");
  assert.deepEqual(pickedPixels, [[-21, -268, 400, 300]]);
  assert.deepEqual([camera.get("yaw"), camera.get("pitch")], before);

  pickPixel(0);
  send("pointerdown", 50, 80);
  send("pointermove", 58, 89);
  send("pointerup", 58, 89);
  assert.ok(camera.get("yaw") < before[0]);
  assert.ok(camera.get("pitch") < before[1]);
  assert.equal(pickedPixels.length, 1);
  assert.equal(selection.textContent, "Selected: wall");

  send("pointerdown", 70, 90);
  send("pointercancel", 70, 90);
  send("pointerup", 70, 90);
  assert.equal(pickedPixels.length, 1);

  send("pointerdown", 70, 90);
  send("pointerup", 70, 90);
  assert.equal(pickedPixels.length, 2);
  assert.equal(selection.textContent, "No element selected.");
});

test("the orientation follows orbit, pan tracks screen pixels and Home resets the view", async () => {
  const { viewer, requests, node, camera } = browser();
  viewer.selectRevision("project", "current", "main");
  viewer.setActive(true);
  requests[0].resolve({ ok: true, body: new ReadableStream({
    start(controller) {
      for (const bytes of triangleScene("current")) controller.enqueue(bytes);
      controller.close();
    },
  }) });
  await tick();

  const canvas = node("#model-canvas");
  const orientation = node("#model-orientation");
  const stroke = (button, shiftKey = false) => {
    const event = { pointerId: 1, isPrimary: true, button, shiftKey, preventDefault() {} };
    canvas.fire("pointerdown", { ...event, clientX: 50, clientY: 80 });
    canvas.fire("pointermove", { ...event, clientX: 90, clientY: 110 });
    canvas.fire("pointerup", { ...event, clientX: 90, clientY: 110 });
  };
  orientation.value = "top";
  orientation.fire("change");
  assert.equal(camera.get("pitch"), -Math.PI / 2);
  const cube = node("#orientation-cube");
  const top = cube.style.transform;

  stroke(1);
  assert.deepEqual(camera.get("panOffset"), [0.2, -0.2]);
  assert.equal(cube.style.transform, top);
  assert.equal(orientation.value, "top");

  stroke(1, true);
  assert.deepEqual(camera.get("panOffset"), [0.2, -0.2]);
  assert.notEqual(cube.style.transform, top);
  assert.equal(orientation.value, "custom");
  const last = cube.style.transform;
  stroke(2);
  assert.notEqual(cube.style.transform, last);

  const before = camera.get("panOffset");
  canvas.fire("wheel", { deltaY: -120, clientX: 40, clientY: 55, preventDefault() {} });
  assert.ok(camera.get("zoom") > 1);
  assert.notDeepEqual(camera.get("panOffset"), before);

  node("#model-home").fire("click");
  assert.equal(orientation.value, "home");
  assert.deepEqual(camera.get("panOffset"), [0, 0]);
  assert.equal(camera.get("zoom"), 1);
});


test("adapter details populate categories and properties; section planes affect drawing and picking", async () => {
  const { viewer, requests, node, pickPixel, passes } = browser();
  viewer.selectRevision("project", "current", "main");
  viewer.setActive(true);
  requests[0].resolve({ ok: true, body: new ReadableStream({
    start(controller) {
      for (const bytes of triangleScene("current", true)) controller.enqueue(bytes);
      controller.close();
    },
  }) });
  await tick();
  assert.equal(node("#model-coverage").textContent, "Roof omitted");
  assert.equal(firstCategory(node).children[0].textContent, "Walls (1)");
  const box = node("#model-section");
  box.fire("click");
  assert.equal(box.attributes.get("aria-pressed"), "true");
  const handles = node("#model-section-handles");
  assert.equal(handles.children.length, 6);
  handles.children[3].fire("keydown", { key: "ArrowDown", preventDefault() {} });
  assert.ok(passes.some(([mode, clip]) => mode === 0 && clip === 2));
  assert.ok(passes.some(([mode]) => mode === 5));
  const canvas = node("#model-canvas");
  const click = { pointerId: 1, isPrimary: true, button: 0, clientX: 50, clientY: 80 };
  pickPixel(1);
  canvas.fire("pointerdown", click);
  canvas.fire("pointerup", click);
  assert.ok(passes.some(([mode, clip]) => mode === 1 && clip === 1));
  assert.deepEqual(node("#model-properties").children[0].children.map((row) => row.textContent),
    ["Category", "Walls", "Name", "South wall", "Type", "Brick", "Height", "3 m"]);
  box.fire("click");
  assert.equal(handles.hidden, true);
});


function comparisonScene(revision, objects, settings = {}, wireVersion = 2) {
  const descriptor = {
    project: "project", revision, protocol_version: 1, object_count: objects.length,
    bounds: { min: [0, 0, 0], max: [10, 5, 5] },
    identity_coverage: "permanent", geometry_coverage: "complete", units: "m", geometry_scope: "Model",
    coordinate_system: "Y up", adapter_declaration: "adapter", generator_id: "test", generator_version: "1",
    ...settings,
  };
  const json = (kind, data) => frame(kind, Buffer.from(JSON.stringify(data)));
  const frames = [Buffer.from([71, 66, 83, 67, 0, wireVersion]), json(1, descriptor), json(4, {
    omissions: descriptor.geometry_coverage === "partial" ? ["One layer is missing."] : [],
  })];
  let bytes = 0;
  for (const [key, name, x, height, element_key] of objects) {
    frames.push(json(5, { category: "Walls", name, type_name: "Brick", material: null, element_key,
      properties: Array.isArray(height) ? height : [{ name: "Height", value: height }] }));
    const label = Buffer.from(name);
    const mesh = Buffer.alloc(20 + 1 + label.length + 36 + 12);
    for (const [index, value] of [1, label.length, 3, 3].entries()) mesh.writeUInt32BE(value, index * 4);
    mesh.fill(255, 16, 20);
    mesh[20] = key;
    label.copy(mesh, 21);
    const positions = [x, 0, 0, x + 1, 0, 0, x, 1, 0];
    const start = 21 + label.length;
    positions.forEach((value, i) => mesh.writeFloatLE(value, start + 4 * i));
    [0, 1, 2].forEach((value, i) => mesh.writeUInt32LE(value, start + 36 + 4 * i));
    frames.push(frame(2, mesh));
    bytes += mesh.length - 16;
  }
  const footer = Buffer.alloc(32);
  [objects.length, objects.length * 3, objects.length * 3, bytes].forEach((value, i) => footer.writeBigUInt64BE(BigInt(value), i * 8));
  frames.push(frame(3, footer));
  return { ok: true, body: new ReadableStream({
    start(controller) {
      for (const bytes of frames) controller.enqueue(bytes);
      controller.close();
    },
  }) };
}

test("an exact-revision preview remains interactive and refines the selected permanent element", async () => {
  const { viewer, requests, node, camera } = browser();
  viewer.selectRevision("project", "saved", "main");
  viewer.setActive(true);
  assert.match(requests[0].url, /level=auto&revision=saved$/);
  requests[0].resolve({
    ...comparisonScene("saved", [[7, "Coarse wall", 0, "3 m"]], { geometry_coverage: "partial" }),
    headers: new Headers({ "X-Bimv-Scene-Level": "preview" }),
  });
  await tick();
  assert.match(node("#model-scene-status").textContent, /^Coarse preview/);
  assert.match(node("#model-coverage").textContent, /One layer is missing/);
  assert.match(requests[1].url, /scene\?revision=saved$/);

  const orientation = node("#model-orientation");
  orientation.value = "left";
  orientation.fire("change");
  const yaw = camera.get("yaw");
  node("#model-section").fire("click");
  firstCategory(node).children[1].children[0].fire("click");
  assert.equal(node("#model-selection").textContent, "Selected: Coarse wall");

  requests[1].resolve(comparisonScene("saved", [[1, "Other wall", 0, "2 m"], [7, "Detailed wall", 2, "3 m"]]));
  await tick();
  assert.equal(node("#model-scene-status").textContent, "Complete scene");
  assert.equal(node("#model-selection").textContent, "Selected: Detailed wall");
  assert.equal(camera.get("yaw"), yaw);
  assert.equal(node("#model-section").attributes.get("aria-pressed"), "true");
});

test("incompatible detail leaves the preview and coverage in place", async () => {
  const { viewer, requests, node, draws } = browser();
  viewer.selectRevision("project", "saved", "main");
  viewer.setActive(true);
  requests[0].resolve({
    ...comparisonScene("saved", [[7, "Coarse wall", 0, "3 m"]], { geometry_coverage: "partial" }),
    headers: new Headers({ "X-Bimv-Scene-Level": "preview" }),
  });
  await tick();
  assert.equal(draws(), 1);
  requests[1].resolve(comparisonScene("saved", [[7, "Another view", 2, "3 m"]], { geometry_scope: "Roof" }));
  await tick();
  assert.equal(node("#model-scene-status").textContent, "Preview only");
  assert.match(node("#model-coverage").textContent, /One layer is missing\..*different view/);
  assert.equal(draws(), 1);
});

test("the overlay classifies stable identities and a list row centers the changed geometry", async () => {
  const { viewer, requests, node, draws, camera, passes } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  assert.match(requests[0].url, /revision=before$/);
  const oldProperties = [
    { name: "Height", value: "3 m" },
    { name: "Tag", value: "A" },
    { name: "Tag", value: "B" },
    { name: "Legacy", value: "Retired" },
  ];
  const newProperties = [
    { name: "Height", value: "4 m" },
    { name: "Tag", value: "A" },
    { name: "Tag", value: "C" },
    { name: "New", value: "" },
  ];
  requests[0].resolve(comparisonScene("before", [[1, "Courtyard", 0, "3 m"], [2, "Divider", 2, oldProperties], [3, "Old wall", 4, "3 m"]]));
  await tick();
  assert.equal(draws(), 0);
  assert.match(requests[1].url, /revision=after$/);
  requests[1].resolve(comparisonScene("after", [[1, "Courtyard", 0, "3 m"], [2, "Divider", 2, newProperties], [4, "New wall", 6, "3 m"]]));
  await tick();
  assert.equal(node("#model-scene-status").textContent, "3D comparison");
  assert.deepEqual(node("#model-diff-legend").children.map((child) => child.textContent),
    ["Added 1", "Modified 1", "Removed 1", "Unchanged 1"]);
  assert.deepEqual(passes.slice(0, 3), [[7, 0, 1], [7, 0, 1], [7, 0, 2]]);
  assert.ok(passes.every(([mode]) => mode !== 8)); // Only a property changed.
  const list = node("#model-diff-results");
  assert.deepEqual(list.children.map((row) => row.className), ["model-diff-row modified", "model-diff-row added", "model-diff-row removed"]);
  list.children[0].fire("click");
  assert.equal(node("#model-selection").textContent, "Selected: Divider");
  assert.ok(camera.get("panOffset").some((value) => value !== 0));
  const [present, previous, changed] = node("#model-properties").children;
  assert.ok(present.children.some((row) => row.textContent === "4 m"));
  assert.ok(previous.children[1].children.some((row) => row.textContent === "3 m"));
  assert.equal(changed.children[0].textContent, "Changed properties");
  assert.deepEqual(changed.children[2].children.map((row) => row.children.map((cell) => cell.textContent)),
    [["Height", "3 m", "4 m"], ["Tag", "B", "C"], ["New", "Absent", ""], ["Legacy", "Retired", "Absent"]]);
});

test("comparison search matches canonical text and preserves bidirectional names", async () => {
  const { viewer, requests, node } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", [[1, "مخطط Café", 0, "3 m"]]));
  await tick();
  requests[1].resolve(comparisonScene("after", [[1, "مخطط Café", 1, "3 m"]]));
  await tick();
  const search = node("#model-diff-search");
  search.value = "CAFE\u0301";
  search.fire("input");
  const results = node("#model-diff-results");
  assert.equal(results.children.length, 1);
  const label = results.children[0].children[0];
  assert.equal(label.textContent, "مخطط Café");
  assert.equal(label.attributes.get("dir"), "auto");
  results.children[0].fire("click");
  const properties = node("#model-properties").children[0];
  const name = properties.children.find((field) => field.textContent === "مخطط Café");
  assert.equal(name.attributes.get("dir"), "auto");
});

test("partial coverage does not claim additions or removals", async () => {
  const { viewer, requests, node } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", [[1, "Shared", 0, "3 m"], [2, "Only base", 2, "3 m"]], { geometry_coverage: "partial" }));
  await tick();
  requests[1].resolve(comparisonScene("after", [[1, "Shared", 1, "3 m"], [3, "Only target", 2, "3 m"]]));
  await tick();
  assert.match(node("#model-coverage").textContent, /cannot be confirmed/);
  assert.match(node("#model-coverage").textContent, /^Base revision: One layer is missing\./);
  assert.doesNotMatch(node("#model-coverage").textContent, /Target revision/);
  assert.deepEqual(node("#model-diff-legend").children.map((child) => child.textContent),
    ["Added 0", "Modified 1", "Removed 0", "Unchanged 0", "Coverage unknown 2", "Previous geometry"]);
  assert.equal(node("#model-diff-results").children.length, 1);
});

test("partial grouped comparisons distinguish missing parts from confirmed geometry changes", async () => {
  const { viewer, requests, node, ranges } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", [
    [1, "Wall", 0, "3 m", "aa"], [2, "Wall", 1, "3 m", "aa"],
    [3, "Column", 4, "3 m", "bb"], [4, "Column", 5, "3 m", "bb"],
  ], { geometry_coverage: "partial" }, 3));
  await tick();
  requests[1].resolve(comparisonScene("after", [
    [1, "Wall", 0, "3 m", "aa"], [3, "Column", 6, "3 m", "bb"],
  ], { geometry_coverage: "partial" }, 3));
  await tick();
  assert.deepEqual(node("#model-diff-legend").children.map((child) => child.textContent),
    ["Added 0", "Modified 1", "Removed 0", "Unchanged 0", "Coverage unknown 1", "Previous geometry"]);
  assert.equal(node("#model-diff-results").children.length, 1);
  assert.equal(node("#model-diff-results").children[0].children[0].textContent, "Column");
  const ghosts = ranges.filter(({ pass }) => pass === 8);
  assert.ok(ghosts.length > 0 && ghosts.every(({ count }) => count === 3));
});

test("incompatible scene identities, generators and duplicate keys fail before drawing", async () => {
  for (const [settings, objects, message] of [
    [{ identity_coverage: "representation_only" }, [[1, "Shared", 0, "3 m"]], /permanent element identities/],
    [{ coordinate_system: "Z up" }, [[1, "Shared", 0, "3 m"]], /coordinate system/],
    [{}, [[1, "Shared", 0, "3 m"], [1, "Duplicate", 0, "3 m"]], /repeated element identity/],
  ]) {
    const { viewer, requests, node, draws } = browser();
    viewer.selectComparison("project", "before", "after", "base", "target");
    viewer.setActive(true);
    requests[0].resolve(comparisonScene("before", [[1, "Shared", 0, "3 m"]]));
    await tick();
    requests[1].resolve(comparisonScene("after", objects, settings));
    await tick();
    assert.match(node("p").textContent, message);
    assert.equal(draws(), 0);
  }
});


test("branches with the same revision share a single scene load", async () => {
  const { viewer, requests, node } = browser();
  viewer.selectComparison("project", "same", "same", "main", "copy");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("same", [[1, "Shared", 0, "3 m"]], { identity_coverage: "representation_only" }));
  await tick();
  assert.equal(requests.length, 1);
  assert.deepEqual(node("#model-diff-legend").children.map((child) => child.textContent),
    ["Added 0", "Modified 0", "Removed 0", "Unchanged 1"]);
});

test("a failed target does not display a partial comparison", async () => {
  const { viewer, requests, node, draws } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", [[1, "Shared", 0, "3 m"]]));
  await tick();
  requests[1].resolve({ ok: false, status: 500, text: async () => "No saved scene." });
  await tick();
  assert.equal(node("p").textContent, "Target revision: No saved scene.");
  assert.equal(node("#model-diff-legend").hidden, true);
  assert.equal(draws(), 0);
});


test("spatial comparison matches permanent elements without inferring additions or removals", async () => {
  const { viewer, requests, node } = browser();
  const baseTile = "a".repeat(64), targetTile = "b".repeat(64), distantTile = "c".repeat(64);
  const distantBase = "d".repeat(64);
  const local = { min: [0, 0, 0], max: [10, 5, 5] };
  const distant = { min: [50, 0, 0], max: [60, 5, 5] };
  const block = (bounds) => ({ bounds, geometry_coverage: "partial" });
  const baseEntries = { [baseTile]: { bounds: local, mesh_count: 2 },
    [distantBase]: { bounds: distant, mesh_count: 1 } };
  const targetEntries = { [distantTile]: { bounds: distant, mesh_count: 1 },
    [targetTile]: { bounds: local, mesh_count: 2 } };
  const replyIndex = (revision, tiles) => ({
    ok: true, headers: new Headers({ "X-Bimv-Scene-Level": "spatial" }), json: async () => ({ version: 1, project: "project", revision, tiles }),
  });
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  assert.match(requests[0].url, /level=comparison&revision=before$/);
  requests[0].resolve(replyIndex("before", baseEntries));
  await tick();
  assert.ok(requests[1].url.endsWith("tile=" + baseTile));
  requests[1].resolve(comparisonScene("before", [
    [1, "Moved wall", 0, "3 m", "aa"], [2, "Base only", 3, "3 m", "bb"],
  ], block(local), 3));
  await tick();
  requests[2].resolve(replyIndex("after", targetEntries));
  await tick();
  assert.ok(requests[3].url.endsWith("tile=" + targetTile));
  requests[3].resolve(comparisonScene("after", [
    [1, "Moved wall", 1, "3 m", "aa"], [3, "Target only", 4, "3 m", "cc"],
  ], block(local), 3));
  await tick();
  assert.equal(requests.length, 4);
  assert.equal(node("#model-scene-status").textContent, "Partial comparison");
  assert.deepEqual(node("#model-diff-legend").children.map((item) => item.textContent),
    ["Added 0", "Modified 1", "Removed 0", "Unchanged 0", "Coverage unknown 2", "Previous geometry"]);
  assert.match(node("#model-coverage").textContent, /addition or removal cannot be confirmed/);

  const selector = node("#model-region");
  assert.deepEqual(selector.children.map((option) => option.value), [baseTile, distantBase]);
  assert.equal(selector.value, baseTile);
  selector.value = distantBase;
  selector.fire("change");
  requests[4].resolve(replyIndex("before", baseEntries));
  await tick();
  assert.ok(requests[5].url.endsWith("tile=" + distantBase));
  requests[5].resolve(comparisonScene("before", [[4, "Distant wall", 51, "3 m", "dd"]], block(distant), 3));
  await tick();
  requests[6].resolve(replyIndex("after", targetEntries));
  await tick();
  assert.ok(requests[7].url.endsWith("tile=" + distantTile));
  requests[7].resolve(comparisonScene("after", [[4, "Distant wall", 52, "3 m", "dd"]], block(distant), 3));
  await tick();
  assert.equal(requests.length, 8);
  assert.equal(selector.value, distantBase);
  assert.deepEqual(node("#model-diff-legend").children.map((item) => item.textContent),
    ["Added 0", "Modified 1", "Removed 0", "Unchanged 0", "Previous geometry"]);
});

test("a spatial comparison prioritizes nearby blocks and reports the coverage limit", async () => {
  const { viewer, requests, node } = browser();
  const baseKey = "a".repeat(64);
  const baseBounds = { min: [0, 0, 0], max: [20, 2, 2] };
  const indexResponse = (revision, tiles) => ({
    ok: true, headers: new Headers({ "X-Bimv-Scene-Level": "spatial" }),
    json: async () => ({ version: 1, project: "project", revision, tiles }),
  });
  const targets = Array.from({ length: 9 }, (_, x) => [
    String(x).repeat(64), { bounds: { min: [x, 0, 0], max: [x + 1, 2, 2] }, mesh_count: 1 },
  ]);
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(indexResponse("before", { [baseKey]: { bounds: baseBounds, mesh_count: 1 } }));
  await tick();
  requests[1].resolve(comparisonScene("before", [[20, "Base", 0, "3 m", "aa"]],
    { bounds: baseBounds, geometry_coverage: "partial" }, 3));
  await tick();
  requests[2].resolve(indexResponse("after", Object.fromEntries(targets)));
  for (let x = 8; x > 0; x--) {
    await tick();
    const [key, { bounds }] = targets[x];
    const request = requests[11 - x];
    assert.ok(request.url.endsWith("tile=" + key));
    request.resolve(comparisonScene("after", [[x, "Target", x, "3 m", "0" + x]],
      { bounds, geometry_coverage: "partial" }, 3));
  }
  await tick();
  assert.equal(requests.length, 11);
  assert.match(node("#model-coverage").textContent, /1 overlapping scene block was outside the comparison limit/);
});

test("moved geometry draws the previous mesh with a dashed outline and respects section clipping", async () => {
  const { viewer, requests, node, passes, camera } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", [[1, "Wall", 0, "3 m"]]));
  await tick();
  requests[1].resolve(comparisonScene("after", [[1, "Wall", 3, "3 m"]]));
  await tick();
  assert.deepEqual(node("#model-diff-legend").children.map((child) => child.textContent),
    ["Added 0", "Modified 1", "Removed 0", "Unchanged 0", "Previous geometry"]);
  assert.equal(node("#model-diff-results").children.length, 1);
  // There are no unchanged objects to draw in the translucent context pass.
  assert.deepEqual(passes.filter(([mode]) => mode === 7 || mode === 8),
    [[8, 0, 0], [8, 0, 0], [7, 0, 2]]);
  assert.ok(passes.some(([mode, , , dashed]) => mode === 3 && dashed === 1));
  node("#model-diff-results").children[0].fire("click");
  const currentPan = [...camera.get("panOffset")];
  const actions = node("#model-properties").children[1].children;
  assert.equal(actions[0].textContent, "Center on previous geometry");
  assert.equal(actions[1].textContent, "Center on current geometry");
  actions[0].fire("click");
  assert.notDeepEqual(camera.get("panOffset"), currentPan);
  actions[1].fire("click");
  assert.ok(camera.get("panOffset").every((value, i) => Math.abs(value - currentPan[i]) < 1e-8));
  assert.equal(node("#model-selection").textContent, "Selected: Wall");
  node("#model-section").fire("click");
  assert.ok(passes.some(([mode, clip]) => mode === 8 && clip === 1));
});

test("grouped comparisons ignore mesh reorder and retain all previous parts of a moved element", async () => {
  const { viewer, requests, node, passes } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", [
    [1, "Wall", 0, "3 m", "aa"], [2, "Wall", 1, "3 m", "aa"],
    [3, "Column", 4, "3 m", "bb"], [4, "Column", 5, "3 m", "bb"],
  ], {}, 3));
  await tick();
  requests[1].resolve(comparisonScene("after", [
    [1, "Wall", 1, "3 m", "aa"], [2, "Wall", 0, "3 m", "aa"],
    [3, "Column", 6, "3 m", "bb"],
  ], {}, 3));
  await tick();
  assert.deepEqual(node("#model-diff-legend").children.map((child) => child.textContent),
    ["Added 0", "Modified 1", "Removed 0", "Unchanged 1", "Previous geometry"]);
  const rows = node("#model-diff-results").children;
  assert.equal(rows.length, 1);
  rows[0].fire("click");
  assert.equal(node("#model-selection").textContent, "Selected: Column");
  assert.ok(passes.some(([mode, , , dashed]) => mode === 3 && dashed === 1));
});

test("previous geometry can be limited to the selected element or hidden", async () => {
  const { viewer, requests, node, passes, ranges } = browser();
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", [[1, "Wall", 0, "3 m"], [2, "Column", 2, "3 m"]]));
  await tick();
  requests[1].resolve(comparisonScene("after", [[1, "Wall", 1, "3 m"], [2, "Column", 3, "3 m"]]));
  await tick();
  const control = node("#model-previous-visibility");
  assert.equal(node("#model-previous-options").hidden, false);
  assert.equal(control.value, "all");
  passes.length = 0;
  ranges.length = 0;
  control.value = "selected";
  control.fire("change");
  assert.ok(passes.every(([mode]) => mode !== 8));

  node("#model-diff-results").children[1].fire("click");
  assert.equal(node("#model-selection").textContent, "Selected: Column");
  assert.deepEqual(passes.filter(([mode]) => mode === 8), [[8, 0, 0], [8, 0, 0]]);
  assert.ok(passes.some(([mode, , , dashed]) => mode === 3 && dashed === 1));
  assert.deepEqual(ranges.filter(({ pass }) => pass === 8), [
    { pass: 8, count: 3, offset: 12 },
    { pass: 8, count: 3, offset: 12 },
  ]);

  passes.length = 0;
  control.value = "hidden";
  control.fire("change");
  assert.ok(passes.every(([mode, , , dashed]) => mode !== 8 && !(mode === 3 && dashed === 1)));
  assert.equal(node("#model-selection").textContent, "Selected: Column");
});

test("one element row and selection survive refinement with interleaved mesh parts", async () => {
  const { viewer, requests, node } = browser();
  viewer.selectRevision("project", "saved", "main");
  viewer.setActive(true);
  requests[0].resolve({
    ...comparisonScene("saved", [[7, "Coarse wall", 0, "3 m", "aa"]],
      { geometry_coverage: "partial" }, 3),
    headers: new Headers({ "X-Bimv-Scene-Level": "preview" }),
  });
  await tick();
  firstCategory(node).children[1].children[0].fire("click");
  requests[1].resolve(comparisonScene("saved", [
    [1, "Detailed wall", 0, "3 m", "aa"],
    [7, "Other wall", 2, "3 m", "bb"],
    [2, "Detailed wall", 4, "3 m", "aa"],
  ], {}, 3));
  await tick();
  const group = firstCategory(node);
  assert.equal(group.children[0].textContent, "Walls (2)");
  assert.equal(group.children[1].children.length, 2);
  assert.equal(node("#model-selection").textContent, "Selected: Detailed wall");
});

test("leaving a grouped comparison during its upload discards the candidate", async () => {
  let now = 0;
  const deferred = [];
  const { viewer, requests, draws, released } = browser({
    clock: { now: () => (now += 10) },
    defer: (resume) => deferred.push(resume),
  });
  const scene = [[1, "Wall", 0, "3 m", "aa"], [2, "Wall", 1, "3 m", "aa"]];
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", scene, {}, 3));
  await tick();
  requests[1].resolve(comparisonScene("after", scene, {}, 3));
  await tick();
  assert.equal(deferred.length, 1);
  assert.equal(draws(), 0);
  viewer.setActive(false);
  assert.equal(requests[1].signal.aborted, true);
  deferred.shift()();
  await tick();
  assert.equal(draws(), 0);
  assert.ok(released() > 0);
});

test("a single element with many parts yields before all its comparison uploads", async () => {
  let now = 0;
  const deferred = [];
  const { viewer, requests, draws, released } = browser({
    clock: { now: () => (now += 10) },
    defer: (resume) => deferred.push(resume),
  });
  const scene = Array.from({ length: 96 }, (_, i) => [i, "Wall", i % 8, "3 m", "aa"]);
  viewer.selectComparison("project", "before", "after", "base", "target");
  viewer.setActive(true);
  requests[0].resolve(comparisonScene("before", scene, {}, 3));
  await tick();
  const moved = scene.map(([key, name, x, height, element]) => [key, name, x + 1, height, element]);
  requests[1].resolve(comparisonScene("after", moved, {}, 3));
  await tick();

  // The target and previous geometry share one element. Yield again
  // before that element completes, rather than only after all its parts.
  for (let i = 0; i < 3; i += 1) {
    assert.equal(deferred.length, 1);
    assert.equal(draws(), 0);
    deferred.shift()();
    await tick();
  }
  assert.equal(deferred.length, 1);
  viewer.setActive(false);
  assert.equal(requests[1].signal.aborted, true);
  deferred.shift()();
  await tick();
  assert.equal(draws(), 0);
  assert.ok(released() > 0);
});

test("opening a spatial-only revision loads the central region first", async () => {
  const { viewer, requests, node } = browser({ defer: () => 1, cancel: () => {} });
  const left = "a".repeat(64), center = "b".repeat(64), right = "c".repeat(64);
  const a = { min: [0, 0, 0], max: [1, 1, 0] };
  const b = { min: [4, 0, 0], max: [5, 1, 0] };
  const c = { min: [8, 0, 0], max: [9, 1, 0] };
  viewer.selectRevision("project", "saved", "main");
  viewer.setActive(true);
  requests[0].resolve({
    ok: true, headers: new Headers({ "X-Bimv-Scene-Level": "spatial" }),
    json: async () => ({
      version: 1, project: "project", revision: "saved",
      tiles: { [right]: { bounds: c, mesh_count: 1 }, [left]: { bounds: a, mesh_count: 1 },
        [center]: { bounds: b, mesh_count: 1 } },
    }),
  });
  await tick();
  assert.equal(requests.length, 2);
  assert.ok(requests[1].url.endsWith("revision=saved&tile=" + center));
  requests[1].resolve(comparisonScene("saved", [[7, "Central wall", 4, "3 m", "aa"]],
    { geometry_coverage: "partial", bounds: b }, 3));
  await tick();
  assert.equal(node("#model-scene-status").textContent, "Region view");
  assert.equal(node("#model-region").value, center);
  assert.deepEqual(node("#model-region").children.map((option) => option.value), [left, center, right]);
  assert.equal(node("#model-region-follow").checked, true);
});

test("browsing regions loads only the selected block and abandons the previous request", async () => {
  const { viewer, requests, node } = browser();
  const near = "a".repeat(64);
  const far = "b".repeat(64);
  const nearBounds = { min: [0, 0, 0], max: [1, 1, 0] };
  const farBounds = { min: [4, 0, 0], max: [5, 1, 0] };
  viewer.selectRevision("project", "saved", "main");
  viewer.setActive(true);
  node("#model-regions").fire("click");
  assert.match(requests[1].url, /\/api\/scene-tiles\?revision=saved$/);
  requests[1].resolve({ ok: true, json: async () => ({
    version: 1, project: "project", revision: "saved",
    tiles: { [far]: { bounds: farBounds, mesh_count: 1 }, [near]: { bounds: nearBounds, mesh_count: 1 } },
  }) });
  await tick();
  const regions = node("#model-region");
  assert.deepEqual(regions.children.map((option) => option.value), ["", near, far]);
  regions.value = near;
  regions.fire("change");
  assert.equal(requests[0].signal.aborted, true);
  assert.match(requests[2].url, new RegExp(`revision=saved&tile=${near}$`));
  regions.value = far;
  regions.fire("change");
  assert.equal(requests[2].signal.aborted, true);
  assert.match(requests[3].url, new RegExp(`revision=saved&tile=${far}$`));
  requests[3].resolve(comparisonScene("saved", [[7, "Far wall", 4, "3 m", "aa"]],
    { geometry_coverage: "partial", bounds: farBounds }, 3));
  await tick();
  assert.equal(node("#model-scene-status").textContent, "Region view");
  assert.match(node("#model-coverage").textContent, /One layer is missing/);
  assert.equal(firstCategory(node).children[1].children[0].textContent, "Far wall");

  regions.value = "";
  regions.fire("change");
  assert.match(requests[4].url, /\/api\/scene\?/);
  regions.value = far;
  regions.fire("change");
  await tick();
  assert.equal(requests[4].signal.aborted, true);
  assert.equal(requests.length, 5);
  assert.equal(node("#model-scene-status").textContent, "Region view");
});

test("adjacent regions share one copy of each mesh and reject inconsistent overlaps", async () => {
  for (const mismatch of [false, true]) {
    const { viewer, requests, node } = browser();
    const left = "a".repeat(64);
    const right = "b".repeat(64);
    const leftBounds = { min: [0, 0, 0], max: [3, 1, 0] };
    const rightBounds = { min: [2, 0, 0], max: [6, 1, 0] };
    viewer.selectRevision("project", "saved", "main");
    viewer.setActive(true);
    node("#model-regions").fire("click");
    requests[1].resolve({ ok: true, json: async () => ({
      version: 1, project: "project", revision: "saved",
      tiles: { [left]: { bounds: leftBounds, mesh_count: 2 }, [right]: { bounds: rightBounds, mesh_count: 2 } },
    }) });
    await tick();
    node("#model-region-nearby").checked = true;
    const select = node("#model-region");
    select.value = left;
    select.fire("change");
    requests[2].resolve(comparisonScene("saved", [[1, "Left wall", 0, "3 m", "aa"], [2, "Shared wall", 2, "3 m", "bb"]],
      { bounds: leftBounds, geometry_coverage: "partial" }, 3));
    await tick();
    assert.match(requests[3].url, new RegExp(`tile=${right}$`));
    requests[3].resolve(comparisonScene("saved", [[2, "Shared wall", 2, mismatch ? "4 m" : "3 m", "bb"],
      [3, "Right wall", 5, "3 m", "cc"]], { bounds: rightBounds, geometry_coverage: "partial" }, 3));
    await tick();
    if (mismatch) {
      assert.match(node("p").textContent, /Overlapping regions disagree/);
    } else {
      assert.equal(node("#model-scene-status").textContent, "Region view · 2 blocks");
      const walls = firstCategory(node).children[1].children;
      assert.deepEqual(walls.map((row) => row.textContent), ["Left wall", "Shared wall", "Right wall"]);
      assert.match(node("#model-scene-description").textContent, /^3 visible elements/);
    }
  }
});

test("camera following loads visible regions without clearing or moving the current view", async () => {
  const timers = new Map();
  let nextTimer = 0;
  const { viewer, requests, node, camera } = browser({
    defer: (callback) => {
      timers.set(++nextTimer, callback);
      return nextTimer;
    },
    cancel: (id) => timers.delete(id),
  });
  const flushTimer = () => {
    const [id, callback] = timers.entries().next().value;
    timers.delete(id);
    callback();
  };
  const left = "a".repeat(64), right = "b".repeat(64);
  const a = { min: [0, 0, 0], max: [1, 1, 0] };
  const b = { min: [4, 0, 0], max: [5, 1, 0] };
  const block = (key, name, x, bounds) => comparisonScene("saved", [[key, name, x, "3 m", "0" + key]],
    { bounds, geometry_coverage: "partial" }, 3);
  viewer.selectRevision("project", "saved", "main");
  viewer.setActive(true);
  node("#model-regions").fire("click");
  requests[1].resolve({ ok: true, json: async () => ({
    version: 1, project: "project", revision: "saved",
    tiles: { [left]: { bounds: a, mesh_count: 1 }, [right]: { bounds: b, mesh_count: 1 } },
  }) });
  await tick();
  node("#model-region").value = left;
  node("#model-region").fire("change");
  requests[2].resolve(block(1, "Left wall", 0, a));
  await tick();
  const follow = node("#model-region-follow");
  follow.checked = true;
  follow.fire("change");
  flushTimer();
  await tick();
  assert.equal(requests.length, 4);
  assert.match(requests[3].url, new RegExp(`tile=${right}$`));

  const canvas = node("#model-canvas");
  const event = { pointerId: 1, isPrimary: true, button: 1, shiftKey: false, preventDefault() {} };
  canvas.fire("pointerdown", { ...event, clientX: 50, clientY: 80 });
  canvas.fire("pointerup", { ...event, clientX: 70, clientY: 80 });
  assert.equal(node("#model-scene-status").textContent, "Region view");
  assert.deepEqual(camera.get("panOffset"), [0.1, 0]);
  requests[3].resolve(block(2, "Right wall", 4, b));
  await tick();
  assert.equal(node("#model-scene-status").textContent, "Region view · 2 blocks");
  assert.deepEqual(camera.get("panOffset"), [0.1, 0]);
  flushTimer();
  assert.equal(requests.length, 4);
});
