<script lang="ts">
  import { onDestroy, tick } from 'svelte';
  import { api, type Entry } from '../api';
  import { language } from '../i18n';
  import FileTypeIcon from './FileTypeIcon.svelte';

  let {
    root,
    path,
    items,
    index,
    onIndexChange,
    rightInset = 0,
  }: {
    root: number;
    path: string;
    items: Entry[];
    index: number;
    onIndexChange: (index: number) => void;
    rightInset?: number;
  } = $props();

  const SLOT_W = 56;
  const SLOT_GAP = 4;
  const STRIDE = SLOT_W + SLOT_GAP;
  const IDLE_MS = 2500;
  const WINDOW_SETTLE_MS = 90;
  const EDGE_PX = 72;
  const THUMB_WIDTH = 320;
  const THUMB_CONCURRENCY = 3;
  const THUMB_TIMEOUT_MS = 12_000;
  const THUMB_CACHE_LIMIT = 256;
  const id = $props.id();

  let expanded = $state(false);
  let handleEl = $state<HTMLButtonElement | null>(null);
  let panelEl = $state<HTMLDivElement | null>(null);
  let stripEl = $state<HTMLDivElement | null>(null);
  let failures = $state<Record<string, true>>({});
  let thumbCache = $state<Record<string, { src: string; index: number }>>({});
  let thumbLoading: Record<string, true> = {};
  let thumbQueue: Array<{ index: number; entry: Entry; key: string }> = [];
  let thumbActive = 0;
  // eslint-disable-next-line svelte/prefer-svelte-reactivity
  const activeThumbs = new Map<string, () => void>();
  let windowFrom = $state(0);
  let windowTo = $state(-1);
  let hideTimer: ReturnType<typeof setTimeout> | null = null;
  let settleTimer: ReturnType<typeof setTimeout> | null = null;
  let wasOpen = false;

  let visible = $derived(items.length > 1);
  let selected = $derived(Math.max(0, Math.min(index, items.length - 1)));
  let panelId = $derived(`${id}-panel`);

  function clearHideTimer(): void {
    if (hideTimer !== null) {
      clearTimeout(hideTimer);
      hideTimer = null;
    }
  }

  function clearSettleTimer(): void {
    if (settleTimer !== null) {
      clearTimeout(settleTimer);
      settleTimer = null;
    }
  }

  function armHide(): void {
    clearHideTimer();
    if (!expanded) return;
    hideTimer = setTimeout(() => {
      hideTimer = null;
      collapse(true);
    }, IDLE_MS);
  }

  function noteActivity(): void {
    if (expanded) armHide();
  }

  function pauseHide(): void {
    if (expanded) clearHideTimer();
  }

  function cancelThumbs(): void {
    for (const cancel of [...activeThumbs.values()]) cancel();
    activeThumbs.clear();
  }

  function collapse(restoreFocus = false): void {
    const hadFocus = panelEl?.contains(document.activeElement) ?? false;
    expanded = false;
    thumbQueue = [];
    cancelThumbs();
    clearHideTimer();
    clearSettleTimer();
    if (restoreFocus && hadFocus) {
      void tick().then(() => handleEl?.focus({ preventScroll: true }));
    }
  }

  function openPanel(focus: boolean): void {
    if (!visible) return;
    expanded = true;
    armHide();
    if (focus) {
      void tick().then(() => panelEl?.focus({ preventScroll: true }));
    }
  }

  function entryPath(entry: Entry): string {
    return path ? `${path}/${entry.name}` : entry.name;
  }

  function failureKey(entry: Entry): string {
    return `${root}\u0000${path}\u0000${entry.name}\u0000${entry.modified}`;
  }

  function thumbSrc(target: number, entry: Entry): string {
    if (!expanded) return '';
    if (failures[failureKey(entry)]) return '';
    return thumbCache[failureKey(entry)]?.src ?? '';
  }

  function pumpThumbs(): void {
    while (thumbActive < THUMB_CONCURRENCY && thumbQueue.length > 0) {
      const job = thumbQueue.shift();
      if (!job) break;
      startThumb(job.index, job.entry, job.key);
    }
  }

  function startThumb(target: number, entry: Entry, key: string): void {
    if (thumbCache[key] || thumbLoading[key] || failures[key]) return;
    thumbLoading[key] = true;
    thumbActive += 1;
    let settled = false;
    const image = new Image();
    image.decoding = 'async';
    const finish = (ok: boolean, permanent = true): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      activeThumbs.delete(key);
      delete thumbLoading[key];
      thumbActive = Math.max(0, thumbActive - 1);
      if (ok) {
        const next = {
          ...thumbCache,
          [key]: { src: image.src, index: target },
        };
        trimThumbCache(next);
        thumbCache = next;
      } else if (permanent) {
        failures = { ...failures, [key]: true };
      }
      pumpThumbs();
    };
    const timer = setTimeout(() => {
      image.onload = null;
      image.onerror = null;
      image.src = '';
      // A slow decode is not a permanent failure; allow a later refresh to retry.
      finish(false, false);
    }, THUMB_TIMEOUT_MS);
    image.onload = () => finish(true);
    image.onerror = () => finish(false);
    activeThumbs.set(key, () => {
      clearTimeout(timer);
      image.onload = null;
      image.onerror = null;
      image.src = '';
      finish(false, false);
    });
    image.src = api.thumbUrl(root, entryPath(entry), THUMB_WIDTH, undefined, true);
  }

  function trimThumbCache(cache: Record<string, { src: string; index: number }>): void {
    const keys = Object.keys(cache);
    if (keys.length <= THUMB_CACHE_LIMIT) return;
    keys.sort(
      (a, b) =>
        Math.abs((cache[b]?.index ?? 0) - selected) - Math.abs((cache[a]?.index ?? 0) - selected),
    );
    for (const key of keys.slice(0, keys.length - THUMB_CACHE_LIMIT)) delete cache[key];
  }

  function refreshThumbs(): void {
    if (!expanded) return;
    const candidates: Record<number, Entry> = {};
    const add = (target: number): void => {
      const entry = items[target];
      if (!entry) return;
      const key = failureKey(entry);
      if (thumbCache[key] || thumbLoading[key] || failures[key]) return;
      candidates[target] = entry;
    };
    for (let i = windowFrom; i <= windowTo; i += 1) add(i);
    for (let delta = -2; delta <= 2; delta += 1) add(selected + delta);
    thumbQueue = Object.entries(candidates)
      .map(([index, entry]) => ({
        index: Number(index),
        entry,
        key: failureKey(entry),
      }))
      .sort(
        (a, b) => Math.abs(a.index - selected) - Math.abs(b.index - selected) || a.index - b.index,
      );
    pumpThumbs();
  }

  function itemKey(entry: Entry): string {
    return entry.item_id !== undefined ? `id:${entry.item_id}` : `name:${entry.name}`;
  }

  function centerSelected(target: number, smooth: boolean): void {
    const strip = stripEl;
    if (!strip) return;
    const max = Math.max(0, strip.scrollWidth - strip.clientWidth);
    const left = Math.max(0, Math.min(max, target * STRIDE - (strip.clientWidth - SLOT_W) / 2));
    strip.scrollTo({ left, behavior: smooth ? 'smooth' : 'auto' });
  }

  function updateWindow(): void {
    const strip = stripEl;
    if (!expanded || !strip) return;
    const total = items.length;
    if (total === 0) {
      windowFrom = 0;
      windowTo = -1;
      return;
    }
    const width = Math.max(strip.clientWidth, SLOT_W);
    const first = Math.max(0, Math.floor(strip.scrollLeft / STRIDE) - 1);
    const last = Math.min(total - 1, Math.ceil((strip.scrollLeft + width) / STRIDE) + 1);
    windowFrom = first;
    windowTo = last;
    refreshThumbs();
  }

  function scheduleWindowUpdate(): void {
    clearSettleTimer();
    settleTimer = setTimeout(() => {
      settleTimer = null;
      updateWindow();
    }, WINDOW_SETTLE_MS);
  }

  function onScroll(): void {
    if (!expanded) return;
    noteActivity();
    scheduleWindowUpdate();
  }

  function onWheel(event: WheelEvent): void {
    const strip = stripEl;
    if (!expanded || !strip) return;
    const max = strip.scrollWidth - strip.clientWidth;
    if (max <= 0) return;
    const scale =
      event.deltaMode === WheelEvent.DOM_DELTA_LINE
        ? 16
        : event.deltaMode === WheelEvent.DOM_DELTA_PAGE
          ? strip.clientWidth
          : 1;
    const raw = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
    const delta = raw * scale;
    if (delta === 0) return;
    event.preventDefault();
    strip.scrollLeft = Math.max(0, Math.min(max, strip.scrollLeft + delta));
    noteActivity();
    scheduleWindowUpdate();
  }

  function selectThumb(target: number): void {
    if (target < 0 || target >= items.length) return;
    noteActivity();
    if (target !== selected) onIndexChange(target);
  }

  function focusThumb(target: number): void {
    void tick().then(() => {
      stripEl
        ?.querySelector<HTMLButtonElement>(`[data-thumb-index="${target}"]`)
        ?.focus({ preventScroll: true });
    });
  }

  function onThumbError(event: Event, entry: Entry): void {
    const image = event.currentTarget;
    if (image instanceof HTMLImageElement) {
      image.hidden = true;
      image.removeAttribute('src');
    }
    const key = failureKey(entry);
    if (thumbCache[key]) {
      const next = { ...thumbCache };
      delete next[key];
      thumbCache = next;
    }
    if (!failures[key]) failures = { ...failures, [key]: true };
  }

  function onPanelKeydown(event: KeyboardEvent): void {
    if (!expanded || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) {
      return;
    }
    const target = event.target;
    if (
      target instanceof HTMLElement &&
      (target.tagName === 'INPUT' ||
        target.tagName === 'TEXTAREA' ||
        target.tagName === 'SELECT' ||
        target.isContentEditable)
    ) {
      return;
    }
    if (event.key === 'Enter') {
      if (target instanceof HTMLButtonElement) return;
      event.preventDefault();
      event.stopPropagation();
      collapse(true);
      return;
    }
    let next: number;
    switch (event.key) {
      case 'ArrowLeft':
        next = Math.max(0, selected - 1);
        break;
      case 'ArrowRight':
        next = Math.min(items.length - 1, selected + 1);
        break;
      case 'Home':
        next = 0;
        break;
      case 'End':
        next = items.length - 1;
        break;
      default:
        return;
    }
    event.preventDefault();
    event.stopPropagation();
    noteActivity();
    if (next !== selected) {
      onIndexChange(next);
      focusThumb(next);
    }
  }

  function onWindowPointerMove(event: PointerEvent): void {
    if (!visible || event.pointerType !== 'mouse' || event.buttons !== 0) return;
    if (event.clientY < window.innerHeight - EDGE_PX) return;
    if (expanded) noteActivity();
    else openPanel(false);
  }

  $effect(() => {
    if (!visible) {
      expanded = false;
      thumbQueue = [];
      cancelThumbs();
      clearHideTimer();
      clearSettleTimer();
    }
  });

  $effect(() => {
    const isOpen = visible && expanded;
    const target = selected;
    if (!isOpen) {
      wasOpen = false;
      clearHideTimer();
      clearSettleTimer();
      return;
    }
    const firstOpen = !wasOpen;
    wasOpen = true;
    armHide();
    const frame = requestAnimationFrame(() => {
      centerSelected(target, !firstOpen);
      if (firstOpen) updateWindow();
      else scheduleWindowUpdate();
      refreshThumbs();
    });
    return () => cancelAnimationFrame(frame);
  });

  $effect(() => {
    if (!expanded || !stripEl) return;
    let scheduled = 0;
    const scheduleMeasure = () => {
      if (scheduled) cancelAnimationFrame(scheduled);
      scheduled = requestAnimationFrame(() => {
        scheduled = 0;
        centerSelected(selected, false);
        updateWindow();
      });
    };
    if (typeof ResizeObserver === 'undefined') {
      window.addEventListener('resize', scheduleMeasure);
      scheduleMeasure();
      return () => {
        window.removeEventListener('resize', scheduleMeasure);
        if (scheduled) cancelAnimationFrame(scheduled);
      };
    }
    const observer = new ResizeObserver(scheduleMeasure);
    observer.observe(stripEl);
    return () => {
      observer.disconnect();
      if (scheduled) cancelAnimationFrame(scheduled);
    };
  });

  onDestroy(() => {
    clearHideTimer();
    clearSettleTimer();
    thumbQueue = [];
    cancelThumbs();
  });
</script>

<svelte:window onpointermove={onWindowPointerMove} />

{#if visible}
  <div
    class="filmstrip-root"
    style={`right:${rightInset}px`}
    data-fh-component="lightbox-filmstrip"
    data-expanded={expanded}
  >
    <button
      class="handle"
      class:hidden={expanded}
      type="button"
      bind:this={handleEl}
      tabindex={expanded ? -1 : 0}
      aria-label={$language === 'en' ? 'Show thumbnail navigation' : '展开缩略图导航'}
      aria-expanded={expanded}
      aria-controls={panelId}
      onclick={(event) => {
        event.stopPropagation();
        openPanel(true);
      }}
    >
      <span class="handle-line"></span>
    </button>

    <div
      id={panelId}
      class="panel"
      class:open={expanded}
      bind:this={panelEl}
      role="toolbar"
      aria-label={$language === 'en' ? 'Thumbnail navigation' : '缩略图导航'}
      aria-orientation="horizontal"
      tabindex={expanded ? 0 : -1}
      inert={!expanded}
      onkeydown={onPanelKeydown}
      onfocusin={noteActivity}
      onpointerdown={noteActivity}
      onpointermove={noteActivity}
      onpointerenter={(event) => {
        if (event.pointerType === 'mouse') pauseHide();
      }}
      onpointerleave={(event) => {
        if (event.pointerType === 'mouse' && expanded) armHide();
      }}
      onclick={(event) => event.stopPropagation()}
    >
      <div class="strip" bind:this={stripEl} onscroll={onScroll} onwheel={onWheel}>
        {#each items as entry, i (itemKey(entry))}
          {@const src = thumbSrc(i, entry)}
          <button
            type="button"
            class="thumb"
            class:current={i === selected}
            data-thumb-index={i}
            title={entry.name}
            aria-label={entry.name}
            aria-current={i === selected ? 'true' : undefined}
            onclick={() => selectThumb(i)}
          >
            {#if src}
              <img
                {src}
                alt=""
                decoding="async"
                draggable="false"
                onerror={(event) => onThumbError(event, entry)}
              />
            {:else}
              <span class="thumb-fallback">
                <FileTypeIcon name={entry.name} size={18} />
              </span>
            {/if}
          </button>
        {/each}
      </div>
      <span class="counter">{selected + 1} / {items.length}</span>
    </div>
  </div>
{/if}

<style>
  .filmstrip-root {
    position: fixed;
    top: auto;
    right: 0;
    bottom: 0;
    left: 0;
    inset: auto 0 0 0;
    z-index: var(--z-modal-nested);
    height: 0;
    color: var(--lightbox-fg);
    font-family: var(--font-ui);
    font-size: var(--fs-12);
    pointer-events: none;
  }

  .handle {
    position: absolute;
    bottom: env(safe-area-inset-bottom, 0px);
    left: 50%;
    display: flex;
    width: 160px;
    height: 32px;
    align-items: flex-end;
    justify-content: center;
    padding: 0 0 9px;
    border: 0;
    background: transparent;
    color: var(--lightbox-fg);
    cursor: pointer;
    pointer-events: auto;
    transform: translateX(-50%);
    transition:
      opacity var(--motion-fast) var(--ease),
      color var(--motion-fast) var(--ease);
    -webkit-tap-highlight-color: transparent;
  }

  .handle:hover .handle-line,
  .handle:focus-visible .handle-line {
    opacity: 0.7;
  }

  .handle.hidden {
    opacity: 0;
    pointer-events: none;
  }

  .handle-line {
    width: 80px;
    height: 6px;
    border-radius: 999px;
    background: currentColor;
    opacity: 0.35;
    transition: opacity var(--motion-fast) var(--ease);
  }

  .panel {
    position: absolute;
    bottom: calc(12px + env(safe-area-inset-bottom, 0px));
    left: 50%;
    display: flex;
    width: max-content;
    max-width: 70%;
    height: 44px;
    align-items: center;
    padding: 3px;
    border: 0;
    border-radius: 10px;
    background: rgba(17, 20, 24, 0.74);
    background: color-mix(in srgb, var(--terminal-bg) 74%, transparent);
    -webkit-backdrop-filter: blur(18px) saturate(0.9);
    backdrop-filter: blur(18px) saturate(0.9);
    box-shadow:
      inset 0 0 0 1px rgba(255, 255, 255, 0.14),
      var(--shadow-2);
    box-shadow:
      inset 0 0 0 1px color-mix(in srgb, var(--lightbox-fg) 14%, transparent),
      var(--shadow-2);
    opacity: 0;
    overflow: hidden;
    pointer-events: none;
    transform: translate(-50%, calc(100% + 20px));
    transition:
      opacity var(--motion-base) var(--ease),
      transform var(--motion-slow) var(--ease);
    -webkit-backdrop-filter: blur(10px);
    backdrop-filter: blur(10px);
  }

  .panel.open {
    opacity: 1;
    pointer-events: auto;
    transform: translate(-50%, 0);
  }

  .strip {
    display: flex;
    height: 38px;
    flex: 1 1 auto;
    align-items: center;
    gap: 4px;
    min-width: 0;
    overflow-x: auto;
    overflow-y: hidden;
    overscroll-behavior-x: contain;
    scrollbar-width: none;
    touch-action: pan-x;
  }

  .strip::-webkit-scrollbar {
    display: none;
  }

  .thumb {
    position: relative;
    width: 56px;
    height: 38px;
    flex: 0 0 56px;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: rgba(255, 255, 255, 0.05);
    background: color-mix(in srgb, var(--lightbox-fg) 5%, transparent);
    color: var(--lightbox-fg);
    overflow: hidden;
    transition:
      background var(--motion-fast) var(--ease),
      box-shadow var(--motion-fast) var(--ease);
    -webkit-tap-highlight-color: transparent;
  }

  .thumb:hover {
    background: rgba(255, 255, 255, 0.12);
    background: color-mix(in srgb, var(--lightbox-fg) 12%, transparent);
  }

  .thumb.current {
    background: rgba(255, 255, 255, 0.13);
    background: color-mix(in srgb, var(--lightbox-fg) 13%, transparent);
    box-shadow: inset 0 0 0 1.5px rgba(255, 255, 255, 0.82);
    box-shadow: inset 0 0 0 1.5px color-mix(in srgb, var(--lightbox-fg) 82%, transparent);
  }

  .thumb:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }

  .thumb img {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: cover;
    pointer-events: none;
  }

  .thumb-fallback {
    display: flex;
    width: 100%;
    height: 100%;
    align-items: center;
    justify-content: center;
    opacity: 0.9;
  }

  .counter {
    width: 5.5ch;
    flex: 0 0 5.5ch;
    padding: 0 6px 0 4px;
    text-align: center;
    color: rgba(255, 255, 255, 0.62);
    color: color-mix(in srgb, var(--lightbox-fg) 62%, transparent);
    font-size: var(--fs-11);
    font-variant-numeric: tabular-nums;
    user-select: none;
    white-space: nowrap;
  }

  @media (max-width: 640px) {
    .panel {
      max-width: 70%;
    }

    .handle {
      width: 144px;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .handle,
    .handle-line,
    .panel,
    .thumb {
      transition: none;
    }
  }
</style>
