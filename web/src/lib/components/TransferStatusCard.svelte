<script lang="ts">
  import Icon from './Icon.svelte';
  import FileTypeIcon from './FileTypeIcon.svelte';
  import { language, t } from '../i18n';
  import { uploadManager, type UploadItem } from '../uploads.svelte';
  import { progress, type TransferPhase, type TransportKind } from '../progress';
  import { isScrolledToBottom } from '../transferScroll';

  let items = $derived(uploadManager.items);
  let singleVisible = $derived($progress.visible);
  let batchVisible = $derived(items.length > 0);
  let paused = $derived(items.filter((item) => item.status === 'paused').length);
  let active = $derived(items.filter((item) => item.status === 'uploading').length);
  let queued = $derived(items.filter((item) => item.status === 'queued').length);

  let batchTotal = $derived(items.reduce((sum, item) => sum + item.size, 0));
  let batchDone = $derived(
    items.reduce((sum, item) => sum + item.receivedBytes + item.currentBytes, 0),
  );
  let batchPercent = $derived(percentOf(batchDone, batchTotal, items.length > 0));
  let singlePercent = $derived(
    percentOf($progress.bytesDone, $progress.bytesTotal, $progress.total > 0 && $progress.current >= 0),
  );
  let singleHasBytes = $derived($progress.bytesTotal > 0);
  let singleEta = $derived(
    $progress.bytesPerSecond > 0 && $progress.bytesTotal > $progress.bytesDone
      ? ($progress.bytesTotal - $progress.bytesDone) / $progress.bytesPerSecond
      : null,
  );

  let fileListEl = $state<HTMLUListElement | null>(null);
  let followFiles = $state(true);
  let activeFileKey = $derived.by(() => {
    const files = $progress.files;
    const last = files[files.length - 1];
    return last ? `${last.path}\u0000${last.name}` : '';
  });

  $effect(() => {
    const list = fileListEl;
    if (!list) {
      followFiles = true;
      return;
    }
    if (!activeFileKey || !followFiles) return;
    list.scrollTop = list.scrollHeight;
  });

  function handleFileListScroll(event: Event): void {
    const target = event.currentTarget;
    if (!(target instanceof HTMLElement)) return;
    followFiles = isScrolledToBottom({
      scrollHeight: target.scrollHeight,
      scrollTop: target.scrollTop,
      clientHeight: target.clientHeight,
    });
  }

  let speeds = $state<Record<string, number>>({});
  // Sampling cache is intentionally non-reactive; the effect publishes rates.
  // eslint-disable-next-line svelte/prefer-svelte-reactivity
  const speedSamples = new Map<string, { bytes: number; at: number; speed: number }>();

  $effect(() => {
    const now = performance.now();
    const next: Record<string, number> = {};
    for (const item of items) {
      if (item.status !== 'uploading') continue;
      const bytes = item.receivedBytes + item.currentBytes;
      const previous = speedSamples.get(item.id);
      if (!previous) {
        speedSamples.set(item.id, { bytes, at: now, speed: 0 });
        continue;
      }
      const elapsed = (now - previous.at) / 1000;
      if (elapsed < 0.4) {
        if (previous.speed > 0) next[item.id] = previous.speed;
        continue;
      }
      const instant = bytes >= previous.bytes ? (bytes - previous.bytes) / elapsed : 0;
      const smoothed =
        previous.speed > 0 ? previous.speed * 0.65 + instant * 0.35 : instant;
      speedSamples.set(item.id, { bytes, at: now, speed: smoothed });
      next[item.id] = smoothed;
    }
    for (const id of speedSamples.keys()) {
      if (!items.some((item) => item.id === id)) speedSamples.delete(id);
    }
    speeds = next;
  });

  function percentOf(done: number, total: number, fallback: boolean): number {
    if (total > 0) return Math.min(100, Math.max(0, Math.round((done / total) * 100)));
    return fallback ? 0 : 0;
  }

  function formatBytes(bytes: number): string {
    if (bytes >= 1024 ** 4) return `${(bytes / 1024 ** 4).toFixed(1)} TB`;
    if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
    if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${Math.max(0, Math.round(bytes))} B`;
  }

  function formatRate(bytes: number): string {
    if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} GB/s`;
    if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB/s`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB/s`;
    return `${Math.max(0, bytes).toFixed(0)} B/s`;
  }

  function formatEta(seconds: number): string {
    if (seconds < 1) return '<1s';
    if (seconds < 60) return `${Math.round(seconds)}s`;
    const minutes = Math.floor(seconds / 60);
    const rest = Math.round(seconds % 60);
    return `${minutes}m ${rest}s`;
  }

  function transportLabel(
    transport: TransportKind | null,
    phase: TransferPhase,
  ): string {
    if (transport === 'local') return t($language, '本地传输');
    if (transport === null) {
      if (phase === 'probe') return t($language, '选择传输路径');
      if (phase === 'fallback') return t($language, '已切换路径');
      return '';
    }
    const name = transport === 'webrtc' ? 'WebRTC' : 'HTTP';
    if (phase === 'probe') return t($language, '{transport} 测速', { transport: name });
    if (phase === 'connect') return t($language, '{transport} 连接', { transport: name });
    if (phase === 'selected' || phase === 'transfer') {
      return t($language, '已选用 {transport}', { transport: name });
    }
    if (phase === 'done') return t($language, '{transport} 完成', { transport: name });
    if (phase === 'error') return t($language, '{transport} 失败', { transport: name });
    return name;
  }

  function fallbackLabel(reason: string): string {
    if (reason.includes('too_slow') || reason.includes('not_faster') || reason.includes('relay_faster')) {
      return t($language, 'WebRTC 慢于 HTTP，已切换 HTTP');
    }
    if (reason.includes('probe_failed')) {
      return t($language, 'WebRTC 测速失败，已切换 HTTP');
    }
    if (reason.includes('connect_failed')) {
      return t($language, 'WebRTC 连接失败，已切换 HTTP');
    }
    if (reason.includes('http_failed')) {
      return t($language, 'HTTP 传输中断，正在重试');
    }
    if (reason.includes('http_fallback') || reason.includes('midstream') || reason.includes('stalled')) {
      return t($language, 'WebRTC 中断，已切换 HTTP');
    }
    return t($language, 'WebRTC 失败，已切换 HTTP');
  }

  function singleStatusText(): string {
    if ($progress.status === 'done') return t($language, '完成');
    if ($progress.status === 'error') return t($language, '失败');
    return `${singlePercent}%`;
  }

  function itemPercentage(item: UploadItem): number {
    if (item.size === 0) return item.status === 'queued' || item.status === 'error' ? 0 : 100;
    return Math.min(100, Math.round(((item.receivedBytes + item.currentBytes) / item.size) * 100));
  }

  function filePercent(file: { bytesDone: number; bytesTotal: number; status: string }): number {
    if (file.bytesTotal > 0) {
      return Math.min(100, Math.round((file.bytesDone / file.bytesTotal) * 100));
    }
    return file.status === 'done' ? 100 : 0;
  }

  function fileStatus(file: { bytesDone: number; bytesTotal: number; status: string }): string {
    if (file.status === 'done') return t($language, '完成');
    if (file.status === 'failed') return t($language, '失败');
    if (file.status === 'running') {
      return `${filePercent(file)}% · ${formatBytes(file.bytesDone)} / ${formatBytes(file.bytesTotal)}`;
    }
    return t($language, '等待中');
  }

  function itemStatus(item: UploadItem): string {
    if (item.status === 'queued') return t($language, '排队');
    if (item.status === 'paused') return t($language, '暂停');
    if (item.status === 'error') return t($language, '失败');
    const rate = speeds[item.id];
    return `${itemPercentage(item)}%${rate && rate > 0 ? ` · ${formatRate(rate)}` : ''}`;
  }

  function pauseLabel(item: UploadItem): string {
    return item.status === 'uploading' || item.status === 'queued'
      ? t($language, '暂停')
      : t($language, '继续');
  }

  function anyActive(): boolean {
    return paused > 0 || active > 0 || queued > 0;
  }
</script>

{#if singleVisible || batchVisible}
  <aside class="transfer-card" aria-live="polite">
    {#if singleVisible}
      <section class={`transfer-single ${$progress.status}`}>
        <header class="transfer-head">
          <strong>{$progress.title}</strong>
          <span class="transfer-pct">{singleStatusText()}</span>
        </header>
        {#if $progress.detail}
          <p class="transfer-file" title={$progress.detail}>{$progress.detail}</p>
        {/if}
        <div class="transfer-meta">
          {#if singleHasBytes}
            <span>{formatBytes($progress.bytesDone)} / {formatBytes($progress.bytesTotal)}</span>
          {:else if $progress.total > 0}
            <span>{$progress.current} / {$progress.total}</span>
          {:else}
            <span>{t($language, '处理中')}</span>
          {/if}
          {#if $progress.status === 'running' && $progress.bytesPerSecond > 0}
            <span class="transfer-rate">{formatRate($progress.bytesPerSecond)}</span>
          {/if}
          {#if $progress.status === 'running' && singleEta !== null}
            <span class="transfer-eta">{t($language, '约 {seconds}', { seconds: formatEta(singleEta) })}</span>
          {/if}
        </div>
        {#if $progress.transport || $progress.phase !== 'transfer'}
          <p class="transfer-transport">
            <span class:webrtc={$progress.transport === 'webrtc'}>{transportLabel($progress.transport, $progress.phase)}</span>
            {#if $progress.status === 'running' && $progress.phase === 'selected'}
              · {t($language, '传输中')}
            {/if}
            {#if $progress.phase === 'fallback'}
              <span class="transfer-fallback">· {fallbackLabel($progress.fallbackReason)}</span>
            {/if}
          </p>
        {/if}
        <div class="transfer-track" role="progressbar" aria-valuenow={singlePercent} aria-valuemin="0" aria-valuemax="100">
          <div class="transfer-fill" style={`width:${singlePercent}%`}></div>
        </div>
        {#if $progress.files.length > 1}
          <ul
            class="transfer-list file-list"
            bind:this={fileListEl}
            onscroll={handleFileListScroll}
          >
            {#each $progress.files as file (file.path + file.name)}
              <li class={`transfer-row file-row ${file.status}`} title={file.path}>
                <span class="transfer-name">{file.name}</span>
                <span class="transfer-row-track" aria-hidden="true">
                  <span class="transfer-row-fill" style={`width:${filePercent(file)}%`}></span>
                </span>
                <span class="transfer-row-status">{fileStatus(file)}</span>
              </li>
            {/each}
          </ul>
        {/if}
        {#if $progress.status === 'running' && $progress.onCancel}
          <div class="transfer-actions">
            <button type="button" onclick={() => $progress.onCancel?.()}>{t($language, '取消')}</button>
          </div>
        {/if}
      </section>
    {/if}

    {#if batchVisible}
      <section class="transfer-batch">
        <header class="transfer-head">
          <div class="transfer-summary">
            <strong>{t($language, '上传文件')}</strong>
            <span>
              {batchPercent}% · {formatBytes(batchDone)} / {formatBytes(batchTotal)}
              · {active > 0
                ? t($language, '{count} 个正在上传', { count: active })
                : t($language, '{count} 个排队', { count: queued })}
            </span>
          </div>
          <div class="transfer-actions">
            {#if anyActive()}
              <button
                type="button"
                onclick={() => (paused > 0 ? uploadManager.resumeAll() : uploadManager.pauseAll())}
              >
                {paused > 0 ? t($language, '全部继续') : t($language, '全部暂停')}
              </button>
            {/if}
            <button type="button" class="danger" onclick={() => uploadManager.cancelAll()}>
              {t($language, '全部取消')}
            </button>
          </div>
        </header>
        <p class="transfer-transport">
          <span>HTTP</span>
          · {active > 0 ? t($language, '传输中') : t($language, '等待中')}
        </p>
        <div class="transfer-track" role="progressbar" aria-valuenow={batchPercent} aria-valuemin="0" aria-valuemax="100">
          <div class="transfer-fill" style={`width:${batchPercent}%`}></div>
        </div>
        <ul class="transfer-list">
          {#each items as item (item.id)}
            <li class={`transfer-row ${item.status}`} title={item.error || item.name}>
              {#if item.preview}
                <span class="transfer-thumb" aria-hidden="true">
                  <span
                    class="transfer-thumb-bg"
                    style={`background-image:url("${item.preview.placeholder}")`}
                  ></span>
                  <img src={item.preview.thumbnail} alt="" loading="lazy" decoding="async" />
                </span>
              {:else}
                <span class="transfer-thumb fallback" aria-hidden="true">
                  <FileTypeIcon name={item.name} size={18} />
                </span>
              {/if}
              <span class="transfer-name">{item.name}</span>
              <span class="transfer-row-track" aria-hidden="true">
                <span class="transfer-row-fill" style={`width:${itemPercentage(item)}%`}></span>
              </span>
              <span class="transfer-row-status">{itemStatus(item)}</span>
              <span class="transfer-row-actions">
                {#if item.status === 'error'}
                  <button type="button" onclick={() => uploadManager.retry(item.id)}>
                    {t($language, '重试')}
                  </button>
                {:else}
                  <button
                    type="button"
                    class="icon"
                    aria-label={pauseLabel(item)}
                    title={pauseLabel(item)}
                    onclick={() =>
                      item.status === 'paused'
                        ? uploadManager.resume(item.id)
                        : uploadManager.pause(item.id)}
                  >
                    <Icon name={item.status === 'paused' ? 'play' : 'pause'} size={13} />
                  </button>
                {/if}
                <button
                  type="button"
                  class="icon"
                  aria-label={t($language, '取消')}
                  title={t($language, '取消')}
                  onclick={() => uploadManager.cancel(item.id)}
                >
                  <Icon name="close" size={13} />
                </button>
              </span>
            </li>
          {/each}
        </ul>
      </section>
    {/if}
  </aside>
{/if}

<style>
  .transfer-card {
    position: fixed;
    right: 20px;
    bottom: calc(20px + env(safe-area-inset-bottom, 0px));
    z-index: 86;
    display: grid;
    width: min(460px, calc(100vw - 32px));
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    box-shadow: var(--shadow-2);
  }

  .transfer-single,
  .transfer-batch {
    display: grid;
    gap: 6px;
    padding: 10px 12px;
  }

  .transfer-single + .transfer-batch {
    border-top: 1px solid var(--border);
  }

  .transfer-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 6px 10px;
  }

  .transfer-summary {
    display: flex;
    flex-wrap: wrap;
    min-width: 0;
    align-items: baseline;
    gap: 2px 8px;
  }

  .transfer-head strong {
    font-size: var(--fs-13);
  }

  .transfer-summary span,
  .transfer-pct {
    color: var(--text-2);
    font-size: var(--fs-11);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }

  .transfer-file {
    overflow: hidden;
    margin: 0;
    color: var(--text);
    font-size: var(--fs-12);
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .transfer-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 10px;
    color: var(--text-2);
    font-size: var(--fs-11);
    font-variant-numeric: tabular-nums;
  }

  .transfer-transport {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-11);
    font-variant-numeric: tabular-nums;
  }

  .transfer-transport .webrtc {
    color: var(--accent);
  }

  .transfer-fallback {
    color: var(--warning);
  }

  .transfer-track,
  .transfer-row-track {
    height: 7px;
    overflow: hidden;
    border-radius: 99px;
    background: var(--border);
  }

  .transfer-row-track {
    height: 6px;
  }

  .transfer-fill,
  .transfer-row-fill {
    display: block;
    height: 100%;
    border-radius: 99px;
    background: var(--accent);
    transition: width var(--motion-base) var(--ease);
  }

  .transfer-single.error .transfer-fill,
  .transfer-row.error .transfer-row-fill {
    background: var(--danger);
  }

  .transfer-row.paused .transfer-row-fill {
    background: var(--warning);
  }

  .transfer-row.queued .transfer-row-fill {
    background: var(--text-2);
  }

  .transfer-actions {
    display: flex;
    flex: none;
    gap: 4px;
  }

  .transfer-actions button,
  .transfer-row-actions button {
    padding: 2px 6px;
    border: 0;
    background: none;
    color: var(--text-2);
    font-size: var(--fs-11);
    cursor: pointer;
  }

  .transfer-actions button:hover,
  .transfer-row-actions button:hover {
    color: var(--text);
  }

  .transfer-actions .danger:hover {
    color: var(--danger);
  }

  .transfer-list {
    display: grid;
    max-height: 240px;
    margin: 0;
    padding: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
    list-style: none;
  }

  .transfer-row {
    display: grid;
    min-height: 44px;
    align-items: center;
    grid-template-columns: 38px minmax(0, 1fr) minmax(64px, 1.1fr) 8em 72px;
    gap: 8px;
    border-top: 1px solid var(--border);
  }

  .file-row {
    grid-template-columns: minmax(0, 1fr) minmax(64px, 1.1fr) 9em;
  }

  .transfer-thumb {
    position: relative;
    display: block;
    width: 36px;
    height: 36px;
    overflow: hidden;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface-2);
  }

  .transfer-thumb.fallback {
    display: grid;
    place-items: center;
  }

  .transfer-thumb-bg {
    position: absolute;
    top: -8px;
    right: -8px;
    bottom: -8px;
    left: -8px;
    inset: -8px;
    background-position: center;
    background-size: cover;
    filter: blur(6px);
    opacity: 0.8;
  }

  .transfer-thumb img {
    position: relative;
    display: block;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  .file-list {
    max-height: 180px;
  }

  .file-row.failed .transfer-row-fill {
    background: var(--danger);
  }

  .transfer-row:first-child {
    border-top: 0;
  }

  .transfer-name {
    overflow: hidden;
    color: var(--text);
    font-size: var(--fs-12);
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .transfer-row-status {
    overflow: hidden;
    color: var(--text-2);
    font-size: var(--fs-11);
    font-variant-numeric: tabular-nums;
    text-align: right;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .transfer-row.error .transfer-row-status {
    color: var(--danger);
  }

  .transfer-row-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 2px;
    min-width: 0;
  }

  .transfer-row-actions .icon {
    display: grid;
    width: 22px;
    height: 22px;
    place-items: center;
    padding: 0;
    border-radius: var(--radius-sm);
  }

  .transfer-row-actions .icon:hover {
    background: var(--hover);
  }

  @media (max-width: 560px) {
    .transfer-card {
      right: 8px;
      bottom: calc(8px + env(safe-area-inset-bottom, 0px));
      width: calc(100vw - 16px);
    }

    .transfer-row {
      grid-template-columns: 34px minmax(0, 1fr) 72px 64px;
    }

    .transfer-thumb {
      width: 32px;
      height: 32px;
    }

    .transfer-row-track {
      display: none;
    }
  }
</style>
