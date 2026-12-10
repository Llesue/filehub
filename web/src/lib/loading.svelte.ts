import { SvelteMap } from 'svelte/reactivity';

export type LoadPhase = 'idle' | 'loading' | 'success' | 'error';

export function createDelayedLoading(delay = 150) {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let visible = $state(false);

  const stop = (): void => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    visible = false;
  };

  const start = (): void => {
    stop();
    timer = setTimeout(() => {
      timer = null;
      visible = true;
    }, delay);
  };

  return {
    get visible() {
      return visible;
    },
    start,
    stop,
  };
}

/**
 * Tracks several independent image requests for the lightbox status mark.
 * A request only shows the spinner after `delay`; a fast request produces no
 * visual at all. Once shown, a successful settle turns into a short check
 * before the mark disappears.
 */
export function createLoadTracker(delay = 150, successMs = 700) {
  let phase = $state<LoadPhase>('idle');
  let shown = $state(false);
  let pending = new SvelteMap<string, number>();
  let nextToken = 0;
  let delayTimer: ReturnType<typeof setTimeout> | null = null;
  let successTimer: ReturnType<typeof setTimeout> | null = null;

  function clearDelay(): void {
    if (delayTimer) {
      clearTimeout(delayTimer);
      delayTimer = null;
    }
  }

  function clearSuccess(): void {
    if (successTimer) {
      clearTimeout(successTimer);
      successTimer = null;
    }
  }

  function armDelay(): void {
    if (delayTimer || successTimer) return;
    delayTimer = setTimeout(() => {
      delayTimer = null;
      if (phase === 'loading') shown = true;
    }, delay);
  }

  function begin(key: string): number {
    clearSuccess();
    const token = ++nextToken;
    if (pending.size === 0) shown = false;
    pending.set(key, token);
    phase = 'loading';
    if (!shown) armDelay();
    return token;
  }

  function settle(key: string, token: number, ok: boolean): void {
    if (pending.get(key) !== token) return;
    pending.delete(key);
    if (pending.size > 0) return;
    clearDelay();
    if (!ok) {
      phase = 'error';
      shown = false;
      return;
    }
    if (!shown) {
      phase = 'idle';
      return;
    }
    phase = 'success';
    successTimer = setTimeout(() => {
      successTimer = null;
      phase = 'idle';
      shown = false;
    }, successMs);
  }

  function fail(key: string, token: number): void {
    settle(key, token, false);
  }

  function cancel(key: string, token: number): void {
    if (pending.get(key) !== token) return;
    pending.delete(key);
    if (pending.size > 0) return;
    clearDelay();
    phase = 'idle';
    shown = false;
  }

  function reset(): void {
    pending = new SvelteMap<string, number>();
    clearDelay();
    clearSuccess();
    phase = 'idle';
    shown = false;
  }

  return {
    get phase() {
      return phase;
    },
    get visible() {
      return phase === 'loading' && shown;
    },
    get success() {
      return phase === 'success';
    },
    get error() {
      return phase === 'error';
    },
    begin,
    settle,
    fail,
    cancel,
    reset,
  };
}
