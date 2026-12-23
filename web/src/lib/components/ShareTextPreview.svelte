<script lang="ts">
  import DOMPurify from 'dompurify';
  import { api, ApiError, type ShareTextPreview as TextPreview } from '../api';
  import { language, t } from '../i18n';
  import {
    extractMarkdownOutline,
    renderMarkdown,
    slugifyHeading,
  } from '../markdown';
  import { overlayGuard } from '../overlayGuard';
  import { isMarkdownFileName, resolveShareRelativeTarget } from '../shareText';
  import FileTypeIcon from './FileTypeIcon.svelte';
  import Icon from './Icon.svelte';

  let {
    token,
    path,
    name,
    ticket,
    itemId,
    downloadUrl,
    shareIsDir = false,
    onClose,
  }: {
    token: string;
    path: string;
    name: string;
    ticket?: string;
    itemId?: number;
    downloadUrl: string;
    shareIsDir?: boolean;
    onClose: () => void;
  } = $props();

  const CALLOUT_LABELS: Record<string, string> = {
    note: '提示',
    tip: '技巧',
    important: '重要',
    warning: '警告',
    caution: '注意',
    danger: '危险',
  };

  let status = $state<'loading' | 'ready' | 'error'>('loading');
  let preview = $state<TextPreview | null>(null);
  let rendered = $state('');
  let errorTitle = $state('');
  let errorDetail = $state('');
  let isMarkdown = $derived(isMarkdownFileName(name));

  function formatSize(size: number): string {
    if (size < 1024) return `${size} B`;
    if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
    if (size < 1024 * 1024 * 1024) return `${(size / 1024 / 1024).toFixed(1)} MB`;
    return `${(size / 1024 / 1024 / 1024).toFixed(1)} GB`;
  }

  function renderShareMarkdown(source: string): string {
    const html = renderMarkdown(source);
    const doc = new DOMParser().parseFromString(html, 'text/html');
    const outline = extractMarkdownOutline(source);
    const used = new Set(outline.map((heading) => heading.id));
    let outlineIndex = 0;
    for (const heading of Array.from(doc.querySelectorAll('h1,h2,h3,h4,h5,h6'))) {
      const text = heading.textContent?.trim() ?? '';
      const expected = outline[outlineIndex];
      if (expected && expected.text === text) {
        heading.id = expected.id;
        outlineIndex += 1;
      } else {
        heading.id = slugifyHeading(text, used);
      }
    }
    for (const callout of Array.from(doc.querySelectorAll('.callout'))) {
      const type = callout.getAttribute('data-callout') ?? 'note';
      const title = callout.querySelector('.callout-title');
      if (title && !(title.textContent ?? '').trim()) {
        title.textContent = t($language, CALLOUT_LABELS[type] ?? '提示');
      }
    }
    for (const image of Array.from(doc.querySelectorAll('img'))) {
      const src = image.getAttribute('src');
      if (!src) continue;
      if (/^https?:\/\//i.test(src) || src.startsWith('//')) {
        image.setAttribute('referrerpolicy', 'no-referrer');
        image.setAttribute('loading', 'lazy');
        continue;
      }
      if (/^data:image\//i.test(src)) {
        image.setAttribute('loading', 'lazy');
        continue;
      }
      if (shareIsDir) {
        const target = resolveShareRelativeTarget(src, path);
        if (target) {
          image.setAttribute('src', api.publicDownloadUrl(token, target.path, ticket, true));
          image.setAttribute('loading', 'lazy');
        } else {
          image.removeAttribute('src');
        }
      } else {
        image.removeAttribute('src');
      }
    }
    for (const link of Array.from(doc.querySelectorAll('a'))) {
      const href = link.getAttribute('href');
      if (!href || href.startsWith('#')) continue;
      if (/^(https?:)?\/\//i.test(href) || /^[a-z][a-z0-9+.-]*:/i.test(href)) {
        if (/^(https?:)?\/\//i.test(href)) {
          link.setAttribute('target', '_blank');
          link.setAttribute('rel', 'noopener noreferrer');
        }
        continue;
      }
      if (shareIsDir) {
        const target = resolveShareRelativeTarget(href, path);
        if (target) {
          const url = api.publicDownloadUrl(token, target.path, ticket, true);
          link.setAttribute('href', target.hash ? `${url}${target.hash}` : url);
        } else {
          link.removeAttribute('href');
        }
      } else {
        link.removeAttribute('href');
      }
    }
    return DOMPurify.sanitize(doc.body.innerHTML, {
      ADD_ATTR: ['target', 'rel', 'referrerpolicy', 'loading'],
    });
  }

  function describeError(error: unknown): { title: string; detail: string } {
    if (error instanceof ApiError) {
      if (error.status === 401) {
        return {
          title: t($language, '需要重新解锁'),
          detail: t($language, '分享密码已失效，请关闭后重新输入密码。'),
        };
      }
      if (error.code === 'TOO_LARGE') {
        return {
          title: t($language, '文件过大，无法预览'),
          detail: t($language, '请下载文件后查看。'),
        };
      }
      if (error.code === 'UNSUPPORTED_MEDIA') {
        return {
          title: t($language, '该文件不是文本文件'),
          detail: t($language, '可以在分享页面下载查看。'),
        };
      }
      if (error.code === 'SHARE_REVOKED') {
        return { title: t($language, '分享已停止'), detail: '' };
      }
      if (error.code === 'SHARE_EXPIRED') {
        return { title: t($language, '分享已过期'), detail: '' };
      }
      if (error.status === 404) {
        return { title: t($language, '文件不存在或已被移除'), detail: '' };
      }
      return { title: t($language, '无法预览'), detail: error.message };
    }
    return {
      title: t($language, '无法预览'),
      detail: error instanceof Error ? error.message : String(error),
    };
  }

  async function loadText(
    signal: AbortSignal,
    requestToken: string,
    requestPath: string,
    requestTicket: string | undefined,
    requestItem: number | undefined,
  ): Promise<void> {
    status = 'loading';
    errorTitle = '';
    errorDetail = '';
    try {
      const result = await api.publicText(
        requestToken,
        requestPath,
        requestTicket,
        requestItem,
        signal,
      );
      if (signal.aborted) return;
      preview = result;
      rendered = isMarkdown ? renderShareMarkdown(result.content) : '';
      status = 'ready';
    } catch (error) {
      if (signal.aborted) return;
      if (error instanceof DOMException && error.name === 'AbortError') return;
      const described = describeError(error);
      errorTitle = described.title;
      errorDetail = described.detail;
      status = 'error';
    }
  }

  $effect(() => {
    const requestToken = token;
    const requestPath = path;
    const requestTicket = ticket;
    const requestItem = itemId;
    const controller = new AbortController();
    void loadText(controller.signal, requestToken, requestPath, requestTicket, requestItem);
    return () => controller.abort();
  });
</script>

<div class="share-reader-overlay" role="presentation" use:overlayGuard={onClose}>
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    class="share-reader"
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    aria-label={name}
    onclick={(event) => event.stopPropagation()}
  >
    <header class="reader-head">
      <div class="reader-title">
        <FileTypeIcon name={name} size={22} />
        <div class="reader-name">
          <strong title={name}>{name}</strong>
          <span class="reader-meta">
            {#if preview}{formatSize(preview.size)}{/if}
            {#if preview?.encoding} · {preview.encoding.toUpperCase()}{/if}
            {#if preview?.lossy} · {t($language, '部分字符无法解码')}{/if}
          </span>
        </div>
      </div>
      <div class="reader-actions">
        <a class="reader-download" href={downloadUrl}>{t($language, '下载文件')}</a>
        <button
          type="button"
          class="icon-button"
          aria-label={t($language, '关闭')}
          onclick={onClose}
        >
          <Icon name="close" size={18} />
        </button>
      </div>
    </header>

    <div class="reader-body">
      {#if status === 'loading'}
        <div class="reader-state">
          <span class="reader-spinner" aria-hidden="true"></span>
          <p>{t($language, '加载中…')}</p>
        </div>
      {:else if status === 'error'}
        <div class="reader-state" role="alert">
          <strong>{errorTitle}</strong>
          {#if errorDetail}<p>{errorDetail}</p>{/if}
          <a class="reader-download" href={downloadUrl}>{t($language, '下载文件')}</a>
        </div>
      {:else if preview}
        {#if isMarkdown}
          <!-- eslint-disable-next-line svelte/no-at-html-tags -->
          <article class="reader-markdown">{@html rendered}</article>
        {:else}
          <pre class="reader-text"><code>{preview.content}</code></pre>
        {/if}
      {/if}
    </div>
  </div>
</div>

<style>
  .share-reader-overlay {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    z-index: 70;
    display: grid;
    place-items: center;
    padding: 24px;
    background: var(--scrim);
  }

  .share-reader {
    display: flex;
    width: min(960px, 100%);
    height: min(88vh, 900px);
    height: min(88dvh, 900px);
    flex-direction: column;
    overflow: hidden;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    box-shadow: var(--shadow-2);
  }

  .reader-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 12px 16px;
    border-bottom: 1px solid var(--border);
  }

  .reader-title {
    display: flex;
    min-width: 0;
    align-items: center;
    gap: 10px;
  }

  .reader-name {
    display: flex;
    min-width: 0;
    flex-direction: column;
    gap: 2px;
  }

  .reader-name strong {
    overflow: hidden;
    color: var(--text);
    font-size: var(--fs-15);
    font-weight: 500;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .reader-meta {
    color: var(--text-2);
    font-size: var(--fs-12);
  }

  .reader-actions {
    display: flex;
    flex: 0 0 auto;
    align-items: center;
    gap: 8px;
  }

  .reader-download {
    display: inline-flex;
    height: 32px;
    align-items: center;
    padding: 0 12px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text);
    font-size: var(--fs-13);
    text-decoration: none;
  }

  .reader-download:hover {
    background: var(--hover);
  }

  .reader-body {
    min-height: 0;
    flex: 1;
    overflow: auto;
    padding: 20px 24px;
  }

  .reader-state {
    display: flex;
    min-height: 240px;
    align-items: center;
    justify-content: center;
    flex-direction: column;
    gap: 12px;
    color: var(--text-2);
    text-align: center;
  }

  .reader-state strong {
    color: var(--text);
    font-weight: 500;
  }

  .reader-state p {
    margin: 0;
    font-size: var(--fs-13);
  }

  .reader-spinner {
    width: 22px;
    height: 22px;
    border: 2px solid var(--border);
    border-top-color: var(--accent);
    border-radius: 50%;
    animation: reader-spin 0.8s linear infinite;
  }

  @keyframes reader-spin {
    to {
      transform: rotate(360deg);
    }
  }

  .reader-text {
    margin: 0;
    color: var(--text);
    font-family: var(--font-mono);
    font-size: var(--fs-13);
    line-height: 1.65;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    tab-size: 4;
  }

  .reader-text code {
    padding: 0;
    background: transparent;
    font: inherit;
  }

  .reader-markdown {
    color: var(--text);
    font-size: var(--fs-15);
    line-height: 1.7;
  }

  .reader-markdown :global(h1),
  .reader-markdown :global(h2),
  .reader-markdown :global(h3),
  .reader-markdown :global(h4),
  .reader-markdown :global(h5),
  .reader-markdown :global(h6) {
    color: var(--text);
    line-height: 1.4;
  }

  .reader-markdown :global(code),
  .reader-markdown :global(pre) {
    background: var(--surface-2);
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    tab-size: 4;
  }

  .reader-markdown :global(pre) {
    overflow: auto;
    padding: 12px;
  }

  .reader-markdown :global(pre code) {
    padding: 0;
    background: transparent;
  }

  .reader-markdown :global(p),
  .reader-markdown :global(ul),
  .reader-markdown :global(ol),
  .reader-markdown :global(blockquote),
  .reader-markdown :global(table),
  .reader-markdown :global(pre) {
    margin: 0 0 14px;
  }

  .reader-markdown :global(ul),
  .reader-markdown :global(ol) {
    padding-left: 22px;
  }

  .reader-markdown :global(li + li) {
    margin-top: 4px;
  }

  .reader-markdown :global(a) {
    color: var(--accent-text);
  }

  .reader-markdown :global(blockquote) {
    margin-left: 0;
    padding: 2px 0 2px 12px;
    border-left: 3px solid var(--border);
    color: var(--text-2);
  }

  .reader-markdown :global(hr) {
    margin: 18px 0;
    border: 0;
    border-top: 1px solid var(--border);
  }

  .reader-markdown :global(table) {
    display: block;
    max-width: 100%;
    overflow-x: auto;
    border-collapse: collapse;
  }

  .reader-markdown :global(th),
  .reader-markdown :global(td) {
    padding: 6px 10px;
    border: 1px solid var(--border);
    text-align: left;
    white-space: nowrap;
  }

  .reader-markdown :global(thead th) {
    background: var(--surface-2);
    font-weight: 600;
  }

  .reader-markdown :global(img) {
    max-width: 100%;
    height: auto;
  }

  .reader-markdown :global(code) {
    padding: 1px 5px;
  }

  .reader-markdown :global(li > input[type='checkbox']) {
    margin-right: 6px;
    accent-color: var(--accent);
  }

  .reader-markdown :global(.callout) {
    --callout-color: var(--accent);
    margin: 0 0 14px;
    padding: 10px 12px;
    border-left: 3px solid var(--callout-color);
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    background: color-mix(in srgb, var(--callout-color) 9%, var(--surface));
  }

  .reader-markdown :global(.callout-tip) {
    --callout-color: var(--success);
  }

  .reader-markdown :global(.callout-important) {
    --callout-color: var(--file-image);
  }

  .reader-markdown :global(.callout-warning) {
    --callout-color: var(--warning);
  }

  .reader-markdown :global(.callout-caution) {
    --callout-color: var(--file-video);
  }

  .reader-markdown :global(.callout-danger) {
    --callout-color: var(--danger);
  }

  .reader-markdown :global(.callout-title) {
    margin-bottom: 6px;
    color: var(--callout-color);
    font-size: var(--fs-14);
    font-weight: 600;
  }

  .reader-markdown :global(.callout-body > :last-child) {
    margin-bottom: 0;
  }

  .reader-markdown :global(mark) {
    padding: 0 2px;
    border-radius: 2px;
    background: rgba(255, 213, 79, 0.4);
    background: color-mix(in srgb, var(--warning) 32%, transparent);
    color: inherit;
  }

  @media (max-width: 720px) {
    .share-reader-overlay {
      padding: 0;
    }

    .share-reader {
      width: 100%;
      height: 100vh;
      height: 100dvh;
      border: 0;
      border-radius: 0;
    }

    .reader-body {
      padding: 16px;
    }

    .reader-head {
      padding: 10px 12px;
    }
  }
</style>
