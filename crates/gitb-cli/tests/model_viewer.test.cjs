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

function triangleScene(revision) {
  const descriptor = Buffer.from(JSON.stringify({
    protocol_version: 1, project: "project", revision, object_count: 1,
    bounds: { min: [0, 0, 0], max: [1, 1, 0] },
    geometry_coverage: "complete", identity_coverage: "none", units: "m",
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
  return [
    Buffer.concat([Buffer.from([71, 66, 83, 67, 0, 1]), frame(1, descriptor), frame(2, triangle)]),
    frame(3, footer),
  ];
}

function browser() {
  const nodes = new Map();
  const requests = [];
  let draws = 0;
  let released = 0;
  const graphics = new Proxy({
    NO_ERROR: 0,
    getError: () => 0,
    getShaderParameter: () => true,
    getProgramParameter: () => true,
    getAttribLocation: () => 0,
    drawElements: () => { draws += 1; },
    deleteProgram: () => { released += 1; },
  }, {
    get: (target, key) => target[key] ?? (() => ({})),
  });
  graphics.isContextLost = () => false;
  function node(selector) {
    if (!nodes.has(selector)) {
      nodes.set(selector, {
        addEventListener() {}, append() {}, replaceChildren() {}, setAttribute() {},
        querySelector: node, getContext: () => graphics, clientWidth: 400, clientHeight: 300,
        classList: { remove() {}, toggle() {} }, value: "",
      });
    }
    return nodes.get(selector);
  }
  const window = {};
  vm.runInNewContext(source, {
    AbortController, TextDecoder, window,
    document: { querySelector: node, createElement: node },
    ResizeObserver: class { observe() {} },
    fetch: (url, { signal }) => new Promise((resolve) => requests.push({ signal, resolve, url })),
  });
  return {
    viewer: window.GitBModelViewer.mount({ token: "fixture" }), requests, node,
    draws: () => draws, released: () => released,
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
