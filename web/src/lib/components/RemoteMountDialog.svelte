<script lang="ts">
  import { tick } from 'svelte';
  import { slide } from 'svelte/transition';
  import {
    api,
    ApiError,
    type RemoteGrant,
    type RemoteMount,
  } from '../api';
  import { language, t } from '../i18n';
  import { remoteLatency } from '../remoteLatency.svelte';
  import { relativeTimeParts } from '../time';
  import ConfirmDialog from './ConfirmDialog.svelte';
  import Icon from './Icon.svelte';
  import PencilHint from './PencilHint.svelte';
  import CollapseToggle from './CollapseToggle.svelte';

  const collapseDuration =
    typeof window !== 'undefined' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
      ? 0
      : 180;

  let {
    open,
    csrf,
    onClose,
    onMounted,
    onAliasChanged,
  }: {
    open: boolean;
    csrf: string;
    onClose: () => void;
    onMounted: (rootId: number | null) => void;
    onAliasChanged?: (rootId: number, alias: string) => void;
  } = $props();

  type Group = {
    key: string;
    online: boolean;
    name: string;
    baseUrl: string;
    version: string;
    addresses: string[];
    mounts: RemoteMount[];
  };

  let view = $state<'list' | 'wizard'>('list');
  let mounts = $state<RemoteMount[]>([]);
  let loading = $state(false);
  let error = $state('');
  let testingKey = $state<string | null>(null);
  let removeTarget = $state<RemoteMount | null>(null);
  let addressGroup = $state<Group | null>(null);
  let addressText = $state('');
  let addressBusy = $state(false);
  let editingId = $state<number | null>(null);
  let editingAlias = $state('');
  let editingGroupKey = $state<string | null>(null);
  let editingGroupName = $state('');
  type AvailableGrant = { id: number; label: string; mode: 'ro' | 'rw'; mounted: boolean; mount_id: number | null };
  let availableByGroup = $state<Record<string, AvailableGrant[]>>({});
  let attachBusy = $state(false);
  let expandedGroups = $state<Record<string, boolean>>({});
  let backdropPressed = $state(false);

  let wizardStep = $state<1 | 2>(1);
  let wizardUrl = $state('');
  let wizardToken = $state('');
  let showToken = $state(false);
  let wizardBusy = $state(false);
  let wizardError = $state('');
  let wizardVersion = $state('');
  let wizardIps = $state<string[]>([]);
  let wizardAddressClass = $state('');
  let wizardGrants = $state<RemoteGrant[]>([]);
  let wizardSelected = $state<number[]>([]);
  let wizardAliases = $state<Record<number, string>>({});

  const groups = $derived.by(() => {
    const result: Record<string, Group> = {};
    for (const mount of mounts) {
      const key = mount.token_key ?? `${mount.base_url}:${mount.token_prefix ?? ''}`;
      const existing = result[key];
      const addresses = [mount.base_url];
      for (const address of mount.addresses ?? []) {
        if (!addresses.includes(address.url)) addresses.push(address.url);
      }
      if (existing) {
        existing.mounts.push(mount);
        for (const address of addresses) {
          if (!existing.addresses.includes(address)) existing.addresses.push(address);
        }
      } else {
        result[key] = {
          key,
          online: mount.state === 'online',
          name: mount.token_name || mount.token_prefix || t($language, '远程令牌'),
          baseUrl: mount.base_url,
          version: '',
          addresses,
          mounts: [mount],
        };
      }
    }
    for (const group of Object.values(result)) {
      group.online = group.mounts.some((mount) => mount.state === 'online');
      group.version = group.mounts.find((mount) => mount.peer_version)?.peer_version ?? '';
    }
    return Object.values(result);
  });

  $effect(() => {
    if (!open) return;
    expandedGroups = {};
    view = 'list';
    load();
  });

  function message(value: unknown): string {
    if (value instanceof ApiError) return value.message;
    if (value instanceof Error) return value.message;
    return String(value);
  }

  function formatLastSeen(seconds: number): string {
    const parts = relativeTimeParts(seconds);
    switch (parts.unit) {
      case 'just-now':
        return t($language, '刚刚');
      case 'minute':
        return t($language, '{count} 分钟前', { count: parts.count });
      case 'hour':
        return t($language, '{count} 小时前', { count: parts.count });
      case 'day':
        return t($language, '{count} 天前', { count: parts.count });
      case 'week':
        return t($language, '{count} 周前', { count: parts.count });
      case 'month':
        return t($language, '{count} 个月前', { count: parts.count });
      default:
        return t($language, '{count} 年前', { count: parts.count });
    }
  }

  function mountAllowsPublicShare(mount: RemoteMount): boolean {
    return mount.allow_public_share ?? mount.allow_chain_share;
  }

  function mountAllowsChainGrant(mount: RemoteMount): boolean {
    return mount.allow_chain_grant ?? mount.allow_chain_share;
  }

  function mountTooltip(mount: RemoteMount, group: Group): string {
    const parts = [mount.alias, mount.base_url];
    const version = mount.peer_version || group.version;
    if (version) parts.push(`v${version.replace(/^v/, '')}`);
    parts.push(mount.mode === 'rw' ? t($language, '读写') : t($language, '只读'));
    if (mount.chain_depth > 0) {
      parts.push(`${t($language, '多级共享')} ${mount.chain_depth}`);
    }
    parts.push(
      mountAllowsPublicShare(mount)
        ? t($language, '允许下游分享此目录')
        : t($language, '未允许下游分享此目录'),
    );
    parts.push(
      mountAllowsChainGrant(mount)
        ? t($language, '允许下游继续共享此目录')
        : t($language, '未允许下游继续共享此目录'),
    );
    if (mount.chain_path.length > 0) parts.push(mount.chain_path.join(' ← '));
    if (mount.state === 'online') {
      const ping = remoteLatency.get(group.key);
      parts.push(ping && ping > 0 ? `${ping}ms` : t($language, '在线'));
    } else {
      parts.push(t($language, '离线'));
      parts.push(
        mount.last_ok_at
          ? `${t($language, '上次在线')} ${formatLastSeen(mount.last_ok_at)}`
          : t($language, '从未连接'),
      );
    }
    return parts.join(' · ');
  }

  function toggleGroup(key: string): void {
    expandedGroups = { ...expandedGroups, [key]: !expandedGroups[key] };
  }

  async function load(): Promise<void> {
    loading = true;
    error = '';
    try {
      mounts = (await api.remoteMounts()).mounts;
      await tick();
      await loadAvailable();
    } catch (value) {
      error = message(value);
    } finally {
      loading = false;
    }
  }

  async function loadAvailable(): Promise<void> {
    const next: Record<string, AvailableGrant[]> = {};
    for (const group of groups) {
      const mount = group.mounts[0];
      if (!mount || mount.state !== 'online') continue;
      try {
        next[group.key] = (await api.remoteMountGrants(mount.id)).grants.map((grant) => ({
          id: grant.id,
          label: grant.label,
          mode: grant.mode,
          mounted: grant.mounted,
          mount_id: grant.mount_id,
        }));
      } catch {
        // Offline peers simply have no unmounted rows.
      }
    }
    availableByGroup = next;
  }

  async function test(group: Group): Promise<void> {
    const mount = group.mounts[0];
    if (!mount) return;
    testingKey = group.key;
    error = '';
    try {
      const result = await api.remoteTestMount(mount.id, csrf);
      if (result.ok && result.latency_ms > 0) {
        remoteLatency.set(group.key, result.latency_ms);
      } else {
        remoteLatency.delete(group.key);
      }
      const ids = new Set(group.mounts.map((item) => item.id));
      const version = result.server_version?.trim();
      mounts = mounts.map((item) => {
        if (!ids.has(item.id)) return item;
        return {
          ...item,
          state: result.ok ? 'online' : 'offline',
          peer_version: version || item.peer_version,
        };
      });
      if (result.removed) {
        await load();
        return;
      }
      if (result.ok) {
        await loadAvailable();
      } else {
        error = result.message || t($language, '测试失败');
      }
    } catch (value) {
      error = message(value);
      remoteLatency.delete(group.key);
    } finally {
      testingKey = null;
    }
  }

  function openAddresses(group: Group): void {
    addressGroup = group;
    addressText = group.addresses.join('\n');
  }

  async function saveAddresses(): Promise<void> {
    const group = addressGroup;
    if (!group) return;
    const urls = addressText
      .split(/[\n,]+/)
      .map((value) => value.trim())
      .filter(Boolean);
    if (urls.length === 0) {
      error = t($language, '至少需要一个地址');
      return;
    }
    addressBusy = true;
    error = '';
    try {
      for (const mount of group.mounts) {
        await api.remoteUpdateMountAddresses(mount.id, urls, csrf);
      }
      addressGroup = null;
      await load();
    } catch (value) {
      error = message(value);
    } finally {
      addressBusy = false;
    }
  }

  function beginRename(mount: RemoteMount): void {
    editingId = mount.id;
    editingAlias = mount.alias;
  }

  async function finishRename(mount: RemoteMount): Promise<void> {
    if (editingId !== mount.id) return;
    const alias = editingAlias.trim();
    editingId = null;
    if (!alias || alias === mount.alias) return;
    try {
      await api.remoteRenameMount(mount.id, alias, csrf);
      mounts = mounts.map((item) => (item.id === mount.id ? { ...item, alias } : item));
      onAliasChanged?.(mount.root_id, alias);
    } catch (value) {
      error = message(value);
    }
  }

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

  function beginGroupRename(group: Group): void {
    editingGroupKey = group.key;
    editingGroupName = group.name;
  }

  async function finishGroupRename(group: Group): Promise<void> {
    if (editingGroupKey !== group.key) return;
    const name = editingGroupName.trim();
    editingGroupKey = null;
    if (!name || name === group.name) return;
    const mount = group.mounts[0];
    if (!mount) return;
    try {
      await api.remoteRenameMountToken(mount.id, name, csrf);
      await load();
    } catch (value) {
      error = message(value);
    }
  }

  function applyInvite(value: string): void {
    const url = value.match(/https?:\/\/[^\s]+/);
    const token = value.match(/fhfed_[A-Za-z0-9_-]+/);
    if (url) wizardUrl = url[0].replace(/[),.;]+$/, '');
    if (token) wizardToken = token[0];
  }

  async function toggleMode(mount: RemoteMount): Promise<void> {
    const next = mount.mode === 'rw' ? 'ro' : 'rw';
    error = '';
    if (next === 'rw') {
      if (mount.state !== 'online') {
        error = t($language, '远端离线，无法确认权限');
        return;
      }
      if (remoteModeOf(mount) === 'ro') {
        error = t($language, '远端共享为只读，不能切换为读写');
        return;
      }
    }
    try {
      await api.remoteUpdateMountMode(mount.id, next, csrf);
      mounts = mounts.map((item) => (item.id === mount.id ? { ...item, mode: next } : item));
    } catch (value) {
      error = message(value);
    }
  }

  function remoteModeOf(mount: RemoteMount): 'ro' | 'rw' | null {
    for (const groupGrants of Object.values(availableByGroup)) {
      const grant = groupGrants.find((item) => item.mounted && item.mount_id === mount.id);
      if (grant) return grant.mode;
    }
    return null;
  }

  async function confirmRemove(): Promise<void> {
    const mount = removeTarget;
    removeTarget = null;
    if (!mount) return;
    try {
      await api.remoteDeleteMount(mount.id, csrf);
      await load();
      onMounted(null);
    } catch (value) {
      error = message(value);
    }
  }

  async function attach(group: Group, grantId: number): Promise<void> {
    const mount = group.mounts[0];
    if (!mount) return;
    attachBusy = true;
    error = '';
    try {
      await api.remoteAttachGrant(mount.id, grantId, csrf);
      await load();
      onMounted(null);
    } catch (value) {
      error = message(value);
    } finally {
      attachBusy = false;
    }
  }

  function resetWizard(): void {
    wizardStep = 1;
    wizardUrl = '';
    wizardToken = '';
    showToken = false;
    wizardError = '';
    wizardVersion = '';
    wizardIps = [];
    wizardAddressClass = '';
    wizardGrants = [];
    wizardSelected = [];
    wizardAliases = {};
  }

  async function probeAndPreview(): Promise<void> {
    if (!wizardUrl.trim() || !wizardToken.trim()) return;
    wizardBusy = true;
    wizardError = '';
    try {
      const probe = await api.remoteProbe(wizardUrl.trim(), csrf);
      wizardVersion = probe.server_version;
      wizardIps = probe.resolved_ips;
      wizardAddressClass = probe.address_class;
      const preview = await api.remotePreview(wizardUrl.trim(), wizardToken.trim(), csrf);
      wizardGrants = preview.grants;
      wizardSelected = preview.grants.map((grant) => grant.id);
      for (const grant of preview.grants) {
        wizardAliases[grant.id] = grant.label;
      }
      wizardStep = 2;
    } catch (value) {
      wizardError = message(value);
    } finally {
      wizardBusy = false;
    }
  }

  async function mountSelected(): Promise<void> {
    if (wizardSelected.length === 0) return;
    wizardBusy = true;
    wizardError = '';
    const rootIds: number[] = [];
    try {
      for (const grantId of wizardSelected) {
        const grant = wizardGrants.find((item) => item.id === grantId);
        if (!grant) continue;
        const created = await api.remoteCreateMount(
          [wizardUrl.trim()],
          wizardToken.trim(),
          grantId,
          (wizardAliases[grantId] ?? grant.label).trim() || grant.label,
          csrf,
        );
        rootIds.push(created.root_id);
      }
      resetWizard();
      view = 'list';
      await load();
      onMounted(rootIds[0] ?? null);
    } catch (value) {
      wizardError = message(value);
    } finally {
      wizardBusy = false;
    }
  }

  function formatCache(bytes: number | undefined): string {
    if (!bytes || bytes <= 0) return '';
    if (bytes < 1024) return `${bytes}B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)}KB`;
    return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
  }
</script>

{#if open}
  <div
    class="backdrop"
    role="presentation"
    onpointerdown={backdropDown}
    onclick={(event) => backdropClick(event, onClose)}
  >
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <div
      class="dialog"
      role="dialog"
      tabindex="-1"
      aria-modal="true"
      aria-label={t($language, '远程目录')}
      onclick={(event) => event.stopPropagation()}
    >
      {#if view === 'list'}
        <header>
          <div>
            <h2>{t($language, '远程目录')}</h2>
            <p>{t($language, '挂载另一个 FileHub 实例共享的目录。')}</p>
          </div>
          <button type="button" class="icon" aria-label={t($language, '关闭')} onclick={onClose}>
            <Icon name="close" size={16} />
          </button>
        </header>

        {#if error}<p class="error">{error}</p>{/if}

        {#each groups as group (group.key)}
          {@const ping = remoteLatency.get(group.key)}
          <section class="group ui-card">
            <div class="group-head">
              {#if editingGroupKey === group.key}
                <input
                  class="alias-input group-name-input"
                  bind:value={editingGroupName}
                  use:focusInput
                  onblur={() => void finishGroupRename(group)}
                  onkeydown={(event) => {
                    if (event.key === 'Enter') event.currentTarget.blur();
                    if (event.key === 'Escape') editingGroupKey = null;
                  }}
                />
              {:else}
                <button type="button" class="group-name" onclick={() => beginGroupRename(group)}>
                  {group.name}<PencilHint size={12} />
                </button>
              {/if}
              <span class="server">{group.baseUrl}</span>
              <button
                type="button"
                class="plus"
                aria-label={t($language, '管理服务器地址')}
                title={t($language, '管理服务器地址')}
                onclick={() => openAddresses(group)}
              ><Icon name="plus" size={13} /></button>
              {#if group.addresses.length > 1}
                <span class="addr-count">+{group.addresses.length - 1}</span>
              {/if}
              <span class="badge" class:online-badge={group.online} class:offline-badge={!group.online}>
                {group.online ? t($language, '在线') : t($language, '离线')}
              </span>
              {#if group.version}<span class="badge">v{group.version}</span>{/if}
              {#if ping !== undefined}
                <span
                  class="latency"
                  class:good={ping < 200}
                  class:warn={ping >= 200 && ping < 800}
                  class:bad={ping >= 800}
                >{ping}ms</span>
              {/if}
              <button type="button" class="link" onclick={() => void test(group)}>
                {testingKey === group.key ? t($language, '测试中…') : t($language, '测试链接')}
              </button>
              <CollapseToggle
                expanded={!!expandedGroups[group.key]}
                label={expandedGroups[group.key] ? t($language, '折叠') : t($language, '展开')}
                controls={`mount-group-${group.key}`}
                onToggle={() => toggleGroup(group.key)}
              />
            </div>
            {#if expandedGroups[group.key]}
              <div class="group-body" id={`mount-group-${group.key}`} transition:slide={{ duration: collapseDuration }}>
            {#each group.mounts as mount (mount.id)}
              <div class="mount-row" title={mountTooltip(mount, group)}>
                {#if editingId === mount.id}
                  <input
                    class="alias-input"
                    bind:value={editingAlias}
                    use:focusInput
                    onblur={() => void finishRename(mount)}
                    onkeydown={(event) => {
                      if (event.key === 'Enter') event.currentTarget.blur();
                      if (event.key === 'Escape') {
                        editingId = null;
                        editingAlias = '';
                      }
                    }}
                  />
                {:else}
                  <button type="button" class="alias" title={mountTooltip(mount, group)} onclick={() => beginRename(mount)}>
                    <span class="alias-name">{mount.alias}</span><PencilHint size={12} />
                  </button>
                {/if}
                <span class="cache">
                  {#if formatCache(mount.thumb_cache_bytes)}
                    {t($language, '缩略图缓存')} {formatCache(mount.thumb_cache_bytes)}
                  {/if}
                </span>
                <div class="row-actions">
                  {#if mount.chain_depth > 0}
                    <span class="badge chain-badge">{t($language, '多级共享')} {mount.chain_depth}</span>
                  {/if}
                  {#if mountAllowsPublicShare(mount)}
                    <span class="badge chain-allow">{t($language, '允许下游分享')}</span>
                  {/if}
                  {#if mountAllowsChainGrant(mount)}
                    <span class="badge chain-allow">{t($language, '允许下游继续共享')}</span>
                  {/if}
                  <button
                    type="button"
                    class="badge mode-toggle"
                    title={t($language, '切换读写/只读')}
                    onclick={() => void toggleMode(mount)}
                  >{mount.mode === 'rw' ? t($language, '读写') : t($language, '只读')}</button>
                  <button type="button" class="danger" onclick={() => (removeTarget = mount)}>
                    {t($language, '断开挂载')}
                  </button>
                </div>
              </div>
            {/each}
            {#each (availableByGroup[group.key] ?? []).filter((grant) => !grant.mounted) as grant (grant.id)}
              <div class="mount-row unmounted">
                <span class="alias-text" title={grant.label}>{grant.label}</span>
                <div class="row-actions">
                  <span class="badge mode-label">
                    {grant.mode === 'rw' ? t($language, '读写') : t($language, '只读')}
                  </span>
                  <button
                    type="button"
                    class="add-mount"
                    disabled={attachBusy}
                    onclick={() => void attach(group, grant.id)}
                  >{t($language, '挂载目录')}</button>
                </div>
              </div>
            {/each}
              </div>
            {/if}
          </section>
        {:else}
          {#if !loading}<p class="hint">{t($language, '还没有连接远程目录。')}</p>{/if}
        {/each}

        <footer>
          {#if loading}<span class="loading">{t($language, '加载中…')}</span>{/if}
          <button type="button" class="secondary" onclick={onClose}>{t($language, '关闭')}</button>
          <button
            type="button"
            class="primary"
            onclick={() => {
              resetWizard();
              view = 'wizard';
            }}>+ {t($language, '添加实例')}</button
          >
        </footer>
      {:else}
        <header>
          <div>
            <h2>{wizardStep === 1 ? t($language, '添加 FileHub 实例') : t($language, '挂载远程目录')}</h2>
            {#if wizardStep === 1}
              <p>{t($language, '先校验地址，未保存的令牌不会发送。')}</p>
            {/if}
          </div>
          <button type="button" class="icon" aria-label={t($language, '关闭')} onclick={() => (view = 'list')}>
            <Icon name="close" size={16} />
          </button>
        </header>

        {#if wizardStep === 1}
          <label class="field">
            <span>{t($language, '服务器地址')}</span>
            <input
              bind:value={wizardUrl}
              placeholder="https://nas.example.com"
              oninput={(event) => applyInvite(event.currentTarget.value)}
            />
          </label>
          <label class="field">
            <span>{t($language, '令牌')}</span>
            <div class="token-row">
              <input
                type={showToken ? 'text' : 'password'}
                bind:value={wizardToken}
                oninput={(event) => applyInvite(event.currentTarget.value)}
              />
              <button type="button" onclick={() => (showToken = !showToken)}>
                {showToken ? t($language, '隐藏') : t($language, '显示')}
              </button>
            </div>
          </label>
          <p class="hint">{t($language, '也可以直接粘贴对方给的邀请信息。')}</p>
          {#if wizardVersion}
            <div class="probe">
              <strong>FileHub {wizardVersion}</strong>
              <span>{wizardIps.join(', ')} · {wizardAddressClass}</span>
            </div>
          {/if}
          {#if wizardError}<p class="error">{wizardError}</p>{/if}
          <footer>
            <button type="button" onclick={() => (view = 'list')}>{t($language, '取消')}</button>
            <button
              type="button"
              class="primary"
              disabled={wizardBusy || !wizardUrl.trim() || !wizardToken.trim()}
              onclick={() => void probeAndPreview()}
            >
              {wizardBusy ? t($language, '校验中…') : t($language, '下一步')}
            </button>
          </footer>
        {:else}
          <p class="hint">{wizardUrl} {#if wizardVersion}<span class="badge">v{wizardVersion}</span>{/if}</p>
          <div class="list">
            {#each wizardGrants as grant (grant.id)}
              <label class="grant-row">
                <input type="checkbox" bind:group={wizardSelected} value={grant.id} />
                <span>{grant.label}</span>
                <span class="badge">{grant.mode === 'rw' ? t($language, '读写') : t($language, '只读')}</span>
                <input
                  class="alias-input"
                  value={wizardAliases[grant.id] ?? grant.label}
                  oninput={(event) => (wizardAliases[grant.id] = event.currentTarget.value)}
                  aria-label={t($language, '目录名称')}
                />
              </label>
            {/each}
          </div>
          {#if wizardError}<p class="error">{wizardError}</p>{/if}
          <footer>
            <button type="button" onclick={() => (wizardStep = 1)}>{t($language, '返回')}</button>
            <button
              type="button"
              class="primary"
              disabled={wizardBusy || wizardSelected.length === 0}
              onclick={() => void mountSelected()}
            >
              {wizardBusy ? t($language, '挂载中…') : t($language, '挂载')}
            </button>
          </footer>
        {/if}
      {/if}
    </div>
  </div>

  {#if removeTarget}
    <ConfirmDialog
      open
      title={t($language, '断开挂载')}
      message={t($language, '确定断开「{alias}」？只删除本地挂载，不会撤销远端共享。', {
        alias: removeTarget.alias,
      })}
      confirmLabel={t($language, '断开挂载')}
      danger
      onConfirm={confirmRemove}
      onCancel={() => (removeTarget = null)}
    />
  {/if}

  {#if addressGroup}
    <div
      class="backdrop nested"
      role="presentation"
      onpointerdown={backdropDown}
      onclick={(event) => {
        backdropClick(event, () => (addressGroup = null));
        event.stopPropagation();
      }}
      onkeydown={() => {}}
    >
      <div
        class="dialog small"
        role="dialog"
        tabindex="-1"
        aria-modal="true"
        onclick={(e) => e.stopPropagation()}
        onkeydown={(e) => e.stopPropagation()}
      >
        <header>
          <h2>{t($language, '服务器地址')}</h2>
          <button type="button" class="icon" aria-label={t($language, '关闭')} onclick={() => (addressGroup = null)}>
            <Icon name="close" size={16} />
          </button>
        </header>
        <p class="hint">{t($language, '每行一个地址，第一行为主地址；测试和连接按从上到下尝试。')}</p>
        <textarea bind:value={addressText} rows="6"></textarea>
        {#if error}<p class="error">{error}</p>{/if}
        <footer>
          <button type="button" onclick={() => (addressGroup = null)}>{t($language, '取消')}</button>
          <button type="button" class="primary" disabled={addressBusy} onclick={() => void saveAddresses()}>
            {addressBusy ? t($language, '保存中…') : t($language, '保存')}
          </button>
        </footer>
      </div>
    </div>
  {/if}
{/if}

<style>
  .backdrop { position: fixed; inset: 0; z-index: var(--z-modal); display: grid; place-items: center; padding: 24px; background: var(--scrim); }
  .backdrop.nested { z-index: var(--z-modal-nested); }
  .dialog { display: grid; width: min(var(--modal-lg), 100%); max-height: calc(100vh - 48px); overflow: auto; gap: 14px; padding: 20px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--surface); box-shadow: var(--shadow-2); }
  .dialog.small { width: min(var(--modal-md), 100%); }
  header { display: flex; align-items: flex-start; gap: 12px; }
  header h2 { margin: 0; font-size: var(--fs-20); }
  header p { margin: 4px 0 0; color: var(--text-2); font-size: var(--fs-13); }
  .icon { margin-left: auto; border: none; background: transparent; color: var(--text-2); cursor: pointer; }
  .group { overflow: hidden; }
  .group-head {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0 14px;
    padding: 13px 0;
    border-bottom: 1px solid var(--border);
    flex-wrap: wrap;
  }
  .group-name { display: inline-flex; align-items: center; gap: 4px; border: none; background: transparent; color: var(--text); font: inherit; font-size: var(--fs-16); font-weight: 600; cursor: pointer; padding: 0; }
  .server { color: var(--text-2); font-size: var(--fs-13); overflow-wrap: anywhere; }
  .plus {
    display: grid;
    width: 22px;
    height: 22px;
    padding: 0;
    place-items: center;
    border: 1px solid var(--border);
    border-radius: 999px;
    background: var(--surface);
    color: var(--text-2);
    cursor: pointer;
  }
  .addr-count {
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--surface-2);
    color: var(--text-2);
    font-size: var(--fs-11);
  }
  .link { border: none; background: transparent; color: var(--text-2); cursor: pointer; font-size: var(--fs-12); }
  .group-head .link { margin-left: auto; }
  .latency { font-size: var(--fs-12); }
  .latency.good { color: var(--success); }
  .latency.warn { color: var(--warning); }
  .latency.bad { color: var(--danger); }
  .mount-row {
    display: grid;
    grid-template-columns: 160px 150px minmax(0, 1fr) auto;
    align-items: center;
    column-gap: 12px;
    padding: 7px 14px;
    border: 0;
    font-size: var(--fs-12);
  }
  .mount-row.unmounted { padding-bottom: 12px; }
  .alias, .alias-input { grid-column: 1; }
  .alias { display: inline-flex; align-items: center; gap: 4px; min-width: 0; max-width: 100%; border: none; background: transparent; color: var(--text); cursor: pointer; padding: 0; font: inherit; font-size: var(--fs-13); font-weight: var(--fw-regular); }
  .alias-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .alias-text { grid-column: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: var(--fs-13); font-weight: var(--fw-regular); }
  .alias-input { min-width: 0; width: 100%; padding: 4px 6px; border: 1px solid var(--accent); border-radius: 4px; background: var(--surface); color: var(--text); font-size: var(--fs-12); }
  .group-name-input { width: min(240px, 100%); flex: 0 1 240px; font-size: var(--fs-15); font-weight: var(--fw-semibold); }
  .badge { display: inline-block; padding: 1px 6px; border-radius: 999px; background: var(--surface-2); color: var(--text-2); font-size: var(--fs-11); white-space: nowrap; }
  .badge.online-badge { color: var(--success); }
  .badge.offline-badge { color: var(--danger); }
  .row-actions { grid-column: 4; display: flex; align-items: center; justify-content: flex-end; gap: 8px; }
  .mode-toggle { border: 0; cursor: pointer; }
  .cache { grid-column: 2; min-width: 0; overflow: hidden; color: var(--text-2); font-size: var(--fs-12); font-variant-numeric: tabular-nums; white-space: nowrap; text-overflow: ellipsis; }
  .danger { border: none; background: transparent; color: var(--danger); cursor: pointer; font-size: var(--fs-12); white-space: nowrap; }
  .add-mount { border: none; background: transparent; color: var(--success); cursor: pointer; font-size: var(--fs-12); white-space: nowrap; }
  footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; padding-top: 6px; }
  .loading { margin-right: auto; color: var(--text-2); font-size: var(--fs-12); }
  footer button { padding: 8px 14px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface); color: var(--text); cursor: pointer; }
  footer .secondary { border-color: var(--surface-2); background: var(--surface-2); }
  footer .primary { border-color: var(--accent); background: var(--accent); color: var(--on-accent); }
  .hint, .error { margin: 0; color: var(--text-2); font-size: var(--fs-14); }
  .error { color: var(--danger); }
  .field { display: grid; gap: 6px; }
  .field > span { color: var(--text-2); font-size: var(--fs-14); }
  input, textarea { padding: 9px 10px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface); color: var(--text); font: inherit; }
  .token-row { display: flex; gap: 8px; }
  .token-row input { flex: 1; }
  .token-row button { border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface); color: var(--text); cursor: pointer; }
  .probe { display: grid; gap: 3px; padding: 10px 12px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface-2); color: var(--text-2); font-size: var(--fs-13); }
  .probe strong { color: var(--text); }
  .list { display: grid; gap: 8px; }
  .grant-row { display: flex; align-items: center; gap: 10px; padding: 9px 12px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--surface); color: var(--text); cursor: pointer; text-align: left; }
  .grant-row .alias-input { margin-left: auto; width: 180px; }

  @media (max-width: 640px) {
    .backdrop { padding: 0; align-items: stretch; }
    .dialog {
      display: flex;
      width: 100%;
      height: 100dvh;
      max-height: 100dvh;
      flex-direction: column;
      border-radius: 0;
      padding: 14px;
    }
    .dialog > footer { margin-top: auto; }
    .dialog.small { width: 100%; height: auto; max-height: 100dvh; border-radius: 0; }
    header h2 { font-size: var(--fs-18); }
    .group-name { font-size: var(--fs-15); }
    .group-name-input { width: 100%; flex: 1 1 100%; }
    .group-head { margin: 0 8px; gap: 6px; }
    .server { width: 100%; order: 3; font-size: var(--fs-12); }
    .group-head .link { margin-left: auto; }
    .mount-row { grid-template-columns: minmax(0, 1fr) auto; column-gap: 8px; padding: 8px 10px; }
    .alias, .alias-input { grid-column: 1; }
    .cache { display: none; }
    .row-actions { grid-column: 2; gap: 8px; }
    footer { flex-wrap: wrap; }
    footer button { flex: 1; min-width: 120px; }
    .loading { width: 100%; }
    .grant-row { align-items: flex-start; }
    .grant-row .alias-input { width: 100%; margin-left: 0; }
  }
</style>
