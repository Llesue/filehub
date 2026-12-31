import { getGpuContext, onDeviceLost } from './device';

export interface PanoramaEngine {
  backend: 'webgpu' | 'webgl2';
  maxTextureSize: number;
  setTexture: (source: HTMLImageElement | HTMLCanvasElement) => void;
  clearTexture: () => void;
  render: (yaw: number, pitch: number, fovDegrees: number) => void;
  dispose: () => void;
  onLost?: (callback: () => void) => () => void;
}

const PANORAMA_SHADER = /* wgsl */ `
struct Uniforms {
  yaw: f32,
  pitch: f32,
  tan_half: f32,
  aspect: f32,
};

struct VertexOut {
  @builtin(position) position: vec4<f32>,
  @location(0) ndc: vec2<f32>,
};

@group(0) @binding(0) var panoramaSampler: sampler;
@group(0) @binding(1) var panoramaTexture: texture_2d<f32>;
@group(0) @binding(2) var<uniform> uniforms: Uniforms;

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
  out.ndc = pos;
  return out;
}

fn uv_for(dir: vec3<f32>) -> vec2<f32> {
  let PI = 3.141592653589793;
  let uCoord = 0.5 + atan2(dir.x, -dir.z) / (2.0 * PI);
  let vCoord = 0.5 - asin(clamp(dir.y, -1.0, 1.0)) / PI;
  return vec2<f32>(uCoord, vCoord);
}

fn wrapped_delta(value: vec2<f32>) -> vec2<f32> {
  var delta = value;
  if (delta.x > 0.5) {
    delta.x -= 1.0;
  } else if (delta.x < -0.5) {
    delta.x += 1.0;
  }
  return delta;
}

@fragment
fn fs(input: VertexOut) -> @location(0) vec4<f32> {
  let dir0 = normalize(vec3<f32>(
    input.ndc.x * uniforms.tan_half * uniforms.aspect,
    input.ndc.y * uniforms.tan_half,
    -1.0
  ));
  let cp = cos(uniforms.pitch);
  let sp = sin(uniforms.pitch);
  let dir1 = vec3<f32>(
    dir0.x,
    cp * dir0.y - sp * dir0.z,
    sp * dir0.y + cp * dir0.z
  );
  let cy = cos(uniforms.yaw);
  let sy = sin(uniforms.yaw);
  let dir = vec3<f32>(
    cy * dir1.x + sy * dir1.z,
    dir1.y,
    -sy * dir1.x + cy * dir1.z
  );
  let uv = uv_for(dir);
  // atan2 has a jump at the equirectangular seam. Use wrapped finite
  // difference directions instead of implicit screen-space derivatives so
  // the seam does not select a broken mip level.
  let dx = wrapped_delta(uv_for(normalize(dir + dpdx(dir))) - uv);
  let dy = wrapped_delta(uv_for(normalize(dir + dpdy(dir))) - uv);
  let sampled = textureSampleGrad(panoramaTexture, panoramaSampler, uv, dx, dy);
  return vec4<f32>(sampled.rgb, 1.0);
}
`;

const BLIT_SHADER = /* wgsl */ `
struct VertexOut {
  @builtin(position) position: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var blitSampler: sampler;
@group(0) @binding(1) var blitTexture: texture_2d<f32>;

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

@fragment
fn fs(input: VertexOut) -> @location(0) vec4<f32> {
  return textureSample(blitTexture, blitSampler, input.uv);
}
`;

export async function createWebGpuPanoramaEngine(
  canvas: HTMLCanvasElement,
): Promise<PanoramaEngine | null> {
  const contextInfo = await getGpuContext();
  if (!contextInfo || contextInfo.isLost) return null;
  const device = contextInfo.device;

  try {
    const panoramaModule = device.createShaderModule({ code: PANORAMA_SHADER });
    const blitModule = device.createShaderModule({ code: BLIT_SHADER });
    for (const [name, module] of [
      ['panorama', panoramaModule],
      ['panorama blit', blitModule],
    ] as const) {
      const info = await module.getCompilationInfo();
      const errors = info.messages.filter((message) => message.type === 'error');
      if (errors.length > 0) {
        throw new Error(
          `WebGPU ${name} shader failed: ${errors.map((message) => message.message).join('; ')}`,
        );
      }
    }

    const format = navigator.gpu.getPreferredCanvasFormat();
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
          visibility: GPUShaderStage.FRAGMENT,
          buffer: { type: 'uniform' },
        },
      ],
    });
    const pipeline = await device.createRenderPipelineAsync({
      layout: device.createPipelineLayout({ bindGroupLayouts: [bindGroupLayout] }),
      vertex: { module: panoramaModule, entryPoint: 'vs' },
      fragment: {
        module: panoramaModule,
        entryPoint: 'fs',
        targets: [{ format }],
      },
      primitive: { topology: 'triangle-list' },
    });

    const blitBindGroupLayout = device.createBindGroupLayout({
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
      ],
    });
    const blitPipeline = await device.createRenderPipelineAsync({
      layout: device.createPipelineLayout({ bindGroupLayouts: [blitBindGroupLayout] }),
      vertex: { module: blitModule, entryPoint: 'vs' },
      fragment: {
        module: blitModule,
        entryPoint: 'fs',
        targets: [{ format: 'rgba8unorm' }],
      },
      primitive: { topology: 'triangle-list' },
    });

    const canvasContext = canvas.getContext('webgpu');
    if (!canvasContext) return null;
    canvasContext.configure({
      device,
      format,
      alphaMode: 'opaque',
    });

    const uniformBuffer = device.createBuffer({
      size: 16,
      usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
    });
    const panoramaSampler = device.createSampler({
      addressModeU: 'repeat',
      addressModeV: 'clamp-to-edge',
      magFilter: 'linear',
      minFilter: 'linear',
      mipmapFilter: 'linear',
    });
    const blitSampler = device.createSampler({
      // Keep horizontal mip generation seam-aware so the wrap edge matches
      // the equirectangular sampler.
      addressModeU: 'repeat',
      addressModeV: 'clamp-to-edge',
      magFilter: 'linear',
      minFilter: 'linear',
    });

    const reportedMax = Number(device.limits.maxTextureDimension2D);
    const maxTextureSize =
      Number.isFinite(reportedMax) && reportedMax > 0 ? Math.min(4096, reportedMax) : 4096;

    let texture: GPUTexture | null = null;
    let bindGroup: GPUBindGroup | null = null;
    let disposed = false;

    const releaseTexture = (): void => {
      texture?.destroy();
      texture = null;
      bindGroup = null;
    };

    const setTexture = (source: HTMLImageElement | HTMLCanvasElement): void => {
      const width = source instanceof HTMLImageElement ? source.naturalWidth : source.width;
      const height = source instanceof HTMLImageElement ? source.naturalHeight : source.height;
      if (width <= 0 || height <= 0) throw new Error('panorama source has no pixels');
      if (width > maxTextureSize || height > maxTextureSize) {
        throw new Error('panorama source exceeds the WebGPU texture limit');
      }
      const mipLevels = Math.floor(Math.log2(Math.max(width, height))) + 1;
      const next = device.createTexture({
        size: [width, height, 1],
        format: 'rgba8unorm',
        mipLevelCount: mipLevels,
        usage:
          GPUTextureUsage.TEXTURE_BINDING |
          GPUTextureUsage.COPY_DST |
          GPUTextureUsage.RENDER_ATTACHMENT,
      });
      try {
        device.queue.copyExternalImageToTexture(
          { source },
          { texture: next, mipLevel: 0, origin: [0, 0, 0] },
          [width, height, 1],
        );
        if (mipLevels > 1) {
          const encoder = device.createCommandEncoder();
          for (let level = 1; level < mipLevels; level += 1) {
            const previousView = next.createView({
              baseMipLevel: level - 1,
              mipLevelCount: 1,
            });
            const levelBindGroup = device.createBindGroup({
              layout: blitBindGroupLayout,
              entries: [
                { binding: 0, resource: blitSampler },
                { binding: 1, resource: previousView },
              ],
            });
            const pass = encoder.beginRenderPass({
              colorAttachments: [
                {
                  view: next.createView({ baseMipLevel: level, mipLevelCount: 1 }),
                  clearValue: { r: 0, g: 0, b: 0, a: 0 },
                  loadOp: 'clear',
                  storeOp: 'store',
                },
              ],
            });
            pass.setPipeline(blitPipeline);
            pass.setBindGroup(0, levelBindGroup);
            pass.draw(3, 1, 0, 0);
            pass.end();
          }
          device.queue.submit([encoder.finish()]);
        }
        const nextBindGroup = device.createBindGroup({
          layout: bindGroupLayout,
          entries: [
            { binding: 0, resource: panoramaSampler },
            { binding: 1, resource: next.createView() },
            { binding: 2, resource: { buffer: uniformBuffer } },
          ],
        });
        releaseTexture();
        texture = next;
        bindGroup = nextBindGroup;
      } catch (error) {
        next.destroy();
        throw error;
      }
    };

    const render = (yaw: number, pitch: number, fovDegrees: number): void => {
      if (disposed) return;
      const width = canvas.width;
      const height = canvas.height;
      if (width <= 0 || height <= 0) return;
      const currentTexture = canvasContext.getCurrentTexture();
      if (!currentTexture) return;
      const encoder = device.createCommandEncoder();
      const pass = encoder.beginRenderPass({
        colorAttachments: [
          {
            view: currentTexture.createView(),
            clearValue: { r: 0, g: 0, b: 0, a: 1 },
            loadOp: 'clear',
            storeOp: 'store',
          },
        ],
      });
      if (texture && bindGroup) {
        device.queue.writeBuffer(
          uniformBuffer,
          0,
          new Float32Array([yaw, pitch, Math.tan((fovDegrees * Math.PI) / 360), width / height]),
        );
        pass.setPipeline(pipeline);
        pass.setBindGroup(0, bindGroup);
        pass.draw(3, 1, 0, 0);
      }
      pass.end();
      device.queue.submit([encoder.finish()]);
    };

    const dispose = (): void => {
      if (disposed) return;
      disposed = true;
      releaseTexture();
      uniformBuffer.destroy();
      try {
        canvasContext.unconfigure();
      } catch {
        // Context may already be lost; nothing left to release.
      }
    };

    const engine: PanoramaEngine = {
      backend: 'webgpu',
      maxTextureSize,
      setTexture,
      clearTexture: releaseTexture,
      render,
      dispose,
      onLost: (callback) => onDeviceLost(device, callback),
    };
    return engine;
  } catch (error) {
    console.warn('WebGPU panorama initialization failed', error);
    return null;
  }
}
