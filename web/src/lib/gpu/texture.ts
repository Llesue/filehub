/** Shared texture helpers for the WebGPU modules. */

export type UploadSource =
  | HTMLImageElement
  | HTMLCanvasElement
  | OffscreenCanvas
  | ImageBitmap
  | HTMLVideoElement
  | VideoFrame;

export function fitDimensions(
  width: number,
  height: number,
  maxEdge: number,
): { width: number; height: number; scale: number } {
  const safeWidth = Math.max(1, Math.floor(width));
  const safeHeight = Math.max(1, Math.floor(height));
  const limit = Math.max(1, Math.floor(maxEdge));
  const longest = Math.max(safeWidth, safeHeight);
  if (longest <= limit) return { width: safeWidth, height: safeHeight, scale: 1 };
  const scale = limit / longest;
  return {
    width: Math.max(1, Math.round(safeWidth * scale)),
    height: Math.max(1, Math.round(safeHeight * scale)),
    scale,
  };
}

export interface PreparedUpload {
  source: UploadSource;
  width: number;
  height: number;
  dispose(): void;
}

function isVideoFrame(source: UploadSource): source is VideoFrame {
  return typeof VideoFrame !== 'undefined' && source instanceof VideoFrame;
}

export function sourceDimensions(source: UploadSource): { width: number; height: number } {
  if (source instanceof HTMLImageElement) {
    return { width: source.naturalWidth, height: source.naturalHeight };
  }
  if (source instanceof HTMLVideoElement) {
    return { width: source.videoWidth, height: source.videoHeight };
  }
  if (isVideoFrame(source)) {
    return { width: source.displayWidth, height: source.displayHeight };
  }
  if (source instanceof ImageBitmap) {
    return { width: source.width, height: source.height };
  }
  return { width: source.width, height: source.height };
}

/**
 * Scale an upload source down so it fits within `maxEdge` and the device
 * texture limit. Sources that already fit are passed through without a copy.
 */
export function prepareUploadSource(
  source: UploadSource,
  maxEdge: number,
  reported?: { width: number; height: number },
): PreparedUpload {
  const natural = reported ?? sourceDimensions(source);
  if (natural.width <= 0 || natural.height <= 0) {
    throw new Error('image source has no pixels');
  }
  const fitted = fitDimensions(natural.width, natural.height, maxEdge);
  const videoFrame = isVideoFrame(source);
  if (
    !videoFrame &&
    fitted.width === natural.width &&
    fitted.height === natural.height
  ) {
    return {
      source,
      width: fitted.width,
      height: fitted.height,
      dispose: () => undefined,
    };
  }

  const canvas = document.createElement('canvas');
  canvas.width = fitted.width;
  canvas.height = fitted.height;
  const context = canvas.getContext('2d');
  if (!context) throw new Error('2d canvas unavailable');
  context.imageSmoothingEnabled = true;
  context.imageSmoothingQuality = 'high';
  try {
    context.drawImage(source as CanvasImageSource, 0, 0, fitted.width, fitted.height);
  } catch (error) {
    // ImageData is not valid for drawImage, but histogram callers only pass
    // DOM image sources.
    throw error instanceof Error ? error : new Error('unable to scale image source');
  }
  return {
    source: canvas,
    width: fitted.width,
    height: fitted.height,
    dispose: () => {
      canvas.width = 1;
      canvas.height = 1;
    },
  };
}

export function createRgbaTexture(
  device: GPUDevice,
  width: number,
  height: number,
  usage: GPUTextureUsageFlags,
): GPUTexture {
  return device.createTexture({
    size: [width, height, 1],
    format: 'rgba8unorm',
    usage,
  });
}
