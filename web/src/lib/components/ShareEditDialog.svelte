<script lang="ts">
  import { onMount } from 'svelte';
  import type { ShareInfo } from '../api';
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import ModeSwitch from './ModeSwitch.svelte';
  import { overlayGuard } from '../overlayGuard';
  let {
    share,
    onClose,
    onSave,
  }: { share: ShareInfo; onClose: () => void; onSave: (readOnly: boolean) => Promise<void> } =
    $props();
  let readOnly = $state(false);
  onMount(() => {
    readOnly = share.read_only;
  });
  let busy = $state(false);
  let error = $state('');
  async function submit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    busy = true;
    error = '';
    try {
      await onSave(readOnly);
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
    class="ui-dialog ui-dialog--sm edit-dialog"
    data-fh-component="share-edit-dialog"
    onsubmit={(event) => void submit(event)}
    onclick={(event) => event.stopPropagation()}
  >
    <header class="ui-dialog__header">
      <h2>{t($language, '编辑分享')}</h2>
      <button type="button" class="ui-icon-button" aria-label={t($language, '关闭')} onclick={onClose}>
        <Icon name="close" size={18} />
      </button>
    </header>
    <div class="row">
      <span>{t($language, '权限')}</span>
      <ModeSwitch
        value={readOnly ? 'ro' : 'rw'}
        label={t($language, '分享权限')}
        onChange={(mode) => (readOnly = mode === 'ro')}
      />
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
  .edit-dialog {
    width: min(var(--modal-sm), 100%);
  }
  .row {
    display: flex;
    min-height: var(--control-h);
    align-items: center;
    justify-content: space-between;
    color: var(--text-2);
    font-size: var(--fs-13);
  }
  .error {
    margin: 0;
    color: var(--danger);
    font-size: var(--fs-13);
  }
</style>
