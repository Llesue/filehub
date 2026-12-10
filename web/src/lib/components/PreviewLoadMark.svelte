<script lang="ts">
  import Icon from './Icon.svelte';
  import { language, t } from '../i18n';

  let { visible, success, error }: { visible: boolean; success: boolean; error: boolean } =
    $props();

  let label = $derived(error ? '加载失败' : success ? '完成' : '加载中…');
</script>

<span
  class="load-mark"
  class:loading={visible}
  class:success
  class:error
  role="status"
  aria-label={t($language, label)}
  title={t($language, label)}
>
  {#if success}
    <Icon name="check" size={18} />
  {:else if error}
    <span class="load-error">!</span>
  {:else}
    <span class="load-spinner"></span>
  {/if}
</span>

<style>
  .load-mark {
    display: grid;
    width: 32px;
    height: 32px;
    color: rgb(255 255 255 / 82%);
    place-items: center;
  }

  .load-mark.success {
    color: #6ee7a8;
  }

  .load-mark.error {
    color: #ff9f9f;
    font-weight: 700;
  }

  .load-spinner {
    width: 17px;
    height: 17px;
    border: 2px solid rgb(255 255 255 / 22%);
    border-top-color: rgb(255 255 255 / 88%);
    border-radius: 50%;
    animation: lightbox-spin 0.8s linear infinite;
  }

  @keyframes lightbox-spin {
    to {
      transform: rotate(360deg);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .load-spinner {
      animation: none;
      border-top-color: rgb(255 255 255 / 55%);
    }
  }
</style>
