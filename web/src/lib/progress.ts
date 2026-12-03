import { get, writable } from 'svelte/store';
import { language, t } from './i18n';

export type ProgressStatus = 'running' | 'done' | 'error';

export interface ProgressState {
  visible: boolean;
  title: string;
  detail: string;
  current: number;
  total: number;
  status: ProgressStatus;
  onCancel?: (() => void) | null;
  bytesDone: number;
  bytesTotal: number;
  bytesPerSecond: number;
  sampleBytes: number;
  sampleAt: number;
}

const initial: ProgressState = {
  visible: false,
  title: '',
  detail: '',
  current: 0,
  total: 0,
  status: 'running',
  onCancel: null,
  bytesDone: 0,
  bytesTotal: 0,
  bytesPerSecond: 0,
  sampleBytes: 0,
  sampleAt: 0,
};

export const progress = writable<ProgressState>(initial);

export function startProgress(title: string, total = 0, detail = ''): void {
  progress.set({
    visible: true,
    title,
    detail,
    current: 0,
    total,
    status: 'running',
    onCancel: null,
    bytesDone: 0,
    bytesTotal: 0,
    bytesPerSecond: 0,
    sampleBytes: 0,
    sampleAt: 0,
  });
}

export function setProgressCancel(onCancel: (() => void) | null): void {
  progress.update((value) => ({ ...value, onCancel }));
}

export function updateProgress(
  current: number,
  detail = '',
  total?: number,
  bytesDone?: number,
  bytesTotal?: number,
): void {
  progress.update((value) => {
    const now = Date.now();
    let bytesPerSecond = value.bytesPerSecond;
    let sampleBytes = value.sampleBytes;
    let sampleAt = value.sampleAt;
    if (bytesDone !== undefined) {
      if (sampleAt > 0 && now > sampleAt + 200 && bytesDone >= sampleBytes) {
        const instant = (bytesDone - sampleBytes) / ((now - sampleAt) / 1000);
        bytesPerSecond =
          bytesPerSecond > 0 ? bytesPerSecond * 0.65 + instant * 0.35 : instant;
        sampleBytes = bytesDone;
        sampleAt = now;
      } else if (sampleAt === 0) {
        sampleBytes = bytesDone;
        sampleAt = now;
      }
    }
    return {
      ...value,
      current,
      detail,
      total: total ?? value.total,
      bytesDone: bytesDone ?? value.bytesDone,
      bytesTotal: bytesTotal ?? value.bytesTotal,
      bytesPerSecond,
      sampleBytes,
      sampleAt,
    };
  });
}

export function finishProgress(detail = t(get(language), '完成')): void {
  progress.update((value) => ({ ...value, current: value.total, detail, status: 'done' }));
  setTimeout(() => progress.set(initial), 1800);
}

export function failProgress(detail: string): void {
  progress.update((value) => ({ ...value, detail, status: 'error' }));
  setTimeout(() => progress.set(initial), 4000);
}

export function hideProgress(): void {
  progress.set(initial);
}
