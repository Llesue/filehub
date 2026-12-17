<script lang="ts">
  import { onMount } from 'svelte';
  import { realtimeEvent } from '../events';
  import { api, type ShareInfo } from '../api';
  import { copyText } from '../clipboard';
  import { language, localeOf, t } from '../i18n';
  import { showNotice } from '../notices';
  import { showToast } from '../toast';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import FileTypeIcon from './FileTypeIcon.svelte';
  import Icon from './Icon.svelte';
  import ModeSwitch from './ModeSwitch.svelte';
  import PencilHint from './PencilHint.svelte';
  import ShareQrDialog from './ShareQrDialog.svelte';
  import Switch from './Switch.svelte';

  let { csrf, active = true }: { csrf: string; active?: boolean } = $props();
  let shares = $state<ShareInfo[]>([]);
  let nextCursor = $state<string | null>(null);
  let loading = $state(true);
  let loadingMore = $state(false);
  let sentinel = $state<HTMLElement | null>(null);
  let deleteTarget = $state<ShareInfo | null>(null);
  let resetTarget = $state<ShareInfo | null>(null);
  let qrTarget = $state<{
    url: string;
    title: string;
    expiresAt: number | null;
    isDir: boolean;
    isCollection: boolean;
  } | null>(null);
  let passwordEditId = $state<number | null>(null);
  let passwordDraft = $state('');
  let refreshing = $state(false);
  let wasActive = false;
  let pendingShares = $state<Record<number, boolean>>({});
  let refreshTimer: ReturnType<typeof setInterval> | null = null;

  function setSharePending(id: number, value: boolean): void {
    pendingShares = { ...pendingShares, [id]: value };
  }

  function fileName(path: string): string {
    return path.split(/[\\/]/).pop() ?? path;
  }

  function shareLabel(share: ShareInfo): string {
    if (share.kind === 'collection') {
      return t($language, '{count} 个文件', { count: share.item_count ?? 0 });
    }
    return share.name || fileName(share.real_path);
  }

  async function load(cursor?: string): Promise<void> {
    if (cursor) loadingMore = true;
    else loading = true;
    try {
      const result = await api.listShares(cursor, 100);
      shares = cursor ? [...shares, ...result.shares] : result.shares;
      nextCursor = result.next_cursor;
    } catch (error) {
      showNotice(error instanceof Error ? error.message : t($language, '分享列表加载失败'));
    } finally {
      loading = false;
      loadingMore = false;
    }
  }

  async function refresh(): Promise<void> {
    if (
      !active ||
      loading ||
      loadingMore ||
      refreshing ||
      document.visibilityState === 'hidden'
    ) {
      return;
    }
    refreshing = true;
    try {
      const limit = Math.min(Math.max(shares.length, 100), 200);
      const result = await api.listShares(undefined, limit);
      if (shares.length <= 200) {
        shares = result.shares;
        nextCursor = result.next_cursor;
      } else {
        // Keep already loaded pages; update the first page in place and add new shares.
        const updates = new Map(result.shares.map((share) => [share.id, share]));
        const known = new Set(shares.map((share) => share.id));
        const added = result.shares.filter((share) => !known.has(share.id));
        shares = [...added, ...shares.map((share) => updates.get(share.id) ?? share)];
      }
    } catch (error) {
      console.warn('share list refresh failed', error);
    } finally {
      refreshing = false;
    }
  }

  onMount(() => {
    void load();
    const onScroll = (): void => {
      if (!sentinel || !nextCursor || loadingMore) return;
      if (sentinel.getBoundingClientRect().top < window.innerHeight + 160) void load(nextCursor);
    };
    const onFocus = (): void => {
      if (active) void refresh();
    };
    const onVisibility = (): void => {
      if (active && document.visibilityState === 'visible') void refresh();
    };
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('focus', onFocus);
    document.addEventListener('visibilitychange', onVisibility);
    refreshTimer = setInterval(() => {
      if (active) void refresh();
    }, 15_000);
    const unsubscribe = realtimeEvent.subscribe((event) => {
      if (active && event?.type.startsWith('share.')) void refresh();
    });
    return () => {
      unsubscribe();
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('focus', onFocus);
      document.removeEventListener('visibilitychange', onVisibility);
      if (refreshTimer) clearInterval(refreshTimer);
    };
  });

  $effect(() => {
    if (active && !wasActive) {
      wasActive = true;
      if (!loading) void refresh();
    } else if (!active) {
      wasActive = false;
    }
  });

  async function update(
    share: ShareInfo,
    patch: Parameters<typeof api.updateShare>[1],
  ): Promise<boolean> {
    if (pendingShares[share.id]) return false;
    setSharePending(share.id, true);
    try {
      await api.updateShare(share.id, patch, csrf);
      await refresh();
      return true;
    } catch (error) {
      showNotice(error instanceof Error ? error.message : t($language, '修改分享失败'));
      return false;
    } finally {
      setSharePending(share.id, false);
    }
  }

  function isExpired(share: ShareInfo): boolean {
    return share.expired || (share.expires_at !== null && share.expires_at <= Date.now() / 1000);
  }

  function isStopped(share: ShareInfo): boolean {
    return share.revoked || isExpired(share);
  }

  async function toggleShare(share: ShareInfo): Promise<void> {
    if (!isStopped(share)) {
      await update(share, { revoked: true });
      return;
    }
    if (isExpired(share)) {
      const expiresAt = Math.floor(Date.now() / 1000) + 86_400;
      if (await update(share, { revoked: false, expires_at: expiresAt })) {
        showToast(t($language, '已启用，有效期至 {date}', { date: date(expiresAt) }));
      }
      return;
    }
    await update(share, { revoked: false });
  }

  async function resetLink(share: ShareInfo): Promise<void> {
    try {
      await api.rotateShare(share.id, csrf);
      showToast(t($language, '链接已重置'));
      await refresh();
    } catch (error) {
      showNotice(error instanceof Error ? error.message : t($language, '生成分享地址失败'));
    }
  }

  async function savePassword(share: ShareInfo): Promise<void> {
    await update(share, { password: passwordDraft, clear_password: passwordDraft === '' });
    passwordEditId = null;
    passwordDraft = '';
  }

  async function showQr(share: ShareInfo): Promise<void> {
    try {
      const result = await api.shareUrl(share.id);
      qrTarget = {
        url: `${window.location.origin}${result.url}`,
        title: shareLabel(share),
        expiresAt: share.expires_at,
        isDir: share.is_dir,
        isCollection: share.kind === 'collection',
      };
    } catch (error) {
      showNotice(error instanceof Error ? error.message : t($language, '生成分享地址失败'));
    }
  }

  async function copyAddress(share: ShareInfo): Promise<void> {
    try {
      const result = await api.shareUrl(share.id);
      await copyText(`${window.location.origin}${result.url}`);
    } catch (error) {
      showNotice(error instanceof Error ? error.message : t($language, '生成分享地址失败'));
    }
  }

  async function setExpiry(share: ShareInfo, value: string): Promise<void> {
    if (value === '') return;
    const days = Number(value);
    if (days === 0) await update(share, { clear_expires: true });
    else await update(share, { expires_at: Math.floor(Date.now() / 1000) + days * 86400 });
  }

  function date(value: number | null): string {
    return value ? new Date(value * 1000).toLocaleString(localeOf($language)) : '';
  }

  function relativeTime(value: number | null): string {
    if (!value) return t($language, '永久');
    const diff = value - Date.now() / 1000;
    const abs = Math.abs(diff);
    const formatter = new Intl.RelativeTimeFormat(localeOf($language), { numeric: 'auto' });
    if (abs < 60) return formatter.format(Math.round(diff), 'second');
    if (abs < 3600) return formatter.format(Math.round(diff / 60), 'minute');
    if (abs < 86400) return formatter.format(Math.round(diff / 3600), 'hour');
    if (abs < 86400 * 30) return formatter.format(Math.round(diff / 86400), 'day');
    if (abs < 86400 * 365) return formatter.format(Math.round(diff / (86400 * 30)), 'month');
    return formatter.format(Math.round(diff / (86400 * 365)), 'year');
  }
</script>

<section class="shares-page" data-fh-component="shares-page">
  <header>
    <div>
      <h1>{t($language, '分享管理')}</h1>
      <p>{t($language, '这里只显示你创建的分享。')}</p>
    </div>
    <Icon name="share" size={24} />
  </header>
  {#if loading}<p class="muted">{t($language, '加载中…')}</p>{:else}
    <div class="share-list">
      {#each shares as share (share.id)}
        <article class="share-card ui-card" data-fh-component="share-row" class:revoked={isStopped(share)}>
          <div class="share-head">
            <FileTypeIcon name={shareLabel(share)} isDir={share.is_dir} size={24} />
            <strong>{shareLabel(share)}</strong>
            {#if share.remote}<span class="ui-status">{t($language, '远程')}</span>{/if}
            <div class="share-actions">
              {#if !isStopped(share)}
                {#if passwordEditId === share.id}
                  <form
                    class="inline-password"
                    onsubmit={(event) => {
                      event.preventDefault();
                      void savePassword(share);
                    }}
                  >
                    <input
                      class="ui-input ui-input--sm"
                      bind:value={passwordDraft}
                      placeholder={t($language, '新密码，留空清除')}
                    />
                    <button type="submit" class="small">{t($language, '保存')}</button>
                    <button type="button" class="small" onclick={() => (passwordEditId = null)}
                      >{t($language, '取消')}</button
                    >
                  </form>
                {:else}
                  <button
                    type="button"
                    class="inline-control"
                    disabled={pendingShares[share.id]}
                    onclick={() => {
                      passwordEditId = share.id;
                      passwordDraft = '';
                    }}
                    >{share.has_password ? t($language, '有密码') : t($language, '无密码')}<PencilHint
                      size={11}
                    /></button
                  >
                {/if}
                {#if share.is_dir}
                  <ModeSwitch
                    value={share.read_only ? 'ro' : 'rw'}
                    disabled={pendingShares[share.id] ||
                      (share.remote && share.upstream_writable === false)}
                    label={`${shareLabel(share)} · ${t($language, '权限')}`}
                    onChange={(mode) =>
                      void update(share, { read_only: mode === 'ro' })}
                  />
                {/if}
                <select
                  class="ui-select ui-select--sm"
                  value=""
                  disabled={pendingShares[share.id]}
                  aria-label={t($language, '过期时间')}
                  onchange={(event) => {
                    const select = event.currentTarget;
                    void setExpiry(share, select.value).finally(() => (select.value = ''));
                  }}
                >
                  <option value="" disabled>{t($language, '设置过期时间…')}</option>
                  <option value="0">{t($language, '永久')}</option>
                  <option value="1">{t($language, '1 天')}</option>
                  <option value="7">{t($language, '7 天')}</option>
                  <option value="30">{t($language, '30 天')}</option>
                  <option value="90">{t($language, '90 天')}</option>
                </select>
                <button type="button" class="small" onclick={() => void copyAddress(share)}
                  >{t($language, '复制地址')}</button
                >
                <button type="button" class="small" onclick={() => void showQr(share)}
                  >{t($language, '二维码')}</button
                >
                <button type="button" class="small" onclick={() => (resetTarget = share)}
                  >{t($language, '重置链接')}</button
                >
              {/if}
              <span class="share-toggle">
                <span class="ui-status">{t($language, '分享')}</span>
                <Switch
                  checked={!isStopped(share)}
                  disabled={pendingShares[share.id]}
                  label={t($language, '启用分享')}
                  onchange={() => void toggleShare(share)}
                />
              </span>
              <button
                type="button"
                class="small danger"
                disabled={pendingShares[share.id]}
                onclick={() => (deleteTarget = share)}>{t($language, '删除')}</button
              >
            </div>
          </div>
          <div class="share-meta">
            <span title={date(share.created_at)}
              >{t($language, '分享日期 {date}', { date: relativeTime(share.created_at) })}</span
            >
            <span>{t($language, '访问次数 {count}', { count: share.visit_count })}</span>
            <span>{share.is_dir ? t($language, '目录') : t($language, '文件')}</span>
            <span title={date(share.expires_at)}
              >{t($language, '过期 {date}', { date: relativeTime(share.expires_at) })}</span
            >
            {#if isStopped(share)}
              <span class="danger-text"
                >{isExpired(share) ? t($language, '已过期') : t($language, '已停止')}</span
              >
            {/if}
          </div>
        </article>
      {:else}<p class="muted">{t($language, '还没有分享。')}</p>{/each}
    </div>
    <div bind:this={sentinel} class="sentinel">
      {loadingMore ? t($language, '加载中…') : nextCursor ? t($language, '继续滚动加载') : ''}
    </div>
  {/if}
</section>

{#if qrTarget}
  <ShareQrDialog
    url={qrTarget.url}
    title={qrTarget.title}
    expiresAt={qrTarget.expiresAt}
    isDir={qrTarget.isDir}
    isCollection={qrTarget.isCollection}
    onClose={() => (qrTarget = null)}
  />
{/if}

{#if resetTarget}
  <ConfirmDialog
    open
    title={t($language, '重置链接')}
    message={t($language, '重置后旧链接会立即失效，确定？')}
    confirmLabel={t($language, '重置链接')}
    danger
    onConfirm={() => {
      const target = resetTarget;
      resetTarget = null;
      if (target) void resetLink(target);
    }}
    onCancel={() => (resetTarget = null)}
  />
{/if}

{#if deleteTarget}
  <ConfirmDialog
    open
    title={t($language, '删除分享记录')}
    message={t($language, '永久删除「{name}」的分享记录？', {
      name: shareLabel(deleteTarget),
    })}
    confirmLabel={t($language, '删除')}
    danger
    onConfirm={() => {
      const target = deleteTarget;
      deleteTarget = null;
      if (target) {
        void (async () => {
          try {
            await api.purgeShare(target.id, csrf);
            shares = shares.filter((share) => share.id !== target.id);
            void refresh();
          } catch (error) {
            showNotice(error instanceof Error ? error.message : t($language, '删除分享失败'));
          }
        })();
      }
    }}
    onCancel={() => (deleteTarget = null)}
  />
{/if}

<style>
  .shares-page {
    display: flex;
    width: min(100%, 1100px);
    margin: 0 auto;
    flex-direction: column;
    gap: 18px;
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  h1 {
    margin: 0 0 4px;
    font-size: var(--fs-24);
    font-weight: 500;
  }
  p {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-13);
  }
  .share-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .share-card {
    display: grid;
    gap: 8px;
    padding: 12px;
  }
  .share-card.revoked {
    background: var(--surface-2);
  }
  .share-head {
    display: grid;
    width: 100%;
    min-width: 0;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    gap: 8px;
  }
  .share-head strong {
    overflow: hidden;
    min-width: 0;
    font-size: var(--fs-15);
    font-weight: var(--fw-semibold);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .share-actions {
    display: flex;
    min-width: 0;
    flex-wrap: nowrap;
    align-items: center;
    gap: 4px;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .share-actions::-webkit-scrollbar {
    display: none;
  }
  .share-card {
    overflow: hidden;
  }
  .share-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 14px;
    color: var(--text-2);
    font-size: var(--fs-12);
  }
  .small,
  .inline-control {
    height: var(--control-h-sm);
    padding: 0 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-control);
    background: var(--surface);
    color: var(--text);
    font-size: var(--fs-12);
  }
  .share-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .inline-control {
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--accent-text);
  }
  .small.danger {
    color: var(--danger);
  }
  .inline-password {
    display: flex;
    gap: 4px;
  }
  .inline-password .ui-input {
    width: 150px;
  }
  .danger-text {
    color: var(--danger);
  }
  .sentinel {
    min-height: 30px;
    color: var(--text-2);
    font-size: var(--fs-12);
    text-align: center;
  }
  .muted {
    padding: 16px;
    color: var(--text-2);
  }

  @media (max-width: 640px) {
    .share-card {
      padding: 12px;
    }

    .share-actions {
      flex-wrap: wrap;
      overflow: visible;
    }

    .small,
    .inline-control,
    .ui-select {
      height: 44px;
    }

    .inline-password {
      flex-wrap: wrap;
    }

    .inline-password input {
      width: 100%;
      height: 40px;
    }
  }
</style>
