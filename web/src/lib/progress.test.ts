import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { hideProgress, progress, startProgress, updateProgress } from './progress';

const MiB = 1024 * 1024;

describe('progress speed sampling', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-17T00:00:00Z'));
    hideProgress();
    startProgress('copy', 1, 'movie.mp4', 'http', 'transfer');
  });

  afterEach(() => {
    hideProgress();
    vi.useRealTimers();
  });

  it('keeps the rate stable while polling with unchanged bytes', () => {
    updateProgress(0, '', 1, 0, 100 * MiB);
    vi.advanceTimersByTime(500);
    updateProgress(0, '', 1, MiB, 100 * MiB);
    const first = get(progress).bytesPerSecond;
    expect(first).toBeCloseTo(MiB / 0.5, 1);

    for (let tick = 0; tick < 20; tick += 1) {
      vi.advanceTimersByTime(250);
      updateProgress(0, '', 1, MiB, 100 * MiB);
    }
    expect(get(progress).bytesPerSecond).toBe(first);
  });

  it('measures coarse 4 MiB updates over the full interval without spikes', () => {
    updateProgress(0, '', 1, 0, 100 * MiB);
    for (let index = 1; index <= 20; index += 1) {
      for (let poll = 0; poll < 20; poll += 1) {
        vi.advanceTimersByTime(250);
        updateProgress(0, '', 1, (index - 1) * 4 * MiB, 100 * MiB);
      }
      vi.advanceTimersByTime(250);
      updateProgress(0, '', 1, index * 4 * MiB, 100 * MiB);
    }
    const rate = get(progress).bytesPerSecond;
    expect(rate).toBeGreaterThan(0.7 * MiB);
    expect(rate).toBeLessThan(0.9 * MiB);
  });

  it('resets the baseline when progress rewinds', () => {
    updateProgress(0, '', 1, 4 * MiB, 100 * MiB);
    vi.advanceTimersByTime(1000);
    updateProgress(0, '', 1, 8 * MiB, 100 * MiB);
    expect(get(progress).bytesPerSecond).toBeGreaterThan(0);
    updateProgress(0, '', 1, 0, 100 * MiB);
    expect(get(progress).bytesPerSecond).toBe(0);
    expect(get(progress).sampleBytes).toBe(0);
  });
});
