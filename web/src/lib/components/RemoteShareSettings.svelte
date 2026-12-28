<script lang="ts">
  import {
    api,
    ApiError,
    type RemoteGrantInfo,
    type RemoteMount,
    type RemoteTokenInfo,
    type Root,
  } from '../api';
  import { copyText } from '../clipboard';
  import { realtimeEvent } from '../events';
  import { slide } from 'svelte/transition';
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import PencilHint from './PencilHint.svelte';
  import CollapseToggle from './CollapseToggle.svelte';
  import DirectoryPicker from './DirectoryPicker.svelte';
  import RootSelect from './RootSelect.svelte';
  import Checkbox from './Checkbox.svelte';
  import ModeSwitch from './ModeSwitch.svelte';
  import Switch from './Switch.svelte';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import { focusTrap } from '../focusTrap';
  import { effectiveGrantMode } from '../remotePermissions';

  const collapseDuration =
    typeof window !== 'undefined' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
      ? 0
      : 180;

  let {
    csrf,
    open,
    onClose,
  }: { csrf: string; open: boolean; onClose: () => void } = $props();

  let grants = $state<RemoteGrantInfo[]>([]);
  let tokens = $state<RemoteTokenInfo[]>([]);
  let roots = $state<Root[]>([]);
  let mounts = $state<Record<number, RemoteMount>>({});
  let loading = $state(false);
  let busy = $state(false);
  let error = $state('');

  let grantOpen = $state(false);
  let grantRoot = $state<number | null>(null);
  let grantPath = $state('');
  let grantLabel = $state('');
  let grantMode = $state<'ro' | 'rw'>('ro');
  let grantPublicShare = $state(false);
  let grantChainGrant = $state(false);
  let grantPickerOpen = $state(false);
  let grantRootReadOnly = $derived(
    roots.find((root) => root.id === grantRoot)?.read_only === true,
  );

  $effect(() => {
    if (grantRootReadOnly && grantMode === 'rw') grantMode = 'ro';
  });

  let tokenOpen = $state(false);
  let tokenName = $state('');
  let tokenDays = $state(0);
  let tokenGrants = $state<number[]>([]);

  let addDirToken = $state<RemoteTokenInfo | null>(null);
  let addDirSelected = $state<number[]>([]);

  let editingExpiryId = $state<number | null>(null);
  let editingDays = $state(0);
  let editingGrantId = $state<number | null>(null);
  let editingGrantLabel = $state('');
  let editingTokenId = $state<number | null>(null);
  let editingTokenName = $state('');
  let expandedTokens = $state<Record<number, boolean>>({});
  let pendingGrants = $state<Record<number, boolean>>({});
  let pendingTokens = $state<Record<number, boolean>>({});
  let revokeGrantTarget = $state<RemoteGrantInfo | null>(null);
  let revokeTokenTarget = $state<RemoteTokenInfo | null>(null);

  function grantPending(id: number): boolean {
    return pendingGrants[id] === true;
  }

  function tokenPending(id: number): boolean {
    return pendingTokens[id] === true;
  }

  function setGrantPending(id: number, value: boolean): void {
    pendingGrants = { ...pendingGrants, [id]: value };
  }

  function setTokenPending(id: number, value: boolean): void {
    pendingTokens = { ...pendingTokens, [id]: value };
  }

  let detailsToken = $state<RemoteTokenInfo | null>(null);
  let details = $state<
    Array<{ op: string; path: string | null; status: number; bytes: number; ip: string | null; created_at: number }>
  >([]);
  let detailsBusy = $state(false);

  let newToken = $state('');
  let rotated = $state(false);
  let copied = $state(false);
  let backdropPressed = $state(false);

  $effect(() => {
    if (!open) {
      newToken = '';
      rotated = false;
      copied = false;
      grantOpen = false;
      grantPublicShare = false;
      grantChainGrant = false;
      tokenOpen = false;
      addDirToken = null;
      detailsToken = null;
      editingExpiryId = null;
      editingGrantId = null;
      editingTokenId = null;
      expandedTokens = {};
      pendingGrants = {};
      pendingTokens = {};
      revokeGrantTarget = null;
      revokeTokenTarget = null;
      error = '';
      return;
    }
    void load();
    let reloadTimer: ReturnType<typeof setTimeout> | null = null;
    const unsubscribe = realtimeEvent.subscribe((event) => {
      if (!event) return;
      if (event.type !== 'roots.changed' && event.type !== 'share.revoked') return;
      if (reloadTimer !== null) clearTimeout(reloadTimer);
      reloadTimer = setTimeout(() => {
        reloadTimer = null;
        // Silent: keep the open lists usable instead of flashing 加载中.
        void load(true);
      }, 300);
    });
    return () => {
      if (reloadTimer !== null) clearTimeout(reloadTimer);
      unsubscribe();
    };
  });

  function focusInput(node: HTMLInputElement): void {
    node.focus();
    node.select();
  }

  function backdropDown(event: PointerEvent): void {
    backdropPressed = event.target === event.currentTarget;
  }

  function backdropClick(event: MouseEvent, close: () => void): void {
    if (backdropPressed && event.target === event.currentTarget) close();
    backdropPressed = false;
  }

  function message(value: unknown): string {
    if (value instanceof ApiError) return value.message;
    if (value instanceof Error) return value.message;
    return String(value);
  }

  async function load(silent = false): Promise<void> {
    if (!silent) {
      loading = true;
      error = '';
    }
    try {
      const [grantResult, tokenResult, rootResult, mountResult] = await Promise.all([
        api.remoteGrants(),
        api.remoteTokens(),
        api.roots(),
        api.remoteMounts(true),
      ]);
      grants = grantResult.grants.filter((grant) => !grant.revoked);
      tokens = tokenResult.tokens.filter((token) => !token.revoked);
      const chainAllowed = new Set(
        mountResult.mounts
          .filter((mount) => mount.allow_chain_grant ?? mount.allow_chain_share)
          .map((mount) => mount.root_id),
      );
      roots = rootResult.roots.filter(
        (root) =>
          root.kind !== 'remote' ||
          (root.online !== false && chainAllowed.has(root.id)),
      );
      const nextMounts: Record<number, RemoteMount> = {};
      for (const mount of mountResult.mounts) nextMounts[mount.root_id] = mount;
      mounts = nextMounts;
      if (grantRoot === null || !roots.some((root) => root.id === grantRoot)) {
        grantRoot = roots[0]?.id ?? null;
      }
    } catch (value) {
      if (!silent) error = message(value);
    } finally {
      if (!silent) loading = false;
    }
  }

  function displayPath(grant: RemoteGrantInfo): string {
    return grant.display_path || grant.path;
  }

  function toggleTokenExpanded(id: number): void {
    expandedTokens = { ...expandedTokens, [id]: !expandedTokens[id] };
  }

  function beginGrantRename(grant: RemoteGrantInfo): void {
    editingGrantId = grant.id;
    editingGrantLabel = grant.label;
  }

  async function finishGrantRename(grant: RemoteGrantInfo): Promise<void> {
    if (editingGrantId !== grant.id) return;
    const label = editingGrantLabel.trim();
    editingGrantId = null;
    if (!label || label === grant.label) return;
    try {
      await api.remoteRenameGrant(grant.id, label, csrf);
      grants = grants.map((item) => (item.id === grant.id ? { ...item, label } : item));
    } catch (value) {
      error = message(value);
    }
  }

  function beginTokenRename(token: RemoteTokenInfo): void {
    editingTokenId = token.id;
    editingTokenName = token.name;
  }

  async function finishTokenRename(token: RemoteTokenInfo): Promise<void> {
    if (editingTokenId !== token.id) return;
    const name = editingTokenName.trim();
    editingTokenId = null;
    if (!name || name === token.name) return;
    try {
      await api.remoteRenameToken(token.id, name, csrf);
      tokens = tokens.map((item) => (item.id === token.id ? { ...item, name } : item));
    } catch (value) {
      error = message(value);
    }
  }

  async function updateGrantMode(grant: RemoteGrantInfo, mode: 'ro' | 'rw'): Promise<void> {
    if (effectiveGrantMode(grant) === mode || grantPending(grant.id)) return;
    if (mode === 'rw' && grant.root_read_only) return;
    error = '';
    const previous = grant.mode;
    setGrantPending(grant.id, true);
    grants = grants.map((item) => (item.id === grant.id ? { ...item, mode } : item));
    try {
      await api.remoteUpdateGrantMode(grant.id, mode, csrf);
    } catch (value) {
      grants = grants.map((item) =>
        item.id === grant.id ? { ...item, mode: previous } : item,
      );
      error = message(value);
    } finally {
      setGrantPending(grant.id, false);
    }
  }

  function grantAllowsPublicShare(grant: RemoteGrantInfo): boolean {
    return grant.allow_public_share ?? grant.allow_chain_share;
  }

  function grantAllowsChainGrant(grant: RemoteGrantInfo): boolean {
    return grant.allow_chain_grant ?? grant.allow_chain_share;
  }

  async function updateGrantPermission(
    grant: RemoteGrantInfo,
    permission: 'public' | 'grant',
    allowed: boolean,
  ): Promise<void> {
    if (grantPending(grant.id)) return;
    error = '';
    const previousPublic = grantAllowsPublicShare(grant);
    const previousChain = grantAllowsChainGrant(grant);
    const allowPublicShare = permission === 'public' ? allowed : previousPublic;
    const allowChainGrant = permission === 'grant' ? allowed : previousChain;
    setGrantPending(grant.id, true);
    grants = grants.map((item) =>
      item.id === grant.id
        ? {
            ...item,
            allow_public_share: allowPublicShare,
            allow_chain_grant: allowChainGrant,
            allow_chain_share: allowPublicShare || allowChainGrant,
          }
        : item,
    );
    try {
      await api.remoteUpdateGrantPermissions(
        grant.id,
        { allowPublicShare, allowChainGrant },
        csrf,
      );
    } catch (value) {
      grants = grants.map((item) =>
        item.id === grant.id
          ? {
              ...item,
              allow_public_share: previousPublic,
              allow_chain_grant: previousChain,
              allow_chain_share: previousPublic || previousChain,
            }
          : item,
      );
      error = message(value);
    } finally {
      setGrantPending(grant.id, false);
    }
  }

  function grantLabelOf(id: number): string {
    return grants.find((grant) => grant.id === id)?.label ?? `#${id}`;
  }

  function tokenCountLabel(count: number): string {
    return count === 1
      ? t($language, '1 个令牌')
      : t($language, '{count} 个令牌', { count });
  }

  function grantModeOf(id: number): 'ro' | 'rw' {
    const grant = grants.find((item) => item.id === id);
    return grant ? effectiveGrantMode(grant) : 'ro';
  }

  function toggleAddDir(id: number, checked: boolean): void {
    addDirSelected = checked
      ? [...addDirSelected, id]
      : addDirSelected.filter((item) => item !== id);
  }

  async function createGrant(): Promise<void> {
    if (grantRoot === null || !grantLabel.trim()) return;
    busy = true;
    error = '';
    try {
      await api.remoteCreateGrant(
        grantRoot,
        grantPath.trim(),
        grantLabel.trim(),
        grantMode,
        grantPublicShare,
        grantChainGrant,
        csrf,
      );
      grantOpen = false;
      grantPath = '';
      grantLabel = '';
      grantMode = 'ro';
      grantPublicShare = false;
      grantChainGrant = false;
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      busy = false;
    }
  }

  async function revokeGrant(): Promise<void> {
    const grant = revokeGrantTarget;
    revokeGrantTarget = null;
    if (!grant) return;
    error = '';
    setGrantPending(grant.id, true);
    try {
      await api.remoteRevokeGrant(grant.id, csrf);
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      setGrantPending(grant.id, false);
    }
  }

  async function createToken(): Promise<void> {
    if (!tokenName.trim() || tokenGrants.length === 0) return;
    busy = true;
    error = '';
    newToken = '';
    copied = false;
    try {
      const expiresAt =
        tokenDays > 0 ? Math.floor(Date.now() / 1000) + tokenDays * 86_400 : null;
      const result = await api.remoteCreateToken(
        tokenName.trim(),
        tokenGrants,
        expiresAt,
        csrf,
      );
      newToken = result.token;
      rotated = false;
      tokenOpen = false;
      tokenName = '';
      tokenDays = 0;
      tokenGrants = [];
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      busy = false;
    }
  }

  async function revokeToken(): Promise<void> {
    const token = revokeTokenTarget;
    revokeTokenTarget = null;
    if (!token) return;
    error = '';
    setTokenPending(token.id, true);
    try {
      await api.remoteRevokeToken(token.id, csrf);
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      setTokenPending(token.id, false);
    }
  }

  async function rotateToken(id: number): Promise<void> {
    busy = true;
    error = '';
    try {
      const result = await api.remoteRotateToken(id, csrf);
      newToken = result.token;
      rotated = true;
      copied = false;
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      busy = false;
    }
  }

  function beginExpiry(token: RemoteTokenInfo): void {
    editingExpiryId = token.id;
    editingDays = token.expires_at
      ? Math.max(1, Math.ceil((token.expires_at - Date.now() / 1000) / 86_400))
      : 0;
  }

  async function finishExpiry(token: RemoteTokenInfo): Promise<void> {
    if (editingExpiryId !== token.id) return;
    editingExpiryId = null;
    const days = Number.isFinite(editingDays) ? Math.max(0, Math.floor(editingDays)) : 0;
    try {
      const expiresAt = days > 0 ? Math.floor(Date.now() / 1000) + days * 86_400 : null;
      await api.remoteUpdateTokenExpiry(token.id, expiresAt, csrf);
      await load();
    } catch (value) {
      error = message(value);
    }
  }

  function openAddDir(token: RemoteTokenInfo): void {
    addDirToken = token;
    addDirSelected = [];
  }

  async function confirmAddDir(): Promise<void> {
    const token = addDirToken;
    if (!token || addDirSelected.length === 0) return;
    busy = true;
    error = '';
    try {
      await api.remoteUpdateTokenGrants(
        token.id,
        [...token.grant_ids, ...addDirSelected],
        csrf,
      );
      addDirToken = null;
      addDirSelected = [];
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      busy = false;
    }
  }

  async function removeTokenGrant(token: RemoteTokenInfo, grantId: number): Promise<void> {
    if (token.grant_ids.length <= 1) {
      error = t($language, '令牌至少需要一个共享目录');
      return;
    }
    if (tokenPending(token.id)) return;
    error = '';
    setTokenPending(token.id, true);
    try {
      await api.remoteUpdateTokenGrants(
        token.id,
        token.grant_ids.filter((id) => id !== grantId),
        csrf,
      );
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      setTokenPending(token.id, false);
    }
  }

  async function openDetails(token: RemoteTokenInfo): Promise<void> {
    detailsToken = token;
    detailsBusy = true;
    error = '';
    try {
      details = (await api.remoteTokenActivity(token.id)).activity;
    } catch (value) {
      error = message(value);
    } finally {
      detailsBusy = false;
    }
  }

  function expiryLabel(token: RemoteTokenInfo): string {
    if (!token.expires_at) return t($language, '永久');
    return new Date(token.expires_at * 1000).toLocaleDateString();
  }

  function formatDate(value: number): string {
    return new Date(value * 1000).toLocaleString();
  }

  function formatBytes(value: number): string {
    if (value < 1024) return `${value}B`;
    if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)}KB`;
    return `${(value / 1024 / 1024).toFixed(1)}MB`;
  }

  async function copyToken(): Promise<void> {
    copied = (await copyText(newToken)) || false;
  }

  async function copyInvite(): Promise<void> {
    copied =
      (await copyText(
        `FileHub 远程目录\n${t($language, '网址')}: ${window.location.origin}\n${t($language, '令牌')}: ${newToken}`,
      )) || false;
  }
</script>

{#if open}
  <div
    class="backdrop"
    role="presentation"
    onpointerdown={backdropDown}
    onclick={(event) => backdropClick(event, onClose)}
  >
    <div
      class="dialog"
      role="dialog"
      tabindex="-1"
      aria-modal="true"
      aria-label={t($language, '远程共享设置')}
      data-fh-component="remote-share-settings"
      use:focusTrap
      onclick={(event) => event.stopPropagation()}
      onkeydown={(event) => event.stopPropagation()}
    >
      <header>
        <div>
          <h2>{t($language, '远程共享设置')}</h2>
          <p>{t($language, '允许其他 FileHub 实例挂载你共享的目录。')}</p>
        </div>
        <button type="button" class="icon" aria-label={t($language, '关闭')} onclick={onClose}>
          <Icon name="close" size={16} />
        </button>
      </header>

      {#if error}<p class="error">{error}</p>{/if}

      <div class="section-head ui-section-header">
        <h3>{t($language, '共享目录')}</h3>
        <button type="button" class="add-button" onclick={() => { grantOpen = true; grantPickerOpen = false; }}>
          + {t($language, '添加共享目录')}
        </button>
      </div>
      {#if grants.length > 0}
        <div class="list" data-fh-component="remote-grant-list">
          {#each grants as grant (grant.id)}
            <article class="grant-card ui-card" data-fh-component="remote-grant">
              <div class="grant-head">
                <div class="grant-title">
                  {#if editingGrantId === grant.id}
                    <input
                      class="ui-input ui-input--sm inline-input grant-name-input"
                      bind:value={editingGrantLabel}
                      use:focusInput
                      onblur={() => void finishGrantRename(grant)}
                      onkeydown={(event) => {
                        if (event.key === 'Enter') event.currentTarget.blur();
                        if (event.key === 'Escape') editingGrantId = null;
                      }}
                    />
                  {:else}
                    <button
                      type="button"
                      class="inline-name grant-name"
                      title={t($language, '重命名')}
                      data-fh-part="name"
                      onclick={() => beginGrantRename(grant)}
                    >
                      <span class="inline-text">{grant.label}</span><PencilHint size={11} />
                    </button>
                  {/if}
                  <span class="grant-path" title={displayPath(grant)} data-fh-part="path"
                    >{displayPath(grant)}</span
                  >
                </div>
                <div class="grant-meta">
                  <span class="count" data-fh-part="count">{tokenCountLabel(grant.token_count)}</span>
                  {#if grant.chain_depth > 0}
                    <span class="ui-status" title={grant.chain_path.join(' ← ')}
                      >{t($language, '多级共享 {depth} 级', {
                        depth: grant.chain_depth,
                      })}</span
                    >
                  {/if}
                  <button
                    type="button"
                    class="ui-action ui-action-danger"
                    disabled={grantPending(grant.id)}
                    onclick={() => (revokeGrantTarget = grant)}
                  >
                    {t($language, '撤销')}
                  </button>
                </div>
              </div>
              <div class="grant-options">
                <label class="grant-toggle" data-fh-part="permission">
                  <span>{t($language, '允许下游分享')}</span>
                  <Switch
                    checked={grantAllowsPublicShare(grant)}
                    disabled={grantPending(grant.id)}
                    onchange={(checked) =>
                      void updateGrantPermission(grant, 'public', checked)}
                  />
                </label>
                <label class="grant-toggle" data-fh-part="permission">
                  <span>{t($language, '允许下游继续共享')}</span>
                  <Switch
                    checked={grantAllowsChainGrant(grant)}
                    disabled={grantPending(grant.id)}
                    onchange={(checked) =>
                      void updateGrantPermission(grant, 'grant', checked)}
                  />
                </label>
                <label class="grant-toggle" data-fh-part="mode">
                  <span>{t($language, '读写')}</span>
                  <Switch
                    checked={effectiveGrantMode(grant) === 'rw'}
                    disabled={grantPending(grant.id) || grant.root_read_only}
                    label={grant.root_read_only
                      ? t($language, '目录为只读，不能开启读写')
                      : `${grant.label} · ${t($language, '读写')}`}
                    onchange={(checked) =>
                      void updateGrantMode(grant, checked ? 'rw' : 'ro')}
                  />
                </label>
              </div>
            </article>
          {/each}
        </div>
      {:else}
        {#if !loading}<p class="ui-empty">{t($language, '还没有共享目录。')}</p>{/if}
      {/if}

      <div class="section-head ui-section-header">
        <h3>{t($language, '访问令牌')}</h3>
        <button type="button" class="add-button" onclick={() => (tokenOpen = true)}>
          + {t($language, '添加访问令牌')}
        </button>
      </div>
      <div class="list">
        {#each tokens as token (token.id)}
          <div class="token-card ui-card" data-fh-component="remote-token">
            <div class="token-head">
              <div class="token-title">
                {#if editingTokenId === token.id}
                  <input
                    class="inline-input token-name-input"
                    bind:value={editingTokenName}
                    use:focusInput
                    onblur={() => void finishTokenRename(token)}
                    onkeydown={(event) => {
                      if (event.key === 'Enter') event.currentTarget.blur();
                      if (event.key === 'Escape') editingTokenId = null;
                    }}
                  />
                {:else}
                  <button
                    type="button"
                    class="inline-name token-name"
                    title={t($language, '重命名')}
                    onclick={() => beginTokenRename(token)}
                  >
                    <span class="inline-text">{token.name}</span><PencilHint size={11} />
                  </button>
                {/if}
                <code>{token.prefix}…</code>
              </div>
              <div class="token-head-actions">
                {#if editingExpiryId === token.id}
                  <input
                    class="ui-input ui-input--sm days-input"
                    type="number"
                    min="0"
                    bind:value={editingDays}
                    use:focusInput
                    onblur={() => void finishExpiry(token)}
                    onkeydown={(event) => {
                      if (event.key === 'Enter') event.currentTarget.blur();
                      if (event.key === 'Escape') editingExpiryId = null;
                    }}
                  />
                  <span class="count">{t($language, '天，0 为永久')}</span>
                {:else}
                  <button type="button" class="ui-action" onclick={() => beginExpiry(token)}>
                    {expiryLabel(token)}
                  </button>
                {/if}
                <button type="button" class="ui-action" onclick={() => void openDetails(token)}>
                  {t($language, '详情')}
                </button>
                <button
                  type="button"
                  class="ui-action"
                  disabled={busy || tokenPending(token.id)}
                  onclick={() => void rotateToken(token.id)}
                >
                  {t($language, '轮换')}
                </button>
                <button
                  type="button"
                  class="ui-action ui-action-danger"
                  disabled={busy || tokenPending(token.id)}
                  onclick={() => (revokeTokenTarget = token)}
                >
                  {t($language, '撤销')}
                </button>
                <CollapseToggle
                  expanded={!!expandedTokens[token.id]}
                  label={expandedTokens[token.id] ? t($language, '折叠') : t($language, '展开')}
                  controls={`token-grants-${token.id}`}
                  onToggle={() => toggleTokenExpanded(token.id)}
                />
              </div>
            </div>
            {#if expandedTokens[token.id]}
              <div class="token-grants" id={`token-grants-${token.id}`} transition:slide={{ duration: collapseDuration }}>
                <div class="ui-access-list">
                  {#each token.grant_ids as grantId (grantId)}
                    {@const grant = grants.find((item) => item.id === grantId)}
                    <div class="ui-access-row" data-fh-component="token-grant">
                      <div class="ui-access-main">
                        <div class="ui-access-title">
                          <span class="ui-access-name">{grantLabelOf(grantId)}</span>
                          {#if grant}
                            <span class="ui-access-path" title={displayPath(grant)}
                              >{displayPath(grant)}</span
                            >
                          {/if}
                        </div>
                      </div>
                      <div class="ui-access-actions">
                        {#if grant}
                          <ModeSwitch
                            value={effectiveGrantMode(grant)}
                            disabled={grantPending(grant.id) ||
                              tokenPending(token.id) ||
                              grant.root_read_only}
                            label={grant.root_read_only
                              ? t($language, '目录为只读，不能开启读写')
                              : `${grant.label} · ${t($language, '读写')}`}
                            onChange={(mode) => void updateGrantMode(grant, mode)}
                          />
                        {:else}
                          <span class="ui-status"
                            >{grantModeOf(grantId) === 'rw'
                              ? t($language, '读写')
                              : t($language, '只读')}</span
                          >
                        {/if}
                        <button
                          type="button"
                          class="ui-action ui-action-danger"
                          disabled={busy || tokenPending(token.id)}
                          onclick={() => void removeTokenGrant(token, grantId)}
                        >{t($language, '删除')}</button>
                      </div>
                    </div>
                  {/each}
                </div>
                <button type="button" class="ui-action add-dir" onclick={() => openAddDir(token)}>
                  + {t($language, '添加目录')}
                </button>
              </div>
            {/if}
          </div>
        {:else}
          {#if !loading}<p class="hint">{t($language, '还没有访问令牌。')}</p>{/if}
        {/each}
      </div>

      <footer>
        {#if loading}<span class="loading">{t($language, '加载中…')}</span>{/if}
        <button type="button" class="secondary" onclick={onClose}>{t($language, '关闭')}</button>
      </footer>
    </div>
  </div>

  {#if grantOpen}
    <div
      class="backdrop nested"
      role="presentation"
      onpointerdown={backdropDown}
      onclick={(event) => backdropClick(event, () => (grantOpen = false))}
    >
      <div
        class="dialog small"
        role="dialog"
        tabindex="-1"
        aria-modal="true"
        use:focusTrap
        data-fh-component="dialog"
        onclick={(e) => e.stopPropagation()}
        onkeydown={(e) => e.stopPropagation()}
      >
        <header><h2>{t($language, '添加共享目录')}</h2></header>
        <div class="field">
          <span>{t($language, '根目录')}</span>
          <RootSelect
            roots={roots}
            rootId={grantRoot ?? 0}
            {mounts}
            showLabel={false}
            label={t($language, '根目录')}
            onchange={(value) => {
              grantRoot = value;
              grantPath = '';
              if (roots.find((root) => root.id === value)?.read_only) grantMode = 'ro';
            }}
          />
        </div>
        <label class="field"><span>{t($language, '路径')}</span>
          <div
            class="path-input"
            role="button"
            tabindex="0"
            onclick={() => (grantPickerOpen = !grantPickerOpen)}
            onkeydown={(event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                grantPickerOpen = !grantPickerOpen;
              }
            }}
          >
            <input bind:value={grantPath} placeholder="/" readonly />
            <span class="chevron"><Icon name="chevron-down" size={16} /></span>
          </div>
        </label>
        {#if grantPickerOpen && grantRoot !== null}
          <div class="inline-picker">
            <DirectoryPicker
              {roots}
              rootId={grantRoot}
              path={grantPath}
              showRoot={false}
              excludeSymlinks
              onRootChange={() => {}}
              onPathChange={(value) => (grantPath = value)}
            />
          </div>
        {/if}
        <label class="field"><span>{t($language, '名称')}</span>
          <input class="ui-input" bind:value={grantLabel} />
        </label>
        <div class="field">
          <span>{t($language, '权限')}</span>
          <div class="ui-switch-row">
            <ModeSwitch
              value={grantMode}
              disabled={grantRootReadOnly || busy}
              label={t($language, '权限')}
              onChange={(mode) => (grantMode = mode)}
            />
          </div>
        </div>
        {#if grantRootReadOnly}
          <p class="hint">{t($language, '上游目录只读，只能创建只读共享。')}</p>
        {/if}
        <label class="ui-switch-row">
          <span>{t($language, '允许下游分享此目录')}</span>
          <Switch
            checked={grantPublicShare}
            onchange={(checked) => (grantPublicShare = checked)}
          />
        </label>
        <p class="hint">
          {t($language, '允许下游为这个远程目录创建公开分享链接。默认关闭。')}
        </p>
        <label class="ui-switch-row">
          <span>{t($language, '允许下游继续共享此目录')}</span>
          <Switch
            checked={grantChainGrant}
            onchange={(checked) => (grantChainGrant = checked)}
          />
        </label>
        <p class="hint">
          {t($language, '允许下游为这个远程目录创建新的共享目录。默认关闭。')}
        </p>
        <footer>
          <button type="button" onclick={() => { grantOpen = false; grantPickerOpen = false; }}>{t($language, '取消')}</button>
          <button type="button" class="primary" disabled={busy || !grantLabel.trim()} onclick={() => void createGrant()}>
            {t($language, '添加')}
          </button>
        </footer>
      </div>
    </div>
  {/if}

  {#if tokenOpen}
    <div
      class="backdrop nested"
      role="presentation"
      onpointerdown={backdropDown}
      onclick={(event) => backdropClick(event, () => (tokenOpen = false))}
    >
      <div
        class="dialog small"
        role="dialog"
        tabindex="-1"
        aria-modal="true"
        use:focusTrap
        data-fh-component="dialog"
        onclick={(e) => e.stopPropagation()}
        onkeydown={(e) => e.stopPropagation()}
      >
        <header><h2>{t($language, '添加访问令牌')}</h2></header>
        <label class="field"><span>{t($language, '名称')}</span
          ><input class="ui-input" bind:value={tokenName} /></label>
        <label class="field"><span>{t($language, '有效期（天，0 为永久）')}</span>
          <input class="ui-input" type="number" min="0" bind:value={tokenDays} />
        </label>
        <div class="grant-picker">
          {#each grants as grant (grant.id)}
            <label class="ui-check-row">
              <Checkbox
                checked={tokenGrants.includes(grant.id)}
                label={grant.label}
                onchange={(checked) => {
                  tokenGrants = checked
                    ? [...tokenGrants, grant.id]
                    : tokenGrants.filter((id) => id !== grant.id);
                }}
              />
              <span class="ui-check-row__name">{grant.label}</span>
              <span class="ui-status"
                >{effectiveGrantMode(grant) === 'rw'
                  ? t($language, '读写')
                  : t($language, '只读')}</span
              >
            </label>
          {/each}
        </div>
        <footer>
          <button type="button" onclick={() => (tokenOpen = false)}>{t($language, '取消')}</button>
          <button type="button" class="primary" disabled={busy || !tokenName.trim() || tokenGrants.length === 0} onclick={() => void createToken()}>
            {t($language, '创建')}
          </button>
        </footer>
      </div>
    </div>
  {/if}

  {#if addDirToken}
    <div
      class="backdrop nested"
      role="presentation"
      onpointerdown={backdropDown}
      onclick={(event) => backdropClick(event, () => (addDirToken = null))}
    >
      <div
        class="dialog small"
        role="dialog"
        tabindex="-1"
        aria-modal="true"
        use:focusTrap
        data-fh-component="dialog"
        onclick={(e) => e.stopPropagation()}
        onkeydown={(e) => e.stopPropagation()}
      >
        <header><h2>{t($language, '添加目录')}</h2><span class="hint">{addDirToken.name}</span></header>
        <div class="grant-picker">
          {#each grants as grant (grant.id)}
            {@const authorized = addDirToken?.grant_ids.includes(grant.id) ?? false}
            <label class="ui-check-row" class:is-disabled={authorized}>
              <Checkbox
                checked={authorized || addDirSelected.includes(grant.id)}
                disabled={authorized}
                label={`${grant.label} · ${displayPath(grant)}`}
                onchange={(checked) => toggleAddDir(grant.id, checked)}
              />
              <span class="ui-check-row__name">{grant.label}</span>
              <span class="ui-check-row__path">{displayPath(grant)}</span>
              <span class="ui-status"
                >{effectiveGrantMode(grant) === 'rw'
                  ? t($language, '读写')
                  : t($language, '只读')}</span
              >
              {#if authorized}<span class="ui-status">{t($language, '已包含')}</span>{/if}
            </label>
          {/each}
        </div>
        <footer>
          <button type="button" onclick={() => (addDirToken = null)}>{t($language, '取消')}</button>
          <button type="button" class="primary" disabled={busy || addDirSelected.length === 0} onclick={() => void confirmAddDir()}>
            {t($language, '添加')}
          </button>
        </footer>
      </div>
    </div>
  {/if}

  {#if detailsToken}
    <div
      class="backdrop nested"
      role="presentation"
      onpointerdown={backdropDown}
      onclick={(event) => backdropClick(event, () => (detailsToken = null))}
    >
      <div
        class="dialog small wide"
        role="dialog"
        tabindex="-1"
        aria-modal="true"
        use:focusTrap
        data-fh-component="dialog"
        onclick={(e) => e.stopPropagation()}
        onkeydown={(e) => e.stopPropagation()}
      >
        <header>
          <h2>{t($language, '令牌详情')}</h2>
          <span class="hint">{detailsToken.name} · {detailsToken.prefix}…</span>
        </header>
        <div class="details">
          {#each details as entry, index (index)}
            <div class="detail-row">
              <span class="detail-time">{formatDate(entry.created_at)}</span>
              <span class="detail-op">{entry.op}</span>
              <span class="detail-path path">{entry.path ?? '—'}</span>
              <span class="detail-ip">{entry.ip ?? '—'}</span>
              <span class="detail-bytes">{formatBytes(entry.bytes)}</span>
            </div>
          {:else}
            {#if !detailsBusy}<p class="hint">{t($language, '还没有访问记录。')}</p>{/if}
          {/each}
        </div>
        <footer>
          {#if detailsBusy}<span class="loading">{t($language, '加载中…')}</span>{/if}
          <button type="button" onclick={() => (detailsToken = null)}>{t($language, '关闭')}</button>
        </footer>
      </div>
    </div>
  {/if}

  {#if revokeGrantTarget}
    <ConfirmDialog
      open
      title={t($language, '撤销共享目录')}
      message={t($language, '撤销后下游将无法再访问「{name}」，确定？', {
        name: revokeGrantTarget.label,
      })}
      confirmLabel={t($language, '撤销')}
      danger
      onConfirm={() => void revokeGrant()}
      onCancel={() => (revokeGrantTarget = null)}
    />
  {/if}

  {#if revokeTokenTarget}
    <ConfirmDialog
      open
      title={t($language, '撤销访问令牌')}
      message={t($language, '撤销后该令牌立即失效：{name}', {
        name: revokeTokenTarget.name,
      })}
      confirmLabel={t($language, '撤销')}
      danger
      onConfirm={() => void revokeToken()}
      onCancel={() => (revokeTokenTarget = null)}
    />
  {/if}

  {#if newToken}
    <div class="backdrop nested" role="presentation">
      <div class="dialog small" role="dialog" tabindex="-1" aria-modal="true" use:focusTrap>
        <header><h2>{rotated ? t($language, '令牌已轮换') : t($language, '令牌已创建')}</h2></header>
        <p class="hint">{t($language, '令牌只显示这一次')}</p>
        <code class="token-value">{newToken}</code>
        <div class="token-actions">
          <button type="button" class="secondary" onclick={() => void copyToken()}>
            {copied ? t($language, '已复制') : t($language, '复制令牌')}
          </button>
          <button type="button" class="primary" onclick={() => void copyInvite()}>
            {copied ? t($language, '已复制') : t($language, '复制邀请信息')}
          </button>
        </div>
        <footer><button type="button" class="secondary" onclick={() => (newToken = '')}>{t($language, '关闭')}</button></footer>
      </div>
    </div>
  {/if}
{/if}

<style>
  .backdrop { position: fixed; inset: 0; z-index: var(--z-modal); display: grid; place-items: center; padding: 24px; background: var(--scrim); }
  .backdrop.nested { z-index: var(--z-modal-nested); }
  .dialog { display: grid; width: min(var(--modal-lg), 100%); max-height: calc(100vh - 48px); overflow: auto; gap: 14px; padding: 20px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--surface); box-shadow: var(--shadow-2); }
  .dialog.small { width: min(var(--modal-md), 100%); }
  .dialog.small.wide { width: min(680px, 100%); }
  header { display: flex; align-items: flex-start; gap: 12px; }
  header h2 { margin: 0; font-size: var(--fs-20); }
  header p, .hint { margin: 4px 0 0; color: var(--text-2); font-size: var(--fs-13); }
  .icon { margin-left: auto; border: none; background: transparent; color: var(--text-2); cursor: pointer; }
  .section-head { margin-top: 4px; }
  .section-head h3 { margin: 0; font-size: var(--fs-16); }
  .add-button {
    height: var(--control-h);
    padding: 0 12px;
    border: 1px solid var(--border);
    border-radius: var(--radius-control);
    background: var(--surface);
    color: var(--text);
    cursor: pointer;
  }
  .list { display: grid; gap: 8px; }
  .grant-card { display: grid; gap: 8px; padding: 10px 12px; }
  .grant-head { display: flex; align-items: baseline; gap: 12px; }
  .grant-title { display: flex; min-width: 0; flex: 1; align-items: baseline; gap: 8px; }
  .grant-meta { display: flex; align-items: baseline; gap: 16px; margin-left: auto; white-space: nowrap; }
  .grant-path {
    min-width: 0;
    flex: 1;
    overflow: hidden;
    color: var(--text-2);
    font-family: var(--font-mono);
    font-size: var(--fs-12);
    font-weight: var(--fw-regular);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .grant-options { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 24px; }
  .grant-toggle {
    display: inline-flex;
    min-height: var(--control-h-sm);
    align-items: center;
    gap: 8px;
    color: var(--text);
    cursor: pointer;
    font-size: var(--fs-13);
    white-space: nowrap;
  }
  .grant-name { flex: 0 1 auto; font-weight: var(--fw-semibold); }
  .inline-name {
    display: inline-flex;
    max-width: 100%;
    align-items: center;
    gap: 4px;
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--text);
    cursor: pointer;
    font: inherit;
    font-size: var(--fs-13);
    font-weight: var(--fw-regular);
  }
  .inline-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .inline-input { width: 100%; }
  .grant-name-input { width: 100%; font-weight: var(--fw-semibold); }
  .token-name-input { width: 180px; }
  .count { color: var(--text-2); font-size: var(--fs-12); white-space: nowrap; }
  .token-card { padding: 10px 12px; display: grid; gap: 8px; }
  .token-head { display: flex; align-items: center; justify-content: space-between; gap: 8px 12px; flex-wrap: wrap; }
  .token-title { display: flex; align-items: baseline; gap: 8px; min-width: 0; }
  .token-name { font-size: var(--fs-15); }
  .token-head-actions { display: flex; align-items: center; gap: 8px; margin-left: auto; flex-wrap: wrap; }
  code { font-size: var(--fs-12); color: var(--text-2); }
  .days-input { width: 70px; }
  .token-grants { display: grid; gap: 8px; border-top: 1px solid var(--border); padding-top: 8px; }
  .add-dir { justify-self: start; }
  footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; }
  .loading { margin-right: auto; color: var(--text-2); font-size: var(--fs-12); }
  footer button {
    height: var(--control-h);
    padding: 0 14px;
    border: 1px solid var(--border);
    border-radius: var(--radius-control);
    background: var(--surface);
    color: var(--text);
    cursor: pointer;
  }
  footer .secondary { border-color: var(--surface-2); background: var(--surface-2); }
  footer .primary { border-color: var(--accent); background: var(--accent); color: var(--on-accent); }
  .field { display: grid; gap: 6px; }
  .path-input { display: flex; height: var(--control-h); align-items: center; border: 1px solid var(--border); border-radius: var(--radius-control); background: var(--surface-2); overflow: hidden; }
  .path-input:focus-within { border-color: var(--accent); box-shadow: 0 0 0 2px var(--accent-soft); }
  .path-input:focus-visible { outline: none; }
  .path-input input:focus-visible { outline: none; }
  .path-input input { height: 100%; flex: 1; padding: 0 10px; border: 0; background: transparent; cursor: pointer; }
  .chevron { display: inline-flex; align-items: center; padding-right: 10px; color: var(--text-2); }
  .field > span { color: var(--text-2); font-size: var(--fs-14); }
  .grant-picker {
    display: grid;
    max-height: 240px;
    gap: 0;
    overflow: auto;
    border: 1px solid var(--border);
    border-radius: var(--radius-control);
    padding: 4px;
  }
  .grant-picker .ui-check-row__name { flex: 0 1 auto; }
  .grant-picker .ui-check-row__path { flex: 1 1 160px; }
  .details { display: grid; gap: 2px; max-height: 320px; overflow: auto; border: 1px solid var(--border); border-radius: var(--radius-control); padding: 6px; }
  .detail-row { display: grid; grid-template-columns: 120px 70px minmax(0, 1fr) 120px 80px; gap: 8px; font-size: var(--fs-11); color: var(--text-2); padding: 4px 6px; }
  .detail-op { color: var(--text); }
  .detail-path { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .detail-bytes { text-align: right; font-variant-numeric: tabular-nums; }
  .token-value { padding: 10px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface-2); overflow-wrap: anywhere; }
  .token-actions { display: flex; gap: 8px; justify-content: flex-end; }
  .token-actions button { height: var(--control-h); padding: 0 14px; border: 1px solid var(--border); border-radius: var(--radius-control); cursor: pointer; }
  .token-actions .primary { background: var(--accent); color: var(--on-accent); border-color: var(--accent); }
  .token-actions .secondary { background: var(--surface); color: var(--text); }

  @media (max-width: 640px) {
    .backdrop { padding: 0; align-items: stretch; }
    .dialog {
      display: flex;
      width: 100%;
      height: 100vh;
      height: 100dvh;
      max-height: 100vh;
      max-height: 100dvh;
      flex-direction: column;
      border-radius: 0;
      padding: 14px;
    }
    .dialog > footer { margin-top: auto; }
    .dialog.small, .dialog.small.wide { width: 100%; height: auto; max-height: 100vh; border-radius: 0; }
    .dialog.small, .dialog.small.wide { width: 100%; height: auto; max-height: 100dvh; border-radius: 0; }
    .section-head { align-items: flex-start; gap: 8px; }
    .grant-head { flex-wrap: wrap; align-items: flex-start; }
    .grant-title { flex: 1 1 100%; }
    .grant-meta { width: 100%; justify-content: flex-end; }
    .grant-options { gap: 8px 16px; }
    .grant-toggle { white-space: normal; }
    .token-head { align-items: flex-start; }
    .token-head-actions { width: 100%; margin-left: 0; gap: 10px; }
    .detail-row {
      grid-template-columns: minmax(0, 1fr) auto;
      grid-template-areas:
        'op bytes'
        'path path'
        'time ip';
      gap: 2px 10px;
      padding: 8px 6px;
      border-bottom: 1px solid var(--border);
    }
    .detail-row:last-child { border-bottom: 0; }
    .detail-op { grid-area: op; font-size: var(--fs-12); font-weight: 600; }
    .detail-bytes { grid-area: bytes; }
    .detail-path { grid-area: path; }
    .detail-time { grid-area: time; }
    .detail-ip { grid-area: ip; }
    .details { max-height: none; border: 0; padding: 0; }
    .grant-picker .ui-check-row { flex-wrap: wrap; }
    .grant-picker .ui-check-row__path { flex-basis: 100%; padding-left: 26px; }
    footer { flex-wrap: wrap; }
    footer button { flex: 1; min-width: 120px; }
  }
</style>
