// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const source = readFileSync(path.join(__dirname, "../src/webui/model_viewer.js"), "utf8");

function frame(kind, bytes) {
  const header = Buffer.alloc(5);
  header[0] = kind;
  header.writeUInt32BE(bytes.length, 1);
  return Buffer.concat([header, bytes]);
}

function triangleScene(revision, present = false) {
  const descriptor = Buffer.from(JSON.stringify({
    protocol_version: 1, project: "project", revision, object_count: 1,
    bounds: { min: [0, 0, 0], max: [1, 1, 0] },
    geometry_coverage: present ? "partial" : "complete", identity_coverage: "none", units: "m",
  }));
  const triangle = Buffer.alloc(20 + 1 + 4 + 36 + 12);
  for (const [index, value] of [1, 4, 3, 3].entries()) triangle.writeUInt32BE(value, index * 4);
  triangle.fill(255, 16, 20);
  triangle.write("kwall", 20);
  triangle.writeFloatLE(1, 25 + 12);
  triangle.writeFloatLE(1, 25 + 28);
  triangle.writeUInt32LE(1, 25 + 36 + 4);
  triangle.writeUInt32LE(2, 25 + 36 + 8);
  const footer = Buffer.alloc(32);
  for (const [index, value] of [1n, 3n, 3n, 57n].entries()) footer.writeBigUInt64BE(value, index * 8);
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

function browser() {
  const nodes = new Map();
  const requests = [];
  const pickedPixels = [];
  const camera = new Map();
  let pixelId = 0;
  let draws = 0;
  let released = 0;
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
    drawElements: () => { draws += 1; passes.push([camera.get("drawPass"), camera.get("clipMode")]); },
    drawArrays: () => { passes.push([camera.get("drawPass"), camera.get("clipMode")]); },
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
        fire: (event, fields) => listeners.get(event)?.(fields),
        children: [], attributes: new Map(),
        append(...items) { this.children.push(...items); },
        replaceChildren() { this.children = []; this.textContent = ""; },
        setAttribute(name, value) { this.attributes.set(name, value); },
        setPointerCapture() {},
        querySelectorAll: () => [],
        getBoundingClientRect: () => ({ left: 30, top: 50, width: 400, height: 300 }),
        querySelector: node, getContext: () => graphics, clientWidth: 400, clientHeight: 300,
        classList: { remove() {}, toggle() {} }, value: "", dataset: {}, style: {},
      });
    }
    return nodes.get(selector);
  }
  const window = {};
  let next = 0;
  vm.runInNewContext(source, {
    AbortController, TextDecoder, window,
    document: { querySelector: node, createElement: (tag) => node(`${tag}-${next++}`), createTextNode: (text) => text },
    ResizeObserver: class { observe() {} },
    fetch: (url, { signal }) => new Promise((resolve) => requests.push({ signal, resolve, url })),
  });
  return {
    viewer: window.GitBModelViewer.mount({ token: "fixture" }), requests, node,
    draws: () => draws, released: () => released,
    pickPixel: (id) => { pixelId = id; }, pickedPixels, camera, passes,
  };
}

const tick = () => new Promise((resolve) => setImmediate(resolve));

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
  assert.equal(node("#model-object-results").children[0].children[0].textContent, "Walls (1)");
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
