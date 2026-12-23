<script lang="ts">
  import { onDestroy } from 'svelte';
  import { language, t } from '../i18n';
  import { webGpuAllowed } from '../gpu/device';
  import {
    GpuHistogram,
    IMAGE_HISTOGRAM_MAX_EDGE,
    VIDEO_HISTOGRAM_MAX_EDGE,
  } from '../gpu/histogram';
  import { collectRgbBins } from '../gpu/histogramMath';

  let {
    src,
    video = null,
    originalSrc = '',
    animated = false,
    mimeType = '',
  }: {
    src: string;
    video?: HTMLVideoElement | null;
    originalSrc?: string;
    animated?: boolean;
    mimeType?: string;
  } = $props();

  let canvas = $state<HTMLCanvasElement | null>(null);
  let status = $state<'loading' | 'ready' | 'error'>('loading');
  let token = 0;

  const CHANNELS = [
    { color: 'rgb(255, 83, 83)', offset: 0 },
    { color: 'rgb(72, 205, 100)', offset: 256 },
    { color: 'rgb(80, 132, 255)', offset: 512 },
  ];
  const WIDTH = 512;
  const HEIGHT = 256;
  const VIDEO_SAMPLE_MS = 250;

  $effect(() => {
    const target = canvas;
    const element = video;
    const url = src;
    const original = originalSrc;
    const isAnimated = animated;
    const mime = mimeType;
    if (!target) return;
    const current = ++token;
    status = 'loading';
    let stopped = false;
    let cleanup: (() => void) | null = null;
    const alive = (): boolean => !stopped && current === token;

    const run = element
      ? setupVideo(target, element, alive)
      : setupImage(target, url, original, isAnimated, mime, alive);
    void run.then((result) => {
      if (stopped) {
        result?.();
        return;
      }
      cleanup = result;
    });

    return () => {
      stopped = true;
      cleanup?.();
      cleanup = null;
    };
  });

  onDestroy(() => {
    token += 1;
  });

  function loadImage(url: string): Promise<HTMLImageElement> {
    return new Promise((resolve, reject) => {
      const image = new Image();
      image.decoding = 'async';
      image.onload = () => resolve(image);
      image.onerror = () => reject(new Error('histogram image failed to load'));
      image.src = url;
    });
  }

  async function setupImage(
    target: HTMLCanvasElement,
    url: string,
    originalUrl: string,
    isAnimated: boolean,
    mimeHint: string,
    alive: () => boolean,
  ): Promise<(() => void) | null> {
    if (!url) {
      status = 'loading';
      return null;
    }
    let image: HTMLImageElement;
    try {
      image = await loadImage(url);
    } catch {
      if (alive()) status = 'error';
      return null;
    }
    if (!alive()) return null;

    let histogram: GpuHistogram | null = null;
    let stopRun: (() => void) | null = null;
    const drawStaticCpu = (): void => {
      if (alive()) drawImageCpu(target, image);
    };
    const fallbackToStatic = (): void => {
      if (!alive()) return;
      stopRun?.();
      stopRun = null;
      histogram?.dispose();
      histogram = null;
      drawStaticCpu();
    };

    if (webGpuAllowed()) {
      histogram = await GpuHistogram.create({
        onBins: (bins) => {
          if (alive()) drawBins(target, bins);
        },
        onLost: () => fallbackToStatic(),
      });
      if (!alive()) {
        histogram?.dispose();
        return null;
      }
      if (histogram && isAnimated && originalUrl) {
        stopRun = await startAnimatedGpu(
          originalUrl,
          mimeHint,
          histogram,
          alive,
          fallbackToStatic,
        );
        if (!alive()) {
          stopRun?.();
          histogram?.dispose();
          return null;
        }
        if (stopRun) {
          const activeHistogram = histogram;
          return () => {
            stopRun?.();
            stopRun = null;
            activeHistogram?.dispose();
          };
        }
      }
      if (histogram) {
        let ok = false;
        try {
          ok = await histogram.updateSource(
            image,
            image.naturalWidth,
            image.naturalHeight,
            IMAGE_HISTOGRAM_MAX_EDGE,
          );
        } catch (error) {
          console.warn('WebGPU image histogram failed', error);
        }
        if (!alive()) {
          histogram.dispose();
          return null;
        }
        if (ok) {
          const activeHistogram = histogram;
          return () => activeHistogram.dispose();
        }
        histogram.dispose();
        histogram = null;
      }
    }

    drawStaticCpu();
    return null;
  }

  async function startAnimatedGpu(
    url: string,
    mimeHint: string,
    histogram: GpuHistogram,
    alive: () => boolean,
    onFailure: () => void,
  ): Promise<(() => void) | null> {
    if (typeof ImageDecoder !== 'function') return null;
    let response: Response;
    try {
      response = await fetch(url, { credentials: 'same-origin' });
    } catch {
      return null;
    }
    if (!response.ok) return null;
    let data: ArrayBuffer;
    try {
      data = await response.arrayBuffer();
    } catch {
      return null;
    }
    if (!alive()) return null;
    const type = resolveImageMime(mimeHint, response.headers.get('content-type'), url);
    if (!type) return null;
    try {
      if (!(await ImageDecoder.isTypeSupported(type))) return null;
    } catch {
      return null;
    }

    let decoder: ImageDecoder | null = null;
    try {
      decoder = new ImageDecoder({ data, type });
      await decoder.tracks.ready;
      const track = decoder.tracks.selectedTrack;
      const frameCount = track?.frameCount ?? 0;
      if (!track || frameCount <= 1) {
        decoder.close();
        decoder = null;
        return null;
      }
      const activeDecoder = decoder;
      let stopped = false;
      let timer: number | null = null;
      let frameIndex = 0;
      let inFlight = false;
      let visibilityHandler: (() => void) | null = null;
      let decoderClosed = false;

      const stop = (): void => {
        if (stopped && decoderClosed) return;
        stopped = true;
        if (timer !== null) {
          clearTimeout(timer);
          timer = null;
        }
        if (visibilityHandler) {
          document.removeEventListener('visibilitychange', visibilityHandler);
          visibilityHandler = null;
        }
        if (!decoderClosed) {
          decoderClosed = true;
          try {
            activeDecoder.close();
          } catch {
            // Decoder already closed.
          }
        }
      };

      const fail = (): void => {
        stop();
        onFailure();
      };

      const waitForVisible = (): void => {
        if (stopped || visibilityHandler) return;
        visibilityHandler = () => {
          if (document.visibilityState !== 'visible') return;
          if (visibilityHandler) {
            document.removeEventListener('visibilitychange', visibilityHandler);
            visibilityHandler = null;
          }
          schedule(0);
        };
        document.addEventListener('visibilitychange', visibilityHandler);
      };

      const schedule = (delay: number): void => {
        if (stopped) return;
        if (timer !== null) clearTimeout(timer);
        timer = window.setTimeout(() => {
          timer = null;
          void tick();
        }, delay);
      };

      const tick = async (): Promise<void> => {
        if (stopped || inFlight) return;
        if (document.visibilityState !== 'visible') {
          waitForVisible();
          return;
        }
        inFlight = true;
        const started = performance.now();
        let frame: VideoFrame | null = null;
        try {
          const result = await activeDecoder.decode({ frameIndex });
          if (stopped) {
            result.image.close();
            return;
          }
          frame = result.image;
          const durationMs = Math.max(
            33,
            Math.min(10_000, (frame.duration ?? 40_000) / 1000),
          );
          const ok = await histogram.updateSource(
            frame,
            frame.displayWidth,
            frame.displayHeight,
            VIDEO_HISTOGRAM_MAX_EDGE,
          );
          if (stopped) return;
          if (!ok) throw new Error('animated histogram frame failed');
          frame.close();
          frame = null;
          frameIndex = (frameIndex + 1) % frameCount;
          const elapsed = performance.now() - started;
          schedule(Math.max(0, durationMs - elapsed));
        } catch {
          if (!stopped) fail();
        } finally {
          frame?.close();
          inFlight = false;
        }
      };

      void tick();
      return stop;
    } catch {
      try {
        decoder?.close();
      } catch {
        // Decoder creation failed before it became usable.
      }
      return null;
    }
  }

  async function setupVideo(
    target: HTMLCanvasElement,
    element: HTMLVideoElement,
    alive: () => boolean,
  ): Promise<(() => void) | null> {
    let histogram: GpuHistogram | null = null;
    let gpuRun: (() => void) | null = null;
    let cpuRun: (() => void) | null = null;
    let lostHandled = false;

    const fallbackToCpu = (): void => {
      if (!alive() || lostHandled) return;
      lostHandled = true;
      gpuRun?.();
      gpuRun = null;
      histogram?.dispose();
      histogram = null;
      if (!cpuRun) cpuRun = startVideoCpu(target, element, alive);
    };

    if (webGpuAllowed()) {
      histogram = await GpuHistogram.create({
        onBins: (bins) => {
          if (alive()) drawBins(target, bins);
        },
        onLost: () => fallbackToCpu(),
      });
      if (!alive()) {
        histogram?.dispose();
        return null;
      }
      if (histogram) {
        gpuRun = startVideoGpu(element, histogram, alive, fallbackToCpu);
        if (gpuRun) {
          const activeHistogram = histogram;
          return () => {
            gpuRun?.();
            gpuRun = null;
            cpuRun?.();
            cpuRun = null;
            activeHistogram.dispose();
          };
        }
        histogram.dispose();
        histogram = null;
      }
    }

    cpuRun = startVideoCpu(target, element, alive);
    return () => {
      cpuRun?.();
      cpuRun = null;
    };
  }

  function startVideoGpu(
    element: HTMLVideoElement,
    histogram: GpuHistogram,
    alive: () => boolean,
    onFailure: () => void,
  ): (() => void) | null {
    let stopped = false;
    let videoFrameId: number | null = null;
    let rafId = 0;
    let lastRaf = 0;
    let needsSample = true;
    const supportsVideoFrameCallback = typeof element.requestVideoFrameCallback === 'function';

    const sample = (): void => {
      if (stopped || !alive()) return;
      if (document.visibilityState !== 'visible') return;
      if (element.readyState < 2 || element.videoWidth <= 0) return;
      const result = histogram.updateVideo(element);
      if (result === 'failed') {
        cleanup();
        onFailure();
      }
    };

    const cleanup = (): void => {
      if (stopped) return;
      stopped = true;
      if (videoFrameId !== null && typeof element.cancelVideoFrameCallback === 'function') {
        element.cancelVideoFrameCallback(videoFrameId);
      }
      videoFrameId = null;
      if (rafId) cancelAnimationFrame(rafId);
      rafId = 0;
      element.removeEventListener('play', handlePlay);
      element.removeEventListener('seeked', handleSeeked);
      element.removeEventListener('loadeddata', handleLoaded);
      document.removeEventListener('visibilitychange', handleVisibility);
    };

    const schedule = (): void => {
      if (stopped || !alive()) return;
      if (supportsVideoFrameCallback) {
        if (videoFrameId !== null) return;
        videoFrameId = element.requestVideoFrameCallback(() => {
          videoFrameId = null;
          if (stopped) return;
          if (!element.paused && !element.ended) {
            sample();
            schedule();
          } else if (needsSample) {
            needsSample = false;
            sample();
          }
        });
        return;
      }
      if (rafId) return;
      const loop = (now: number): void => {
        rafId = 0;
        if (stopped) return;
        if (
          !element.paused &&
          !element.ended &&
          document.visibilityState === 'visible' &&
          element.readyState >= 2
        ) {
          if (now - lastRaf >= 1000 / 60) {
            lastRaf = now;
            sample();
          }
        }
        if (!stopped && !element.paused && !element.ended) {
          rafId = requestAnimationFrame(loop);
        }
      };
      rafId = requestAnimationFrame(loop);
    };

    const handlePlay = (): void => {
      needsSample = false;
      schedule();
    };
    const handleSeeked = (): void => {
      needsSample = true;
      sample();
      schedule();
    };
    const handleLoaded = (): void => {
      needsSample = true;
      sample();
    };
    const handleVisibility = (): void => {
      if (document.visibilityState !== 'visible') return;
      if (element.paused) {
        needsSample = true;
        sample();
      } else {
        schedule();
      }
    };

    element.addEventListener('play', handlePlay);
    element.addEventListener('seeked', handleSeeked);
    element.addEventListener('loadeddata', handleLoaded);
    document.addEventListener('visibilitychange', handleVisibility);
    handleLoaded();
    if (!element.paused && !element.ended) schedule();
    return cleanup;
  }

  function startVideoCpu(
    target: HTMLCanvasElement,
    element: HTMLVideoElement,
    alive: () => boolean,
  ): () => void {
    const sample = document.createElement('canvas');
    sample.width = 256;
    sample.height = 144;
    const sampleContext = sample.getContext('2d', { willReadFrequently: true });
    if (!sampleContext) {
      if (alive()) status = 'error';
      return () => undefined;
    }
    let timer: ReturnType<typeof setTimeout> | null = null;
    let stopped = false;
    const tick = (): void => {
      if (stopped) return;
      if (
        document.visibilityState === 'visible' &&
        element.readyState >= 2 &&
        element.videoWidth > 0
      ) {
        try {
          sampleContext.drawImage(element, 0, 0, sample.width, sample.height);
          const pixels = sampleContext.getImageData(0, 0, sample.width, sample.height).data;
          if (alive()) drawBins(target, collectRgbBins(pixels));
        } catch {
          if (alive()) status = 'error';
        }
      }
      timer = setTimeout(tick, VIDEO_SAMPLE_MS);
    };
    tick();
    return () => {
      stopped = true;
      if (timer) clearTimeout(timer);
    };
  }

  function resolveImageMime(
    hint: string,
    headerType: string | null,
    url: string,
  ): string {
    const candidates = [hint, headerType ?? ''];
    for (const candidate of candidates) {
      const value = candidate.split(';', 1)[0]?.trim().toLowerCase() ?? '';
      if (value.startsWith('image/')) return value;
    }
    const lower = url.toLowerCase();
    if (lower.includes('.gif')) return 'image/gif';
    if (lower.includes('.webp')) return 'image/webp';
    if (lower.includes('.png')) return 'image/png';
    if (lower.includes('.avif')) return 'image/avif';
    if (lower.includes('.jpg') || lower.includes('.jpeg')) return 'image/jpeg';
    return '';
  }

  function drawImageCpu(target: HTMLCanvasElement, image: HTMLImageElement): void {
    const sample = document.createElement('canvas');
    const naturalWidth = image.naturalWidth;
    const naturalHeight = image.naturalHeight;
    if (naturalWidth <= 0 || naturalHeight <= 0) {
      status = 'error';
      return;
    }
    const scale = Math.min(1, 256 / naturalWidth, 256 / naturalHeight);
    sample.width = Math.max(1, Math.round(naturalWidth * scale));
    sample.height = Math.max(1, Math.round(naturalHeight * scale));
    const sampleContext = sample.getContext('2d', { willReadFrequently: true });
    if (!sampleContext) {
      status = 'error';
      return;
    }
    sampleContext.drawImage(image, 0, 0, sample.width, sample.height);
    const pixels = sampleContext.getImageData(0, 0, sample.width, sample.height).data;
    drawBins(target, collectRgbBins(pixels));
  }

  function drawBins(target: HTMLCanvasElement, bins: Uint32Array): void {
    let max = 1;
    for (const count of bins) max = Math.max(max, count);
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    target.width = Math.round(WIDTH * dpr);
    target.height = Math.round(HEIGHT * dpr);
    const context = target.getContext('2d');
    if (!context) {
      status = 'error';
      return;
    }
    context.setTransform(dpr, 0, 0, dpr, 0, 0);
    context.clearRect(0, 0, WIDTH, HEIGHT);
    context.fillStyle = 'rgb(15 15 18 / 0.9)';
    context.fillRect(0, 0, WIDTH, HEIGHT);
    context.strokeStyle = 'rgb(255 255 255 / 0.08)';
    context.lineWidth = 1;
    for (let x = 0; x <= WIDTH; x += WIDTH / 4) {
      context.beginPath();
      context.moveTo(x + 0.5, 0);
      context.lineTo(x + 0.5, HEIGHT);
      context.stroke();
    }
    for (let y = 0; y <= HEIGHT; y += HEIGHT / 4) {
      context.beginPath();
      context.moveTo(0, y + 0.5);
      context.lineTo(WIDTH, y + 0.5);
      context.stroke();
    }
    context.globalCompositeOperation = 'screen';
    const baseline = HEIGHT - 1;
    for (const channel of CHANNELS) {
      context.beginPath();
      context.moveTo(0, baseline);
      for (let bin = 0; bin < 256; bin += 1) {
        const value = (bins[channel.offset + bin] ?? 0) / max;
        const x = (bin / 255) * WIDTH;
        const y = baseline - Math.sqrt(value) * (HEIGHT - 10);
        context.lineTo(x, y);
      }
      context.lineTo(WIDTH, baseline);
      context.closePath();
      context.fillStyle = channel.color;
      context.globalAlpha = 0.42;
      context.fill();
    }
    context.globalAlpha = 1;
    context.globalCompositeOperation = 'source-over';
    for (const channel of CHANNELS) {
      context.beginPath();
      for (let bin = 0; bin < 256; bin += 1) {
        const value = (bins[channel.offset + bin] ?? 0) / max;
        const x = (bin / 255) * WIDTH;
        const y = baseline - Math.sqrt(value) * (HEIGHT - 10);
        if (bin === 0) context.moveTo(x, y);
        else context.lineTo(x, y);
      }
      context.globalAlpha = 0.75;
      context.strokeStyle = channel.color;
      context.lineWidth = 1;
      context.stroke();
    }
    context.globalAlpha = 1;
    status = 'ready';
  }
</script>

<div class="histogram" data-fh-component="lightbox-histogram">
  <canvas bind:this={canvas} aria-label={t($language, '直方图')}></canvas>
  {#if status !== 'ready'}
    <p class="state">
      {status === 'error' ? t($language, '无法计算直方图') : t($language, '直方图计算中…')}
    </p>
  {/if}
</div>

<style>
  .histogram {
    position: relative;
    width: 100%;
    height: 142px;
    min-height: 142px;
    flex: 0 0 142px;
    aspect-ratio: 2 / 1;
    overflow: hidden;
    border: 1px solid rgb(255 255 255 / 8%);
    border-radius: 7px;
    background: rgb(10 10 12 / 75%);
  }

  canvas {
    display: block;
    width: 100%;
    height: 100%;
  }

  .state {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    display: grid;
    margin: 0;
    color: rgb(255 255 255 / 36%);
    font-size: var(--fs-11);
    place-items: center;
    pointer-events: none;
  }
</style>
