import { getGpuContext, onDeviceLost, type GpuContext } from './device';
import { fitDimensions, prepareUploadSource, sourceDimensions, type UploadSource } from './texture';

export const HISTOGRAM_BINS = 768;
export const VIDEO_HISTOGRAM_MAX_EDGE = 1024;
export const IMAGE_HISTOGRAM_MAX_EDGE = 2048;
const BINS_BYTES = HISTOGRAM_BINS * 4;
const STAGING_COUNT = 3;
const WORKGROUP_SIZE = 16;
const ZERO_BINS = new Uint32Array(HISTOGRAM_BINS);

const HISTOGRAM_SHADER = /* wgsl */ `
struct Params {
  width: u32,
  height: u32,
  pad0: u32,
  pad1: u32,
};

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> bins: array<atomic<u32>>;
@group(0) @binding(2) var<uniform> params: Params;

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
  if (gid.x >= params.width || gid.y >= params.height) {
    return;
  }
  let pixel = textureLoad(src, vec2<i32>(i32(gid.x), i32(gid.y)), 0);
  let alpha = u32(round(clamp(pixel.a, 0.0, 1.0) * 255.0));
  if (alpha < 16u) {
    return;
  }
  let red = u32(round(clamp(pixel.r, 0.0, 1.0) * 255.0));
  let green = u32(round(clamp(pixel.g, 0.0, 1.0) * 255.0));
  let blue = u32(round(clamp(pixel.b, 0.0, 1.0) * 255.0));
  atomicAdd(&bins[red], 1u);
  atomicAdd(&bins[256u + green], 1u);
  atomicAdd(&bins[512u + blue], 1u);
}
`;

const VIDEO_COPY_SHADER = /* wgsl */ `
struct VertexOut {
  @builtin(position) position: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) index: u32) -> VertexOut {
  var positions = array<vec2<f32>, 3>(
    vec2<f32>(-1.0, -1.0),
    vec2<f32>(3.0, -1.0),
    vec2<f32>(-1.0, 3.0)
  );
  let pos = positions[index];
  var out: VertexOut;
  out.position = vec4<f32>(pos, 0.0, 1.0);
  out.uv = vec2<f32>((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
  return out;
}

@group(0) @binding(0) var videoTexture: texture_external;
@group(0) @binding(1) var videoSampler: sampler;

@fragment
fn fs(input: VertexOut) -> @location(0) vec4<f32> {
  return textureSampleBaseClampToEdge(videoTexture, videoSampler, input.uv);
}
`;

export type VideoFrameSubmitResult = 'submitted' | 'busy' | 'failed';

export interface HistogramCallbacks {
  onBins: (bins: Uint32Array) => void;
  onLost?: () => void;
}

interface StagingBuffer {
  buffer: GPUBuffer;
  busy: boolean;
}

function ceilDiv(value: number, divisor: number): number {
  return Math.max(1, Math.ceil(value / divisor));
}

export class GpuHistogram {
  private context: GpuContext;
  private device: GPUDevice;
  private callbacks: HistogramCallbacks;
  private binsBuffer: GPUBuffer;
  private paramsBuffer: GPUBuffer;
  private staging: StagingBuffer[] = [];
  private computePipeline: GPUComputePipeline;
  private computeBindGroupLayout: GPUBindGroupLayout;
  private copyPipeline: GPURenderPipeline;
  private copyBindGroupLayout: GPUBindGroupLayout;
  private sampler: GPUSampler;
  private frameTexture: GPUTexture | null = null;
  private frameBindGroup: GPUBindGroup | null = null;
  private frameWidth = 0;
  private frameHeight = 0;
  private detachLost: () => void;
  private destroyed = false;
  private lost = false;

  private constructor(
    context: GpuContext,
    callbacks: HistogramCallbacks,
    resources: {
      binsBuffer: GPUBuffer;
      paramsBuffer: GPUBuffer;
      staging: StagingBuffer[];
      computePipeline: GPUComputePipeline;
      computeBindGroupLayout: GPUBindGroupLayout;
      copyPipeline: GPURenderPipeline;
      copyBindGroupLayout: GPUBindGroupLayout;
      sampler: GPUSampler;
    },
  ) {
    this.context = context;
    this.device = context.device;
    this.callbacks = callbacks;
    this.binsBuffer = resources.binsBuffer;
    this.paramsBuffer = resources.paramsBuffer;
    this.staging = resources.staging;
    this.computePipeline = resources.computePipeline;
    this.computeBindGroupLayout = resources.computeBindGroupLayout;
    this.copyPipeline = resources.copyPipeline;
    this.copyBindGroupLayout = resources.copyBindGroupLayout;
    this.sampler = resources.sampler;
    this.detachLost = onDeviceLost(this.device, () => {
      if (this.destroyed) return;
      this.lost = true;
      this.callbacks.onLost?.();
    });
  }

  static async create(callbacks: HistogramCallbacks): Promise<GpuHistogram | null> {
    const context = await getGpuContext();
    if (!context || context.isLost) return null;
    const device = context.device;
    try {
      const histogramModule = device.createShaderModule({ code: HISTOGRAM_SHADER });
      const copyModule = device.createShaderModule({ code: VIDEO_COPY_SHADER });
      for (const [name, module] of [
        ['histogram', histogramModule],
        ['video copy', copyModule],
      ] as const) {
        const info = await module.getCompilationInfo();
        const errors = info.messages.filter((message) => message.type === 'error');
        if (errors.length > 0) {
          throw new Error(
            `WebGPU ${name} shader failed: ${errors.map((message) => message.message).join('; ')}`,
          );
        }
      }

      const computeBindGroupLayout = device.createBindGroupLayout({
        entries: [
          {
            binding: 0,
            visibility: GPUShaderStage.COMPUTE,
            texture: { sampleType: 'float', viewDimension: '2d' },
          },
          {
            binding: 1,
            visibility: GPUShaderStage.COMPUTE,
            buffer: { type: 'storage' },
          },
          {
            binding: 2,
            visibility: GPUShaderStage.COMPUTE,
            buffer: { type: 'uniform' },
          },
        ],
      });
      const computePipeline = await device.createComputePipelineAsync({
        layout: device.createPipelineLayout({ bindGroupLayouts: [computeBindGroupLayout] }),
        compute: { module: histogramModule, entryPoint: 'main' },
      });

      const copyBindGroupLayout = device.createBindGroupLayout({
        entries: [
          {
            binding: 0,
            visibility: GPUShaderStage.FRAGMENT,
            externalTexture: {},
          },
          {
            binding: 1,
            visibility: GPUShaderStage.FRAGMENT,
            sampler: { type: 'filtering' },
          },
        ],
      });
      const copyPipeline = await device.createRenderPipelineAsync({
        layout: device.createPipelineLayout({ bindGroupLayouts: [copyBindGroupLayout] }),
        vertex: { module: copyModule, entryPoint: 'vs' },
        fragment: {
          module: copyModule,
          entryPoint: 'fs',
          targets: [{ format: 'rgba8unorm' }],
        },
        primitive: { topology: 'triangle-list' },
      });

      const binsBuffer = device.createBuffer({
        size: BINS_BYTES,
        usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_SRC | GPUBufferUsage.COPY_DST,
      });
      const paramsBuffer = device.createBuffer({
        size: 16,
        usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
      });
      const staging: StagingBuffer[] = [];
      for (let index = 0; index < STAGING_COUNT; index += 1) {
        staging.push({
          buffer: device.createBuffer({
            size: BINS_BYTES,
            usage: GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST,
          }),
          busy: false,
        });
      }
      const sampler = device.createSampler({
        addressModeU: 'clamp-to-edge',
        addressModeV: 'clamp-to-edge',
        magFilter: 'linear',
        minFilter: 'linear',
      });
      return new GpuHistogram(context, callbacks, {
        binsBuffer,
        paramsBuffer,
        staging,
        computePipeline,
        computeBindGroupLayout,
        copyPipeline,
        copyBindGroupLayout,
        sampler,
      });
    } catch (error) {
      console.warn('WebGPU histogram initialization failed', error);
      return null;
    }
  }

  get available(): boolean {
    return !this.destroyed && !this.lost && !this.context.isLost;
  }

  private ensureFrameTexture(width: number, height: number): boolean {
    if (this.frameTexture && this.frameWidth === width && this.frameHeight === height) {
      return true;
    }
    try {
      this.frameTexture?.destroy();
      this.frameTexture = null;
      this.frameBindGroup = null;
      const texture = this.device.createTexture({
        size: [width, height, 1],
        format: 'rgba8unorm',
        usage:
          GPUTextureUsage.TEXTURE_BINDING |
          GPUTextureUsage.COPY_DST |
          GPUTextureUsage.RENDER_ATTACHMENT,
      });
      const bindGroup = this.device.createBindGroup({
        layout: this.computeBindGroupLayout,
        entries: [
          { binding: 0, resource: texture.createView() },
          { binding: 1, resource: { buffer: this.binsBuffer } },
          { binding: 2, resource: { buffer: this.paramsBuffer } },
        ],
      });
      this.frameTexture = texture;
      this.frameBindGroup = bindGroup;
      this.frameWidth = width;
      this.frameHeight = height;
      return true;
    } catch (error) {
      console.warn('WebGPU histogram texture allocation failed', error);
      return false;
    }
  }

  private acquireStaging(): number {
    for (let index = 0; index < this.staging.length; index += 1) {
      const entry = this.staging[index];
      if (entry && !entry.busy) {
        entry.busy = true;
        return index;
      }
    }
    return -1;
  }

  private encodeCompute(
    encoder: GPUCommandEncoder,
    width: number,
    height: number,
    stagingBuffer: GPUBuffer,
  ): void {
    const bindGroup = this.frameBindGroup;
    const texture = this.frameTexture;
    if (!bindGroup || !texture) throw new Error('histogram frame texture missing');
    this.device.queue.writeBuffer(this.binsBuffer, 0, ZERO_BINS);
    this.device.queue.writeBuffer(
      this.paramsBuffer,
      0,
      new Uint32Array([width, height, 0, 0]),
    );
    const pass = encoder.beginComputePass();
    pass.setPipeline(this.computePipeline);
    pass.setBindGroup(0, bindGroup);
    pass.dispatchWorkgroups(
      ceilDiv(width, WORKGROUP_SIZE),
      ceilDiv(height, WORKGROUP_SIZE),
      1,
    );
    pass.end();
    encoder.copyBufferToBuffer(this.binsBuffer, 0, stagingBuffer, 0, BINS_BYTES);
  }

  private finishStaging(index: number): Promise<Uint32Array | null> {
    const entry = this.staging[index];
    if (!entry) return Promise.resolve(null);
    return entry.buffer
      .mapAsync(GPUMapMode.READ)
      .then(() => {
        const mapped = new Uint32Array(entry.buffer.getMappedRange());
        const copy = new Uint32Array(mapped);
        entry.buffer.unmap();
        entry.busy = false;
        return copy;
      })
      .catch((error) => {
        entry.busy = false;
        if (this.destroyed || this.lost || this.context.isLost) return null;
        console.warn('WebGPU histogram readback failed', error);
        return null;
      });
  }

  /**
   * Upload a decoded image / video frame and compute its 768-bin histogram.
   * Resolves false when the source cannot be uploaded or the device was lost.
   */
  async updateSource(
    source: UploadSource,
    width?: number,
    height?: number,
    maxEdge = IMAGE_HISTOGRAM_MAX_EDGE,
  ): Promise<boolean> {
    if (!this.available) return false;
    const stagingIndex = this.acquireStaging();
    if (stagingIndex < 0) return false;
    let prepared: ReturnType<typeof prepareUploadSource> | null = null;
    try {
      const natural = width && height ? { width, height } : sourceDimensions(source);
      const limit = Math.min(
        Math.floor(maxEdge),
        this.device.limits.maxTextureDimension2D,
      );
      prepared = prepareUploadSource(source, limit, natural);
      if (!this.ensureFrameTexture(prepared.width, prepared.height)) {
        prepared.dispose();
        const entry = this.staging[stagingIndex];
        if (entry) entry.busy = false;
        return false;
      }
      const texture = this.frameTexture;
      if (!texture) throw new Error('histogram texture unavailable');
      this.device.queue.copyExternalImageToTexture(
        { source: prepared.source },
        { texture },
        [prepared.width, prepared.height, 1],
      );
      const encoder = this.device.createCommandEncoder();
      this.encodeCompute(
        encoder,
        prepared.width,
        prepared.height,
        this.staging[stagingIndex]!.buffer,
      );
      this.device.queue.submit([encoder.finish()]);
      const bins = await this.finishStaging(stagingIndex);
      if (!bins || this.destroyed) return false;
      this.callbacks.onBins(bins);
      return true;
    } catch (error) {
      console.warn('WebGPU histogram source update failed', error);
      const entry = this.staging[stagingIndex];
      if (entry) entry.busy = false;
      return false;
    } finally {
      prepared?.dispose();
    }
  }

  /**
   * Import the current video frame and schedule a histogram update. The frame
   * is dropped when all readback staging buffers are still in flight.
   */
  updateVideo(video: HTMLVideoElement): VideoFrameSubmitResult {
    if (!this.available) return 'failed';
    if (video.readyState < 2 || video.videoWidth <= 0 || video.videoHeight <= 0) {
      return 'busy';
    }
    let externalTexture: GPUExternalTexture;
    try {
      externalTexture = this.device.importExternalTexture({ source: video });
    } catch (error) {
      console.warn('WebGPU external video texture failed', error);
      return 'failed';
    }
    const limit = Math.min(
      VIDEO_HISTOGRAM_MAX_EDGE,
      this.device.limits.maxTextureDimension2D,
    );
    const fitted = fitDimensions(video.videoWidth, video.videoHeight, limit);
    if (!this.ensureFrameTexture(fitted.width, fitted.height)) return 'failed';
    const stagingIndex = this.acquireStaging();
    if (stagingIndex < 0) return 'busy';
    const texture = this.frameTexture;
    if (!texture) {
      const entry = this.staging[stagingIndex];
      if (entry) entry.busy = false;
      return 'failed';
    }
    try {
      const externalBindGroup = this.device.createBindGroup({
        layout: this.copyBindGroupLayout,
        entries: [
          { binding: 0, resource: externalTexture },
          { binding: 1, resource: this.sampler },
        ],
      });
      const encoder = this.device.createCommandEncoder();
      const pass = encoder.beginRenderPass({
        colorAttachments: [
          {
            view: texture.createView(),
            clearValue: { r: 0, g: 0, b: 0, a: 0 },
            loadOp: 'clear',
            storeOp: 'store',
          },
        ],
      });
      pass.setPipeline(this.copyPipeline);
      pass.setBindGroup(0, externalBindGroup);
      pass.draw(3, 1, 0, 0);
      pass.end();
      this.encodeCompute(
        encoder,
        fitted.width,
        fitted.height,
        this.staging[stagingIndex]!.buffer,
      );
      this.device.queue.submit([encoder.finish()]);
      void this.finishStaging(stagingIndex).then((bins) => {
        if (bins && !this.destroyed) this.callbacks.onBins(bins);
      });
      return 'submitted';
    } catch (error) {
      console.warn('WebGPU histogram video update failed', error);
      const entry = this.staging[stagingIndex];
      if (entry) entry.busy = false;
      return 'failed';
    }
  }

  dispose(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    this.detachLost();
    for (const entry of this.staging) {
      if (entry.busy) {
        try {
          entry.buffer.unmap();
        } catch {
          // Already unmapped or destroyed; nothing else to release.
        }
      }
      entry.buffer.destroy();
    }
    this.staging = [];
    this.frameBindGroup = null;
    this.frameTexture?.destroy();
    this.frameTexture = null;
    this.binsBuffer.destroy();
    this.paramsBuffer.destroy();
  }
}
