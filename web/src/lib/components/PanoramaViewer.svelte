<script lang="ts">
  import { onDestroy } from 'svelte';
  import { language } from '../i18n';
  import { createWebGpuPanoramaEngine, type PanoramaEngine } from '../gpu/panorama';

  type Status = 'loading' | 'ready' | 'fallback';
  type FailureKind = 'unsupported' | 'context' | 'texture' | 'invalid';

  type Engine = PanoramaEngine;

  const DEFAULT_FOV = 75;
  const MIN_FOV = 30;
  const MAX_FOV = 100;
  const MAX_PITCH = (85 * Math.PI) / 180;

  const VERTEX_SOURCE = `#version 300 es
in vec2 a_pos;
out vec2 v_ndc;
void main() {
  v_ndc = a_pos;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
`;

  const FRAGMENT_SOURCE = `#version 300 es
precision highp float;
in vec2 v_ndc;
uniform sampler2D u_texture;
uniform float u_yaw;
uniform float u_pitch;
uniform float u_tanHalf;
uniform float u_aspect;
out vec4 out_color;
const float PI = 3.141592653589793;
vec2 uv_for(vec3 dir) {
  return vec2(0.5 + atan(dir.x, -dir.z) / (2.0 * PI),
              0.5 - asin(clamp(dir.y, -1.0, 1.0)) / PI);
}
vec2 wrapped_delta(vec2 delta) {
  if (delta.x > 0.5) delta.x -= 1.0;
  else if (delta.x < -0.5) delta.x += 1.0;
  return delta;
}
void main() {
  vec3 dir = normalize(vec3(v_ndc.x * u_tanHalf * u_aspect, v_ndc.y * u_tanHalf, -1.0));
  float cp = cos(u_pitch);
  float sp = sin(u_pitch);
  dir = vec3(dir.x, cp * dir.y - sp * dir.z, sp * dir.y + cp * dir.z);
  float cy = cos(u_yaw);
  float sy = sin(u_yaw);
  dir = vec3(cy * dir.x + sy * dir.z, dir.y, -sy * dir.x + cy * dir.z);
  vec2 uv = uv_for(dir);
  vec2 dx = wrapped_delta(uv_for(normalize(dir + dFdx(dir))) - uv);
  vec2 dy = wrapped_delta(uv_for(normalize(dir + dFdy(dir))) - uv);
  out_color = vec4(textureGrad(u_texture, uv, dx, dy).rgb, 1.0);
}
`;

  let {
    src,
    alt = '',
    onExit,
    onLoad,
    autoSpin = true,
  }: {
    src: string;
    alt?: string;
    onExit?: () => void;
    onLoad?: () => void;
    autoSpin?: boolean;
  } = $props();

  let host = $state<HTMLDivElement | null>(null);
  let canvas: HTMLCanvasElement | null = null;
  let status = $state<Status>('loading');
  let failureKind = $state<FailureKind | null>(null);
  let fov = $state(DEFAULT_FOV);
  let dragging = $state(false);
  let canvasEpoch = $state(0);
  let engineReady = $state(0);

  let engine: Engine | null = null;
  let observer: ResizeObserver | null = null;
  let detachInput: (() => void) | null = null;
  let detachEngineLost: (() => void) | null = null;
  let boundCanvas: HTMLCanvasElement | null = null;
  let engineInitToken = 0;
  let forceWebGL2 = false;
  let gpuRetryUsed = false;
  let keyboardBound = false;
  let contextLost = false;
  let disposed = false;
  let frame = 0;
  let loadToken = 0;
  let yaw = 0;
  let pitch = 0;
  const AUTO_SPIN_RAD_PER_SEC = (0.3 * Math.PI) / 180;
  let autoSpinFrame = 0;
  let autoSpinLast = 0;
  let autoSpinStopped = false;

  const copy = $derived(
    $language === 'en'
      ? {
          loading: 'Loading panorama…',
          reset: 'Reset view',
          exit: 'Exit panorama',
          hint: 'Drag to look around · Scroll to zoom · Double-click to toggle · P / Esc to exit',
          panorama: '360° panorama preview',
          failure: {
            unsupported: 'WebGPU and WebGL2 are unavailable; showing the flat image.',
            context: 'The graphics context was lost; showing the flat image.',
            texture: 'The panorama texture failed to load; showing the flat image.',
            invalid: 'The panorama image is unavailable; showing the flat image.',
          },
        }
      : {
          loading: '正在加载全景…',
          reset: '复位视角',
          exit: '退出全景',
          hint: '拖动转向 · 滚轮缩放 · 双击切换视角 · P / Esc 退出',
          panorama: '360° 全景预览',
          failure: {
            unsupported: '当前浏览器不支持 WebGPU / WebGL2，已切换为平面预览。',
            context: '图形上下文已丢失，已切换为平面预览。',
            texture: '全景纹理加载失败，已切换为平面预览。',
            invalid: '全景图片不可用，已切换为平面预览。',
          },
        },
  );

  const failureText = $derived(failureKind ? copy.failure[failureKind] : '');

  $effect(() => {
    const container = host;
    const epoch = canvasEpoch;
    void epoch;
    if (!container || disposed) return;
    const target = document.createElement('canvas');
    target.className = 'stage';
    target.setAttribute('aria-label', alt || copy.panorama);
    container.replaceChildren(target);
    canvas = target;
    if (!keyboardBound) {
      window.addEventListener('keydown', handleKeyDown);
      keyboardBound = true;
    }
    const token = ++engineInitToken;
    let cancelled = false;
    void setupEngine(target, token, () => cancelled);
    return () => {
      cancelled = true;
      releaseEngine(target);
      if (canvas === target) canvas = null;
      target.remove();
    };
  });

  $effect(() => {
    const label = alt || copy.panorama;
    if (canvas) canvas.setAttribute('aria-label', label);
  });

  $effect(() => {
    const target = canvas;
    const url = src;
    const ready = engineReady;
    const epoch = canvasEpoch;
    void ready;
    void epoch;
    if (!target || disposed) return;
    const active = engine;
    if (!active || boundCanvas !== target || contextLost) {
      if (contextLost) {
        status = 'fallback';
        failureKind = 'context';
        onLoad?.();
      }
      return;
    }
    loadToken += 1;
    const token = loadToken;
    yaw = 0;
    pitch = 0;
    fov = DEFAULT_FOV;
    status = 'loading';
    failureKind = null;
    active.clearTexture();
    requestDraw();

    if (!url) {
      status = 'fallback';
      failureKind = 'invalid';
      stopAutoSpin();
      onLoad?.();
      return;
    }

    void loadPanorama(active, url, token);
  });

  onDestroy(() => {
    disposed = true;
    engineInitToken += 1;
    loadToken += 1;
    stopAutoSpin();
    cancelDraw();
    releaseEngine(canvas);
    window.removeEventListener('keydown', handleKeyDown);
  });

  async function setupEngine(
    target: HTMLCanvasElement,
    token: number,
    isCancelled: () => boolean,
  ): Promise<void> {
    contextLost = false;
    status = 'loading';
    failureKind = null;
    let next: Engine | null = null;
    if (!forceWebGL2) {
      try {
        next = await createWebGpuPanoramaEngine(target);
      } catch (error) {
        console.warn('WebGPU panorama engine failed', error);
        next = null;
      }
      if (isCancelled() || disposed || token !== engineInitToken || canvas !== target) {
        next?.dispose();
        return;
      }
    }
    if (!next) {
      next = createWebGL2Engine(target);
      if (!next && !isCancelled()) {
        await new Promise((resolve) => setTimeout(resolve, 80));
        if (isCancelled() || disposed || token !== engineInitToken || canvas !== target) {
          return;
        }
        next = createWebGL2Engine(target);
      }
    }
    if (!next) {
      status = 'fallback';
      failureKind = 'unsupported';
      onLoad?.();
      return;
    }
    attachEngine(next, target, token);
    engineReady += 1;
  }

  function attachEngine(next: Engine, target: HTMLCanvasElement, token: number): void {
    engine = next;
    boundCanvas = target;
    if (next.backend === 'webgpu') {
      detachEngineLost = next.onLost?.(() => {
        if (disposed || token !== engineInitToken || boundCanvas !== target) return;
        void recoverWebGpu(target, token);
      }) ?? null;
    } else {
      target.addEventListener('webglcontextlost', handleContextLost);
    }
    observer?.disconnect();
    if (typeof ResizeObserver === 'undefined') {
      observer = null;
    } else {
      observer = new ResizeObserver(() => {
        resizeCanvas();
        requestDraw();
      });
      observer.observe(target);
    }
    detachInput?.();
    detachInput = bindInput(target);
    resizeCanvas();
  }

  function releaseEngine(target: HTMLCanvasElement | null = null): void {
    detachEngineLost?.();
    detachEngineLost = null;
    if (target) target.removeEventListener('webglcontextlost', handleContextLost);
    if (boundCanvas) boundCanvas.removeEventListener('webglcontextlost', handleContextLost);
    boundCanvas = null;
    observer?.disconnect();
    observer = null;
    detachInput?.();
    detachInput = null;
    cancelDraw();
    engine?.dispose();
    engine = null;
  }

  async function recoverWebGpu(target: HTMLCanvasElement, token: number): Promise<void> {
    releaseEngine(target);
    if (disposed || token !== engineInitToken || canvas !== target) return;
    if (!gpuRetryUsed) {
      gpuRetryUsed = true;
      status = 'loading';
      failureKind = null;
      let next: Engine | null = null;
      try {
        next = await createWebGpuPanoramaEngine(target);
      } catch (error) {
        console.warn('WebGPU panorama recovery failed', error);
      }
      if (disposed || token !== engineInitToken || canvas !== target) {
        next?.dispose();
        return;
      }
      if (next) {
        attachEngine(next, target, token);
        engineReady += 1;
        return;
      }
    }
    // WebGPU cannot reuse a canvas that already has a WebGPU context after
    // the fallback decision, so create a fresh canvas for WebGL2.
    forceWebGL2 = true;
    canvasEpoch += 1;
  }

  function clamp(value: number, min: number, max: number): number {
    return Math.min(max, Math.max(min, value));
  }

  function setFov(value: number): void {
    const next = clamp(value, MIN_FOV, MAX_FOV);
    if (Math.abs(next - fov) < 0.01) return;
    fov = next;
    requestDraw();
  }

  function resizeCanvas(): void {
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    let scale = Math.min(window.devicePixelRatio || 1, 2);
    const longest = Math.max(rect.width, rect.height) * scale;
    if (longest > 4096) scale *= 4096 / longest;
    const width = Math.max(1, Math.round(rect.width * scale));
    const height = Math.max(1, Math.round(rect.height * scale));
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
  }

  function requestDraw(): void {
    if (frame || disposed || contextLost || !engine) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      if (disposed || contextLost || !engine) return;
      engine.render(yaw, pitch, fov);
    });
  }

  function cancelDraw(): void {
    if (!frame) return;
    cancelAnimationFrame(frame);
    frame = 0;
  }

  async function loadPanorama(active: Engine, url: string, token: number): Promise<void> {
    try {
      const image = await loadImage(url);
      if (disposed || token !== loadToken || active !== engine) return;
      const source = prepareSource(image, active.maxTextureSize);
      active.setTexture(source);
      status = 'ready';
      onLoad?.();
      requestDraw();
      startAutoSpin();
    } catch {
      if (disposed || token !== loadToken || active !== engine) return;
      status = 'fallback';
      failureKind = 'texture';
      stopAutoSpin();
      onLoad?.();
    }
  }

  function loadImage(url: string): Promise<HTMLImageElement> {
    return new Promise((resolve, reject) => {
      const image = new Image();
      image.decoding = 'async';
      image.onload = () => resolve(image);
      image.onerror = () => reject(new Error('panorama image failed to load'));
      image.src = url;
    });
  }

  function prepareSource(
    image: HTMLImageElement,
    maxEdge: number,
  ): HTMLImageElement | HTMLCanvasElement {
    const width = image.naturalWidth;
    const height = image.naturalHeight;
    if (width <= 0 || height <= 0) throw new Error('panorama image has no pixels');
    if (width <= maxEdge && height <= maxEdge) return image;

    const scale = maxEdge / Math.max(width, height);
    const targetWidth = Math.max(1, Math.round(width * scale));
    const targetHeight = Math.max(1, Math.round(height * scale));
    const target = document.createElement('canvas');
    target.width = targetWidth;
    target.height = targetHeight;
    const context = target.getContext('2d');
    if (!context) throw new Error('canvas 2d context unavailable');
    context.imageSmoothingEnabled = true;
    context.imageSmoothingQuality = 'high';
    context.drawImage(image, 0, 0, targetWidth, targetHeight);
    return target;
  }

  function handleContextLost(event: Event): void {
    event.preventDefault();
    contextLost = true;
    loadToken += 1;
    cancelDraw();
    if (!disposed) {
      status = 'fallback';
      failureKind = 'context';
    }
  }

  function stopAutoSpin(): void {
    autoSpinStopped = true;
    if (autoSpinFrame) cancelAnimationFrame(autoSpinFrame);
    autoSpinFrame = 0;
  }

  function startAutoSpin(): void {
    if (!autoSpin || autoSpinStopped || status !== 'ready' || disposed) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    let hash = 2166136261;
    for (const char of alt || '') {
      hash ^= char.codePointAt(0) ?? 0;
      hash = Math.imul(hash, 16777619);
    }
    const direction = (hash >>> 0) % 2 === 0 ? 1 : -1;
    autoSpinLast = performance.now();
    const tick = (now: number): void => {
      if (autoSpinStopped || disposed || status !== 'ready') return;
      const delta = Math.min(0.1, (now - autoSpinLast) / 1000);
      autoSpinLast = now;
      yaw += direction * AUTO_SPIN_RAD_PER_SEC * delta;
      requestDraw();
      autoSpinFrame = requestAnimationFrame(tick);
    };
    autoSpinFrame = requestAnimationFrame(tick);
  }

  function handleKeyDown(event: KeyboardEvent): void {
    stopAutoSpin();
    if (event.defaultPrevented || event.repeat || event.isComposing) return;
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    const target = event.target;
    if (target instanceof HTMLElement) {
      const tag = target.tagName;
      if (target.isContentEditable || tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
        return;
      }
    }
    if (event.key !== 'Escape' && event.key !== 'p' && event.key !== 'P') return;
    if (!onExit) return;
    event.preventDefault();
    onExit();
  }

  function bindInput(target: HTMLCanvasElement): () => void {
    const pointers: Array<{ id: number; x: number; y: number }> = [];
    let activePointer: number | null = null;
    let lastX = 0;
    let lastY = 0;
    let pinchStart = 0;
    let pinchFov = DEFAULT_FOV;

    const pointerDistance = (): number => {
      const first = pointers[0];
      const second = pointers[1];
      if (!first || !second) return 0;
      return Math.hypot(first.x - second.x, first.y - second.y);
    };

    const handlePointerDown = (event: PointerEvent): void => {
      stopAutoSpin();
      if (event.pointerType === 'mouse' && event.button !== 0) return;
      target.setPointerCapture(event.pointerId);
      pointers.push({ id: event.pointerId, x: event.clientX, y: event.clientY });
      if (pointers.length === 1) {
        activePointer = event.pointerId;
        lastX = event.clientX;
        lastY = event.clientY;
        dragging = true;
      } else if (pointers.length === 2) {
        activePointer = null;
        dragging = false;
        pinchStart = pointerDistance();
        pinchFov = fov;
      }
    };

    const handlePointerMove = (event: PointerEvent): void => {
      const point = pointers.find((entry) => entry.id === event.pointerId);
      if (!point) return;
      point.x = event.clientX;
      point.y = event.clientY;

      if (pointers.length >= 2) {
        const distance = pointerDistance();
        if (pinchStart > 0 && distance > 0) {
          setFov(pinchFov * (pinchStart / distance));
        }
        return;
      }

      if (activePointer !== event.pointerId) return;
      const dx = event.clientX - lastX;
      const dy = event.clientY - lastY;
      lastX = event.clientX;
      lastY = event.clientY;
      const radiansPerPixel = (fov * Math.PI) / 180 / Math.max(1, target.clientHeight);
      yaw += dx * radiansPerPixel;
      pitch = clamp(pitch + dy * radiansPerPixel, -MAX_PITCH, MAX_PITCH);
      requestDraw();
    };

    const handlePointerEnd = (event: PointerEvent): void => {
      const index = pointers.findIndex((entry) => entry.id === event.pointerId);
      if (index < 0) return;
      pointers.splice(index, 1);
      if (pointers.length === 1) {
        const entry = pointers[0];
        if (entry) {
          activePointer = entry.id;
          lastX = entry.x;
          lastY = entry.y;
          dragging = true;
        }
      } else if (pointers.length === 0) {
        activePointer = null;
        dragging = false;
        pinchStart = 0;
      } else {
        pinchStart = pointerDistance();
        pinchFov = fov;
      }
    };

    const handleWheel = (event: WheelEvent): void => {
      stopAutoSpin();
      event.preventDefault();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? 100 : 1;
      setFov(fov * Math.exp(event.deltaY * unit * 0.0015));
    };

    const handleDoubleClick = (event: MouseEvent): void => {
      event.preventDefault();
      setFov(fov > 55 ? 35 : 75);
    };

    target.addEventListener('pointerdown', handlePointerDown);
    target.addEventListener('pointermove', handlePointerMove);
    target.addEventListener('pointerup', handlePointerEnd);
    target.addEventListener('pointercancel', handlePointerEnd);
    target.addEventListener('lostpointercapture', handlePointerEnd);
    target.addEventListener('wheel', handleWheel, { passive: false });
    target.addEventListener('dblclick', handleDoubleClick);

    return () => {
      target.removeEventListener('pointerdown', handlePointerDown);
      target.removeEventListener('pointermove', handlePointerMove);
      target.removeEventListener('pointerup', handlePointerEnd);
      target.removeEventListener('pointercancel', handlePointerEnd);
      target.removeEventListener('lostpointercapture', handlePointerEnd);
      target.removeEventListener('wheel', handleWheel);
      target.removeEventListener('dblclick', handleDoubleClick);
    };
  }

  function compileShader(
    gl: WebGL2RenderingContext,
    type: number,
    source: string,
  ): WebGLShader | null {
    const shader = gl.createShader(type);
    if (!shader) return null;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
      gl.deleteShader(shader);
      return null;
    }
    return shader;
  }

  function createWebGL2Engine(target: HTMLCanvasElement): Engine | null {
    const gl = target.getContext('webgl2', {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      preserveDrawingBuffer: false,
      powerPreference: 'high-performance',
    });
    if (!gl) return null;

    const vertexShader = compileShader(gl, gl.VERTEX_SHADER, VERTEX_SOURCE);
    const fragmentShader = compileShader(gl, gl.FRAGMENT_SHADER, FRAGMENT_SOURCE);
    if (!vertexShader || !fragmentShader) {
      if (vertexShader) gl.deleteShader(vertexShader);
      if (fragmentShader) gl.deleteShader(fragmentShader);
      return null;
    }

    const program = gl.createProgram();
    if (!program) {
      gl.deleteShader(vertexShader);
      gl.deleteShader(fragmentShader);
      return null;
    }
    gl.attachShader(program, vertexShader);
    gl.attachShader(program, fragmentShader);
    gl.linkProgram(program);
    gl.deleteShader(vertexShader);
    gl.deleteShader(fragmentShader);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      gl.deleteProgram(program);
      return null;
    }

    const vertexArray = gl.createVertexArray();
    const vertexBuffer = gl.createBuffer();
    if (!vertexArray || !vertexBuffer) {
      if (vertexArray) gl.deleteVertexArray(vertexArray);
      if (vertexBuffer) gl.deleteBuffer(vertexBuffer);
      gl.deleteProgram(program);
      return null;
    }

    gl.bindVertexArray(vertexArray);
    gl.bindBuffer(gl.ARRAY_BUFFER, vertexBuffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const positionLocation = gl.getAttribLocation(program, 'a_pos');
    if (positionLocation < 0) {
      gl.bindVertexArray(null);
      gl.deleteBuffer(vertexBuffer);
      gl.deleteVertexArray(vertexArray);
      gl.deleteProgram(program);
      return null;
    }
    gl.enableVertexAttribArray(positionLocation);
    gl.vertexAttribPointer(positionLocation, 2, gl.FLOAT, false, 0, 0);
    gl.bindVertexArray(null);

    const yawLocation = gl.getUniformLocation(program, 'u_yaw');
    const pitchLocation = gl.getUniformLocation(program, 'u_pitch');
    const tanHalfLocation = gl.getUniformLocation(program, 'u_tanHalf');
    const aspectLocation = gl.getUniformLocation(program, 'u_aspect');
    const textureLocation = gl.getUniformLocation(program, 'u_texture');
    if (!yawLocation || !pitchLocation || !tanHalfLocation || !aspectLocation || !textureLocation) {
      gl.deleteBuffer(vertexBuffer);
      gl.deleteVertexArray(vertexArray);
      gl.deleteProgram(program);
      return null;
    }

    gl.useProgram(program);
    gl.uniform1i(textureLocation, 0);
    gl.useProgram(null);

    const reportedMax = Number(gl.getParameter(gl.MAX_TEXTURE_SIZE));
    const maxTextureSize =
      Number.isFinite(reportedMax) && reportedMax > 0 ? Math.min(4096, reportedMax) : 4096;

    let texture: WebGLTexture | null = null;

    const releaseTexture = (): void => {
      if (!texture) return;
      gl.deleteTexture(texture);
      texture = null;
    };

    const setTexture = (source: HTMLImageElement | HTMLCanvasElement): void => {
      const next = gl.createTexture();
      if (!next) throw new Error('unable to create WebGL texture');
      gl.bindTexture(gl.TEXTURE_2D, next);
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
      gl.generateMipmap(gl.TEXTURE_2D);
      const error = gl.getError();
      gl.bindTexture(gl.TEXTURE_2D, null);
      if (error !== gl.NO_ERROR) {
        gl.deleteTexture(next);
        throw new Error(`WebGL texture upload failed: ${error}`);
      }
      releaseTexture();
      texture = next;
    };

    const render = (viewYaw: number, viewPitch: number, fovDegrees: number): void => {
      const width = target.width;
      const height = target.height;
      if (width <= 0 || height <= 0) return;
      gl.viewport(0, 0, width, height);
      gl.clearColor(0, 0, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      if (!texture) return;
      gl.useProgram(program);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.uniform1f(yawLocation, viewYaw);
      gl.uniform1f(pitchLocation, viewPitch);
      gl.uniform1f(tanHalfLocation, Math.tan((fovDegrees * Math.PI) / 360));
      gl.uniform1f(aspectLocation, width / height);
      gl.bindVertexArray(vertexArray);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      gl.bindVertexArray(null);
    };

    const dispose = (): void => {
      releaseTexture();
      gl.deleteBuffer(vertexBuffer);
      gl.deleteVertexArray(vertexArray);
      gl.deleteProgram(program);
      gl.getExtension('WEBGL_lose_context')?.loseContext();
    };

    return {
      backend: 'webgl2',
      maxTextureSize,
      setTexture,
      clearTexture: releaseTexture,
      render,
      dispose,
    };
  }
</script>

<div
  class="panorama-viewer"
  class:grabbing={dragging}
  class:fallback={status === 'fallback'}
  data-fh-component="panorama-viewer"
>
  <div class="stage-host" bind:this={host}></div>

  {#if status === 'fallback'}
    <img
      class="fallback-image"
      {src}
      alt={alt || copy.panorama}
      draggable="false"
      decoding="async"
    />
    <p class="notice" role="status">{failureText}</p>
  {/if}

  {#if status === 'loading'}
    <p class="loading" role="status">{copy.loading}</p>
  {/if}

  {#if status === 'ready'}
    <p class="hint">{copy.hint}</p>
  {/if}
</div>

<style>
  .panorama-viewer {
    position: relative;
    width: 100%;
    height: 100%;
    min-height: 160px;
    overflow: hidden;
    background: var(--terminal-bg);
    color: var(--lightbox-fg);
    user-select: none;
    -webkit-user-select: none;
  }

  .stage-host {
    width: 100%;
    height: 100%;
  }

  .stage-host :global(.stage) {
    display: block;
    width: 100%;
    height: 100%;
    cursor: grab;
    touch-action: none;
  }

  .panorama-viewer.grabbing .stage-host :global(.stage) {
    cursor: grabbing;
  }

  .panorama-viewer.fallback .stage-host :global(.stage) {
    visibility: hidden;
  }

  .fallback-image {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    width: 100%;
    height: 100%;
    background: var(--terminal-bg);
    object-fit: contain;
  }

  .loading {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    display: grid;
    margin: 0;
    background: var(--scrim-strong);
    color: var(--lightbox-fg);
    font-size: var(--fs-13);
    pointer-events: none;
    place-items: center;
  }

  .hint {
    position: absolute;
    bottom: 16px;
    left: 50%;
    max-width: calc(100% - 24px);
    margin: 0;
    padding: 4px 10px;
    border-radius: var(--radius-pill);
    background: var(--scrim-strong);
    color: var(--lightbox-fg);
    font-size: var(--fs-11);
    overflow: hidden;
    pointer-events: none;
    text-overflow: ellipsis;
    transform: translateX(-50%);
    white-space: nowrap;
  }

  .notice {
    position: absolute;
    right: 12px;
    bottom: 12px;
    max-width: min(420px, calc(100% - 24px));
    margin: 0;
    padding: 6px 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius-control);
    background: var(--surface);
    color: var(--text-2);
    font-size: var(--fs-12);
    line-height: var(--lh-tight);
  }

  @media (max-width: 640px) {
    .hint {
      display: none;
    }
  }
</style>
