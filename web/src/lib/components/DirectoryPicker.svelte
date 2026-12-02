<script lang="ts">
  import { api, type Entry, type RemoteMount, type Root } from '../api';
  import { language, t } from '../i18n';
  import FileName from './FileName.svelte';
  import Icon from './Icon.svelte';
  import RootSelect from './RootSelect.svelte';

  let {
    roots,
    rootId,
    path,
    mounts,
    showRoot = true,
    rootLabel,
    rootName,
    excludeSymlinks = false,
    onRootChange,
    onPathChange,
    onReadOnly,
  }: {
    roots: Root[];
    rootId: number;
    path: string;
    mounts?: Record<number, RemoteMount>;
    showRoot?: boolean;
    rootLabel?: string;
    rootName?: (root: Root) => string;
    excludeSymlinks?: boolean;
    onRootChange: (rootId: number) => void;
    onPathChange: (path: string) => void;
    onReadOnly?: (readOnly: boolean) => void;
  } = $props();

  let directories = $state<Entry[]>([]);
  let loading = $state(false);
  let error = $state('');
  let loadSeq = 0;

  $effect(() => {
    const activeRoot = rootId;
    const activePath = path;
    const seq = ++loadSeq;
    void load(activeRoot, activePath, seq);
  });

  async function load(activeRoot: number, activePath: string, seq: number): Promise<void> {
    if (!activeRoot) {
      directories = [];
      loading = false;
      error = '';
      return;
    }
    loading = true;
    error = '';
    try {
      const result = await api.list(activeRoot, activePath, 'name', 'asc', false);
      if (seq !== loadSeq) return;
      directories = result.entries.filter(
        (entry) =>
          entry.is_dir &&
          (!excludeSymlinks || !entry.is_symlink) &&
          !(entry.is_symlink && entry.symlink_state !== undefined && entry.symlink_state !== 'ok'),
      );
      onReadOnly?.(result.read_only);
    } catch (value) {
      if (seq !== loadSeq) return;
      error = value instanceof Error ? value.message : t($language, '目录加载失败');
      directories = [];
      onReadOnly?.(false);
    } finally {
      if (seq === loadSeq) loading = false;
    }
  }

  function enter(name: string): void {
    onPathChange(path ? `${path}/${name}` : name);
  }

  function up(): void {
    onPathChange(path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');
  }

  function changeRoot(next: number): void {
    onRootChange(next);
  }
</script>

{#if showRoot}
  <RootSelect
    {roots}
    {rootId}
    {mounts}
    label={rootLabel ?? t($language, '存储目录')}
    {rootName}
    onchange={changeRoot}
  />
{/if}

<div class="picker-path">
  <button type="button" class="crumb" onclick={() => onPathChange('')}>/</button>
  {#each path.split('/').filter(Boolean) as segment, index (index)}
    <button
      type="button"
      class="crumb"
      onclick={() => onPathChange(path.split('/').slice(0, index + 1).join('/'))}
      >{segment}</button
    >
  {/each}
</div>

<div class="picker-list">
  {#if loading}
    <p class="picker-note">{t($language, '加载中…')}</p>
  {:else if error}
    <p class="picker-error">{error}</p>
  {:else}
    {#if path}
      <button type="button" class="picker-row" onclick={up}>
        <Icon name="folder" size={18} />
        <span>.. {t($language, '上一级')} ..</span>
      </button>
    {/if}
    {#each directories as directory (directory.name)}
      <button type="button" class="picker-row" onclick={() => enter(directory.name)}>
        <Icon name="folder" size={18} />
        <FileName name={directory.name} isDir />
      </button>
    {/each}
    {#if directories.length === 0}
      <p class="picker-empty">{t($language, '当前目录没有子目录，可直接选择这里。')}</p>
    {/if}
  {/if}
</div>

<style>
  .picker-path {
    display: flex;
    min-height: 32px;
    flex-wrap: wrap;
    align-items: center;
    gap: 2px;
    color: var(--text-2);
    font-family: var(--font-mono);
    font-size: var(--fs-12);
  }

  .crumb {
    padding: 2px 4px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--accent-text);
    font: inherit;
  }

  .crumb:hover {
    background: var(--hover);
  }

  .picker-list {
    max-height: 280px;
    overflow: auto;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface-2);
  }

  .picker-row {
    display: flex;
    width: 100%;
    min-height: 40px;
    align-items: center;
    gap: 10px;
    padding: 6px 12px;
    border: 0;
    border-bottom: 1px solid var(--border);
    background: transparent;
    color: var(--text);
    text-align: left;
  }

  .picker-row:hover {
    background: var(--hover);
  }

  .picker-row :global(svg) {
    flex: 0 0 auto;
  }

  .picker-row :global(.file-name) {
    flex: 1;
    min-width: 0;
  }

  .picker-note,
  .picker-empty,
  .picker-error {
    margin: 0;
    padding: 14px 12px;
    color: var(--text-2);
    font-size: var(--fs-13);
  }

  .picker-error {
    color: var(--danger);
  }
</style>
