<script lang="ts">
  import type { ServerPath } from '../api';
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import Checkbox from './Checkbox.svelte';
  import ModeSwitch from './ModeSwitch.svelte';
  import { overlayGuard } from '../overlayGuard';

  let {
    paths,
    assigned,
    onClose,
    onAssign,
  }: {
    paths: ServerPath[];
    assigned: string[];
    onClose: () => void;
    onAssign: (items: Array<{ path: ServerPath; readOnly: boolean }>) => Promise<void>;
  } = $props();

  let selected = $state<number[]>([]);
  let modes = $state<Record<number, 'ro' | 'rw'>>({});
  let busy = $state(false);
  let error = $state('');

  function modeOf(id: number): 'ro' | 'rw' {
    return modes[id] ?? 'rw';
  }

  function toggle(id: number, checked: boolean): void {
    selected = checked ? [...selected, id] : selected.filter((item) => item !== id);
  }

  async function submit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const items = selected
      .map((id) => paths.find((item) => item.id === id))
      .filter((path): path is ServerPath => path !== undefined)
      .map((path) => ({ path, readOnly: modeOf(path.id) === 'ro' }));
    if (items.length === 0) {
      error = t($language, '请选择外部路径');
      return;
    }
    busy = true;
    error = '';
    try {
      await onAssign(items);
      onClose();
    } catch (err) {
      error = err instanceof Error ? err.message : t($language, '分配失败');
    } finally {
      busy = false;
    }
  }
</script>

<div class="ui-dialog-overlay" role="presentation" use:overlayGuard={onClose}>
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <form
    class="ui-dialog assign-dialog"
    data-fh-component="assign-path"
    onsubmit={(event) => void submit(event)}
    onclick={(event) => event.stopPropagation()}
  >
    <header class="ui-dialog__header">
      <h2>{t($language, '分配外部路径')}</h2>
      <button type="button" class="ui-icon-button" aria-label={t($language, '关闭')} onclick={onClose}
        ><Icon name="close" size={18} /></button
      >
    </header>
    <div class="path-list">
      {#each paths as path (path.id)}
        {@const disabled = assigned.includes(path.real_path)}
        <div class="ui-check-row" class:is-disabled={disabled}>
          <Checkbox
            checked={disabled || selected.includes(path.id)}
            disabled={disabled}
            label={`${path.alias} · ${path.real_path}`}
            onchange={(checked) => toggle(path.id, checked)}
          />
          <span class="path-name">{path.alias}</span>
          <span class="path-real">{path.real_path}</span>
          {#if disabled}
            <span class="ui-status">{t($language, '已分配')}</span>
          {:else}
            <ModeSwitch
              value={modeOf(path.id)}
              label={`${path.alias} · ${t($language, '权限')}`}
              onChange={(mode) => (modes = { ...modes, [path.id]: mode })}
            />
          {/if}
        </div>
      {/each}
      {#if paths.length === 0}<p class="ui-empty">
          {t($language, '还没有外部路径，请先在外部路径区添加。')}
        </p>{/if}
    </div>
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    <footer class="ui-dialog__footer">
      <button type="button" class="ui-button ui-button--ghost" onclick={onClose}
        >{t($language, '取消')}</button
      ><button type="submit" class="ui-button ui-button--primary" disabled={busy || selected.length === 0}
        >{busy ? t($language, '分配中…') : t($language, '分配 {count} 项', { count: selected.length })}</button
      >
    </footer>
  </form>
</div>

<style>
  .assign-dialog {
    width: min(var(--modal-md), 100%);
  }
  .path-list {
    max-height: 340px;
    overflow: auto;
    border: 1px solid var(--border);
    border-radius: var(--radius-control);
    background: var(--surface-2);
  }
  .path-list .ui-check-row {
    padding: 8px 10px;
  }
  .path-name {
    width: 100px;
    flex: 0 0 100px;
    overflow: hidden;
    font-weight: var(--fw-semibold);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .path-real {
    min-width: 0;
    flex: 1;
    overflow: hidden;
    color: var(--text-2);
    font-family: var(--font-mono);
    font-size: var(--fs-12);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .error {
    margin: 0;
    color: var(--danger);
    font-size: var(--fs-13);
  }
  @media (max-width: 640px) {
    .path-name {
      width: auto;
      flex: 0 1 auto;
    }
    .path-real {
      flex-basis: 100%;
      padding-left: 26px;
    }
    .ui-check-row {
      flex-wrap: wrap;
    }
  }
</style>
