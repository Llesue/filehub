<script lang="ts">
  import { onMount } from 'svelte';
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import { overlayGuard } from '../overlayGuard';
  let {
    value,
    onClose,
    onSave,
  }: {
    value: number | null;
    onClose: () => void;
    onSave: (bytes: number | null) => Promise<void>;
  } = $props();
  let amount = $state<string | number>('');
  let unit = $state('GB');
  onMount(() => {
    amount = value ? String(Math.round(value / 1024 ** 3)) : '15';
  });
  let busy = $state(false);
  let error = $state('');
  function bytes(): number | null {
    const raw = String(amount).trim();
    if (!raw) return null;
    const value = Number(raw);
    if (!Number.isFinite(value)) throw new Error(t($language, '请输入有效的配额数字'));
    return (
      Math.max(0, value) *
      (unit === 'B'
        ? 1
        : unit === 'KB'
          ? 1024
          : unit === 'MB'
            ? 1024 ** 2
            : unit === 'GB'
              ? 1024 ** 3
              : 1024 ** 4)
    );
  }
  async function submit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    busy = true;
    error = '';
    try {
      await onSave(bytes());
      onClose();
    } catch (err) {
      error = err instanceof Error ? err.message : t($language, '保存失败');
    } finally {
      busy = false;
    }
  }
</script>

<div class="ui-dialog-overlay" role="presentation" use:overlayGuard={onClose}>
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <form
    class="ui-dialog ui-dialog--sm quota-dialog"
    data-fh-component="quota-dialog"
    onsubmit={(event) => void submit(event)}
    onclick={(event) => event.stopPropagation()}
  >
    <header class="ui-dialog__header">
      <h2>{t($language, '配置配额')}</h2>
      <button type="button" class="ui-icon-button" aria-label={t($language, '关闭')} onclick={onClose}
        ><Icon name="close" size={18} /></button
      >
    </header>
    <p class="hint">{t($language, '留空表示不限制；只统计用户 home 目录。')}</p>
    <div class="quota-row">
      <input
        class="ui-input"
        bind:value={amount}
        type="number"
        min="0"
        placeholder={t($language, '不限制')}
      /><select class="ui-select" bind:value={unit}
        ><option>B</option><option>KB</option><option>MB</option><option>GB</option><option>TB</option></select
      >
    </div>
    {#if error}<p class="error">{error}</p>{/if}
    <footer class="ui-dialog__footer">
      <button type="button" class="ui-button ui-button--ghost" onclick={onClose}
        >{t($language, '取消')}</button
      ><button type="submit" class="ui-button ui-button--primary" disabled={busy}
        >{busy ? t($language, '保存中…') : t($language, '保存')}</button
      >
    </footer>
  </form>
</div>

<style>
  .quota-dialog {
    width: min(var(--modal-sm), 100%);
  }
  .hint {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-13);
  }
  .quota-row {
    display: grid;
    grid-template-columns: 1fr 100px;
    gap: 8px;
  }
  .error {
    margin: 0;
    color: var(--danger);
    font-size: var(--fs-13);
  }
</style>
