import { webGpuAllowed } from './device';
import { GpuHistogram } from './histogram';
import { collectRgbBins } from './histogramMath';

export interface UploadPreview {
  /** Object URL for the ~320px thumbnail. */
  thumbnail: string;
  /** Object URL for the tiny blurred placeholder. */
  placeholder: string;
  width: number;
  height: number;
  histogram?: Uint32Array;
  dispose: () => void;
}

const THUMB_MAX_EDGE = 320;
const PLACEHOLDER_EDGE = 16;
const VIDEO_TIMEOUT_MS = 2500;

function extensionOf(name: string): string {
  return name.toLowerCase().split('.').pop() ?? '';
}

function isImageFile(file: File): boolean {
  if (file.type.startsWith('image/')) return true;
  return ['jpg', 'jpeg', 'png', 'gif', 'webp', 'bmp', 'avif', 'ico'].includes(
    extensionOf(file.name),
  );
}

function isVideoFile(file: File): boolean {
  if (file.type.startsWith('video/')) return true;
  return ['mp4', 'mov', 'mkv', 'webm', 'avi', 'm4v', 'mpg', 'mpeg', 'wmv', 'flv', '3gp'].includes(
    extensionOf(file.name),
  );
}

interface DecodedSource {
  source: CanvasImageSource;
  width: number;
  height: number;
  cleanup: () => void;
}

function decodeImageFile(file: File): Promise<DecodedSource> {
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(file);
    const image = new Image();
    image.decoding = 'async';
    image.onload = () => {
      if (image.naturalWidth <= 0 || image.naturalHeight <= 0) {
        URL.revokeObjectURL(url);
        reject(new Error('image has no pixels'));
        return;
      }
      resolve({
        source: image,
        width: image.naturalWidth,
        height: image.naturalHeight,
        cleanup: () => URL.revokeObjectURL(url),
      });
    };
    image.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error('image decode failed'));
    };
    image.src = url;
  });
}

async function decodeVideoFile(file: File): Promise<DecodedSource> {
  const url = URL.createObjectURL(file);
  const video = document.createElement('video');
  video.muted = true;
  video.playsInline = true;
  video.preload = 'auto';
  video.src = url;
  try {
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('video thumbnail timeout')), VIDEO_TIMEOUT_MS);
      const done = (): void => {
        clearTimeout(timer);
        resolve();
      };
      const fail = (): void => {
        clearTimeout(timer);
        reject(new Error('video thumbnail failed'));
      };
      video.onloadeddata = done;
      video.onerror = fail;
    });
    if (video.videoWidth <= 0 || video.videoHeight <= 0) {
      throw new Error('video has no frame');
    }
    return {
      source: video,
      width: video.videoWidth,
      height: video.videoHeight,
      cleanup: () => {
        video.removeAttribute('src');
        video.load();
        URL.revokeObjectURL(url);
      },
    };
  } catch (error) {
    video.removeAttribute('src');
    URL.revokeObjectURL(url);
    throw error;
  }
}

function fit(width: number, height: number, maxEdge: number): { width: number; height: number } {
  const scale = Math.min(1, maxEdge / Math.max(1, width, height));
  return {
    width: Math.max(1, Math.round(width * scale)),
    height: Math.max(1, Math.round(height * scale)),
  };
}

function encodeCanvas(canvas: HTMLCanvasElement, quality: number): Promise<Blob | null> {
  return new Promise((resolve) => {
    canvas.toBlob((blob) => resolve(blob), 'image/jpeg', quality);
  });
}

function collectCpuBins(canvas: HTMLCanvasElement): Uint32Array | undefined {
  const context = canvas.getContext('2d', { willReadFrequently: true });
  if (!context) return undefined;
  try {
    const pixels = context.getImageData(0, 0, canvas.width, canvas.height).data;
    return collectRgbBins(pixels);
  } catch {
    return undefined;
  }
}

async function computeHistogram(canvas: HTMLCanvasElement): Promise<Uint32Array | undefined> {
  if (webGpuAllowed()) {
    let result: Uint32Array | undefined;
    const histogram = await GpuHistogram.create({
      onBins: (bins) => {
        result = bins;
      },
    });
    if (histogram) {
      try {
        const ok = await histogram.updateSource(canvas, canvas.width, canvas.height, 2048);
        if (ok && result) return result;
      } catch {
        // Fall through to the lightweight CPU thumbnail histogram.
      } finally {
        histogram.dispose();
      }
    }
  }
  return collectCpuBins(canvas);
}

/**
 * Generate a local upload thumbnail, blurred placeholder and optional RGB
 * histogram. Any decode or canvas failure returns null so the queue falls
 * back to the file-type icon without blocking the upload.
 */
export async function preprocessUploadPreview(file: File): Promise<UploadPreview | null> {
  if (typeof document === 'undefined') return null;
  const image = isImageFile(file);
  const video = !image && isVideoFile(file);
  if (!image && !video) return null;
  let decoded: DecodedSource | null = null;
  let thumbnailUrl = '';
  let placeholderUrl = '';
  try {
    decoded = image ? await decodeImageFile(file) : await decodeVideoFile(file);
    const thumbSize = fit(decoded.width, decoded.height, THUMB_MAX_EDGE);
    const thumb = document.createElement('canvas');
    thumb.width = thumbSize.width;
    thumb.height = thumbSize.height;
    const thumbContext = thumb.getContext('2d');
    if (!thumbContext) throw new Error('thumbnail canvas unavailable');
    thumbContext.imageSmoothingEnabled = true;
    thumbContext.imageSmoothingQuality = 'high';
    thumbContext.drawImage(decoded.source, 0, 0, thumb.width, thumb.height);

    const placeholderSize = fit(decoded.width, decoded.height, PLACEHOLDER_EDGE);
    const placeholder = document.createElement('canvas');
    placeholder.width = placeholderSize.width;
    placeholder.height = placeholderSize.height;
    const placeholderContext = placeholder.getContext('2d');
    if (!placeholderContext) throw new Error('placeholder canvas unavailable');
    placeholderContext.imageSmoothingEnabled = true;
    placeholderContext.imageSmoothingQuality = 'high';
    placeholderContext.drawImage(decoded.source, 0, 0, placeholder.width, placeholder.height);

    const thumbBlob = await encodeCanvas(thumb, 0.84);
    const placeholderBlob = await encodeCanvas(placeholder, 0.55);
    if (!thumbBlob || !placeholderBlob) throw new Error('thumbnail encode failed');
    thumbnailUrl = URL.createObjectURL(thumbBlob);
    placeholderUrl = URL.createObjectURL(placeholderBlob);
    const histogram = await computeHistogram(thumb);
    let disposed = false;
    return {
      thumbnail: thumbnailUrl,
      placeholder: placeholderUrl,
      width: thumb.width,
      height: thumb.height,
      histogram,
      dispose: () => {
        if (disposed) return;
        disposed = true;
        URL.revokeObjectURL(thumbnailUrl);
        URL.revokeObjectURL(placeholderUrl);
      },
    };
  } catch (error) {
    if (thumbnailUrl) URL.revokeObjectURL(thumbnailUrl);
    if (placeholderUrl) URL.revokeObjectURL(placeholderUrl);
    console.warn('upload preview preprocessing failed', error);
    return null;
  } finally {
    decoded?.cleanup();
  }
}

export function disposeUploadPreview(preview: UploadPreview | undefined | null): void {
  preview?.dispose();
}
