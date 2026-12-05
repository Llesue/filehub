<script lang="ts">
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import { overlayGuard } from '../overlayGuard';
  let {
    onClose,
    onSave,
  }: { onClose: () => void; onSave: (path: string, alias: string) => Promise<void> } = $props();
  let path = $state('');
  let alias = $state('');
  let busy = $state(false);
  let error = $state('');
  async function submit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    busy = true;
    error = '';
    try {
      await onSave(path.trim(), alias.trim());
      onClose();
    } catch (err) {
      error = err instanceof Error ? err.message : t($language, '添加失败');
    } finally {
      busy = false;
    }
  }
</script>

<div class="ui-dialog-overlay" role="presentation" use:overlayGuard={onClose}>
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <form
    class="ui-dialog ui-dialog--sm path-dialog"
    data-fh-component="external-path-dialog"
    onsubmit={(event) => void submit(event)}
    onclick={(event) => event.stopPropagation()}
  >
    <header class="ui-dialog__header">
      <h2>{t($language, '添加外部路径')}</h2>
      <button type="button" class="ui-icon-button" aria-label={t($language, '关闭')} onclick={onClose}
        ><Icon name="close" size={18} /></button
      >
    </header>
    <label class="ui-field"
      ><span>{t($language, '服务器目录')}</span><input
        class="ui-input"
        bind:value={path}
        placeholder="/mnt/red"
      /></label
    >
    <label class="ui-field"
      ><span>{t($language, '别名')}</span><input
        class="ui-input"
        bind:value={alias}
        placeholder={t($language, '红盘')}
      /></label
    >
    <p class="hint">
      {t($language, '目录必须已存在且可读；添加后到用户卡片的“分配外部路径”中授权。')}
    </p>
    {#if error}<p class="error">{error}</p>{/if}
    <footer class="ui-dialog__footer">
      <button type="button" class="ui-button ui-button--ghost" onclick={onClose}
        >{t($language, '取消')}</button
      ><button type="submit" class="ui-button ui-button--primary" disabled={busy || !path.trim() || !alias.trim()}
        >{busy ? t($language, '添加中…') : t($language, '添加')}</button
      >
    </footer>
  </form>
</div>

<style>
  .path-dialog {
    width: min(var(--modal-sm), 100%);
  }
  .hint {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-12);
  }
  .error {
    margin: 0;
    color: var(--danger);
    font-size: var(--fs-13);
  }
</style>
