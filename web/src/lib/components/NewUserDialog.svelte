<script lang="ts">
  import { onMount } from 'svelte';
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import { overlayGuard } from '../overlayGuard';

  let {
    defaultQuotaBytes = 15 * 1024 ** 3,
    onClose,
    onSave,
  }: {
    defaultQuotaBytes?: number;
    onClose: () => void;
    onSave: (username: string, password: string, quotaBytes: number) => Promise<void>;
  } = $props();

  let username = $state('');
  let password = $state(randomPassword());
  let quota = $state('');
  let unit = $state('GB');
  onMount(() => {
    quota = String(Math.round(defaultQuotaBytes / 1024 ** 3));
  });
  let busy = $state(false);
  let error = $state('');

  function randomPassword(): string {
    const alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%';
    const bytes = crypto.getRandomValues(new Uint8Array(24));
    return Array.from(bytes, (value) => alphabet[value % alphabet.length]).join('');
  }

  function bytes(): number {
    const value = Number(quota);
    const multiplier =
      unit === 'B' ? 1 : unit === 'KB' ? 1024 : unit === 'MB' ? 1024 ** 2 : 1024 ** 3;
    return Math.max(0, value) * multiplier;
  }

  async function submit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    error = '';
    if (!username.trim() || !password) {
      error = t($language, '用户名和密码不能为空');
      return;
    }
    busy = true;
    try {
      await onSave(username.trim(), password, bytes());
      onClose();
    } catch (err) {
      error = err instanceof Error ? err.message : t($language, '创建用户失败');
    } finally {
      busy = false;
    }
  }
</script>

<div class="ui-dialog-overlay" role="presentation" use:overlayGuard={onClose}>
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <form
    class="ui-dialog ui-dialog--sm user-dialog"
    data-fh-component="new-user-dialog"
    onsubmit={(event) => void submit(event)}
    onclick={(event) => event.stopPropagation()}
  >
    <header class="ui-dialog__header">
      <h2>{t($language, '新建用户')}</h2>
      <button type="button" class="ui-icon-button" aria-label={t($language, '关闭')} onclick={onClose}
        ><Icon name="close" size={18} /></button
      >
    </header>
    <label class="ui-field"
      ><span>{t($language, '用户名')}</span><input
        class="ui-input"
        bind:value={username}
        autocomplete="off"
      /></label
    >
    <label class="ui-field"
      ><span>{t($language, '临时密码（首次登录必须修改）')}</span><input
        class="ui-input"
        bind:value={password}
        autocomplete="new-password"
        minlength="6"
      /></label
    >
    <label class="ui-field">
      <span>{t($language, '配额')}</span>
      <div class="quota-row">
        <input class="ui-input" bind:value={quota} type="number" min="0" /><select
          class="ui-select"
          bind:value={unit}
          ><option>B</option><option>KB</option><option>MB</option><option>GB</option><option>TB</option></select
        >
      </div></label
    >
    {#if error}<p class="error">{error}</p>{/if}
    <footer class="ui-dialog__footer">
      <button type="button" class="ui-button ui-button--ghost" onclick={onClose}
        >{t($language, '取消')}</button
      ><button type="submit" class="ui-button ui-button--primary" disabled={busy}
        >{busy ? t($language, '创建中…') : t($language, '创建用户')}</button
      >
    </footer>
  </form>
</div>

<style>
  .user-dialog {
    width: min(var(--modal-sm), 100%);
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
