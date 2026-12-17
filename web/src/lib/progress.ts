import { get, writable } from 'svelte/store';
import { language, t } from './i18n';

export type ProgressStatus = 'running' | 'done' | 'error';

export interface ProgressFile {
  name: string;
  path: string;
  bytesDone: number;
  bytesTotal: number;
  status: string;
}
export type TransportKind = 'local' | 'http' | 'webrtc';
export type TransferPhase =
  | 'probe'
  | 'connect'
  | 'selected'
  | 'transfer'
  | 'fallback'
  | 'done'
  | 'error';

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
  transport: TransportKind | null;
  phase: TransferPhase;
  fallbackReason: string;
  files: ProgressFile[];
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
  transport: null,
  phase: 'transfer',
  fallbackReason: '',
  files: [],
};

export const progress = writable<ProgressState>(initial);

let resetTimer: ReturnType<typeof setTimeout> | null = null;

function clearResetTimer(): void {
  if (resetTimer !== null) {
    clearTimeout(resetTimer);
    resetTimer = null;
  }
}

function scheduleReset(delayMs: number): void {
  clearResetTimer();
  resetTimer = setTimeout(() => {
    resetTimer = null;
    progress.set(initial);
  }, delayMs);
}

export function startProgress(
  title: string,
  total = 0,
  detail = '',
  transport: TransportKind | null = null,
  phase: TransferPhase = 'transfer',
): void {
  clearResetTimer();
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
    transport,
    phase,
    fallbackReason: '',
    files: [],
  });
}

export function setProgressCancel(onCancel: (() => void) | null): void {
  progress.update((value) => ({ ...value, onCancel }));
}

export function setProgressTransport(
  transport: TransportKind | null,
  phase: TransferPhase,
  fallbackReason = '',
): void {
  progress.update((value) => ({
    ...value,
    transport,
    phase,
    fallbackReason: phase === 'fallback' ? fallbackReason : '',
  }));
}

export function setProgressFiles(files: ProgressFile[]): void {
  progress.update((value) => ({ ...value, files }));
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
      if (sampleAt === 0 || bytesDone < sampleBytes) {
        // Start (or restart) the baseline instead of treating a rewind as a
        // zero-byte sample.
        sampleBytes = bytesDone;
        sampleAt = now;
        bytesPerSecond = 0;
      } else if (bytesDone > sampleBytes && now > sampleAt + 200) {
        // Only sample when bytes actually advanced. Unchanged polls must keep
        // the previous rate and baseline; otherwise a coarse backend report
        // (e.g. every 4 MiB) decays to zero between jumps and spikes when the
        // next jump arrives.
        const instant = (bytesDone - sampleBytes) / ((now - sampleAt) / 1000);
        bytesPerSecond =
          bytesPerSecond > 0 ? bytesPerSecond * 0.65 + instant * 0.35 : instant;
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
  progress.update((value) => ({
    ...value,
    current: value.total,
    bytesDone: value.bytesTotal > 0 ? value.bytesTotal : value.bytesDone,
    detail,
    status: 'done',
    phase: 'done',
  }));
  scheduleReset(1800);
}

export function failProgress(detail: string): void {
  progress.update((value) => ({ ...value, detail, status: 'error', phase: 'error' }));
  scheduleReset(4000);
}

export function hideProgress(): void {
  clearResetTimer();
  progress.set(initial);
}
