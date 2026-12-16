import { afterEach, describe, expect, it, vi } from 'vitest';
import { webGpuAllowed } from './device';
import { collectRgbBins } from './histogramMath';
import { GpuHistogram } from './histogram';
import { fitDimensions } from './texture';
import { TileCompositor } from './tiles';

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('fitDimensions', () => {
  it('keeps small images unchanged and scales large dimensions proportionally', () => {
    expect(fitDimensions(640, 480, 2048)).toEqual({ width: 640, height: 480, scale: 1 });
    expect(fitDimensions(8000, 4000, 2048)).toEqual({
      width: 2048,
      height: 1024,
      scale: 2048 / 8000,
    });
    expect(fitDimensions(1, 4000, 1000)).toEqual({ width: 1, height: 1000, scale: 0.25 });
  });
});

describe('collectRgbBins', () => {
  it('bins opaque pixels and skips alpha below 16', () => {
    const bins = collectRgbBins(
      new Uint8ClampedArray([
        255, 0, 10, 255,
        10, 255, 20, 16,
        200, 100, 50, 15,
      ]),
    );
    expect(bins[255]).toBe(1);
    expect(bins[256]).toBe(1);
    expect(bins[512 + 10]).toBe(1);
    expect(bins[512 + 20]).toBe(1);
    expect(bins[200]).toBe(0);
    expect(bins.reduce((sum, value) => sum + value, 0)).toBe(6);
  });
});

describe('WebGPU capability gating', () => {
  it('returns false without navigator.gpu', () => {
    vi.stubGlobal('navigator', {});
    expect(webGpuAllowed()).toBe(false);
  });

  it('honors the ?gpu=0/1 debug switch and the localStorage switch', () => {
    vi.stubGlobal('navigator', { gpu: {} });
    vi.stubGlobal('window', { location: { search: '?gpu=0' } });
    expect(webGpuAllowed()).toBe(false);
    vi.stubGlobal('window', { location: { search: '?gpu=1' } });
    expect(webGpuAllowed()).toBe(true);
    vi.stubGlobal('window', { location: { search: '' } });
    vi.stubGlobal('localStorage', {
      getItem: (key: string) => (key === 'filehub.webgpu' ? '0' : null),
    });
    expect(webGpuAllowed()).toBe(false);
  });

  it('returns null GPU helpers when WebGPU is unavailable', async () => {
    vi.stubGlobal('navigator', {});
    expect(await GpuHistogram.create({ onBins: () => undefined })).toBeNull();
    expect(
      await TileCompositor.create({} as HTMLCanvasElement, { urlFor: () => '' }),
    ).toBeNull();
  });
});
