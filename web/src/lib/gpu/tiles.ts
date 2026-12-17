import { getGpuContext, onDeviceLost } from './device';

export interface TileManifestData {
  width: number;
  height: number;
  tile_size: number;
  cols: number;
  rows: number;
  format?: string;
  alpha?: boolean;
}

export interface TileView {
  /** Logical (CSS pixel) canvas size. */
  canvasWidth: number;
  canvasHeight: number;
  /** Full transformed image rect in logical canvas coordinates. */
  rect: { x: number; y: number; width: number; height: number };
}

export interface TileCompositorOptions {
  urlFor: (x: number, y: number) => string;
  onUpdate?: () => void;
  onLost?: () => void;
  memoryBudget?: number;
  concurrency?: number;
}

interface TileEntry {
  texture: GPUTexture;
  uniformBuffer: GPUBuffer;
  bindGroup: GPUBindGroup;
  bytes: number;
  lastUsed: number;
}

interface PendingTile {
  controller: AbortController;
  queued: boolean;
  started: boolean;
}

const TILE_SHADER = /* wgsl */ `
struct Uniforms {
  // xLeft, yTop, xRight, yBottom in NDC.
  rect: vec4<f32>,
};

struct VertexOut {
  @builtin(position) position: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var tileSampler: sampler;
@group(0) @binding(1) var tileTexture: texture_2d<f32>;
@group(0) @binding(2) var<uniform> uniforms: Uniforms;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> VertexOut {
  var corners = array<vec2<f32>, 4>(
    vec2<f32>(0.0, 0.0),
    vec2<f32>(1.0, 0.0),
    vec2<f32>(0.0, 1.0),
    vec2<f32>(1.0, 1.0)
  );
  let corner = corners[index];
  let x = mix(uniforms.rect.x, uniforms.rect.z, corner.x);
  let y = mix(uniforms.rect.y, uniforms.rect.w, corner.y);
  var out: VertexOut;
  out.position = vec4<f32>(x, y, 0.0, 1.0);
  out.uv = corner;
  return out;
}

@fragment
fn fs(input: VertexOut) -> @location(0) vec4<f32> {
  return textureSample(tileTexture, tileSampler, input.uv);
}
`;

const DEFAULT_MEMORY_BUDGET = 96 * 1024 * 1024;
const DEFAULT_CONCURRENCY = 6;
const FAILURE_RETRY_MS = 10_000;

export class TileCompositor {
  private canvas: HTMLCanvasElement;
  private device: GPUDevice;
  private context: GPUCanvasContext;
  private pipeline: GPURenderPipeline;
  private bindGroupLayout: GPUBindGroupLayout;
  private sampler: GPUSampler;
  private options: TileCompositorOptions;
  private memoryBudget: number;
  private concurrency: number;
  private manifest: TileManifestData | null = null;
  private entries = new Map<string, TileEntry>();
  private pending = new Map<string, PendingTile>();
  private queue: string[] = [];
  private wanted = new Set<string>();
  private failed = new Map<string, number>();
  private frameId = 0;
  private activeLoads = 0;
  private destroyed = false;
  private lost = false;
  private detachLost: () => void;
  private canvasConfigured = false;

  private constructor(
    canvas: HTMLCanvasElement,
    device: GPUDevice,
    context: GPUCanvasContext,
    pipeline: GPURenderPipeline,
    bindGroupLayout: GPUBindGroupLayout,
    sampler: GPUSampler,
    options: TileCompositorOptions,
    detachLost: () => void,
  ) {
    this.canvas = canvas;
    this.device = device;
    this.context = context;
    this.pipeline = pipeline;
    this.bindGroupLayout = bindGroupLayout;
    this.sampler = sampler;
    this.options = options;
    this.memoryBudget = options.memoryBudget ?? DEFAULT_MEMORY_BUDGET;
    this.concurrency = Math.max(1, options.concurrency ?? DEFAULT_CONCURRENCY);
    this.detachLost = detachLost;
  }

  static async create(
    canvas: HTMLCanvasElement,
    options: TileCompositorOptions,
  ): Promise<TileCompositor | null> {
    const contextInfo = await getGpuContext();
    if (!contextInfo || contextInfo.isLost) return null;
    const device = contextInfo.device;
    try {
      const module = device.createShaderModule({ code: TILE_SHADER });
      const info = await module.getCompilationInfo();
      const errors = info.messages.filter((message) => message.type === 'error');
      if (errors.length > 0) {
        throw new Error(errors.map((message) => message.message).join('; '));
      }
      const bindGroupLayout = device.createBindGroupLayout({
        entries: [
          {
            binding: 0,
            visibility: GPUShaderStage.FRAGMENT,
            sampler: { type: 'filtering' },
          },
          {
            binding: 1,
            visibility: GPUShaderStage.FRAGMENT,
            texture: { sampleType: 'float', viewDimension: '2d' },
          },
          {
            binding: 2,
            visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT,
            buffer: { type: 'uniform' },
          },
        ],
      });
      const format = navigator.gpu.getPreferredCanvasFormat();
      const pipeline = await device.createRenderPipelineAsync({
        layout: device.createPipelineLayout({ bindGroupLayouts: [bindGroupLayout] }),
        vertex: { module, entryPoint: 'vs' },
        fragment: {
          module,
          entryPoint: 'fs',
          targets: [
            {
              format,
              blend: {
                color: {
                  srcFactor: 'one',
                  dstFactor: 'one-minus-src-alpha',
                  operation: 'add',
                },
                alpha: {
                  srcFactor: 'one',
                  dstFactor: 'one-minus-src-alpha',
                  operation: 'add',
                },
              },
            },
          ],
        },
        primitive: { topology: 'triangle-strip' },
      });
      const context = canvas.getContext('webgpu');
      if (!context) return null;
      context.configure({ device, format, alphaMode: 'premultiplied' });
      const sampler = device.createSampler({
        addressModeU: 'clamp-to-edge',
        addressModeV: 'clamp-to-edge',
        magFilter: 'linear',
        minFilter: 'linear',
      });
      let lostCallback: (() => void) | null = null;
      const detachLost = onDeviceLost(device, () => {
        lostCallback?.();
      });
      const compositor = new TileCompositor(
        canvas,
        device,
        context,
        pipeline,
        bindGroupLayout,
        sampler,
        options,
        detachLost,
      );
      lostCallback = () => {
        if (compositor.destroyed || compositor.lost) return;
        compositor.lost = true;
        compositor.abortPending();
        options.onLost?.();
      };
      compositor.canvasConfigured = true;
      return compositor;
    } catch (error) {
      console.warn('WebGPU tile compositor initialization failed', error);
      return null;
    }
  }

  get available(): boolean {
    return !this.destroyed && !this.lost;
  }

  setManifest(next: TileManifestData): void {
    if (this.destroyed) return;
    const previous = this.manifest;
    const changed =
      !previous ||
      previous.width !== next.width ||
      previous.height !== next.height ||
      previous.tile_size !== next.tile_size ||
      previous.cols !== next.cols ||
      previous.rows !== next.rows ||
      previous.format !== next.format ||
      previous.alpha !== next.alpha;
    this.manifest = {
      width: next.width,
      height: next.height,
      tile_size: next.tile_size,
      cols: next.cols,
      rows: next.rows,
      format: next.format,
      alpha: next.alpha,
    };
    if (changed) {
      this.clearEntries();
    }
  }

  clearManifest(): void {
    this.manifest = null;
    this.clearEntries();
  }

  render(view: TileView): boolean {
    const manifest = this.manifest;
    if (this.destroyed || this.lost || !manifest || !this.canvasConfigured) return false;
    const cssWidth = Math.max(1, view.canvasWidth);
    const cssHeight = Math.max(1, view.canvasHeight);
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const pixelWidth = Math.max(1, Math.round(cssWidth * dpr));
    const pixelHeight = Math.max(1, Math.round(cssHeight * dpr));
    if (this.canvas.width !== pixelWidth) this.canvas.width = pixelWidth;
    if (this.canvas.height !== pixelHeight) this.canvas.height = pixelHeight;
    this.frameId += 1;

    const rect = view.rect;
    const rectValid =
      rect.width > 0 &&
      rect.height > 0 &&
      manifest.width > 0 &&
      manifest.height > 0;
    let drawn = 0;
    const drawEntries: Array<{ entry: TileEntry; uniforms: Float32Array<ArrayBuffer> }> = [];
    this.wanted.clear();

    if (rectValid) {
      const visibleLeft = Math.max(0, rect.x);
      const visibleTop = Math.max(0, rect.y);
      const visibleRight = Math.min(cssWidth, rect.x + rect.width);
      const visibleBottom = Math.min(cssHeight, rect.y + rect.height);
      if (visibleRight > visibleLeft && visibleBottom > visibleTop) {
        const sourceX0 = Math.max(
          0,
          ((visibleLeft - rect.x) / rect.width) * manifest.width,
        );
        const sourceY0 = Math.max(
          0,
          ((visibleTop - rect.y) / rect.height) * manifest.height,
        );
        const sourceX1 = Math.min(
          manifest.width,
          ((visibleRight - rect.x) / rect.width) * manifest.width,
        );
        const sourceY1 = Math.min(
          manifest.height,
          ((visibleBottom - rect.y) / rect.height) * manifest.height,
        );
        if (sourceX1 > sourceX0 && sourceY1 > sourceY0) {
          const tile = Math.max(1, manifest.tile_size);
          const cols = Math.max(1, manifest.cols);
          const rows = Math.max(1, manifest.rows);
          const tx0 = Math.max(0, Math.floor(sourceX0 / tile) - 1);
          const ty0 = Math.max(0, Math.floor(sourceY0 / tile) - 1);
          const tx1 = Math.min(cols - 1, Math.floor((sourceX1 - 0.0001) / tile) + 1);
          const ty1 = Math.min(rows - 1, Math.floor((sourceY1 - 0.0001) / tile) + 1);
          const viewCenterX = cssWidth / 2;
          const viewCenterY = cssHeight / 2;
          const missing: Array<{ x: number; y: number; key: string; distance: number }> = [];

          for (let ty = ty0; ty <= ty1; ty += 1) {
            for (let tx = tx0; tx <= tx1; tx += 1) {
              const key = `${tx},${ty}`;
              this.wanted.add(key);
              const entry = this.entries.get(key);
              if (entry) {
                entry.lastUsed = this.frameId;
                const srcLeft = tx * tile;
                const srcTop = ty * tile;
                const srcWidth = Math.min(tile, manifest.width - srcLeft);
                const srcHeight = Math.min(tile, manifest.height - srcTop);
                if (srcWidth <= 0 || srcHeight <= 0) continue;
                const dstLeft = rect.x + (srcLeft / manifest.width) * rect.width;
                const dstTop = rect.y + (srcTop / manifest.height) * rect.height;
                const dstRight =
                  rect.x + ((srcLeft + srcWidth) / manifest.width) * rect.width;
                const dstBottom =
                  rect.y + ((srcTop + srcHeight) / manifest.height) * rect.height;
                const ndcLeft = (dstLeft / cssWidth) * 2 - 1;
                const ndcRight = (dstRight / cssWidth) * 2 - 1;
                const ndcTop = 1 - (dstTop / cssHeight) * 2;
                const ndcBottom = 1 - (dstBottom / cssHeight) * 2;
                drawEntries.push({
                  entry,
                  uniforms: new Float32Array([ndcLeft, ndcTop, ndcRight, ndcBottom]),
                });
                drawn += 1;
                continue;
              }
              const centerSrcX = (tx + 0.5) * tile;
              const centerSrcY = (ty + 0.5) * tile;
              const centerX = rect.x + (centerSrcX / manifest.width) * rect.width;
              const centerY = rect.y + (centerSrcY / manifest.height) * rect.height;
              const distance = Math.hypot(centerX - viewCenterX, centerY - viewCenterY);
              missing.push({ x: tx, y: ty, key, distance });
            }
          }
          missing.sort((left, right) => left.distance - right.distance);
          for (const item of missing) {
            this.requestTile(item.x, item.y, item.key);
          }
        }
      }
    }

    this.cancelUnwantedPending();
    this.enforceBudget();

    try {
      const currentTexture = this.context.getCurrentTexture();
      if (!currentTexture) return drawn > 0;
      for (const item of drawEntries) {
        this.device.queue.writeBuffer(item.entry.uniformBuffer, 0, item.uniforms);
      }
      const encoder = this.device.createCommandEncoder();
      const pass = encoder.beginRenderPass({
        colorAttachments: [
          {
            view: currentTexture.createView(),
            clearValue: { r: 0, g: 0, b: 0, a: 0 },
            loadOp: 'clear',
            storeOp: 'store',
          },
        ],
      });
      if (drawEntries.length > 0) {
        pass.setPipeline(this.pipeline);
        for (const item of drawEntries) {
          pass.setBindGroup(0, item.entry.bindGroup);
          pass.draw(4, 1, 0, 0);
        }
      }
      pass.end();
      this.device.queue.submit([encoder.finish()]);
    } catch (error) {
      console.warn('WebGPU tile compositor render failed', error);
      return false;
    }
    return drawn > 0;
  }

  private requestTile(x: number, y: number, key: string): void {
    if (this.pending.has(key) || this.entries.has(key)) return;
    const failedAt = this.failed.get(key);
    if (failedAt !== undefined && Date.now() - failedAt < FAILURE_RETRY_MS) return;
    const controller = new AbortController();
    this.pending.set(key, { controller, queued: true, started: false });
    this.queue.push(key);
    void x;
    void y;
    this.pumpQueue();
  }

  private cancelUnwantedPending(): void {
    if (this.pending.size === 0) return;
    for (const [key, pending] of this.pending) {
      if (this.wanted.has(key)) continue;
      if (!pending.started) {
        pending.controller.abort();
        this.pending.delete(key);
      }
    }
    if (this.queue.length > 0) {
      this.queue = this.queue.filter((key) => this.wanted.has(key) && this.pending.has(key));
    }
  }

  private pumpQueue(): void {
    while (this.activeLoads < this.concurrency && this.queue.length > 0) {
      const key = this.queue.shift();
      if (!key) break;
      const pending = this.pending.get(key);
      if (!pending || pending.started || pending.controller.signal.aborted) continue;
      if (!this.wanted.has(key)) {
        pending.controller.abort();
        this.pending.delete(key);
        continue;
      }
      pending.started = true;
      pending.queued = false;
      this.activeLoads += 1;
      void this.loadTile(key, pending)
        .finally(() => {
          this.activeLoads = Math.max(0, this.activeLoads - 1);
          this.pumpQueue();
        });
    }
  }

  private async loadTile(key: string, pending: PendingTile): Promise<void> {
    const [xText, yText] = key.split(',');
    const x = Number(xText);
    const y = Number(yText);
    if (!Number.isFinite(x) || !Number.isFinite(y)) {
      this.pending.delete(key);
      return;
    }
    let bitmap: ImageBitmap | null = null;
    try {
      const response = await fetch(this.options.urlFor(x, y), {
        credentials: 'same-origin',
        signal: pending.controller.signal,
      });
      if (!response.ok) throw new Error(`tile ${key} HTTP ${response.status}`);
      const blob = await response.blob();
      bitmap = await createImageBitmap(blob);
      if (
        this.destroyed ||
        this.lost ||
        pending.controller.signal.aborted ||
        !this.manifest
      ) {
        bitmap.close();
        this.pending.delete(key);
        return;
      }
      const texture = this.device.createTexture({
        size: [bitmap.width, bitmap.height, 1],
        format: 'rgba8unorm',
        usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
      });
      this.device.queue.copyExternalImageToTexture(
        { source: bitmap },
        { texture },
        [bitmap.width, bitmap.height, 1],
      );
      const uniformBuffer = this.device.createBuffer({
        size: 16,
        usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
      });
      const bindGroup = this.device.createBindGroup({
        layout: this.bindGroupLayout,
        entries: [
          { binding: 0, resource: this.sampler },
          { binding: 1, resource: texture.createView() },
          { binding: 2, resource: { buffer: uniformBuffer } },
        ],
      });
      const bytes = bitmap.width * bitmap.height * 4;
      bitmap.close();
      bitmap = null;
      this.pending.delete(key);
      this.failed.delete(key);
      this.entries.set(key, {
        texture,
        uniformBuffer,
        bindGroup,
        bytes,
        lastUsed: this.frameId,
      });
      this.enforceBudget();
      this.options.onUpdate?.();
    } catch {
      if (bitmap) bitmap.close();
      this.pending.delete(key);
      if (!this.destroyed && !this.lost && !pending.controller.signal.aborted) {
        this.failed.set(key, Date.now());
      }
    }
  }

  private enforceBudget(): void {
    let total = 0;
    for (const entry of this.entries.values()) total += entry.bytes;
    if (total <= this.memoryBudget) return;
    const candidates = [...this.entries.entries()]
      .filter(([key]) => !this.wanted.has(key))
      .sort((left, right) => left[1].lastUsed - right[1].lastUsed);
    for (const [key, entry] of candidates) {
      if (total <= this.memoryBudget) break;
      this.entries.delete(key);
      entry.texture.destroy();
      entry.uniformBuffer.destroy();
      total -= entry.bytes;
    }
    if (total <= this.memoryBudget) return;
    const all = [...this.entries.entries()].sort(
      (left, right) => left[1].lastUsed - right[1].lastUsed,
    );
    for (const [key, entry] of all) {
      if (total <= this.memoryBudget || this.entries.size <= 1) break;
      this.entries.delete(key);
      entry.texture.destroy();
      entry.uniformBuffer.destroy();
      total -= entry.bytes;
    }
  }

  private abortPending(): void {
    for (const pending of this.pending.values()) {
      pending.controller.abort();
    }
    this.pending.clear();
    this.queue = [];
    this.activeLoads = 0;
  }

  private clearEntries(): void {
    this.abortPending();
    for (const entry of this.entries.values()) {
      entry.texture.destroy();
      entry.uniformBuffer.destroy();
    }
    this.entries.clear();
    this.wanted.clear();
    this.failed.clear();
  }

  dispose(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    this.detachLost();
    this.clearEntries();
    try {
      this.context.unconfigure();
    } catch {
      // Context may already be lost.
    }
  }
}
