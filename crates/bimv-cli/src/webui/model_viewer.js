// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
(() => {
  "use strict";

  const MAX_SCENE_BYTES = 512 * 1024 * 1024;
  const MAX_OBJECTS = 100_000;
  const MAX_COMPARISON_RANGES = 128;
  const MAX_VERTICES = 10_000_000;
  const MAX_INDICES = 30_000_000;
  const MAX_LABEL_BYTES = 1024;
  const MAX_KEY_BYTES = 4096;
  const MAX_PRESENTATION_BYTES = 16 * 1024;
  const MAX_TOTAL_PRESENTATION_BYTES = 16 * 1024 * 1024;
  const UPLOAD_VERTICES = 8192;
  const UPLOAD_INDICES = 24576;
  const REGION_CACHE_WIRE_BYTES = 16 * 1024 * 1024;
  const REGION_CACHE_BLOCKS = 16;
  const REOPEN_WIRE_BYTES = 4 * 1024 * 1024;
  const REOPEN_GPU_BYTES = 16 * 1024 * 1024;
  const REOPEN_OBJECTS = 4096;
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const QUARTER_TURN = Math.PI / 2;
  const views = new Map([
    ["home", [-0.65, -0.48]],
    ["front", [0, 0]],
    ["back", [Math.PI, 0]],
    ["left", [-QUARTER_TURN, 0]],
    ["right", [QUARTER_TURN, 0]],
    ["top", [0, -QUARTER_TURN]],
    ["bottom", [0, QUARTER_TURN]],
  ]);
  const pass = { normal: 0, picking: 1, selection: 2, mask: 3, occluder: 4, cap: 5, box: 6, comparison: 7, previous: 8 };

  class SceneReader {
    constructor(reader, budget) {
      this.reader = reader;
      this.budget = budget;
      this.chunk = new Uint8Array(0);
      this.offset = 0;
      this.done = false;
    }

    async advance() {
      while (!this.done && this.offset === this.chunk.byteLength) {
        const next = await this.reader.read();
        if (next.done) {
          this.done = true;
          return;
        }
        this.budget.bytes += next.value.byteLength;
        if (this.budget.bytes > MAX_SCENE_BYTES) throw new Error("The requested geometry exceeds the 512 MiB browser limit.");
        this.chunk = next.value;
        this.offset = 0;
      }
    }

    async readExact(length) {
      if (!Number.isSafeInteger(length) || length < 0 || length > MAX_SCENE_BYTES) {
        throw new Error("The scene contains an invalid frame size.");
      }
      if (length === 0) return new Uint8Array(0);
      if (this.offset === this.chunk.byteLength) await this.advance();
      if (this.done) throw new Error("The scene ended before its completion marker.");
      const available = this.chunk.byteLength - this.offset;
      if (available >= length) {
        const output = this.chunk.subarray(this.offset, this.offset + length);
        this.offset += length;
        return output;
      }

      const output = new Uint8Array(length);
      let written = 0;
      while (written < length) {
        if (this.offset === this.chunk.byteLength) await this.advance();
        if (this.done) throw new Error("The scene ended before its completion marker.");
        const count = Math.min(length - written, this.chunk.byteLength - this.offset);
        output.set(this.chunk.subarray(this.offset, this.offset + count), written);
        written += count;
        this.offset += count;
      }
      return output;
    }

    async assertEnd() {
      await this.advance();
      if (!this.done) throw new Error("The scene has unexpected trailing bytes.");
    }
  }

  function u32be(bytes, offset = 0) {
    return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(offset, false);
  }

  function createRenderer(canvas) {
    const gl = canvas.getContext("webgl2", { alpha: true, antialias: true, stencil: true, powerPreference: "low-power" });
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
      uniform vec2 panOffset;
      out vec4 surfaceColor;
      out vec3 surfacePosition;
      out vec3 modelPosition;
      void main() {
        vec3 p = (position - center) * scale;
        float cx = cos(yaw); float sx = sin(yaw);
        float cp = cos(pitch); float sp = sin(pitch);
        float x = p.x * cx + p.z * sx;
        float z = -p.x * sx + p.z * cx;
        float y = p.y * cp - z * sp;
        z = p.y * sp + z * cp;
        vec2 fit = vec2(min(1.0, 1.0 / aspect), min(1.0, aspect));
        gl_Position = vec4(vec2(x, y) * fit * zoom + panOffset, z * 0.18, 1.0);
        surfaceColor = color;
        modelPosition = position;
        surfacePosition = vec3(x, y, z);
      }`;
    const fragmentSource = `#version 300 es
      precision highp float;
      uniform int drawPass;
      uniform int surfaceFilter;
      uniform int clipMode;
      uniform int clipAxis;
      uniform float clipSign;
      uniform float clipPlane;
      uniform vec3 sectionMin;
      uniform vec3 sectionMax;
      in vec4 surfaceColor;
      in vec3 surfacePosition;
      in vec3 modelPosition;
      out vec4 outputColor;
      void main() {
        if (clipMode == 1 && (any(lessThan(modelPosition, sectionMin)) ||
            any(greaterThan(modelPosition, sectionMax)))) discard;
        if (clipMode == 2 && (modelPosition[clipAxis] - clipPlane) * clipSign <= 0.0) discard;
        if (drawPass == 5) {
          float stripe = step(5.5, mod(gl_FragCoord.x + gl_FragCoord.y, 8.0));
          outputColor = vec4(mix(vec3(0.86, 0.63, 0.32), vec3(0.62, 0.42, 0.22), stripe), 1.0);
          return;
        }
        if (drawPass == 6) {
          outputColor = vec4(0.98, 0.69, 0.36, 1.0);
          return;
        }
        if (surfaceFilter == 1 && surfaceColor.a == 1.0) discard;
        if (surfaceFilter == 2 && surfaceColor.a != 1.0) discard;
        if (drawPass == 1) {
          outputColor = surfaceColor;
          return;
        }
        if (drawPass == 3 || drawPass == 4) {
          outputColor = vec4(float(drawPass == 3), 0.0, 0.0, 1.0);
          return;
        }
        vec3 normal = normalize(cross(dFdx(surfacePosition), dFdy(surfacePosition)));
        float light = 0.54 + 0.46 * abs(dot(normal, normalize(vec3(-0.45, 0.65, 0.65))));
        if (drawPass == 8) {
          outputColor = vec4(vec3(1.0, 0.84, 0.28) * light, 0.45);
          return;
        }
        bool selected = drawPass == 2;
        vec3 color = selected ? mix(surfaceColor.rgb, vec3(0.13, 0.83, 0.93), 0.65) : surfaceColor.rgb;
        float alpha = drawPass == 7 ? surfaceColor.a : (selected ? 0.5 : 1.0);
        outputColor = vec4(color * light, alpha);
      }`;
    const program = compileProgram(gl, vertexSource, fragmentSource);

    const locations = {
      position: gl.getAttribLocation(program, "position"),
      color: gl.getAttribLocation(program, "color"),
      center: gl.getUniformLocation(program, "center"),
      scale: gl.getUniformLocation(program, "scale"),
      yaw: gl.getUniformLocation(program, "yaw"),
      pitch: gl.getUniformLocation(program, "pitch"),
      zoom: gl.getUniformLocation(program, "zoom"),
      aspect: gl.getUniformLocation(program, "aspect"),
      panOffset: gl.getUniformLocation(program, "panOffset"),
      drawPass: gl.getUniformLocation(program, "drawPass"),
      surfaceFilter: gl.getUniformLocation(program, "surfaceFilter"),
      clipMode: gl.getUniformLocation(program, "clipMode"),
      clipAxis: gl.getUniformLocation(program, "clipAxis"),
      clipSign: gl.getUniformLocation(program, "clipSign"),
      clipPlane: gl.getUniformLocation(program, "clipPlane"),
      sectionMin: gl.getUniformLocation(program, "sectionMin"),
      sectionMax: gl.getUniformLocation(program, "sectionMax"),
    };
    const meshBuffers = () => ({
      vao: gl.createVertexArray(), positionBuffer: null, indexBuffer: null,
      positionCapacity: 0, indexCapacity: 0, positionBytes: 0, indexBytes: 0, indexCount: 0, batch: null,
    });
    const state = {
      ...meshBuffers(), gl, program, locations, previous: null,
      colorBuffer: null, colorCapacity: 0, colorBytes: 0,
      objects: [], descriptor: null, selected: -1, comparison: false, retainKeys: false, verifiedBytes: null,
      pickTarget: null,
      outline: null, outlineUnavailable: false,
      yaw: views.get("home")[0], pitch: views.get("home")[1], zoom: 1,
      panX: 0, panY: 0,
      section: null, sectionGeometry: null, hasStencil: gl.getContextAttributes()?.stencil,
    };
    gl.bindVertexArray(state.vao);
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

    function uploadGeometry(buffers, positions, indices) {
      gl.bindVertexArray(buffers.vao);
      gl.enableVertexAttribArray(locations.position);
      [buffers.positionBuffer, buffers.positionCapacity] = grow(buffers.positionBuffer, buffers.positionCapacity,
        buffers.positionBytes + positions.byteLength, buffers.positionBytes, gl.ARRAY_BUFFER);
      gl.bindBuffer(gl.ARRAY_BUFFER, buffers.positionBuffer);
      gl.bufferSubData(gl.ARRAY_BUFFER, buffers.positionBytes, positions);
      gl.vertexAttribPointer(locations.position, 3, gl.FLOAT, false, 0, 0);
      buffers.positionBytes += positions.byteLength;

      [buffers.indexBuffer, buffers.indexCapacity] = grow(buffers.indexBuffer, buffers.indexCapacity,
        buffers.indexBytes + indices.byteLength, buffers.indexBytes, gl.ELEMENT_ARRAY_BUFFER);
      gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, buffers.indexBuffer);
      gl.bufferSubData(gl.ELEMENT_ARRAY_BUFFER, buffers.indexBytes, indices);
      buffers.indexBytes += indices.byteLength;
      buffers.indexCount += indices.length;
    }

    function fillColors(colors, from, to, [red, green, blue, alpha]) {
      for (let i = from; i < to; i += 4) {
        colors[i] = red;
        colors[i + 1] = green;
        colors[i + 2] = blue;
        colors[i + 3] = alpha;
      }
    }

    function uploadColors(colors, bytes) {
      [state.colorBuffer, state.colorCapacity] = grow(state.colorBuffer, state.colorCapacity,
        state.colorBytes + bytes, state.colorBytes, gl.ARRAY_BUFFER);
      gl.bindBuffer(gl.ARRAY_BUFFER, state.colorBuffer);
      while (bytes > 0) {
        const length = Math.min(colors.length, bytes);
        gl.bufferSubData(gl.ARRAY_BUFFER, state.colorBytes, colors.subarray(0, length));
        state.colorBytes += length;
        bytes -= length;
      }
      gl.vertexAttribPointer(locations.color, 4, gl.UNSIGNED_BYTE, true, 0, 0);
    }

    function flushBatch(buffers) {
      const { batch } = buffers;
      if (!batch?.indicesUsed) return;
      uploadGeometry(buffers, batch.positions.subarray(0, batch.positionsUsed),
        batch.indices.subarray(0, batch.indicesUsed));
      if (batch.colors) uploadColors(batch.colors, batch.positionsUsed / 3 * 4);
      batch.positionsUsed = 0;
      batch.indicesUsed = 0;
    }

    function queueMesh(buffers, { positions, indices }, palette) {
      const batch = buffers.batch ??= {
        positions: new Float32Array(UPLOAD_VERTICES * 3),
        indices: new Uint32Array(UPLOAD_INDICES),
        colors: palette ? new Uint8Array(UPLOAD_VERTICES * 4) : null,
        positionsUsed: 0,
        indicesUsed: 0,
      };
      const vertexCount = positions.length / 3;
      const vertexStart = buffers.positionBytes / 12 + batch.positionsUsed / 3;
      if (vertexStart + vertexCount > MAX_VERTICES) throw new Error("This scene exceeds the browser vertex limit.");
      if (buffers.indexCount + batch.indicesUsed + indices.length > MAX_INDICES) throw new Error("This scene exceeds the browser triangle index limit.");

      if (batch.positionsUsed + positions.length > batch.positions.length ||
          batch.indicesUsed + indices.length > batch.indices.length) flushBatch(buffers);
      if (positions.length > batch.positions.length || indices.length > batch.indices.length) {
        // A single large mesh already owns its decoded arrays.
        for (let i = 0; i < indices.length; i += 1) indices[i] += vertexStart;
        uploadGeometry(buffers, positions, indices);
        if (palette) {
          const colorBytes = vertexCount * 4;
          fillColors(batch.colors, 0, Math.min(batch.colors.length, colorBytes), palette);
          uploadColors(batch.colors, colorBytes);
        }
        return;
      }

      batch.positions.set(positions, batch.positionsUsed);
      for (let i = 0; i < indices.length; i += 1) batch.indices[batch.indicesUsed + i] = indices[i] + vertexStart;
      if (palette) fillColors(batch.colors, batch.positionsUsed / 3 * 4,
        (batch.positionsUsed / 3 + vertexCount) * 4, palette);
      batch.positionsUsed += positions.length;
      batch.indicesUsed += indices.length;
    }

    function addPrevious(object, mesh) {
      state.previous ??= meshBuffers();
      const buffers = state.previous;
      object.previousRange ??= {
        start: buffers.indexCount + (buffers.batch?.indicesUsed ?? 0),
        count: 0,
      };
      queueMesh(buffers, mesh);
      object.previousRange.count += mesh.indices.length;
    }

    const elements = new Map();
    state.elementCount = 0;
    state.changedElements = [];
    state.add = (mesh, change, previousDetails, previousMesh, parts) => {
      const { positions, color, indices, label, details } = mesh;
      const firstIndex = state.indexCount + (state.batch?.indicesUsed ?? 0);
      const palette = change ? window.BimvSceneDiff.styles[change].rgba : color;
      queueMesh(state, mesh, palette);

      const context = change === "unchanged" || change === "unknown";
      const category = details?.category || "Uncategorized elements";
      const searchText = searchKey(`${label} ${category} ${details?.name ?? ""} ${details?.type_name ?? ""}`);
      const index = state.objects.length;
      const elementKey = details?.element_key;
      const primary = elements.get(elementKey) ?? index;
      const object = {
        primary,
        label, details, category, searchText, change, previousDetails, context,
        key: state.retainKeys ? mesh.key : undefined,
        center: change && !context ? objectCenter(parts ?? [mesh]) : null, count: positions.length / 3,
        firstIndex, indexCount: indices.length,
      };
      if (primary === index) {
        if (elementKey) elements.set(elementKey, index);
        state.elementCount += 1;
        if (change && !context) state.changedElements.push(index);
      } else {
        const first = state.objects[primary];
        first.parts ??= [{ firstIndex: first.firstIndex, indexCount: first.indexCount }];
        first.parts.push(object);
      }
      state.objects.push(object);
      if (previousMesh) {
        object.previousCenter = objectCenter([previousMesh]);
        addPrevious(object, previousMesh);
      }
    };

    state.addGroup = (parts, change, previousDetails, previousParts = [], pause) => {
      state.add(parts[0], change, previousDetails, undefined, parts);
      const object = state.objects.at(-1);
      if (previousParts.length) object.previousCenter = objectCenter(previousParts);
      const palette = window.BimvSceneDiff.styles[change].rgba;
      const total = parts.length + previousParts.length;
      let next = 1;
      function uploadParts() {
        while (next < total) {
          if (next < parts.length) {
            const mesh = parts[next];
            queueMesh(state, mesh, palette);
            object.count += mesh.positions.length / 3;
            object.indexCount += mesh.indices.length;
          } else {
            addPrevious(object, previousParts[next - parts.length]);
          }
          next += 1;
          if (next % 32 === 0) {
            const pending = pause();
            if (pending) return pending.then(uploadParts);
          }
        }
        return undefined;
      }
      return uploadParts();
    };

    state.finish = () => {
      for (const buffers of [state, state.previous]) {
        if (!buffers) continue;
        flushBatch(buffers);
        buffers.batch = null;
      }
      if (state.comparison) state.comparisonRanges = comparisonRanges(state.objects);
      const error = gl.getError();
      if (error === gl.OUT_OF_MEMORY) throw new Error("The browser ran out of graphics memory for this scene.");
      if (error !== gl.NO_ERROR) throw new Error(`The browser refused a model graphics upload (WebGL error ${error}).`);
    };

    state.dispose = () => {
      for (const buffers of [state, state.previous]) {
        if (!buffers) continue;
        gl.deleteBuffer(buffers.positionBuffer);
        gl.deleteBuffer(buffers.indexBuffer);
        gl.deleteVertexArray(buffers.vao);
      }
      gl.deleteBuffer(state.colorBuffer);
      if (state.pickTarget) deletePickTarget(gl, state.pickTarget);
      if (state.outline) deleteOutline(gl, state.outline);
      if (state.sectionGeometry) {
        gl.deleteBuffer(state.sectionGeometry.buffer);
        gl.deleteVertexArray(state.sectionGeometry.vao);
      }
      gl.deleteProgram(state.program);
    };
    return state;
  }

  function compileProgram(gl, vertexSource, fragmentSource) {
    const program = gl.createProgram();
    const shaders = [];
    try {
      for (const [type, source] of [[gl.VERTEX_SHADER, vertexSource], [gl.FRAGMENT_SHADER, fragmentSource]]) {
        const shader = gl.createShader(type);
        shaders.push(shader);
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
          throw new Error(gl.getShaderInfoLog(shader) || "Unable to initialize the model view.");
        }
        gl.attachShader(program, shader);
      }
      gl.linkProgram(program);
      if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
        throw new Error(gl.getProgramInfoLog(program) || "Unable to initialize the model view.");
      }
      return program;
    } catch (error) {
      gl.deleteProgram(program);
      throw error;
    } finally {
      for (const shader of shaders) gl.deleteShader(shader);
    }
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
      // Build one RGBA word per mesh part and repeat it for its vertices.
      // Keep the byte order seen by WebGL independent of the host.
      const batch = new Uint32Array(16 * 1024);
      const wordBuffer = new Uint32Array(1);
      const packed = new DataView(wordBuffer.buffer);
      let written = 0;
      let used = 0;
      for (const object of state.objects) {
        const id = object.primary + 1;
        packed.setUint32(0, id | ((object.context ? 82 : 255) << 24), true);
        const word = wordBuffer[0];
        let remaining = object.count;
        while (remaining > 0) {
          const count = Math.min(remaining, batch.length - used);
          batch.fill(word, used, used + count);
          used += count;
          remaining -= count;
          if (used === batch.length) {
            gl.bufferSubData(gl.ARRAY_BUFFER, written, batch);
            written += batch.byteLength;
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
      bindGeometry(state, ids, canvas.width / canvas.height);
      if (state.comparison) {
        filterSurfaces(state, 1);
        drawComparisonLayer(state, pass.picking, "context");
        gl.clear(gl.DEPTH_BUFFER_BIT);
        filterSurfaces(state, 2);
        drawComparisonLayer(state, pass.picking, "changes");
      } else {
        drawRange(state, pass.picking, 0, state.indexCount);
      }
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
    bindGeometry(state, state.colorBuffer, pixelWidth / pixelHeight);
    const selected = state.objects[state.selected];
    if (state.comparison) {
      drawComparison(state, pixelWidth, pixelHeight);
    } else if (!selected) {
      drawRange(state, pass.normal, 0, state.indexCount);
    } else {
      drawSelection(state, selected);
    }
    if (selected) drawOutline(state, pixelWidth, pixelHeight, selected);
    if (state.section) {
      bindGeometry(state, state.colorBuffer, pixelWidth / pixelHeight);
      drawSection(state, pixelWidth / pixelHeight);
    }
  }

  function filterSurfaces(state, mode) {
    state.gl.uniform1i(state.locations.surfaceFilter, mode);
  }

  function comparisonRanges(objects) {
    const ranges = { context: [], changes: [] };
    for (const { context, firstIndex, indexCount } of objects) {
      if (indexCount === 0) continue;
      const layer = ranges[context ? "context" : "changes"];
      const last = layer.at(-1);
      if (last && last.start + last.count === firstIndex) {
        last.count += indexCount;
      } else {
        if (ranges.context.length + ranges.changes.length === MAX_COMPARISON_RANGES) return null;
        layer.push({ start: firstIndex, count: indexCount });
      }
    }
    return ranges;
  }

  function drawComparisonLayer(state, mode, layer) {
    const ranges = state.comparisonRanges?.[layer];
    if (!ranges) {
      drawRange(state, mode, 0, state.indexCount);
      return;
    }
    for (const { start, count } of ranges) drawRange(state, mode, start, count);
  }

  function drawComparison(state, width, height) {
    const { gl, previous } = state;
    const previousRange = !previous || state.previousVisibility === "hidden" ? null
      : state.previousVisibility === "selected" ? state.objects[state.selected]?.previousRange
      : { start: 0, count: previous.indexCount };
    filterSurfaces(state, 1);
    drawTranslucent(state, () => drawComparisonLayer(state, pass.comparison, "context"));
    if (previousRange) {
      // Put the translucent fill behind solid changes and keep the dashed outline visible.
      gl.clear(gl.DEPTH_BUFFER_BIT);
      gl.bindVertexArray(previous.vao);
      filterSurfaces(state, 0);
      drawTranslucent(state, () => drawRange(state, pass.previous, previousRange.start, previousRange.count));
      bindGeometry(state, state.colorBuffer, width / height);
    }
    gl.clear(gl.DEPTH_BUFFER_BIT);
    filterSurfaces(state, 2);
    drawComparisonLayer(state, pass.comparison, "changes");
    if (previousRange) drawOutline(state, width, height, null, previousRange);
  }

  function drawTranslucent(state, drawLayer) {
    const { gl } = state;
    // Blend only the nearest surface of this layer at each pixel.
    gl.colorMask(false, false, false, false);
    drawLayer();
    gl.colorMask(true, true, true, true);
    gl.depthFunc(gl.EQUAL);
    gl.depthMask(false);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    drawLayer();
    gl.disable(gl.BLEND);
    gl.depthMask(true);
    gl.depthFunc(gl.LESS);
  }

  function searchKey(text) {
    return text.normalize("NFC").toLocaleLowerCase().normalize("NFC");
  }

  function objectCenter(parts) {
    const min = [Infinity, Infinity, Infinity];
    const max = [-Infinity, -Infinity, -Infinity];
    for (const { positions } of parts) {
      for (let i = 0; i < positions.length; i += 3) {
        for (let axis = 0; axis < 3; axis += 1) {
          const value = positions[i + axis];
          min[axis] = Math.min(min[axis], value);
          max[axis] = Math.max(max[axis], value);
        }
      }
    }
    return min.map((value, i) => value / 2 + max[i] / 2);
  }

  function drawSelection(state, selected) {
    const { gl } = state;
    drawOtherObjects(state, selected, pass.normal);
    // Keep only the nearest selected surface before blending its tint.
    gl.colorMask(false, false, false, false);
    drawElement(state, selected, pass.normal);
    gl.colorMask(true, true, true, true);
    gl.depthFunc(gl.EQUAL);
    gl.depthMask(false);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    drawElement(state, selected, pass.selection);
    gl.disable(gl.BLEND);
    gl.depthMask(true);
    gl.depthFunc(gl.LESS);
  }

  function bindGeometry(state, colors, aspect) {
    const { gl, locations, descriptor } = state;
    gl.useProgram(state.program);
    gl.bindVertexArray(state.vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, state.positionBuffer);
    gl.vertexAttribPointer(locations.position, 3, gl.FLOAT, false, 0, 0);
    gl.bindBuffer(gl.ARRAY_BUFFER, colors);
    gl.vertexAttribPointer(locations.color, 4, gl.UNSIGNED_BYTE, true, 0, 0);
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, state.indexBuffer);
    const { center, scale } = fitScene(descriptor.bounds);
    filterSurfaces(state, 0);
    gl.uniform1i(locations.clipMode, Number(Boolean(state.section)));
    if (state.section) {
      gl.uniform3fv(locations.sectionMin, state.section.min);
      gl.uniform3fv(locations.sectionMax, state.section.max);
    }
    gl.uniform3fv(locations.center, center);
    gl.uniform1f(locations.scale, scale);
    gl.uniform1f(locations.yaw, state.yaw);
    gl.uniform1f(locations.pitch, state.pitch);
    gl.uniform1f(locations.zoom, state.zoom);
    gl.uniform1f(locations.aspect, aspect);
    gl.uniform2f(locations.panOffset, state.panX, state.panY);
  }

  function fitScene({ min, max }) {
    const center = min.map((v, i) => v / 2 + max[i] / 2);
    const radius = Math.max(Math.hypot(...max.map((v, i) => v / 2 - min[i] / 2)), 1e-6);
    return { center, scale: 0.92 / radius };
  }

  function sectionCorner({ min, max }, corner) {
    return min.map((value, axis) => corner & (1 << axis) ? max[axis] : value);
  }

  function drawSectionGeometry(state, points, primitive, mode) {
    const { gl, locations } = state;
    state.sectionGeometry ??= { vao: gl.createVertexArray(), buffer: gl.createBuffer() };
    const { vao, buffer } = state.sectionGeometry;
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(points.flat()), gl.STREAM_DRAW);
    gl.enableVertexAttribArray(locations.position);
    gl.vertexAttribPointer(locations.position, 3, gl.FLOAT, false, 0, 0);
    gl.uniform1i(locations.clipMode, 0);
    gl.uniform1i(locations.drawPass, mode);
    gl.drawArrays(primitive, 0, points.length);
  }

  function drawSection(state, aspect) {
    const { gl, locations, section, descriptor, yaw, pitch } = state;
    if (state.hasStencil) {
      const forward = [-Math.sin(yaw) * Math.cos(pitch), Math.sin(pitch), Math.cos(yaw) * Math.cos(pitch)];
      for (let axis = 0; axis < 3; axis += 1) {
        if (Math.abs(forward[axis]) < 1e-6) continue;
        const sign = forward[axis] > 0 ? -1 : 1;
        const plane = section[sign < 0 ? "min" : "max"][axis];
        if (plane <= descriptor.bounds.min[axis] || plane >= descriptor.bounds.max[axis]) continue;
        const bit = 1 << axis;
        const a = sign < 0 ? 0 : bit;
        const b = a | (1 << ((axis + 1) % 3));
        const c = a | (1 << ((axis + 2) % 3));
        const d = b | c;
        bindGeometry(state, state.colorBuffer, aspect);
        if (state.comparison) filterSurfaces(state, 2);
        gl.enable(gl.STENCIL_TEST);
        gl.clear(gl.STENCIL_BUFFER_BIT);
        gl.disable(gl.DEPTH_TEST);
        gl.depthMask(false);
        gl.colorMask(false, false, false, false);
        gl.stencilFunc(gl.ALWAYS, 0, 0xff);
        gl.stencilOpSeparate(gl.FRONT, gl.KEEP, gl.KEEP, gl.INCR_WRAP);
        gl.stencilOpSeparate(gl.BACK, gl.KEEP, gl.KEEP, gl.DECR_WRAP);
        gl.uniform1i(locations.clipMode, 2);
        gl.uniform1i(locations.clipAxis, axis);
        gl.uniform1f(locations.clipSign, sign);
        gl.uniform1f(locations.clipPlane, plane);
        // Count crossings in the removed half-space, then shade only inside closed solids.
        if (state.comparison) drawComparisonLayer(state, pass.normal, "changes");
        else drawRange(state, pass.normal, 0, state.indexCount);
        gl.colorMask(true, true, true, true);
        gl.enable(gl.DEPTH_TEST);
        gl.depthMask(true);
        gl.stencilFunc(gl.NOTEQUAL, 0, 0xff);
        gl.stencilOp(gl.KEEP, gl.KEEP, gl.KEEP);
        drawSectionGeometry(state, [a, b, d, a, d, c].map((corner) => sectionCorner(section, corner)), gl.TRIANGLES, pass.cap);
        gl.disable(gl.STENCIL_TEST);
      }
    }
    const edges = [];
    for (let corner = 0; corner < 8; corner += 1) {
      for (let bit = 1; bit < 8; bit <<= 1) {
        if (!(corner & bit)) edges.push(sectionCorner(section, corner), sectionCorner(section, corner | bit));
      }
    }
    gl.disable(gl.DEPTH_TEST);
    drawSectionGeometry(state, edges, gl.LINES, pass.box);
    gl.enable(gl.DEPTH_TEST);
  }

  function projectPoint(state, point, width, height) {
    const { center, scale } = fitScene(state.descriptor.bounds);
    const [x, y, z] = point.map((value, i) => (value - center[i]) * scale);
    const { yaw, pitch, zoom, panX, panY } = state;
    const rotatedX = x * Math.cos(yaw) + z * Math.sin(yaw);
    const depth = -x * Math.sin(yaw) + z * Math.cos(yaw);
    const rotatedY = y * Math.cos(pitch) - depth * Math.sin(pitch);
    return [width * (1 + panX) / 2 + rotatedX * zoom * Math.min(width, height) / 2,
      height * (1 - panY) / 2 - rotatedY * zoom * Math.min(width, height) / 2];
  }

  function drawRange(state, mode, start, count) {
    if (count === 0) return;
    const { gl, locations } = state;
    gl.uniform1i(locations.drawPass, mode);
    gl.drawElements(gl.TRIANGLES, count, gl.UNSIGNED_INT, start * 4);
  }

  function drawElement(state, selected, mode) {
    for (const part of selected.parts ?? [selected]) {
      drawRange(state, mode, part.firstIndex, part.indexCount);
    }
  }

  function drawOtherObjects(state, selected, mode) {
    const changedRanges = state.comparison && !selected.context && !selected.parts
      ? state.comparisonRanges?.changes : null;
    if (changedRanges) {
      const selectedEnd = selected.firstIndex + selected.indexCount;
      for (const { start, count } of changedRanges) {
        const end = start + count;
        const before = Math.min(end, selected.firstIndex);
        const after = Math.max(start, selectedEnd);
        if (before > start) drawRange(state, mode, start, before - start);
        if (end > after) drawRange(state, mode, after, end - after);
      }
      return;
    }
    let start = 0;
    for (const part of selected.parts ?? [selected]) {
      drawRange(state, mode, start, part.firstIndex - start);
      start = part.firstIndex + part.indexCount;
    }
    drawRange(state, mode, start, state.indexCount - start);
  }

  function createOutline(gl) {
    const program = compileProgram(gl, `#version 300 es
      out vec2 uv;
      void main() {
        vec2 corner = vec2((gl_VertexID == 1) ? 2.0 : 0.0, (gl_VertexID == 2) ? 2.0 : 0.0);
        gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
        uv = corner;
      }`, `#version 300 es
      precision highp float;
      uniform sampler2D mask;
      uniform bool dashed;
      in vec2 uv;
      out vec4 outputColor;
      void main() {
        ivec2 extent = textureSize(mask, 0);
        ivec2 point = clamp(ivec2(uv * vec2(extent)), ivec2(0), extent - 1);
        if (texelFetch(mask, point, 0).r > 0.5) discard;
        bool border = false;
        vec2 normal = vec2(0.0);
        for (int y = -1; y <= 1; ++y) {
          for (int x = -1; x <= 1; ++x) {
            ivec2 neighbor = clamp(point + ivec2(x, y), ivec2(0), extent - 1);
            if (texelFetch(mask, neighbor, 0).r > 0.5) {
              border = true;
              normal += vec2(x, y);
            }
          }
        }
        if (!border) discard;
        if (dashed) {
          float along = abs(normal.x) > abs(normal.y) ? gl_FragCoord.y : gl_FragCoord.x;
          if (mod(along, 11.0) >= 6.5) discard;
          outputColor = vec4(1.0, 0.93, 0.62, 1.0);
        } else {
          outputColor = vec4(0.25, 0.95, 1.0, 1.0);
        }
      }`);
    return {
      program, dashed: gl.getUniformLocation(program, "dashed"),
      framebuffer: gl.createFramebuffer(), texture: gl.createTexture(),
      depth: gl.createRenderbuffer(), width: 0, height: 0,
    };
  }

  function deleteOutline(gl, outline) {
    gl.deleteFramebuffer(outline.framebuffer);
    gl.deleteTexture(outline.texture);
    gl.deleteRenderbuffer(outline.depth);
    gl.deleteProgram(outline.program);
  }

  function drawOutline(state, width, height, selected, previousRange) {
    if (state.outlineUnavailable) return;
    const { gl } = state;
    const scale = Math.min(1, 2048 / Math.max(width, height));
    const maskWidth = Math.max(1, Math.round(width * scale));
    const maskHeight = Math.max(1, Math.round(height * scale));
    try {
      state.outline ??= createOutline(gl);
      const outline = state.outline;
      gl.bindFramebuffer(gl.FRAMEBUFFER, outline.framebuffer);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, outline.texture);
      if (maskWidth !== outline.width || maskHeight !== outline.height) {
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.R8, maskWidth, maskHeight, 0, gl.RED, gl.UNSIGNED_BYTE, null);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, outline.texture, 0);
        gl.bindRenderbuffer(gl.RENDERBUFFER, outline.depth);
        gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, maskWidth, maskHeight);
        gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, outline.depth);
        if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
          throw new Error("Selection outline framebuffer is unavailable.");
        }
        outline.width = maskWidth;
        outline.height = maskHeight;
      }

      // Render a silhouette mask for the previous layer or the selected element.
      gl.bindTexture(gl.TEXTURE_2D, null);
      gl.viewport(0, 0, maskWidth, maskHeight);
      gl.clearBufferfv(gl.COLOR, 0, [0, 0, 0, 0]);
      gl.clear(gl.DEPTH_BUFFER_BIT);
      bindGeometry(state, state.colorBuffer, width / height);
      if (selected) {
        if (state.comparison && !selected.context) filterSurfaces(state, 2);
        drawOtherObjects(state, selected, pass.occluder);
        drawElement(state, selected, pass.mask);
      } else {
        gl.bindVertexArray(state.previous.vao);
        drawRange(state, pass.mask, previousRange.start, previousRange.count);
      }

      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.viewport(0, 0, width, height);
      gl.disable(gl.DEPTH_TEST);
      gl.useProgram(outline.program);
      gl.uniform1i(outline.dashed, Number(!selected));
      gl.bindVertexArray(null);
      gl.bindTexture(gl.TEXTURE_2D, outline.texture);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    } catch {
      if (state.outline) deleteOutline(gl, state.outline);
      state.outline = null;
      state.outlineUnavailable = true;
    } finally {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.bindTexture(gl.TEXTURE_2D, null);
      gl.bindRenderbuffer(gl.RENDERBUFFER, null);
      gl.enable(gl.DEPTH_TEST);
      gl.viewport(0, 0, width, height);
    }
  }

  function intersectBounds(a, b) {
    return a.min.every((value, axis) => value <= b.max[axis] && b.min[axis] <= a.max[axis]);
  }

  function unionBounds(a, b) {
    return {
      min: a.min.map((value, axis) => Math.min(value, b.min[axis])),
      max: a.max.map((value, axis) => Math.max(value, b.max[axis])),
    };
  }

  function sameMesh(a, b) {
    return a.label === b.label && JSON.stringify(a.details) === JSON.stringify(b.details) &&
      ["color", "positions", "indices"].every((field) => a[field].length === b[field].length &&
        a[field].every((value, i) => value === b[field][i]));
  }

  async function parseScene(response, project, revision, { budget, onDescriptor, onMesh }, signal) {
    if (!response.body) throw new Error("This browser cannot stream the model scene.");
    const reader = new SceneReader(response.body.getReader(), budget);
    const header = await reader.readExact(6);
    const version = new DataView(header.buffer, header.byteOffset, header.byteLength).getUint16(4, false);
    if (String.fromCharCode(...header.subarray(0, 4)) !== "GBSC" || ![1, 2, 3].includes(version)) {
      throw new Error("The adapter returned an unsupported scene format.");
    }
    let descriptor = null;
    let coverage = null;
    let details = null;
    let presentationBytes = 0;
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
      if (details && kind !== 2) throw new Error("Element details were not followed by a mesh.");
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
        onDescriptor?.(descriptor, version);
      } else if (version >= 2 && (kind === 4 || kind === 5)) {
        if (!descriptor || length > MAX_PRESENTATION_BYTES ||
            length > MAX_TOTAL_PRESENTATION_BYTES - presentationBytes ||
            length > MAX_TOTAL_PRESENTATION_BYTES - budget.presentation) {
          throw new Error("The scene details exceed the browser limit or are out of sequence.");
        }
        presentationBytes += length;
        budget.presentation += length;
        const data = JSON.parse(decoder.decode(await reader.readExact(length)));
        const text = (value, max = 1024) => typeof value === "string" && value.length <= max;
        if (kind === 4) {
          if (coverage || objects > 0 || !Array.isArray(data?.omissions) ||
              data.omissions.length > 32 || !data.omissions.every((value) => text(value, 512)) ||
              (descriptor.geometry_coverage !== "complete" && data.omissions.length === 0)) {
            throw new Error("The scene returned invalid coverage details.");
          }
          coverage = data;
        } else {
          const key = data?.element_key;
          const validElementKey = version === 3
            ? typeof key === "string" && /^(?:[0-9a-f]{2}){1,128}$/.test(key)
            : key == null;
          if (!coverage || !validElementKey || !text(data?.name, 512) || !text(data.category, 256) ||
              (data.type_name != null && !text(data.type_name, 512)) ||
              !Array.isArray(data.properties) || data.properties.length > 32 ||
              !data.properties.every((item) => text(item?.name, 256) && text(item.value))) {
            throw new Error("The scene returned invalid element details.");
          }
          details = data;
        }
      } else if (kind === 2) {
        if (!descriptor || length < 20 || (version >= 2 && !details)) {
          throw new Error("A mesh is missing its descriptor or element details.");
        }
        const metadata = await reader.readExact(20);
        const keyBytes = u32be(metadata, 0);
        const labelBytes = u32be(metadata, 4);
        const vertexCount = u32be(metadata, 8);
        const indexCount = u32be(metadata, 12);
        const color = Uint8Array.from(metadata.subarray(16, 20));
        const geometryBytes = vertexCount * 12 + indexCount * 4;
        if (keyBytes < 1 || keyBytes > MAX_KEY_BYTES || labelBytes < 1 || labelBytes > MAX_LABEL_BYTES ||
            vertexCount < 1 || vertexCount > 2_000_000 || indexCount < 3 || indexCount > 6_000_000 || indexCount % 3 !== 0 ||
            20 + keyBytes + labelBytes + geometryBytes !== length) {
          throw new Error("The adapter returned an invalid mesh frame.");
        }
        if (objects >= descriptor.object_count || budget.objects >= MAX_OBJECTS ||
            budget.vertices + vertexCount > MAX_VERTICES || budget.indices + indexCount > MAX_INDICES ||
            logicalBytes + length - 16 > MAX_SCENE_BYTES) {
          throw new Error("The scene exceeds its declared object count or a browser resource limit.");
        }
        const payload = await reader.readExact(length - 20);
        signal.throwIfAborted();
        // Keys and colors can outlive an HTTP chunk during comparison and refinement.
        const key = Uint8Array.from(payload.subarray(0, keyBytes));
        const geometryStart = keyBytes + labelBytes;
        const label = decoder.decode(payload.subarray(keyBytes, geometryStart));
        const vertexView = new DataView(payload.buffer, payload.byteOffset + geometryStart, vertexCount * 12);
        const positions = new Float32Array(vertexCount * 3);
        const bounds = descriptor.bounds;
        const chunkSize = 65_536;
        const sliceMs = 8;
        const largeMesh = positions.length + indexCount > chunkSize;
        let deadline = largeMesh ? performance.now() + sliceMs : Infinity;
        async function yieldDecode() {
          await new Promise((resume) => setTimeout(resume, 0));
          signal.throwIfAborted();
          deadline = performance.now() + sliceMs;
        }
        for (let start = 0; start < positions.length; start += chunkSize) {
          if (largeMesh && performance.now() >= deadline) await yieldDecode();
          const end = Math.min(start + chunkSize, positions.length);
          for (let i = start; i < end; i += 1) {
            const value = vertexView.getFloat32(i * 4, true);
            if (!Number.isFinite(value)) throw new Error("The adapter returned a non-finite vertex.");
            positions[i] = value;
            const axis = i % 3;
            if (value < bounds.min[axis] || value > bounds.max[axis]) throw new Error("The adapter returned geometry outside its declared bounds.");
          }
        }
        const indexView = new DataView(payload.buffer, payload.byteOffset + geometryStart + vertexCount * 12, indexCount * 4);
        const indices = new Uint32Array(indexCount);
        for (let start = 0; start < indexCount; start += chunkSize) {
          if (largeMesh && performance.now() >= deadline) await yieldDecode();
          const end = Math.min(start + chunkSize, indexCount);
          for (let i = start; i < end; i += 1) {
            const value = indexView.getUint32(i * 4, true);
            if (value >= vertexCount) throw new Error("The adapter returned an out-of-range mesh index.");
            indices[i] = value;
          }
        }
        onMesh({ positions, indices, color, key, label, details });
        budget.objects += 1;
        budget.vertices += vertexCount;
        budget.indices += indexCount;
        details = null;
        objects += 1;
        verticesTotal += vertexCount;
        indicesTotal += indexCount;
        logicalBytes += keyBytes + labelBytes + vertexCount * 12 + indexCount * 4 + 4;
      } else if (kind === 3) {
        if (!descriptor || length !== 32 || (version >= 2 && !coverage)) throw new Error("The scene completion marker is invalid.");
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
    return { descriptor, coverage, wireVersion: version };
  }

  function canRetainScene(state) {
    if (!state || state.comparison || state.verifiedBytes === null ||
        state.verifiedBytes > REOPEN_WIRE_BYTES || state.objects.length > REOPEN_OBJECTS) return false;
    const meshBytes = state.positionCapacity + state.indexCapacity + state.colorCapacity;
    // Allow four bytes per pixel for each of the mask and depth attachments.
    const outlineBytes = state.outline ? state.outline.width * state.outline.height * 8 : 0;
    const pickBytes = state.pickTarget ? state.colorBytes + 8 : 0;
    // The section box uses one small buffer for its faces and edges.
    const sectionBytes = state.sectionGeometry ? 1024 : 0;
    return meshBytes + outlineBytes + pickBytes + sectionBytes <= REOPEN_GPU_BYTES;
  }

  function checkRefinement(preview, detail) {
    for (const field of ["adapter_declaration", "coordinate_system", "units", "geometry_scope"]) {
      if (!preview[field] || preview[field] !== detail[field]) {
        throw new Error("The detail scene describes a different view.");
      }
    }
    for (const corner of ["min", "max"]) {
      if (preview.bounds[corner].some((value, axis) => value !== detail.bounds[corner][axis])) {
        throw new Error("The detail scene uses different view bounds.");
      }
    }
  }

  function matchingSelection(previous, next) {
    if (previous.descriptor.identity_coverage !== "permanent" ||
        next.descriptor.identity_coverage !== "permanent") return -1;
    const previousObject = previous.objects[previous.selected];
    const elementKey = previousObject?.details?.element_key;
    if (elementKey) {
      return next.objects.findIndex((object) => object.details?.element_key === elementKey);
    }
    const key = previousObject?.key;
    if (!key) return -1;
    let selected = -1;
    for (const [index, object] of next.objects.entries()) {
      if (key.length !== object.key?.length || !key.every((value, offset) => object.key[offset] === value)) continue;
      if (selected !== -1) return -1;
      selected = index;
    }
    return selected;
  }

  function mount({ token, apiPrefix = "" }) {
    const canvas = document.querySelector("#model-canvas");
    const viewport = document.querySelector(".model-viewport");
    const message = document.querySelector("#model-viewport-message");
    const messageTitle = document.querySelector("#model-view-title");
    const messageText = message.querySelector("p");
    const status = document.querySelector("#model-scene-status");
    const browseRegions = document.querySelector("#model-regions");
    const regionSelect = document.querySelector("#model-region");
    const regionStatus = document.querySelector("#model-region-status");
    const nearby = document.querySelector("#model-region-nearby");
    const nearbyControl = document.querySelector("#model-region-nearby-control");
    const follow = document.querySelector("#model-region-follow");
    const followControl = document.querySelector("#model-region-follow-control");
    const search = document.querySelector("#model-object-search");
    const results = document.querySelector("#model-object-results");
    const description = document.querySelector("#model-scene-description");
    const selection = document.querySelector("#model-selection");
    const properties = document.querySelector("#model-properties");
    const coverageMessage = document.querySelector("#model-coverage");
    const navigation = document.querySelector("#model-navigation");
    const cube = document.querySelector("#orientation-cube");
    const faces = cube.querySelectorAll("[data-orientation]");
    const orientation = document.querySelector("#model-orientation");
    const panButton = document.querySelector("#model-pan");
    const sectionButton = document.querySelector("#model-section");
    const sectionHandles = document.querySelector("#model-section-handles");
    const diffLegend = document.querySelector("#model-diff-legend");
    const diffSidebar = document.querySelector("#model-diff-sidebar");
    const diffSearch = document.querySelector("#model-diff-search");
    const diffResults = document.querySelector("#model-diff-results");
    const previousOptions = document.querySelector("#model-previous-options");
    const previousVisibility = document.querySelector("#model-previous-visibility");
    const diffPagination = document.querySelector("#model-diff-pagination");
    const diffPrevious = document.querySelector("#model-diff-previous");
    const diffNext = document.querySelector("#model-diff-next");
    const handles = [];
    let savedSection = null;
    let sectionDrag = null;
    let active = false;
    let revision = null;
    let baseRevision = null;
    let comparisonRegion = null;
    let comparisonRegions = new Map();
    const changePageSize = 30;
    let changePage = 0;
    let changeMatches = [];
    let project = null;
    let pending = null;
    let indexRequest = null;
    let followRequest = null;
    let followTimer = null;
    let regions = new Map();
    const regionCache = new Map();
    let regionCacheBytes = 0;
    let region = null;
    let renderer = null;
    let contextLost = false;
    let objects = [];
    let drag = null;
    let panMode = false;
    let currentOrientation = "home";
    let drawFrame = null;

    function clear(title, detail, state = "Unavailable") {
      cancelDraw();
      renderer?.dispose();
      renderer = null;
      drag = null;
      objects = [];
      search.disabled = true;
      results.replaceChildren();
      diffResults.replaceChildren();
      diffLegend.hidden = true;
      previousOptions.hidden = true;
      diffPagination.hidden = true;
      diffSearch.disabled = true;
      changeMatches = [];
      selection.hidden = true;
      selection.textContent = "";
      navigation.hidden = true;
      sectionHandles.hidden = true;
      sectionButton.setAttribute("aria-pressed", "false");
      savedSection = null;
      sectionDrag = null;
      coverageMessage.hidden = true;
      showProperties(null);
      viewport.classList.remove("has-scene");
      status.textContent = state;
      messageTitle.textContent = title;
      messageText.textContent = detail;
      description.hidden = true;
    }

    function sceneTileUrl(revisionId, digest = null) {
      const address = `${apiPrefix}/api/scene-tiles?revision=${encodeURIComponent(revisionId)}`;
      return digest ? `${address}&tile=${encodeURIComponent(digest)}` : address;
    }

    function readRegionIndex(index, expectedProject, expectedRevision) {
      const entries = Object.entries(index.tiles ?? {});
      if (index.version !== 1 || index.revision !== expectedRevision || index.project !== expectedProject ||
          !entries.length || entries.length > 1024 ||
          !entries.every(([digest, entry]) => /^[0-9a-f]{64}$/.test(digest) &&
            Number.isSafeInteger(entry?.mesh_count) && entry.mesh_count > 0 &&
            ["min", "max"].every((corner) => Array.isArray(entry.bounds?.[corner]) &&
              entry.bounds[corner].length === 3 && entry.bounds[corner].every(Number.isFinite)))) {
        throw new Error("The saved region index is invalid.");
      }
      entries.sort(([, a], [, b]) => a.bounds.min[0] - b.bounds.min[0] ||
        a.bounds.min[1] - b.bounds.min[1] || a.bounds.min[2] - b.bounds.min[2]);
      return entries;
    }

    function installRegionIndex(index, includeWholeModel = true) {
      const entries = readRegionIndex(index, project, revision);
      regions = new Map(entries);
      renderRegionOptions(entries, region, includeWholeModel);
      nearbyControl.hidden = followControl.hidden = !region || regions.size < 2;
    }

    function renderRegionOptions(entries, selected, includeWholeModel) {
      regionSelect.replaceChildren();
      const addOption = (value, label) => {
        const option = document.createElement("option");
        option.value = value;
        option.textContent = label;
        regionSelect.append(option);
      };
      if (includeWholeModel) addOption("", "Whole model");
      entries.forEach(([digest, entry], index) => {
        const extent = [0, 1, 2].map((axis) => [entry.bounds.min[axis], entry.bounds.max[axis]]
          .map((value) => value.toLocaleString(undefined, { maximumFractionDigits: 2 })).join("–"));
        addOption(digest, `Region ${index + 1} · X ${extent[0]}, Y ${extent[1]}, Z ${extent[2]}`);
      });
      regionSelect.value = selected ?? "";
      regionSelect.hidden = false;
      browseRegions.hidden = true;
      regionStatus.textContent = "";
    }

    async function discoverRegions() {
      if (!active || !revision || baseRevision || indexRequest) return;
      const request = new AbortController();
      const { signal } = request;
      indexRequest = request;
      browseRegions.disabled = true;
      regionStatus.textContent = "Reading available regions…";
      try {
        const response = await fetch(sceneTileUrl(revision), {
          headers: { Authorization: `Bearer ${token}` },
          credentials: "omit", cache: "no-store", signal,
        });
        if (response.status === 404) throw new Error("No saved regions for this revision.");
        if (!response.ok) throw new Error("Saved regions could not be read.");
        const index = await response.json();
        signal.throwIfAborted();
        installRegionIndex(index);
      } catch (error) {
        if (!signal.aborted) regionStatus.textContent = error.message;
      } finally {
        if (indexRequest === request) {
          indexRequest = null;
          browseRegions.disabled = false;
        }
      }
    }

    async function readComparisonRevision(projectId, revisionId, reader, signal, focus = null) {
      const scene = await readRevision(projectId, revisionId, reader, signal, "comparison");
      if (scene.level !== "spatial") return scene;
      const entries = readRegionIndex(scene.index, projectId, revisionId);
      let batch;
      let omitted = 0;
      if (focus === null) {
        comparisonRegions = new Map(entries);
        const frame = entries.map(([, entry]) => entry.bounds).reduce(unionBounds);
        comparisonRegion = comparisonRegions.has(comparisonRegion)
          ? comparisonRegion : closestRegion(entries, frame)[0];
        renderRegionOptions(entries, comparisonRegion, false);
        batch = [[comparisonRegion, comparisonRegions.get(comparisonRegion)]];
      } else {
        const overlap = entries.filter(([, entry]) => intersectBounds(focus, entry.bounds));
        overlap.sort(([, a], [, b]) => regionDistance(a, focus) - regionDistance(b, focus));
        batch = overlap.length ? overlap.slice(0, 8) : [closestRegion(entries, focus)];
        omitted = overlap.length - batch.length;
      }
      const loaded = await readRegions(projectId, revisionId, batch, reader.budget,
        (descriptor) => reader.onDescriptor(descriptor, 3), reader.onMesh, signal);
      if (omitted > 0) {
        const label = omitted === 1 ? "block was" : "blocks were";
        loaded.coverage.omissions.push(`${omitted} overlapping scene ${label} outside the comparison limit.`);
      }
      return loaded;
    }

    function regionDistance({ bounds }, frame) {
      return Math.hypot(...bounds.min.map((min, axis) =>
        min / 2 + bounds.max[axis] / 2 - frame.min[axis] / 2 - frame.max[axis] / 2));
    }

    function closestRegion(entries, frame) {
      return entries.reduce((best, entry) =>
        regionDistance(entry[1], frame) < regionDistance(best[1], frame) ? entry : best);
    }

    async function readRevision(projectId, revisionId, reader, signal, mode = null, tile = null) {
      const query = mode ? `level=${mode}&` : "";
      const url = tile ? sceneTileUrl(revisionId, tile)
        : `${apiPrefix}/api/scene?${query}revision=${encodeURIComponent(revisionId)}`;
      const response = await fetch(url, {
        headers: { Authorization: `Bearer ${token}` },
        credentials: "omit", cache: "no-store", signal,
      });
      signal.throwIfAborted();
      if (!response.ok) {
        const detail = await response.text();
        throw new Error(detail || `Scene request failed (${response.status}).`);
      }
      const level = tile ? "tile" : response.headers?.get("X-Bimv-Scene-Level") ?? "detail";
      if (mode && level === "spatial") {
        const index = await response.json();
        signal.throwIfAborted();
        return { level, index };
      }
      if (!tile && level !== "detail" && !(mode === "auto" && level === "preview")) {
        throw new Error("The service returned an unexpected scene level.");
      }
      const scene = await parseScene(response, projectId, revisionId, {
        ...reader,
        onDescriptor: (descriptor, version) => reader.onDescriptor?.(descriptor, version, level),
      }, signal);
      return { ...scene, level, bytes: reader.budget.bytes };
    }

    function spatialFrame() {
      return [...regions.values()].map(({ bounds }) => bounds).reduce(unionBounds);
    }

    function regionBatch(selected) {
      const first = regions.get(selected);
      const batch = [[selected, first]];
      if (nearby.checked) {
        for (const [digest, entry] of regions) {
          if (batch.length === 8) break;
          if (digest !== selected && intersectBounds(first.bounds, entry.bounds)) {
            batch.push([digest, entry]);
          }
        }
      }
      return batch;
    }

    async function readRegion(projectId, revisionId, digest, reader, signal) {
      signal.throwIfAborted();
      const { budget, onDescriptor, onMesh } = reader;
      const cached = regionCache.get(digest);
      if (cached) {
        const { scene, meshes, work } = cached;
        if (budget.bytes + work.bytes > MAX_SCENE_BYTES ||
            budget.objects + work.objects > MAX_OBJECTS ||
            budget.vertices + work.vertices > MAX_VERTICES ||
            budget.indices + work.indices > MAX_INDICES ||
            budget.presentation + work.presentation > MAX_TOTAL_PRESENTATION_BYTES) {
          throw new Error("The requested geometry exceeds the browser resource limits.");
        }
        regionCache.delete(digest);
        regionCache.set(digest, cached);
        onDescriptor(scene.descriptor, scene.wireVersion);
        for (const mesh of meshes) onMesh(mesh);
        for (const field of Object.keys(work)) budget[field] += work[field];
        return scene;
      }
      const before = { ...budget };
      const meshes = [];
      const scene = await readRevision(projectId, revisionId, {
        budget, onDescriptor,
        onMesh(mesh) {
          onMesh(mesh);
          meshes.push(mesh);
        },
      }, signal, null, digest);
      signal.throwIfAborted();
      const work = Object.fromEntries(Object.keys(before).map((field) => [field, budget[field] - before[field]]));
      if (work.bytes <= REGION_CACHE_WIRE_BYTES) {
        // A superseded request cannot publish into the current revision cache.
        if (regionCache.has(digest)) regionCacheBytes -= regionCache.get(digest).work.bytes;
        regionCache.delete(digest);
        regionCache.set(digest, { scene, meshes, work });
        regionCacheBytes += work.bytes;
        while (regionCache.size > REGION_CACHE_BLOCKS || regionCacheBytes > REGION_CACHE_WIRE_BYTES) {
          const oldest = regionCache.keys().next().value;
          regionCacheBytes -= regionCache.get(oldest).work.bytes;
          regionCache.delete(oldest);
        }
      }
      return scene;
    }

    async function readRegions(projectId, revisionId, batch, budget, prepare, meshSink, signal, frame = null) {
      const bounds = frame ?? batch.map(([, entry]) => entry.bounds).reduce(unionBounds);
      const meshes = new Map();
      const omissions = new Set();
      let first;
      for (const [digest, entry] of batch) {
        const scene = await readRegion(projectId, revisionId, digest, {
          budget,
          onDescriptor(descriptor, version) {
            if (version !== 3 || descriptor.object_count !== entry.mesh_count ||
                descriptor.geometry_coverage !== "partial" ||
                ["min", "max"].some((corner) => descriptor.bounds[corner]
                  .some((value, axis) => value !== entry.bounds[corner][axis]))) {
              throw new Error("The scene block does not match the selected region.");
            }
            if (!first) {
              prepare({ ...descriptor, bounds });
            } else if (["adapter_declaration", "coordinate_system", "units", "geometry_scope",
              "generator_id", "generator_version", "identity_coverage"]
              .some((field) => first.descriptor[field] !== descriptor[field])) {
              throw new Error("The scene blocks describe different views.");
            }
          },
          onMesh(mesh) {
            const key = String.fromCharCode(...mesh.key);
            const previous = meshes.get(key);
            if (previous) {
              if (!sameMesh(previous, mesh)) throw new Error("Overlapping regions disagree about a mesh.");
            } else {
              meshes.set(key, mesh);
              meshSink(mesh);
            }
          },
        }, signal);
        first ??= scene;
        for (const reason of sceneOmissions(scene)) omissions.add(reason);
      }
      return { ...first, descriptor: { ...first.descriptor, bounds }, coverage: { omissions: [...omissions] },
        regionCount: batch.length, tileKeys: batch.map(([key]) => key).sort().join(",") };
    }

    function sceneOmissions(scene) {
      if (scene.coverage?.omissions.length) return scene.coverage.omissions;
      if (scene.descriptor.geometry_coverage === "complete") return [];
      return [`Coverage is limited to ${scene.descriptor.geometry_scope}. The producer supplied no omission list.`];
    }

    function showScene(next, loaded, counts, comparison = []) {
      const previous = renderer;
      if (previous) {
        for (const field of ["yaw", "pitch", "zoom", "panX", "panY", "section"]) {
          next[field] = previous[field];
        }
        next.selected = matchingSelection(previous, next);
        for (const object of next.objects) object.key = undefined;
        previous.dispose();
      } else {
        currentOrientation = "home";
      }
      next.tileKeys = loaded.tileKeys;
      next.verifiedBytes = loaded.level === "detail" ? loaded.bytes : null;
      renderer = next;
      objects = next.objects;
      viewport.classList.toggle("has-scene", objects.length > 0);
      navigation.hidden = objects.length === 0;
      const preview = loaded.level === "preview";
      const partial = comparison.some(({ scene }) => scene.descriptor.geometry_coverage !== "complete");
      status.textContent = counts ? (partial ? "Partial comparison" : "3D comparison")
        : loaded.level === "tile" ? (loaded.regionCount > 1 ? `Region view · ${loaded.regionCount} blocks` : "Region view")
        : preview ? "Coarse preview · Loading detail"
          : loaded.descriptor.geometry_coverage === "complete" ? "Complete scene" : "Partial scene";
      if (counts) {
        showDiff(counts, comparison, partial);
      } else {
        const omissions = sceneOmissions(loaded);
        coverageMessage.hidden = !preview && omissions.length === 0;
        coverageMessage.textContent = omissions.length
          ? omissions.join(" · ")
          : `Coverage: ${loaded.descriptor.geometry_scope}.`;
      }
      messageTitle.textContent = objects.length > 0 ? "Model scene ready" : "No geometry in this scene";
      messageText.textContent = `${next.elementCount.toLocaleString()} elements · ${loaded.descriptor.units} · ${loaded.descriptor.geometry_scope}`;
      description.textContent = `${next.elementCount.toLocaleString()} visible elements · ${loaded.descriptor.units} · ${loaded.descriptor.geometry_scope}`;
      description.hidden = false;
      search.disabled = objects.length === 0;
      if (previous?.selected >= 0) selectObject(renderer.selected);
      if (!counts) renderMatches();
      scheduleDraw();
    }

    async function load() {
      if (!active || !revision || !project || pending || renderer || contextLost) return;
      const request = new AbortController();
      pending = request;
      const { signal } = request;
      const currentProject = project;
      const current = revision;
      const base = baseRevision;
      const budget = { bytes: 0, objects: 0, vertices: 0, indices: 0, presentation: 0 };
      let failedSide = "";
      let candidate = null;
      const prepare = (descriptor, retainKeys = false) => {
        signal.throwIfAborted();
        candidate = createRenderer(canvas);
        candidate.descriptor = descriptor;
        candidate.comparison = Boolean(base);
        candidate.retainKeys = retainKeys;
      };
      clear(base ? "Loading comparison…" : "Loading revision…",
        base ? "Reading the base and target scenes." : "Reading the adapter scene for this exact saved revision.", "Loading");
      try {
        let loaded;
        let counts = null;
        let comparison = [];
        if (region) {
          loaded = await readRegions(currentProject, current, regionBatch(region), budget,
            prepare, (mesh) => candidate.add(mesh), signal, follow.checked ? spatialFrame() : null);
        } else if (base === current) {
          loaded = await readComparisonRevision(currentProject, current, {
            budget,
            onDescriptor: (descriptor) => prepare(descriptor),
            onMesh: (mesh) => candidate.add(mesh, "unchanged"),
          }, signal);
          counts = { added: 0, modified: 0, removed: 0, unchanged: candidate.elementCount, unknown: 0 };
          comparison = [{ scene: loaded, label: "Selected revision" }];
        } else if (base) {
          let diff;
          failedSide = "Base revision: ";
          const source = await readComparisonRevision(currentProject, base, {
            budget,
            onDescriptor(_, version) {
              const { createDiff, createGroupedDiff } = window.BimvSceneDiff;
              diff = version === 3
                ? createGroupedDiff((...args) => candidate.addGroup(...args))
                : createDiff((...args) => candidate.add(...args));
            },
            onMesh: (mesh) => diff.base(mesh),
          }, signal);
          failedSide = "Target revision: ";
          loaded = await readComparisonRevision(currentProject, current, {
            budget,
            onDescriptor(target, wireVersion) {
              failedSide = "";
              if (source.wireVersion !== wireVersion) {
                throw new Error("The scenes use different wire versions. Export both revisions with the same settings.");
              }
              prepare(diff.pair(source.descriptor, target));
              failedSide = "Target revision: ";
            },
            onMesh: diff.target,
          }, signal, source.level === "tile" ? source.descriptor.bounds : null);
          failedSide = "";
          await diff.finish(signal);
          counts = diff.counts;
          comparison = [
            { scene: source, label: "Base revision" },
            { scene: loaded, label: "Target revision" },
          ];
        } else {
          loaded = await readRevision(currentProject, current, {
            budget,
            onDescriptor: (descriptor, _, level) => prepare(descriptor, level === "preview"),
            onMesh: (mesh) => candidate.add(mesh),
          }, signal, "auto");
          if (loaded.level === "spatial") {
            installRegionIndex(loaded.index, false);
            const frame = spatialFrame();
            const nearest = closestRegion([...regions], frame);
            region = regionSelect.value = nearest[0];
            follow.checked = true;
            nearbyControl.hidden = followControl.hidden = regions.size < 2;
            loaded = await readRegions(currentProject, current, [nearest], budget, prepare,
              (mesh) => candidate.add(mesh), signal, frame);
          } else if (loaded.level === "preview") {
            signal.throwIfAborted();
            candidate.finish();
            showScene(candidate, loaded, null);
            candidate = null;
            const preview = renderer.descriptor;
            loaded = await readRevision(currentProject, current, {
              budget: { bytes: 0, objects: 0, vertices: 0, indices: 0, presentation: 0 },
              onDescriptor(detail) {
                checkRefinement(preview, detail);
                prepare(detail, true);
              },
              onMesh: (mesh) => candidate.add(mesh),
            }, signal);
          }
        }
        signal.throwIfAborted();
        candidate.finish();
        showScene(candidate, loaded, counts, comparison);
        candidate = null;
      } catch (error) {
        if (!signal.aborted) {
          if (renderer) {
            status.textContent = "Preview only";
            coverageMessage.hidden = false;
            coverageMessage.textContent += ` Detail unavailable: ${error.message}`;
          } else {
            clear(base ? "3D comparison unavailable" : "3D scene unavailable", failedSide + error.message);
          }
        }
      } finally {
        candidate?.dispose();
        request.abort();
        if (pending === request) pending = null;
      }
    }

    function visibleRegions(state) {
      const width = canvas.clientWidth, height = canvas.clientHeight;
      if (!width || !height) return [];
      const margin = 30;
      const candidates = [];
      for (const [digest, entry] of regions) {
        const { bounds } = entry;
        if (state.section && !intersectBounds(state.section, bounds)) continue;
        const corners = Array.from({ length: 8 }, (_, mask) =>
          projectPoint(state, bounds.min.map((value, axis) => mask & (1 << axis)
            ? bounds.max[axis] : value), width, height));
        const x = corners.map((point) => point[0]);
        const y = corners.map((point) => point[1]);
        const left = Math.min(...x), right = Math.max(...x);
        const top = Math.min(...y), bottom = Math.max(...y);
        if (left > width + margin || right < -margin || top > height + margin || bottom < -margin) continue;
        const dx = Math.max(left - width / 2, width / 2 - right, 0);
        const dy = Math.max(top - height / 2, height / 2 - bottom, 0);
        candidates.push({ digest, entry, distance: Math.hypot(dx, dy) });
      }
      candidates.sort((a, b) => a.distance - b.distance || a.digest.localeCompare(b.digest));
      return candidates.slice(0, 8).map(({ digest, entry }) => [digest, entry]);
    }

    function stopFollowing() {
      if (followTimer !== null) clearTimeout(followTimer);
      followTimer = null;
      followRequest?.abort();
      followRequest = null;
    }

    function scheduleFollow() {
      if (!follow.checked || !region || !renderer?.tileKeys || followTimer !== null) return;
      followTimer = setTimeout(() => {
        followTimer = null;
        refreshVisibleRegions();
      }, 120);
    }

    async function refreshVisibleRegions() {
      if (!active || !follow.checked || !region || !renderer?.tileKeys || pending) return;
      const batch = visibleRegions(renderer);
      const keys = batch.map(([key]) => key).sort().join(",");
      if (followRequest?.keys === keys) return;
      followRequest?.abort();
      followRequest = null;
      if (!keys || renderer.tileKeys === keys) {
        regionStatus.textContent = keys ? "" : "No archived regions in this view.";
        return;
      }
      const request = new AbortController();
      request.keys = keys;
      followRequest = request;
      const { signal } = request;
      const budget = { bytes: 0, objects: 0, vertices: 0, indices: 0, presentation: 0 };
      const frame = renderer.descriptor.bounds;
      let next;
      regionStatus.textContent = "Loading regions in view…";
      try {
        const loaded = await readRegions(project, revision, batch, budget, (descriptor) => {
          next = createRenderer(canvas);
          next.descriptor = descriptor;
        }, (mesh) => next.add(mesh), signal, frame);
        signal.throwIfAborted();
        if (visibleRegions(renderer).map(([key]) => key).sort().join(",") !== keys) {
          scheduleFollow();
          return;
        }
        next.finish();
        showScene(next, loaded, null);
        next = null;
        regionStatus.textContent = "";
      } catch (error) {
        if (!signal.aborted) regionStatus.textContent = error.message;
      } finally {
        next?.dispose();
        if (followRequest === request) followRequest = null;
      }
    }

    function reset() {
      diffSearch.value = "";
      changePage = 0;
      stopFollowing();
      pending?.abort();
      pending = null;
      indexRequest?.abort();
      indexRequest = null;
      regions.clear();
      regionCache.clear();
      regionCacheBytes = 0;
      region = null;
      comparisonRegion = null;
      comparisonRegions.clear();
      browseRegions.hidden = Boolean(baseRevision);
      browseRegions.disabled = !revision;
      regionSelect.hidden = true;
      nearby.checked = false;
      follow.checked = false;
      nearbyControl.hidden = followControl.hidden = true;
      regionSelect.replaceChildren();
      regionStatus.textContent = "";
      clear("Choose a revision to view", "The viewer displays geometry supplied by the format adapter for that exact saved revision.", "Waiting");
    }

    function reloadRegion() {
      stopFollowing();
      pending?.abort();
      pending = null;
      clear("Loading region…", "Reading the selected geometry.");
      load();
    }

    browseRegions.addEventListener("click", discoverRegions);
    regionSelect.addEventListener("change", () => {
      const tile = regionSelect.value || null;
      if (!active) return;
      if (baseRevision) {
        if (tile !== comparisonRegion && comparisonRegions.has(tile)) {
          comparisonRegion = tile;
          reloadRegion();
        }
        return;
      }
      if (tile === region || (tile && !regions.has(tile))) return;
      region = tile;
      nearbyControl.hidden = followControl.hidden = !region || regions.size < 2;
      reloadRegion();
    });
    nearby.addEventListener("change", () => {
      if (active && region && !baseRevision) reloadRegion();
    });

    follow.addEventListener("change", () => {
      if (follow.checked && renderer?.tileKeys) {
        renderer.descriptor = {
          ...renderer.descriptor,
          bounds: spatialFrame(),
        };
        orient("home");
      } else if (!follow.checked) {
        stopFollowing();
        regionStatus.textContent = "";
      }
    });

    function renderMatchPages(container, entries, pageSize, renderEntry, label) {
      const content = document.createElement("div");
      content.className = label === "elements" ? "viewer-category-items" : "viewer-category-page";
      container.append(content);
      if (entries.length <= pageSize) {
        content.append(...entries.map(renderEntry));
        return;
      }

      const navigation = document.createElement("div");
      navigation.className = "viewer-page-controls";
      navigation.setAttribute("role", "group");
      navigation.setAttribute("aria-label", `Browse ${label}`);
      const previous = document.createElement("button");
      previous.type = "button";
      previous.textContent = "Previous";
      const next = document.createElement("button");
      next.type = "button";
      next.textContent = "Next";
      const range = document.createElement("span");
      range.setAttribute("aria-live", "polite");
      navigation.append(previous, range, next);
      container.append(navigation);

      let start = 0;
      function showPage() {
        const end = Math.min(start + pageSize, entries.length);
        content.replaceChildren(...entries.slice(start, end).map(renderEntry));
        previous.disabled = start === 0;
        next.disabled = end === entries.length;
        range.textContent = `${start + 1}–${end} of ${entries.length} ${label}`;
        if (document.activeElement === previous && previous.disabled) next.focus();
        if (document.activeElement === next && next.disabled) previous.focus();
      }
      previous.addEventListener("click", () => {
        start -= pageSize;
        showPage();
      });
      next.addEventListener("click", () => {
        start += pageSize;
        showPage();
      });
      showPage();
    }

    function renderMatches() {
      const query = searchKey(search.value.trim());
      const groups = new Map();
      for (const [index, object] of objects.entries()) {
        if (object.primary !== index || (query && !object.searchText.includes(query))) continue;
        let group = groups.get(object.category);
        if (!group) {
          group = [];
          groups.set(object.category, group);
        }
        group.push(index);
      }
      results.replaceChildren();
      if (groups.size === 0) {
        if (query) results.append(document.createTextNode("No matching element in this scene."));
        return;
      }
      const ordered = [...groups].sort(([a], [b]) => a.localeCompare(b));
      renderMatchPages(results, ordered, 64, ([category, matches]) => {
        const group = document.createElement("details");
        const title = document.createElement("summary");
        title.textContent = `${category} (${matches.length.toLocaleString()})`;
        title.setAttribute("dir", "auto");
        group.append(title);
        function renderCategory() {
          renderMatchPages(group, matches, 30, (index) => {
            const button = document.createElement("button");
            button.type = "button";
            button.textContent = objects[index].label;
            button.setAttribute("dir", "auto");
            button.title = objects[index].label;
            button.setAttribute("aria-pressed", String(renderer?.selected === index));
            button.dataset.objectIndex = String(index);
            button.addEventListener("click", () => selectObject(index));
            return button;
          }, "elements");
        }
        if (ordered.length <= 6) {
          group.open = true;
          renderCategory();
        } else {
          const open = () => {
            if (!group.open) return;
            group.removeEventListener("toggle", open);
            renderCategory();
          };
          group.addEventListener("toggle", open);
        }
        return group;
      }, "categories");
    }

    function setDiffMode(enabled) {
      diffSidebar.hidden = !enabled;
      document.querySelector("#model-summary").hidden = enabled;
      document.querySelector("#model-object-controls").hidden = enabled;
    }

    function showDiff(counts, comparison, partial) {
      const styles = window.BimvSceneDiff.styles;
      diffLegend.replaceChildren();
      for (const kind of Object.keys(styles)) {
        if (kind === "unknown" && counts[kind] === 0) continue;
        const item = document.createElement("li");
        item.className = `model-diff-key ${kind}`;
        item.textContent = `${styles[kind].label} ${counts[kind].toLocaleString()}`;
        diffLegend.append(item);
      }
      if (renderer.previous) {
        const previous = document.createElement("li");
        previous.className = "model-diff-key previous";
        previous.textContent = "Previous geometry";
        diffLegend.append(previous);
      }
      diffLegend.hidden = false;
      previousOptions.hidden = !renderer.previous;
      renderer.previousVisibility = "all";
      previousVisibility.value = "all";
      const coverage = comparison.flatMap(({ scene, label }) => {
        const omissions = sceneOmissions(scene);
        return omissions.length ? [`${label}: ${omissions.join(" · ")}`] : [];
      });
      if (partial) {
        coverage.push(counts.unknown
          ? "Unmatched elements or mesh parts are gray where a modification, addition or removal cannot be confirmed."
          : "The comparison covers only the supplied geometry and properties.");
      }
      coverageMessage.hidden = coverage.length === 0;
      coverageMessage.textContent = coverage.join(" · ");
      diffSearch.disabled = renderer.changedElements.length === 0;
      filterChanges();
    }

    function filterChanges() {
      const query = searchKey(diffSearch.value.trim());
      const styles = window.BimvSceneDiff.styles;
      const changed = renderer?.changedElements ?? [];
      const matchingKinds = new Set(query ? Object.keys(styles).filter(
        (kind) => searchKey(styles[kind].label).includes(query)
      ) : []);
      changeMatches = query ? changed.filter((index) => {
        const object = objects[index];
        return object.searchText.includes(query) || matchingKinds.has(object.change);
      }) : changed;
      const lastPage = Math.max(0, Math.ceil(changeMatches.length / changePageSize) - 1);
      changePage = Math.min(changePage, lastPage);
      renderChangeList();
    }

    function renderChangeList() {
      const styles = window.BimvSceneDiff.styles;
      const first = changePage * changePageSize;
      const end = Math.min(first + changePageSize, changeMatches.length);
      diffResults.replaceChildren();
      for (let row = first; row < end; row += 1) {
        const index = changeMatches[row];
        const object = objects[index];
        const { label } = styles[object.change];
        const button = document.createElement("button");
        button.type = "button";
        button.className = `model-diff-row ${object.change}`;
        button.dataset.objectIndex = String(index);
        button.setAttribute("aria-pressed", String(renderer.selected === index));
        const name = document.createElement("strong");
        name.textContent = object.label;
        name.setAttribute("dir", "auto");
        const kind = document.createElement("span");
        kind.textContent = label;
        button.append(name, kind);
        button.addEventListener("click", () => {
          centerOn(object.center);
          selectObject(index);
        });
        diffResults.append(button);
      }
      if (changeMatches.length === 0) {
        diffResults.textContent = diffSearch.value.trim() ? "No matching changes." : "No confirmed visible changes.";
      }
      const pages = Math.ceil(changeMatches.length / changePageSize);
      diffPagination.hidden = pages <= 1;
      diffPrevious.disabled = changePage === 0;
      diffNext.disabled = changePage + 1 >= pages;
      document.querySelector("#model-diff-page").textContent = pages ? `${changePage + 1} / ${pages}` : "";
    }

    previousVisibility.addEventListener("change", () => {
      if (!renderer?.comparison) return;
      renderer.previousVisibility = previousVisibility.value;
      scheduleDraw();
    });

    diffSearch.addEventListener("input", () => {
      changePage = 0;
      filterChanges();
    });
    diffPrevious.addEventListener("click", () => {
      changePage -= 1;
      renderChangeList();
    });
    diffNext.addEventListener("click", () => {
      changePage += 1;
      renderChangeList();
    });

    function centerOn(point) {
      if (!renderer) return;
      const width = Math.max(1, canvas.clientWidth);
      const height = Math.max(1, canvas.clientHeight);
      const [x, y] = projectPoint(renderer, point, width, height);
      renderer.panX += 1 - 2 * x / width;
      renderer.panY += 2 * y / height - 1;
      scheduleDraw();
    }

    function showProperties(object) {
      properties.replaceChildren();
      if (!object) {
        properties.textContent = "Select an element to inspect its properties.";
        return;
      }
      const rows = document.createElement("dl");
      const detail = object.details;
      const fields = detail ? elementFields(detail) : [{ name: "Element", value: object.label }];
      if (object.change) fields.unshift({ name: "Comparison", value: window.BimvSceneDiff.styles[object.change].label });
      appendProperties(rows, fields);
      properties.append(rows);
      if (!detail) properties.append(document.createTextNode("This scene contains labels only."));
      if (object.previousCenter) {
        const controls = document.createElement("div");
        controls.className = "model-geometry-actions";
        for (const [label, point] of [
          ["Center on previous geometry", object.previousCenter],
          ["Center on current geometry", object.center],
        ]) {
          const button = document.createElement("button");
          button.type = "button";
          button.textContent = label;
          button.addEventListener("click", () => centerOn(point));
          controls.append(button);
        }
        properties.append(controls);
      }
      if (object.change === "modified" && object.previousDetails) {
        const previous = document.createElement("details");
        const summary = document.createElement("summary");
        summary.textContent = "Base element properties";
        const baseRows = document.createElement("dl");
        const baseFields = elementFields(object.previousDetails);
        appendProperties(baseRows, baseFields);
        previous.append(summary, baseRows);
        properties.append(previous);
        if (detail) showChangedProperties(baseFields, elementFields(detail));
      }
    }

    function elementFields(detail) {
      return [
        { name: "Category", value: detail.category, builtin: true },
        { name: "Name", value: detail.name, builtin: true },
        ...(detail.type_name ? [{ name: "Type", value: detail.type_name, builtin: true }] : []),
        ...(detail.material?.name ? [{ name: "Material", value: detail.material.name, builtin: true }] : []),
        ...detail.properties,
      ];
    }

    function showChangedProperties(before, after) {
      function group(fields) {
        const groups = new Map();
        for (const { name, value, builtin } of fields) {
          const key = (builtin ? "field:" : "property:") + name;
          const values = groups.get(key);
          if (values) values.values.push(value);
          else groups.set(key, { name, values: [value] });
        }
        return groups;
      }
      const base = group(before);
      const target = group(after);
      const table = document.createElement("table");
      table.className = "model-property-diff";
      const body = document.createElement("tbody");
      for (const key of new Set([...target.keys(), ...base.keys()])) {
        const old = base.get(key);
        const current = target.get(key);
        for (let i = 0; i < Math.max(old?.values.length ?? 0, current?.values.length ?? 0); i += 1) {
          const earlier = old?.values[i];
          const later = current?.values[i];
          if (earlier === later) continue;
          const row = document.createElement("tr");
          const name = document.createElement("th");
          name.scope = "row";
          name.setAttribute("dir", "auto");
          name.textContent = current?.name ?? old.name;
          row.append(name);
          for (const value of [earlier, later]) {
            const cell = document.createElement("td");
            cell.setAttribute("dir", "auto");
            cell.textContent = value ?? "Absent";
            row.append(cell);
          }
          body.append(row);
        }
      }
      if (!body.children.length) return;
      const caption = document.createElement("caption");
      caption.textContent = "Changed properties";
      const headings = document.createElement("thead");
      const heading = document.createElement("tr");
      for (const label of ["Property", "Previous", "Current"]) {
        const cell = document.createElement("th");
        cell.scope = "col";
        cell.textContent = label;
        heading.append(cell);
      }
      headings.append(heading);
      table.append(caption, headings, body);
      properties.append(table);
    }

    function appendProperties(rows, fields) {
      for (const field of fields) {
        const key = document.createElement("dt");
        const value = document.createElement("dd");
        key.textContent = field.name;
        key.setAttribute("dir", "auto");
        value.textContent = field.value;
        value.setAttribute("dir", "auto");
        rows.append(key, value);
      }
    }

    function selectObject(index) {
      if (!renderer) return;
      renderer.selected = index;
      scheduleDraw();
      selection.textContent = index >= 0 ? `Selected: ${objects[index].label}` : "No element selected.";
      selection.hidden = false;
      showProperties(objects[index]);
      const currentList = renderer.comparison ? diffResults : results;
      for (const item of currentList.querySelectorAll("[data-object-index]")) {
        item.setAttribute("aria-pressed", String(Number(item.dataset.objectIndex) === index));
      }
    }

    function orient(name) {
      const angles = views.get(name);
      if (!renderer || !angles) return;
      [renderer.yaw, renderer.pitch] = angles;
      if (name === "home") {
        renderer.panX = 0;
        renderer.panY = 0;
        renderer.zoom = 1;
      }
      currentOrientation = name;
      scheduleDraw();
    }

    for (const face of faces) {
      face.addEventListener("click", () => orient(face.dataset.orientation));
    }
    orientation.addEventListener("change", () => orient(orientation.value));
    document.querySelector("#model-home").addEventListener("click", () => orient("home"));
    panButton.addEventListener("click", () => {
      panMode = !panMode;
      panButton.setAttribute("aria-pressed", String(panMode));
      viewport.classList.toggle("pan-mode", panMode);
    });

    function scheduleDraw() {
      if (!active || !renderer || drawFrame !== null) return;
      drawFrame = requestAnimationFrame(() => {
        drawFrame = null;
        if (active && renderer) drawViewport();
      });
    }

    function cancelDraw() {
      if (drawFrame !== null) cancelAnimationFrame(drawFrame);
      drawFrame = null;
    }

    function drawViewport() {
      cube.style.transform = `rotateX(${renderer.pitch}rad) rotateY(${-renderer.yaw}rad)`;
      orientation.value = currentOrientation;
      for (const face of faces) {
        face.setAttribute("aria-pressed", String(face.dataset.orientation === currentOrientation));
      }
      draw(renderer, canvas);
      scheduleFollow();
      if (!renderer.section) return;
      const { min, max } = renderer.section;
      const width = canvas.clientWidth;
      const height = canvas.clientHeight;
      const occupied = [];
      for (const { handle, side, axis } of handles) {
        const point = min.map((v, i) => (v + max[i]) / 2);
        point[axis] = renderer.section[side][axis];
        let [x, y] = projectPoint(renderer, point, width, height);
        const visible = x >= 0 && x <= width && y >= 0 && y <= height;
        handle.hidden = !visible && sectionDrag?.handle !== handle;
        while (occupied.some(([a, b]) => Math.hypot(a - x, b - y) < 23)) x += 24;
        occupied.push([x, y]);
        handle.style.left = `${x}px`;
        handle.style.top = `${y}px`;
      }
    }

    function moveSectionFace(side, axis, distance) {
      const box = renderer.section;
      const { min, max } = renderer.descriptor.bounds;
      const gap = Math.max((max[axis] - min[axis]) * 0.002, 1e-8);
      const lower = side === "min" ? min[axis] - gap : box.min[axis] + gap;
      const upper = side === "max" ? max[axis] + gap : box.max[axis] - gap;
      box[side][axis] = Math.max(lower, Math.min(upper, box[side][axis] + distance));
      scheduleDraw();
    }

    for (const [axis, name] of ["X", "Y", "Z"].entries()) {
      for (const side of ["min", "max"]) {
        const handle = document.createElement("button");
        const label = `${name}${side === "min" ? "−" : "+"}`;
        handle.type = "button";
        handle.className = "section-handle";
        handle.textContent = label;
        handle.title = `Move ${name} ${side === "min" ? "minimum" : "maximum"} section face`;
        handle.setAttribute("aria-label", handle.title);
        sectionHandles.append(handle);
        handles.push({ handle, side, axis });
        handle.addEventListener("pointerdown", (event) => {
          if (!renderer?.section || sectionDrag || event.button !== 0) return;
          const width = canvas.clientWidth;
          const height = canvas.clientHeight;
          const origin = renderer.descriptor.bounds.min;
          const step = renderer.descriptor.bounds.max.map((value, i) => i === axis ? value : origin[i]);
          const span = step[axis] - origin[axis];
          if (span <= 0) return;
          const [a, b] = projectPoint(renderer, origin, width, height);
          const [c, d] = projectPoint(renderer, step, width, height);
          const [dx, dy] = Math.hypot(c - a, d - b) >= 12 ? [c - a, d - b] : [0, -Math.max(height / 2, 1)];
          sectionDrag = { handle, id: event.pointerId, x: event.clientX, y: event.clientY, dx, dy, span };
          handle.setPointerCapture(event.pointerId);
        });
        handle.addEventListener("pointermove", (event) => {
          if (!renderer?.section || sectionDrag?.id !== event.pointerId || sectionDrag.handle !== handle) return;
          const { x, y, dx, dy, span } = sectionDrag;
          sectionDrag.x = event.clientX;
          sectionDrag.y = event.clientY;
          moveSectionFace(side, axis, span * ((event.clientX - x) * dx + (event.clientY - y) * dy) / (dx * dx + dy * dy));
        });
        handle.addEventListener("lostpointercapture", () => {
          if (sectionDrag?.handle === handle) sectionDrag = null;
        });
        handle.addEventListener("keydown", (event) => {
          if (!renderer?.section || !["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(event.key)) return;
          event.preventDefault();
          const { min, max } = renderer.descriptor.bounds;
          const direction = ["ArrowRight", "ArrowUp"].includes(event.key) ? 1 : -1;
          moveSectionFace(side, axis, (max[axis] - min[axis]) * direction * (event.shiftKey ? 0.05 : 0.01));
        });
      }
    }
    sectionButton.addEventListener("click", () => {
      if (!renderer) return;
      const { min, max } = renderer.descriptor.bounds;
      savedSection ??= { min: [...min], max: [...max] };
      renderer.section = renderer.section ? null : savedSection;
      const enabled = Boolean(renderer.section);
      sectionButton.setAttribute("aria-pressed", String(enabled));
      sectionHandles.hidden = !enabled;
      sectionDrag = null;
      scheduleDraw();
    });

    function moveCamera(event) {
      const dx = event.clientX - drag.x;
      const dy = event.clientY - drag.y;
      if (!drag.moved && Math.hypot(dx, dy) < 5) return;
      drag.moved = true;
      if (dx === 0 && dy === 0) return;
      const pan = drag.button === 1 ? !event.shiftKey : drag.button === 0 && panMode;
      if (pan) {
        renderer.panX += 2 * dx / Math.max(1, canvas.clientWidth);
        renderer.panY -= 2 * dy / Math.max(1, canvas.clientHeight);
      } else {
        renderer.yaw = (renderer.yaw - dx * 0.008) % (2 * Math.PI);
        renderer.pitch = Math.max(-QUARTER_TURN, Math.min(QUARTER_TURN, renderer.pitch - dy * 0.008));
        currentOrientation = "custom";
      }
      drag.x = event.clientX;
      drag.y = event.clientY;
      scheduleDraw();
    }

    search.addEventListener("input", renderMatches);
    canvas.addEventListener("pointerdown", (event) => {
      if (!renderer || drag || !event.isPrimary || ![0, 1, 2].includes(event.button)) return;
      if (event.button !== 0) event.preventDefault();
      drag = { pointerId: event.pointerId, button: event.button, x: event.clientX, y: event.clientY, moved: false };
      canvas.setPointerCapture(event.pointerId);
    });
    canvas.addEventListener("pointermove", (event) => {
      if (renderer && drag?.pointerId === event.pointerId) moveCamera(event);
    });
    canvas.addEventListener("pointerup", (event) => {
      if (!renderer || drag?.pointerId !== event.pointerId) return;
      moveCamera(event);
      const clicked = !drag.moved && drag.button === 0;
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
    canvas.addEventListener("contextmenu", (event) => {
      if (renderer) event.preventDefault();
    });
    canvas.addEventListener("auxclick", (event) => {
      if (renderer && event.button === 1) event.preventDefault();
    });
    canvas.addEventListener("wheel", (event) => {
      if (!renderer) return;
      event.preventDefault();
      const rect = canvas.getBoundingClientRect();
      if (rect.width === 0 || rect.height === 0) return;
      const delta = event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? rect.height : 1);
      const zoom = Math.max(0.35, Math.min(8, renderer.zoom * Math.exp(-delta * 0.001)));
      const anchorX = 2 * (event.clientX - rect.left) / rect.width - 1;
      const anchorY = 1 - 2 * (event.clientY - rect.top) / rect.height;
      const ratio = zoom / renderer.zoom;
      renderer.panX = anchorX + (renderer.panX - anchorX) * ratio;
      renderer.panY = anchorY + (renderer.panY - anchorY) * ratio;
      renderer.zoom = zoom;
      scheduleDraw();
    }, { passive: false });
    canvas.addEventListener("webglcontextlost", (event) => {
      event.preventDefault();
      contextLost = true;
      reset();
    });
    canvas.addEventListener("webglcontextrestored", () => {
      contextLost = false;
      load();
    });
    new ResizeObserver(scheduleDraw).observe(viewport);

    return {
      selectRevision(projectId, revisionId, branchName) {
        const changed = project !== projectId || revision !== revisionId || baseRevision !== null;
        baseRevision = null;
        setDiffMode(false);
        project = projectId;
        revision = revisionId;
        document.querySelector("#model-branch-label").textContent = `Branch: ${branchName || "—"}`;
        document.querySelector("#model-revision-label").textContent = revision ? `Revision: ${revision.slice(0, 12)}` : "Revision: —";
        if (changed) {
          reset();
          load();
        }
      },
      selectComparison(projectId, before, after, beforeLabel, afterLabel) {
        const changed = project !== projectId || revision !== after || baseRevision !== before;
        project = projectId;
        revision = after;
        baseRevision = before;
        setDiffMode(true);
        document.querySelector("#model-branch-label").textContent = `Base: ${beforeLabel} (${before.slice(0, 12)})`;
        document.querySelector("#model-revision-label").textContent = `Target: ${afterLabel} (${after.slice(0, 12)})`;
        if (changed) {
          reset();
          load();
        }
      },
      setActive(visible) {
        if (active === visible) return;
        active = visible;
        if (active) {
          if (renderer) scheduleDraw();
          else load();
        } else if (pending || !canRetainScene(renderer)) {
          reset();
        } else {
          cancelDraw();
          drag = null;
          sectionDrag = null;
        }
      },
    };
  }

  window.BimvModelViewer = { mount };
})();
