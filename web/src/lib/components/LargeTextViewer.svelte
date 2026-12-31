<script lang="ts">
  import { language, t } from '../i18n';
  import { api } from '../api';

  let {
    rootId,
    path,
    name,
    size,
    encoding = 'utf-8',
    onClose,
  }: {
    rootId: number;
    path: string;
    name: string;
    size: number;
    encoding?: string;
    onClose: () => void;
  } = $props();

  let offset = $state(0);
  let content = $state('');
  let loading = $state(true);
  let error = $state('');
  let eof = $state(false);
  let nextOffset = $state(0);
  let previousOffset = $state<number | null>(null);
  let loadedOffset = $state(0);
  const CHUNK_BYTES = 256 * 1024;

  function decodeChunk(value: string): string {
    try {
      const binary = atob(value);
      const bytes = new Uint8Array(binary.length);
      for (let index = 0; index < binary.length; index += 1) {
        bytes[index] = binary.charCodeAt(index);
      }
      return new TextDecoder(encoding === 'utf-8' ? 'utf-8' : encoding, { fatal: false }).decode(
        bytes,
      );
    } catch {
      return '';
    }
  }

  async function loadChunk(target: number, back: number | null = null): Promise<void> {
    loading = true;
    error = '';
    try {
      const chunk = await api.getFileChunk(rootId, path, target, CHUNK_BYTES, encoding);
      loadedOffset = chunk.offset;
      content = decodeChunk(chunk.base64);
      nextOffset = chunk.next_offset;
      eof = chunk.eof;
      previousOffset = back;
      offset = chunk.offset;
    } catch (caught) {
      error = caught instanceof Error ? caught.message : t($language, '读取文件失败');
      eof = true;
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void loadChunk(0);
  });

  function handleKeydown(event: KeyboardEvent): void {
    if (event.key === 'Escape' && !event.defaultPrevented) {
      event.preventDefault();
      onClose();
    }
  }

  function formatBytes(value: number): string {
    if (value < 1024) return `${value} B`;
    if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KiB`;
    if (value < 1024 * 1024 * 1024) return `${(value / 1024 / 1024).toFixed(1)} MiB`;
    return `${(value / 1024 / 1024 / 1024).toFixed(2)} GiB`;
  }
</script>

<svelte:window onkeydown={handleKeydown} />

<div class="large-text-overlay" role="presentation">
  <div class="large-text-panel" role="dialog" aria-modal="true" aria-labelledby="large-text-title">
    <header class="large-text-header">
      <div class="large-text-title">
        <strong id="large-text-title">{name}</strong>
        <span class="large-text-badge">{t($language, '只读 · 大文件模式')}</span>
        <span class="large-text-meta">{formatBytes(size)} · {encoding}</span>
      </div>
      <div class="large-text-actions">
        <a href={api.downloadUrl(rootId, path)} download>{t($language, '下载文件')}</a>
        <button type="button" class="ghost" onclick={onClose}>{t($language, '关闭')}</button>
      </div>
    </header>
    <div class="large-text-body">
      {#if error}
        <p class="large-text-error" role="alert">{error}</p>
      {:else}
        <pre class="large-text-content">{content}</pre>
        {#if loading}<p class="large-text-status">{t($language, '正在加载…')}</p>{/if}
      {/if}
    </div>
    <footer class="large-text-footer">
      <span>
        {formatBytes(loadedOffset)} / {formatBytes(size)}
      </span>
      <div class="large-text-pager">
        <button
          type="button"
          class="ghost"
          disabled={loading || offset === 0}
          onclick={() => (previousOffset !== null ? void loadChunk(previousOffset) : void loadChunk(0))}
        >{t($language, '上一块')}</button>
        <button
          type="button"
          class="ghost"
          disabled={loading || eof}
          onclick={() => void loadChunk(nextOffset, offset)}
        >{t($language, '下一块')}</button>
      </div>
    </footer>
  </div>
</div>

<style>
  .large-text-overlay {
    position: fixed;
    inset: 0;
    z-index: 90;
    display: grid;
    padding: 18px;
    background: rgb(0 0 0 / 72%);
    place-items: center;
  }

  .large-text-panel {
    display: flex;
    width: min(1180px, 100%);
    height: min(88vh, 900px);
    flex-direction: column;
    overflow: hidden;
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    background: var(--surface);
    color: var(--text);
    box-shadow: var(--shadow-2);
  }

  .large-text-header,
  .large-text-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 12px 16px;
    border-bottom: 1px solid var(--border);
  }

  .large-text-footer {
    border-top: 1px solid var(--border);
    border-bottom: 0;
    color: var(--text-2);
    font-size: var(--fs-13);
  }

  .large-text-title,
  .large-text-actions,
  .large-text-pager {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .large-text-title strong {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .large-text-badge {
    padding: 2px 7px;
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    color: var(--text-2);
    font-size: var(--fs-12);
  }

  .large-text-meta {
    color: var(--text-2);
    font-size: var(--fs-12);
  }

  .large-text-body {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow: auto;
    background: var(--surface);
  }

  .large-text-content {
    margin: 0;
    padding: 16px;
    color: var(--text);
    font-family: var(--font-mono);
    font-size: var(--fs-13);
    line-height: 1.6;
    white-space: pre;
  }

  .large-text-status,
  .large-text-error {
    padding: 16px;
    color: var(--text-2);
  }

  .large-text-error {
    color: var(--danger);
  }

  .large-text-actions a {
    color: var(--accent);
    font-size: var(--fs-13);
  }
</style>
