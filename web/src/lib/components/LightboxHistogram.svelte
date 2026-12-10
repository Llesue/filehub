<script lang="ts">
  import { onDestroy } from 'svelte';
  import { language, t } from '../i18n';

  let { src, video = null }: { src: string; video?: HTMLVideoElement | null } = $props();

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
    if (!target) return;
    const current = ++token;
    status = 'loading';

    if (element) {
      const sample = document.createElement('canvas');
      sample.width = 256;
      sample.height = 144;
      const sampleContext = sample.getContext('2d', { willReadFrequently: true });
      if (!sampleContext) {
        status = 'error';
        return;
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
            drawBins(collectBins(pixels));
            if (current === token) status = 'ready';
          } catch {
            if (current === token) status = 'error';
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

    if (!url) {
      status = 'loading';
      return;
    }
    const loaded = new Image();
    loaded.decoding = 'async';
    loaded.onload = () => {
      if (current !== token) return;
      drawImage(loaded);
    };
    loaded.onerror = () => {
      if (current === token) status = 'error';
    };
    loaded.src = url;
    return () => {
      token += 1;
    };
  });

  onDestroy(() => {
    token += 1;
  });

  function collectBins(pixels: Uint8ClampedArray): Uint32Array {
    const bins = new Uint32Array(768);
    for (let index = 0; index < pixels.length; index += 4) {
      if ((pixels[index + 3] ?? 0) < 16) continue;
      const red = pixels[index] ?? 0;
      const green = pixels[index + 1] ?? 0;
      const blue = pixels[index + 2] ?? 0;
      bins[red] = (bins[red] ?? 0) + 1;
      bins[256 + green] = (bins[256 + green] ?? 0) + 1;
      bins[512 + blue] = (bins[512 + blue] ?? 0) + 1;
    }
    return bins;
  }

  function drawImage(image: HTMLImageElement): void {
    const target = canvas;
    if (!target) return;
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
    drawBins(collectBins(pixels));
    status = 'ready';
  }

  function drawBins(bins: Uint32Array): void {
    const target = canvas;
    if (!target) return;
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
    inset: 0;
    display: grid;
    margin: 0;
    color: rgb(255 255 255 / 36%);
    font-size: var(--fs-11);
    place-items: center;
    pointer-events: none;
  }
</style>
