<script lang="ts">
  import { language, t } from '../i18n';

  let { state }: { state: 'building' | 'deferred' | 'failed' } = $props();
</script>

<div class="tile-cache-note" class:failed={state === 'failed'} role="status">
  {state === 'building'
    ? t($language, '正在准备 1:1 缓存…')
    : state === 'deferred'
      ? t($language, '等待系统资源，当前为预览放大')
      : t($language, '1:1 缓存不可用，当前为预览放大')}
</div>

<style>
  .tile-cache-note {
    position: absolute;
    top: 58px;
    left: 50%;
    z-index: 4;
    padding: 6px 12px;
    border-radius: 999px;
    background: rgb(32 33 36 / 78%);
    color: #fff;
    font-size: 12px;
    line-height: 1.4;
    pointer-events: none;
    transform: translateX(-50%);
  }

  .tile-cache-note.failed {
    background: rgb(120 40 40 / 82%);
  }
</style>
