<script lang="ts">
  import { api, type RemoteMount, type Root } from '../api';
  import { avatarColor, avatarInitial } from '../avatar';
  import Icon from './Icon.svelte';

  let {
    root,
    mount = null,
    size = 18,
  }: {
    root: Root;
    mount?: RemoteMount | null;
    size?: number;
  } = $props();

  let failed = $state(false);
  let lastKey = $state('');

  $effect(() => {
    const key = `${root.id}:${mount?.id ?? 0}:${mount?.avatar_key ?? mount?.avatar_version ?? 0}`;
    if (key !== lastKey) {
      lastKey = key;
      failed = false;
    }
  });
</script>

{#if root.kind !== 'remote'}
  <span class="root-badge" style={`--root-badge-size:${size}px`}>
    <Icon name="server" size={size} />
  </span>
{:else if mount && mount.avatar_version && !failed}
  <span class="root-badge avatar" style={`--root-badge-size:${size}px`}>
    <img
      src={api.remoteAvatarUrl(mount.id, mount.avatar_version, mount.avatar_key)}
      alt=""
      loading="lazy"
      onerror={() => (failed = true)}
    />
  </span>
{:else if mount?.owner_name}
  <span
    class="root-badge avatar initial"
    style={`--root-badge-size:${size}px;background:${avatarColor(mount.owner_name)}`}
  >
    {avatarInitial(mount.owner_name)}
  </span>
{:else}
  <span class="root-badge" style={`--root-badge-size:${size}px`}>
    <Icon name="globe" size={size} />
  </span>
{/if}

<style>
  .root-badge {
    display: inline-grid;
    width: var(--root-badge-size);
    height: var(--root-badge-size);
    flex: 0 0 auto;
    place-items: center;
    overflow: hidden;
    border-radius: 5px;
    color: var(--text-2);
  }

  .root-badge.avatar {
    border-radius: 50%;
    background: var(--surface-2);
  }

  .root-badge.avatar img {
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  .root-badge.initial {
    color: #fff;
    font-size: calc(var(--root-badge-size) * 0.46);
    font-weight: 650;
    line-height: 1;
  }
</style>
