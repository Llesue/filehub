<script lang="ts">
  import { focusTrap } from '../focusTrap';
  import { onMount } from 'svelte';
  import { type RemoteMount, type Root } from '../api';
  import { language, rootAlias, t } from '../i18n';
  import DirectoryPicker from './DirectoryPicker.svelte';
  import Switch from './Switch.svelte';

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
    class="ui-dialog-overlay"
    role="presentation"
    onpointerdown={(event) => (overlayPressed = event.target === event.currentTarget)}
    onclick={(event) => {
      if (overlayPressed && event.target === event.currentTarget) onClose();
      overlayPressed = false;
    }}
  >
    <!-- svelte-ignore a11y_no_noninteractive_element_to_interactive_role -->
    <form
      class="ui-dialog transfer-dialog" data-fh-component="transfer-dialog"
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
      <label class="option ui-switch-row">
        <span>{t($language, '保留修改时间')}</span>
        <Switch checked={preserveMtime} onchange={(checked) => (preserveMtime = checked)} />
      </label>
      <footer class="ui-dialog__footer">
        <button type="button" class="ui-button ui-button--ghost" onclick={onClose}>{t($language, '取消')}</button>
        <button type="submit" class="ui-button ui-button--primary" disabled={targetReadOnly}
          >{mode === 'copy' ? t($language, '复制到这里') : t($language, '移动到这里')}</button
        >
      </footer>
    </form>
  </div>
{/if}

<style>
  .transfer-dialog {
    width: min(var(--modal-md), 100%);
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
    color: var(--text-2);
    cursor: pointer;
    font-size: var(--fs-13);
  }
</style>
