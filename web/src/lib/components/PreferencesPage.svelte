<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type Capabilities, type User, type UserPreferences } from '../api';
  import { language, t, type Lang } from '../i18n';
  import { showNotice } from '../notices';
  import AvatarCropper from './AvatarCropper.svelte';
  import Icon from './Icon.svelte';
  import PasswordDialog from './PasswordDialog.svelte';
  import RemoteShareSettings from './RemoteShareSettings.svelte';
  import Switch from './Switch.svelte';

  let {
    user,
    csrf,
    preferences,
    capabilities,
    system,
    canShareRemote,
    canMountRemote,
    onPreferences,
  }: {
    user: User;
    csrf: string;
    preferences: UserPreferences;
    capabilities: Capabilities;
    system: { thumbnails: boolean; editor: boolean; terminal: boolean };
    canShareRemote: boolean;
    canMountRemote: boolean;
    onPreferences: (preferences: UserPreferences) => void;
  } = $props();

  let passwordOpen = $state(false);
  let sharingOpen = $state(false);
  let avatarInput = $state<HTMLInputElement | null>(null);
  let avatarCropSrc = $state('');
  let pending = $state<Record<string, boolean>>({});
  let shareActivityNotify = $state(true);

  onMount(() => {
    try {
      shareActivityNotify = localStorage.getItem('filehub.notify.share_activity') !== '0';
    } catch {
      shareActivityNotify = true;
    }
  });

  function setShareActivityNotify(enabled: boolean): void {
    shareActivityNotify = enabled;
    try {
      localStorage.setItem('filehub.notify.share_activity', enabled ? '1' : '0');
    } catch {
      // localStorage may be unavailable; the in-memory toggle still applies.
    }
  }

  async function persist(
    patch: Parameters<typeof api.updatePreferences>[0],
    key?: string,
  ): Promise<void> {
    if (key && pending[key]) return;
    if (key) pending = { ...pending, [key]: true };
    try {
      const result = await api.updatePreferences(patch, csrf);
      onPreferences(result.preferences);
    } catch (error) {
      showNotice(error instanceof Error ? error.message : t($language, '偏好保存失败'));
    } finally {
      if (key) {
        const next = { ...pending };
        delete next[key];
        pending = next;
      }
    }
  }

  function chooseAvatar(event: Event): void {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = '';
    if (!file) return;
    avatarCropSrc = URL.createObjectURL(file);
  }

  async function saveCroppedAvatar(blob: Blob): Promise<void> {
    try {
      const result = await api.uploadAvatar(blob, csrf);
      onPreferences(result.preferences);
    } catch (error) {
      showNotice(error instanceof Error ? error.message : t($language, '头像上传失败'));
    } finally {
      avatarCropSrc = '';
    }
  }

  async function changePassword(current: string, next: string): Promise<void> {
    await api.changePassword(current, next, csrf);
    showNotice(t($language, '密码已更新'), 'info', t($language, '修改成功'));
  }
</script>

<section class="preferences-page" data-fh-component="preferences-page">
  <header class="page-header">
    <div>
      <h1>{t($language, '个人设置')}</h1>
      <p>{t($language, '账号、外观和文件浏览行为，修改后即时保存。')}</p>
    </div>
    <Icon name="settings" size={24} />
  </header>

  <section class="pref-card ui-card">
    <h2>{t($language, '账号')}</h2>
    <div class="profile-row">
      <button type="button" class="avatar-button" onclick={() => avatarInput?.click()}>
        {#if preferences.avatar_version > 0}
          <img src={api.avatarUrl(user.id, preferences.avatar_version)} alt={t($language, '头像')} />
        {:else}
          {user.username.slice(0, 1).toUpperCase()}
        {/if}
        <span class="avatar-edit pencil-hint"><Icon name="pencil" size={14} /></span>
      </button>
      <div class="profile-info">
        <strong>{user.username}</strong>
        <button type="button" class="link" onclick={() => (passwordOpen = true)}
          >{t($language, '修改密码')}</button
        >
      </div>
      <input
        bind:this={avatarInput}
        class="hidden-input"
        type="file"
        accept="image/jpeg,image/png,image/webp"
        onchange={chooseAvatar}
      />
    </div>
  </section>

  {#if canShareRemote}
    <section class="pref-card ui-card">
      <h2>{t($language, '远程共享设置')}</h2>
      <p class="hint">{t($language, '把本地目录共享给其他 FileHub 实例。')}</p>
      <button type="button" class="pref-action" onclick={() => (sharingOpen = true)}>
        {t($language, '管理远程共享')}
      </button>
    </section>
    <RemoteShareSettings {csrf} open={sharingOpen} onClose={() => (sharingOpen = false)} />
  {/if}

  <section class="pref-card ui-card">
    <h2>{t($language, '外观')}</h2>
    <label class="pref-row" data-fh-component="setting-row">
      <span>{t($language, '主题')}</span>
      <select
        class="ui-select"
        value={preferences.theme}
        onchange={(event) =>
          void persist({
            theme: (event.currentTarget as HTMLSelectElement).value as 'light' | 'dark' | 'system',
          })}
      >
        <option value="system">{t($language, '跟随系统')}</option>
        <option value="light">{t($language, '浅色')}</option>
        <option value="dark">{t($language, '深色')}</option>
      </select>
    </label>
    <label class="pref-row" data-fh-component="setting-row">
      <span>{t($language, '语言')}</span>
      <select
        class="ui-select"
        value={preferences.language}
        onchange={(event) =>
          void persist({ language: (event.currentTarget as HTMLSelectElement).value as Lang })}
      >
        <option value="zh-CN">{t($language, '中文')}</option>
        <option value="en">English</option>
      </select>
    </label>
    {#if system.editor}
      <label class="pref-row" data-fh-component="setting-row">
        <span>{t($language, '启用文本文件编辑')}</span>
        <Switch
          checked={preferences.editor_enabled}
          disabled={pending.editor_enabled}
          onchange={(checked) => void persist({ editor_enabled: checked }, 'editor_enabled')}
        />
      </label>
    {/if}
    {#if system.terminal && capabilities.terminal}
      <label class="pref-row" data-fh-component="setting-row">
        <span>{t($language, '启用终端')}</span>
        <Switch
          checked={preferences.terminal_enabled}
          disabled={pending.terminal_enabled}
          onchange={(checked) => void persist({ terminal_enabled: checked }, 'terminal_enabled')}
        />
      </label>
    {/if}
  </section>

  <section class="pref-card ui-card">
    <h2>{t($language, '文件浏览')}</h2>
    {#if canMountRemote}
      <label class="pref-row" data-fh-component="setting-row">
        <span>{t($language, '启用远程目录挂载')}</span>
        <Switch
          checked={preferences.remote_mount_enabled}
          disabled={pending.remote_mount_enabled}
          onchange={(checked) =>
            void persist({ remote_mount_enabled: checked }, 'remote_mount_enabled')}
        />
      </label>
    {/if}
    <label class="pref-row" data-fh-component="setting-row">
      <span>{t($language, '显示隐藏文件')}</span>
      <Switch
        checked={preferences.show_hidden}
        disabled={pending.show_hidden}
        onchange={(checked) => void persist({ show_hidden: checked }, 'show_hidden')}
      />
    </label>
    {#if system.thumbnails}
      <label class="pref-row" data-fh-component="setting-row">
        <span>{t($language, '显示缩略图')}</span>
        <Switch
          checked={preferences.show_thumbnails}
          disabled={pending.show_thumbnails}
          onchange={(checked) => void persist({ show_thumbnails: checked }, 'show_thumbnails')}
        />
      </label>
    {/if}
    <label class="pref-row" data-fh-component="setting-row">
      <span>{t($language, '分享访问通知')}</span>
      <Switch checked={shareActivityNotify} onchange={setShareActivityNotify} />
    </label>
    <label class="pref-row" data-fh-component="setting-row">
      <span>{t($language, '上传同名文件')}</span>
      <select
        class="ui-select"
        value={preferences.upload_conflict}
        onchange={(event) =>
          void persist({
            upload_conflict: (event.currentTarget as HTMLSelectElement).value as
              'rename' | 'overwrite' | 'skip',
          })}
      >
        <option value="rename">{t($language, '自动重命名')}</option>
        <option value="overwrite">{t($language, '覆盖')}</option>
        <option value="skip">{t($language, '跳过')}</option>
      </select>
    </label>
  </section>

  {#if Object.keys(pending).length > 0}<p class="saving">{t($language, '保存中…')}</p>{/if}
</section>

<PasswordDialog
  open={passwordOpen}
  onClose={() => (passwordOpen = false)}
  onSave={changePassword}
/>

{#if avatarCropSrc}
  <AvatarCropper
    src={avatarCropSrc}
    onConfirm={(blob) => void saveCroppedAvatar(blob)}
    onClose={() => (avatarCropSrc = '')}
  />
{/if}

<style>
  .preferences-page {
    display: flex;
    width: min(100%, 1000px);
    margin: 0 auto;
    flex-direction: column;
    gap: 18px;
  }
  .page-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  h1 {
    margin: 0 0 4px;
    font-size: var(--fs-24);
    font-weight: 500;
  }
  .page-header p {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-13);
  }
  .pref-card {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding: 16px;
  }
  h2 {
    margin: 0;
    font-size: var(--fs-16);
    font-weight: 600;
  }
  .profile-row {
    display: flex;
    align-items: center;
    gap: 14px;
  }
  .avatar-button {
    position: relative;
    display: grid;
    width: 64px;
    height: 64px;
    flex: 0 0 auto;
    place-items: center;
    overflow: visible;
    padding: 0;
    box-sizing: border-box;
    border: 1px solid var(--border);
    border-radius: 50%;
    background: var(--accent-soft);
    color: var(--accent-text);
    font-size: var(--fs-24);
    font-weight: 600;
  }
  .avatar-button img {
    display: block;
    width: 100%;
    height: 100%;
    border-radius: 50%;
    object-fit: cover;
  }
  .avatar-edit {
    position: absolute;
    right: -10px;
    bottom: -8px;
    display: grid;
    width: 23px;
    height: 23px;
    place-items: center;
    border: 2px solid var(--surface);
    border-radius: 50%;
    background: var(--accent);
    color: var(--on-accent);
  }
  .profile-info {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .profile-info strong {
    font-size: var(--fs-16);
  }
  .link {
    align-self: flex-start;
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--accent-text);
    font-size: var(--fs-13);
  }
  .hint {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-13);
  }

  .hidden-input {
    display: none;
  }
  .pref-action {
    align-self: flex-start;
    height: var(--control-h);
    padding: 0 12px;
    border: 1px solid var(--border);
    border-radius: var(--radius-control);
    background: var(--surface-2);
    color: var(--text);
    cursor: pointer;
  }

  .pref-row {
    display: flex;
    min-height: 44px;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    color: var(--text);
    font-size: var(--fs-13);
  }
  .pref-row .ui-select {
    width: min(220px, 50%);
  }
  .saving {
    color: var(--text-2);
    font-size: var(--fs-12);
    text-align: right;
  }
</style>
