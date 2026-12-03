<script lang="ts">
  import { focusTrap } from '../focusTrap';
  import { onMount } from 'svelte';
  import { type RemoteMount, type Root } from '../api';
  import { language, rootAlias, t } from '../i18n';
  import DirectoryPicker from './DirectoryPicker.svelte';

  let {
    open,
    mode,
    count,
    roots,
    mounts,
    initialRoot,
    initialPath,
    onConfirm,
    onClose,
  }: {
    open: boolean;
    mode: 'copy' | 'move';
    count: number;
    roots: Root[];
    mounts?: Record<number, RemoteMount>;
    initialRoot: number | null;
    initialPath: string;
    onConfirm: (rootId: number, path: string, preserveMtime: boolean) => void;
    onClose: () => void;
  } = $props();

  let rootId = $state(0);
  let path = $state('');
  let targetReadOnly = $state(false);
  let preserveMtime = $state(true);
  let overlayPressed = false;

  onMount(() => {
    rootId = initialRoot ?? roots[0]?.id ?? 0;
    path = initialPath;
  });

  function submit(event: SubmitEvent): void {
    event.preventDefault();
    if (rootId && !targetReadOnly) onConfirm(rootId, path, preserveMtime);
  }
</script>

{#if open}
  <div
    class="dialog-overlay"
    role="presentation"
    onpointerdown={(event) => (overlayPressed = event.target === event.currentTarget)}
    onclick={(event) => {
      if (overlayPressed && event.target === event.currentTarget) onClose();
      overlayPressed = false;
    }}
  >
    <!-- svelte-ignore a11y_no_noninteractive_element_to_interactive_role -->
    <form
      class="transfer-dialog"
      role="dialog"
      aria-modal="true"
      aria-label={mode === 'copy' ? t($language, '复制到') : t($language, '移动到')}
      onsubmit={submit}
      onclick={(event) => event.stopPropagation()}
      use:focusTrap
      onkeydown={(event) => {
        if (event.key === 'Escape') onClose();
      }}
    >
      <h2>{mode === 'copy' ? t($language, '复制到') : t($language, '移动到')}</h2>
      <p class="hint">{t($language, '共 {count} 项，点击选择目标目录。', { count })}</p>
      <DirectoryPicker
        {roots}
        {mounts}
        {rootId}
        {path}
        rootLabel={t($language, '存储目录')}
        rootName={(root) => rootAlias($language, root.alias)}
        onRootChange={(id) => {
          rootId = id;
          path = '';
        }}
        onPathChange={(value) => (path = value)}
        onReadOnly={(value) => (targetReadOnly = value)}
      />
      {#if targetReadOnly}
        <p class="readonly-hint">{t($language, '目标目录不可写')}</p>
      {/if}
      <label class="option">
        <input type="checkbox" bind:checked={preserveMtime} />
        <span>{t($language, '保留修改时间')}</span>
      </label>
      <div class="dialog-actions">
        <button type="button" class="ghost" onclick={onClose}>{t($language, '取消')}</button>
        <button type="submit" disabled={targetReadOnly}
          >{mode === 'copy' ? t($language, '复制到这里') : t($language, '移动到这里')}</button
        >
      </div>
    </form>
  </div>
{/if}

<style>
  .dialog-overlay {
    position: fixed;
    inset: 0;
    z-index: var(--z-modal);
    display: grid;
    place-items: center;
    padding: 24px;
    background: var(--scrim);
  }

  .transfer-dialog {
    display: grid;
    width: min(var(--modal-md), 100%);
    gap: 12px;
    padding: var(--modal-padding);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    box-shadow: var(--shadow-2);
  }

  h2 {
    margin: 0;
    font-size: var(--fs-20);
    font-weight: 600;
  }

  .hint {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-13);
  }

  .readonly-hint {
    margin: 0;
    color: var(--danger);
    font-size: var(--fs-13);
  }

  .option {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--text-2);
    font-size: var(--fs-13);
    cursor: pointer;
  }

  .option input {
    width: 15px;
    height: 15px;
    margin: 0;
    accent-color: var(--accent);
  }

  .dialog-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }

  .dialog-actions button {
    height: 38px;
    padding: 0 16px;
    border: 1px solid var(--accent);
    border-radius: var(--radius-sm);
    background: var(--accent);
    color: var(--on-accent);
  }

  .dialog-actions button.ghost {
    border-color: var(--border);
    background: transparent;
    color: var(--text);
  }
</style>
