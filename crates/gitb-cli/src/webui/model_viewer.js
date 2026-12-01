// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
(() => {
  "use strict";

  const MAX_SCENE_BYTES = 512 * 1024 * 1024;
  const MAX_OBJECTS = 100_000;
  const MAX_VERTICES = 10_000_000;
  const MAX_INDICES = 30_000_000;
  const MAX_LABEL_BYTES = 1024;
  const MAX_KEY_BYTES = 4096;
  const decoder = new TextDecoder("utf-8", { fatal: true });

  class SceneReader {
    constructor(reader) {
      this.reader = reader;
      this.chunks = [];
      this.offset = 0;
      this.received = 0;
      this.done = false;
    }

    async readExact(length) {
      if (!Number.isSafeInteger(length) || length < 0 || length > MAX_SCENE_BYTES) {
        throw new Error("The scene contains an invalid frame size.");
      }
      const output = new Uint8Array(length);
      let written = 0;
      while (written < length) {
        if (this.chunks.length === 0) {
          if (this.done) throw new Error("The scene ended before its completion marker.");
          const next = await this.reader.read();
          if (next.done) {
            this.done = true;
            throw new Error("The scene ended before its completion marker.");
          }
          this.received += next.value.byteLength;
          if (this.received > MAX_SCENE_BYTES) throw new Error("The scene exceeds the 512 MiB browser limit.");
          this.chunks.push(next.value);
        }
        const chunk = this.chunks[0];
        const count = Math.min(length - written, chunk.byteLength - this.offset);
        output.set(chunk.subarray(this.offset, this.offset + count), written);
        written += count;
        this.offset += count;
        if (this.offset === chunk.byteLength) {
          this.chunks.shift();
          this.offset = 0;
        }
      }
      return output;
    }

    async assertEnd() {
      if (this.chunks.length !== 0 || this.offset !== 0) throw new Error("The scene has unexpected trailing bytes.");
      if (!this.done) {
        const next = await this.reader.read();
        if (!next.done) throw new Error("The scene has unexpected trailing bytes.");
        this.done = true;
      }
    }
  }

  function u32be(bytes, offset = 0) {
    return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(offset, false);
  }

  function createRenderer(canvas) {
    const gl = canvas.getContext("webgl2", { alpha: true, antialias: true, powerPreference: "low-power" });
    if (!gl) throw new Error("This browser does not support WebGL 2.");
    const vertexSource = `#version 300 es
      in vec3 position;
      in vec4 color;
      uniform vec3 center;
      uniform float scale;
      uniform float yaw;
      uniform float pitch;
      uniform float zoom;
      uniform float aspect;
      out vec4 surfaceColor;
      out vec3 surfacePosition;
      void main() {
        vec3 p = (position - center) * scale;
        float cx = cos(yaw); float sx = sin(yaw);
        float cp = cos(pitch); float sp = sin(pitch);
        float x = p.x * cx + p.z * sx;
        float z = -p.x * sx + p.z * cx;
        float y = p.y * cp - z * sp;
        z = p.y * sp + z * cp;
        vec2 fit = vec2(min(1.0, 1.0 / aspect), min(1.0, aspect));
        gl_Position = vec4(vec2(x, y) * fit * zoom, z * 0.18, 1.0);
        surfaceColor = color;
        surfacePosition = vec3(x, y, z);
      }`;
    const fragmentSource = `#version 300 es
      precision highp float;
      uniform bool picking;
      in vec4 surfaceColor;
      in vec3 surfacePosition;
      out vec4 outputColor;
      void main() {
        if (picking) {
          outputColor = surfaceColor;
          return;
        }
        vec3 normal = normalize(cross(dFdx(surfacePosition), dFdy(surfacePosition)));
        float light = 0.54 + 0.46 * abs(dot(normal, normalize(vec3(-0.45, 0.65, 0.65))));
        outputColor = vec4(surfaceColor.rgb * light, 1.0);
      }`;
    const shader = (type, source) => {
      const item = gl.createShader(type);
      gl.shaderSource(item, source);
      gl.compileShader(item);
      if (!gl.getShaderParameter(item, gl.COMPILE_STATUS)) {
        const detail = gl.getShaderInfoLog(item);
        gl.deleteShader(item);
        throw new Error(detail || "Unable to initialize the model view.");
      }
      return item;
    };
    const program = gl.createProgram();
    const shaders = [];
    try {
      shaders.push(shader(gl.VERTEX_SHADER, vertexSource));
      shaders.push(shader(gl.FRAGMENT_SHADER, fragmentSource));
      for (const item of shaders) gl.attachShader(program, item);
      gl.linkProgram(program);
      if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program) || "Unable to initialize the model view.");
    } catch (error) {
      gl.deleteProgram(program);
      throw error;
    } finally {
      for (const item of shaders) gl.deleteShader(item);
    }
    gl.useProgram(program);

    const locations = {
      position: gl.getAttribLocation(program, "position"),
      color: gl.getAttribLocation(program, "color"),
      center: gl.getUniformLocation(program, "center"),
      scale: gl.getUniformLocation(program, "scale"),
      yaw: gl.getUniformLocation(program, "yaw"),
      pitch: gl.getUniformLocation(program, "pitch"),
      zoom: gl.getUniformLocation(program, "zoom"),
      aspect: gl.getUniformLocation(program, "aspect"),
      picking: gl.getUniformLocation(program, "picking"),
    };
    const vao = gl.createVertexArray();
    const state = {
      gl, program, locations, vao,
      positionBuffer: null, colorBuffer: null, indexBuffer: null,
      positionCapacity: 0, colorCapacity: 0, indexCapacity: 0,
      positionBytes: 0, colorBytes: 0, indexBytes: 0,
      indexCount: 0, objects: [], descriptor: null, selected: -1,
      pickTarget: null,
      yaw: -0.65, pitch: -0.48, zoom: 1.0,
    };
    gl.bindVertexArray(vao);
    gl.enableVertexAttribArray(locations.position);
    gl.enableVertexAttribArray(locations.color);
    gl.enable(gl.DEPTH_TEST);
    gl.disable(gl.CULL_FACE);
    gl.clearColor(0.055, 0.075, 0.10, 1);

    const grow = (old, capacity, required, used, target) => {
      if (required <= capacity) return [old, capacity];
      let nextCapacity = Math.max(4096, capacity);
      while (nextCapacity < required) nextCapacity = Math.min(MAX_SCENE_BYTES, Math.max(required, Math.ceil(nextCapacity * 1.5)));
      if (nextCapacity < required) throw new Error("The scene exceeds the browser GPU buffer limit.");
      const next = gl.createBuffer();
      gl.bindBuffer(target, next);
      gl.bufferData(target, nextCapacity, gl.DYNAMIC_DRAW);
      if (old) {
        gl.bindBuffer(gl.COPY_READ_BUFFER, old);
        gl.bindBuffer(gl.COPY_WRITE_BUFFER, next);
        gl.copyBufferSubData(gl.COPY_READ_BUFFER, gl.COPY_WRITE_BUFFER, 0, 0, used);
      }
      const error = gl.getError();
      if (error !== gl.NO_ERROR) {
        gl.deleteBuffer(next);
        if (error === gl.OUT_OF_MEMORY) throw new Error("The browser ran out of graphics memory for this scene.");
        throw new Error(`The browser refused a model graphics buffer (WebGL error ${error}).`);
      }
      if (old) gl.deleteBuffer(old);
      return [next, nextCapacity];
    };

    state.add = (vertices, colors, indices, label) => {
      const vertexStart = state.positionBytes / 12;
      if (vertexStart + vertices.length / 3 > MAX_VERTICES) throw new Error("This scene exceeds the browser vertex limit.");
      if (state.indexCount + indices.length > MAX_INDICES) throw new Error("This scene exceeds the browser triangle index limit.");
      for (let i = 0; i < indices.length; i += 1) {
        const absolute = indices[i] + vertexStart;
        if (absolute > 0xffffffff) throw new Error("This scene contains an unsupported mesh index.");
        indices[i] = absolute;
      }

      [state.positionBuffer, state.positionCapacity] = grow(state.positionBuffer, state.positionCapacity, state.positionBytes + vertices.byteLength, state.positionBytes, gl.ARRAY_BUFFER);
      gl.bindBuffer(gl.ARRAY_BUFFER, state.positionBuffer);
      gl.bufferSubData(gl.ARRAY_BUFFER, state.positionBytes, vertices);
      gl.vertexAttribPointer(locations.position, 3, gl.FLOAT, false, 0, 0);
      state.positionBytes += vertices.byteLength;

      [state.colorBuffer, state.colorCapacity] = grow(state.colorBuffer, state.colorCapacity, state.colorBytes + colors.byteLength, state.colorBytes, gl.ARRAY_BUFFER);
      gl.bindBuffer(gl.ARRAY_BUFFER, state.colorBuffer);
      gl.bufferSubData(gl.ARRAY_BUFFER, state.colorBytes, colors);
      gl.vertexAttribPointer(locations.color, 4, gl.UNSIGNED_BYTE, true, 0, 0);
      const object = { label, start: vertexStart, count: vertices.length / 3, color: colors.slice(0, 4) };
      state.colorBytes += colors.byteLength;

      [state.indexBuffer, state.indexCapacity] = grow(state.indexBuffer, state.indexCapacity, state.indexBytes + indices.byteLength, state.indexBytes, gl.ELEMENT_ARRAY_BUFFER);
      gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, state.indexBuffer);
      gl.bufferSubData(gl.ELEMENT_ARRAY_BUFFER, state.indexBytes, indices);
      state.indexBytes += indices.byteLength;
      state.indexCount += indices.length;
      state.objects.push(object);
      return object;
    };

    state.select = (index) => {
      if (state.selected === index) return;
      if (state.selected >= 0) setObjectColor(state, state.objects[state.selected], state.objects[state.selected].color);
      state.selected = index;
      if (index >= 0) setObjectColor(state, state.objects[index], [255, 190, 36, 255]);
      draw(state, canvas);
    };
    state.dispose = () => {
      gl.deleteBuffer(state.positionBuffer);
      gl.deleteBuffer(state.colorBuffer);
      gl.deleteBuffer(state.indexBuffer);
      if (state.pickTarget) deletePickTarget(gl, state.pickTarget);
      gl.deleteVertexArray(state.vao);
      gl.deleteProgram(state.program);
    };
    return state;
  }

  function setObjectColor(state, object, color) {
    const { gl } = state;
    const bytes = new Uint8Array(object.count * 4);
    for (let i = 0; i < object.count; i += 1) bytes.set(color, i * 4);
    gl.bindBuffer(gl.ARRAY_BUFFER, state.colorBuffer);
    gl.bufferSubData(gl.ARRAY_BUFFER, object.start * 4, bytes);
  }

  function deletePickTarget(gl, target) {
    gl.deleteBuffer(target.ids);
    gl.deleteFramebuffer(target.framebuffer);
    gl.deleteRenderbuffer(target.color);
    gl.deleteRenderbuffer(target.depth);
  }

  function createPickTarget(state) {
    const { gl } = state;
    const target = {
      ids: gl.createBuffer(),
      framebuffer: gl.createFramebuffer(),
      color: gl.createRenderbuffer(),
      depth: gl.createRenderbuffer(),
    };
    try {
      gl.bindFramebuffer(gl.FRAMEBUFFER, target.framebuffer);
      gl.bindRenderbuffer(gl.RENDERBUFFER, target.color);
      gl.renderbufferStorage(gl.RENDERBUFFER, gl.RGBA8, 1, 1);
      gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.RENDERBUFFER, target.color);
      gl.bindRenderbuffer(gl.RENDERBUFFER, target.depth);
      gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, 1, 1);
      gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, target.depth);
      if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
        throw new Error("The browser could not prepare selection in the 3D view.");
      }

      gl.bindBuffer(gl.ARRAY_BUFFER, target.ids);
      gl.bufferData(gl.ARRAY_BUFFER, state.colorBytes, gl.STATIC_DRAW);
      // Upload IDs in fixed-size batches, with zero reserved for the background.
      const batch = new Uint8Array(64 * 1024);
      let written = 0;
      let used = 0;
      for (let index = 0; index < state.objects.length; index += 1) {
        const id = index + 1;
        for (let vertex = 0; vertex < state.objects[index].count; vertex += 1) {
          batch[used++] = id & 255;
          batch[used++] = (id >>> 8) & 255;
          batch[used++] = (id >>> 16) & 255;
          batch[used++] = 255;
          if (used === batch.length) {
            gl.bufferSubData(gl.ARRAY_BUFFER, written, batch);
            written += used;
            used = 0;
          }
        }
      }
      if (used > 0) gl.bufferSubData(gl.ARRAY_BUFFER, written, batch.subarray(0, used));
      if (gl.getError() !== gl.NO_ERROR) throw new Error("The browser could not upload element IDs for selection.");
      return target;
    } catch (error) {
      deletePickTarget(gl, target);
      throw error;
    } finally {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.bindRenderbuffer(gl.RENDERBUFFER, null);
    }
  }

  function pickObject(state, canvas, clientX, clientY) {
    const { gl } = state;
    if (!state.descriptor || state.indexCount === 0 || gl.isContextLost()) return -1;
    const rect = canvas.getBoundingClientRect();
    const x = Math.floor((clientX - rect.left) * canvas.width / rect.width);
    const top = Math.floor((clientY - rect.top) * canvas.height / rect.height);
    if (!Number.isFinite(x) || !Number.isFinite(top) || x < 0 || x >= canvas.width ||
        top < 0 || top >= canvas.height) return -1;
    const y = canvas.height - top - 1;
    state.pickTarget ??= createPickTarget(state);
    const { framebuffer, ids } = state.pickTarget;
    const pixel = new Uint8Array(4);
    try {
      gl.bindFramebuffer(gl.FRAMEBUFFER, framebuffer);
      gl.disable(gl.DITHER);
      gl.viewport(-x, -y, canvas.width, canvas.height);
      gl.clearBufferfv(gl.COLOR, 0, [0, 0, 0, 0]);
      gl.clear(gl.DEPTH_BUFFER_BIT);
      drawGeometry(state, ids, canvas.width / canvas.height, true);
      gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
      if (gl.getError() !== gl.NO_ERROR) throw new Error("The browser could not read the selected element.");
    } finally {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.enable(gl.DITHER);
      gl.viewport(0, 0, canvas.width, canvas.height);
    }
    const index = (pixel[0] | (pixel[1] << 8) | (pixel[2] << 16)) - 1;
    return index < state.objects.length ? index : -1;
  }

  function draw(state, canvas) {
    const { gl } = state;
    if (!state.descriptor || state.indexCount === 0 || gl.isContextLost()) return;
    const width = Math.max(1, canvas.clientWidth);
    const height = Math.max(1, canvas.clientHeight);
    const ratio = Math.min(window.devicePixelRatio || 1, 2);
    const pixelWidth = Math.round(width * ratio);
    const pixelHeight = Math.round(height * ratio);
    if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
      canvas.width = pixelWidth;
      canvas.height = pixelHeight;
    }
    gl.viewport(0, 0, pixelWidth, pixelHeight);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    drawGeometry(state, state.colorBuffer, pixelWidth / pixelHeight, false);
  }

  function drawGeometry(state, colors, aspect, picking) {
    const { gl, locations, descriptor } = state;
    gl.useProgram(state.program);
    gl.bindVertexArray(state.vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, state.positionBuffer);
    gl.vertexAttribPointer(locations.position, 3, gl.FLOAT, false, 0, 0);
    gl.bindBuffer(gl.ARRAY_BUFFER, colors);
    gl.vertexAttribPointer(locations.color, 4, gl.UNSIGNED_BYTE, true, 0, 0);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, state.indexBuffer);
    const min = descriptor.bounds.min;
    const max = descriptor.bounds.max;
    const center = min.map((v, i) => v / 2 + max[i] / 2);
    const radius = Math.max(Math.hypot(...max.map((v, i) => v / 2 - min[i] / 2)), 1e-6);
    gl.uniform3fv(locations.center, center);
    gl.uniform1f(locations.scale, 0.92 / radius);
    gl.uniform1f(locations.yaw, state.yaw);
    gl.uniform1f(locations.pitch, state.pitch);
    gl.uniform1f(locations.zoom, state.zoom);
    gl.uniform1f(locations.aspect, aspect);
    gl.uniform1i(locations.picking, picking ? 1 : 0);
    gl.drawElements(gl.TRIANGLES, state.indexCount, gl.UNSIGNED_INT, 0);
  }

  async function parseScene(response, project, revision, renderer, signal) {
    if (!response.body) throw new Error("This browser cannot stream the model scene.");
    const reader = new SceneReader(response.body.getReader());
    const header = await reader.readExact(6);
    if (String.fromCharCode(...header.subarray(0, 4)) !== "GBSC" || new DataView(header.buffer).getUint16(4, false) !== 1) {
      throw new Error("The adapter returned an unsupported scene format.");
    }
    let descriptor = null;
    let objects = 0;
    let verticesTotal = 0;
    let indicesTotal = 0;
    let logicalBytes = 0;
    let complete = false;
    while (!complete) {
      const frameHeader = await reader.readExact(5);
      signal.throwIfAborted();
      const kind = frameHeader[0];
      const length = u32be(frameHeader, 1);
      if (kind === 1) {
        if (descriptor || length > 64 * 1024) throw new Error("The scene descriptor is invalid or too large.");
        descriptor = JSON.parse(decoder.decode(await reader.readExact(length)));
        if (descriptor.protocol_version !== 1 || descriptor.project !== project || descriptor.revision !== revision) {
          throw new Error("The adapter returned geometry for a different project or revision.");
        }
        if (!Number.isSafeInteger(descriptor.object_count) || descriptor.object_count < 0 || descriptor.object_count > MAX_OBJECTS) {
          throw new Error("The model exceeds the browser object limit.");
        }
        for (let axis = 0; axis < 3; axis += 1) {
          if (!Number.isFinite(descriptor.bounds?.min?.[axis]) || !Number.isFinite(descriptor.bounds?.max?.[axis]) || descriptor.bounds.min[axis] > descriptor.bounds.max[axis]) {
            throw new Error("The adapter returned invalid model bounds.");
          }
        }
      } else if (kind === 2) {
        if (!descriptor || length < 20) throw new Error("A model object appeared before its descriptor.");
        const metadata = await reader.readExact(20);
        const keyBytes = u32be(metadata, 0);
        const labelBytes = u32be(metadata, 4);
        const vertexCount = u32be(metadata, 8);
        const indexCount = u32be(metadata, 12);
        const color = metadata.subarray(16, 20);
        const geometryBytes = vertexCount * 12 + indexCount * 4;
        if (keyBytes < 1 || keyBytes > MAX_KEY_BYTES || labelBytes < 1 || labelBytes > MAX_LABEL_BYTES ||
            vertexCount < 1 || vertexCount > 2_000_000 || indexCount < 3 || indexCount > 6_000_000 || indexCount % 3 !== 0 ||
            20 + keyBytes + labelBytes + geometryBytes !== length) {
          throw new Error("The adapter returned an invalid mesh frame.");
        }
        if (objects >= descriptor.object_count || verticesTotal + vertexCount > MAX_VERTICES ||
            indicesTotal + indexCount > MAX_INDICES || logicalBytes + length - 16 > MAX_SCENE_BYTES) {
          throw new Error("The scene exceeds its declared object count or a browser resource limit.");
        }
        const key = await reader.readExact(keyBytes);
        if (key.length === 0) throw new Error("The adapter returned an empty element key.");
        const label = decoder.decode(await reader.readExact(labelBytes));
        const vertexRaw = await reader.readExact(vertexCount * 12);
        const vertexView = new DataView(vertexRaw.buffer, vertexRaw.byteOffset, vertexRaw.byteLength);
        const positions = new Float32Array(vertexCount * 3);
        const bounds = descriptor.bounds;
        for (let i = 0; i < positions.length; i += 1) {
          const value = vertexView.getFloat32(i * 4, true);
          if (!Number.isFinite(value)) throw new Error("The adapter returned a non-finite vertex.");
          positions[i] = value;
          const axis = i % 3;
          if (value < bounds.min[axis] || value > bounds.max[axis]) throw new Error("The adapter returned geometry outside its declared bounds.");
        }
        const indexRaw = await reader.readExact(indexCount * 4);
        signal.throwIfAborted();
        const indexView = new DataView(indexRaw.buffer, indexRaw.byteOffset, indexRaw.byteLength);
        const indices = new Uint32Array(indexCount);
        for (let i = 0; i < indexCount; i += 1) {
          const value = indexView.getUint32(i * 4, true);
          if (value >= vertexCount) throw new Error("The adapter returned an out-of-range mesh index.");
          indices[i] = value;
        }
        const colors = new Uint8Array(vertexCount * 4);
        for (let i = 0; i < vertexCount; i += 1) colors.set(color, i * 4);
        renderer.add(positions, colors, indices, label);
        objects += 1;
        verticesTotal += vertexCount;
        indicesTotal += indexCount;
        logicalBytes += keyBytes + labelBytes + vertexCount * 12 + indexCount * 4 + 4;
      } else if (kind === 3) {
        if (!descriptor || length !== 32) throw new Error("The scene completion marker is invalid.");
        const counters = await reader.readExact(32);
        const view = new DataView(counters.buffer, counters.byteOffset, counters.byteLength);
        const received = [0, 1, 2, 3].map((i) => Number(view.getBigUint64(i * 8, false)));
        if (received.some((value, i) => value !== [objects, verticesTotal, indicesTotal, logicalBytes][i]) || objects !== descriptor.object_count) {
          throw new Error("The scene ended with incomplete or inconsistent object data.");
        }
        complete = true;
      } else {
        throw new Error("The adapter returned an unknown scene frame.");
      }
    }
    await reader.assertEnd();
    return { descriptor, objects: renderer.objects };
  }

  function mount({ token }) {
    const canvas = document.querySelector("#model-canvas");
    const viewport = document.querySelector(".model-viewport");
    const message = document.querySelector("#model-viewport-message");
    const messageTitle = document.querySelector("#model-view-title");
    const messageText = message.querySelector("p");
    const status = document.querySelector("#model-scene-status");
    const search = document.querySelector("#model-object-search");
    const results = document.querySelector("#model-object-results");
    const description = document.querySelector("#model-scene-description");
    const selection = document.querySelector("#model-selection");
    let active = false;
    let revision = null;
    let project = null;
    let pending = null;
    let renderer = null;
    let objects = [];
    let drag = null;

    function clear(title, detail, state = "Unavailable") {
      renderer?.dispose();
      renderer = null;
      drag = null;
      objects = [];
      search.disabled = true;
      results.replaceChildren();
      selection.hidden = true;
      selection.textContent = "";
      viewport.classList.remove("has-scene");
      status.textContent = state;
      messageTitle.textContent = title;
      messageText.textContent = detail;
      description.hidden = true;
    }

    async function load() {
      if (!active || !revision || !project || pending || renderer) return;
      const request = new AbortController();
      pending = request;
      const { signal } = request;
      const currentProject = project;
      const current = revision;
      let candidate = null;
      clear("Loading revision…", "Reading the adapter scene for this exact saved revision.", "Loading");
      try {
        const response = await fetch(`/api/scene?revision=${encodeURIComponent(current)}`, {
          headers: { Authorization: `Bearer ${token}` },
          credentials: "omit", cache: "no-store", signal,
        });
        signal.throwIfAborted();
        if (!response.ok) {
          const detail = await response.text();
          if (response.status === 503) throw new Error("No 3D geometry has been supplied for this saved revision.");
          throw new Error(detail || `Scene request failed (${response.status}).`);
        }
        candidate = createRenderer(canvas);
        const loaded = await parseScene(response, currentProject, current, candidate, signal);
        signal.throwIfAborted();
        renderer = candidate;
        candidate = null;
        objects = loaded.objects;
        renderer.descriptor = loaded.descriptor;
        viewport.classList.toggle("has-scene", objects.length > 0);
        status.textContent = loaded.descriptor.geometry_coverage === "complete" ? "Complete scene" : "Partial scene";
        messageTitle.textContent = objects.length > 0 ? "Model scene ready" : "No geometry in this scene";
        messageText.textContent = `${objects.length.toLocaleString()} elements · ${loaded.descriptor.units} · ${loaded.descriptor.geometry_scope}`;
        description.textContent = `${objects.length.toLocaleString()} visible elements · ${loaded.descriptor.units} · ${loaded.descriptor.geometry_scope}`;
        description.hidden = false;
        search.disabled = objects.length === 0;
        renderMatches();
        draw(renderer, canvas);
      } catch (error) {
        if (!signal.aborted) clear("3D scene unavailable", error.message);
      } finally {
        candidate?.dispose();
        request.abort();
        if (pending === request) pending = null;
      }
    }

    function reset() {
      pending?.abort();
      pending = null;
      clear("Choose a revision to view", "The viewer displays geometry supplied by the format adapter for that exact saved revision.", "Waiting");
    }

    function renderMatches() {
      const query = search.value.trim().toLocaleLowerCase();
      const matches = [];
      for (let i = 0; i < objects.length && matches.length < 30; i += 1) {
        if (!query || objects[i].label.toLocaleLowerCase().includes(query)) matches.push(i);
      }
      results.replaceChildren();
      for (const index of matches) {
        const button = document.createElement("button");
        button.type = "button";
        button.textContent = objects[index].label;
        button.title = objects[index].label;
        button.setAttribute("aria-pressed", String(renderer?.selected === index));
        button.dataset.objectIndex = String(index);
        button.addEventListener("click", () => selectObject(index));
        results.append(button);
      }
      if (query && matches.length === 0) results.append(document.createTextNode("No matching element in this scene."));
      else if (matches.length === 30) results.append(document.createTextNode("Showing up to 30 matches; refine the search to narrow the list."));
    }

    function selectObject(index) {
      if (!renderer) return;
      renderer.select(index);
      selection.textContent = index >= 0 ? `Selected: ${objects[index].label}` : "No element selected.";
      selection.hidden = false;
      for (const item of results.querySelectorAll("button")) {
        item.setAttribute("aria-pressed", String(Number(item.dataset.objectIndex) === index));
      }
    }

    function orbit(event) {
      const dx = event.clientX - drag.x;
      const dy = event.clientY - drag.y;
      if (!drag.moved && Math.hypot(dx, dy) < 5) return;
      drag.moved = true;
      if (dx === 0 && dy === 0) return;
      renderer.yaw -= dx * 0.008;
      renderer.pitch = Math.max(-1.45, Math.min(1.45, renderer.pitch - dy * 0.008));
      drag.x = event.clientX;
      drag.y = event.clientY;
      draw(renderer, canvas);
    }

    search.addEventListener("input", renderMatches);
    canvas.addEventListener("pointerdown", (event) => {
      if (!renderer || drag || !event.isPrimary || event.button !== 0) return;
      drag = { pointerId: event.pointerId, x: event.clientX, y: event.clientY, moved: false };
      canvas.setPointerCapture(event.pointerId);
    });
    canvas.addEventListener("pointermove", (event) => {
      if (renderer && drag?.pointerId === event.pointerId) orbit(event);
    });
    canvas.addEventListener("pointerup", (event) => {
      if (!renderer || drag?.pointerId !== event.pointerId) return;
      orbit(event);
      const clicked = !drag.moved;
      drag = null;
      if (!clicked) return;
      try {
        selectObject(pickObject(renderer, canvas, event.clientX, event.clientY));
      } catch (error) {
        selection.textContent = error.message;
        selection.hidden = false;
      }
    });
    function endGesture(event) {
      if (drag?.pointerId === event.pointerId) drag = null;
    }
    canvas.addEventListener("pointercancel", endGesture);
    canvas.addEventListener("lostpointercapture", endGesture);
    canvas.addEventListener("wheel", (event) => {
      if (!renderer) return;
      event.preventDefault();
      renderer.zoom = Math.max(0.35, Math.min(8, renderer.zoom * Math.exp(-event.deltaY * 0.001)));
      draw(renderer, canvas);
    }, { passive: false });
    new ResizeObserver(() => { if (renderer) draw(renderer, canvas); }).observe(viewport);

    return {
      selectRevision(projectId, revisionId, branchName) {
        const changed = project !== projectId || revision !== revisionId;
        project = projectId;
        revision = revisionId;
        document.querySelector("#model-branch-label").textContent = `Branch: ${branchName || "—"}`;
        document.querySelector("#model-revision-label").textContent = revision ? `Revision: ${revision.slice(0, 12)}` : "Revision: —";
        if (changed) {
          reset();
          load();
        }
      },
      setActive(visible) {
        if (active === visible) return;
        active = visible;
        if (active) load();
        else reset();
      },
    };
  }

  window.GitBModelViewer = { mount };
})();
