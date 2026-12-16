/** Shared RGB histogram binning (768 bins: R, G, B). */
export const HISTOGRAM_BIN_COUNT = 768;

/**
 * Count non-transparent pixels (alpha >= 16) into 768 32-bit bins.
 * Mirrors the GPU compute shader and the original CPU histogram path.
 */
export function collectRgbBins(pixels: ArrayLike<number>): Uint32Array {
  const bins = new Uint32Array(HISTOGRAM_BIN_COUNT);
  for (let index = 0; index + 3 < pixels.length; index += 4) {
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
