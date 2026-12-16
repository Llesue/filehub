<script lang="ts">
  import { onDestroy } from 'svelte';
  import { api, type Entry, type FileProperties } from '../api';
  import { language, localeOf, t } from '../i18n';
  import { createDelayedLoading } from '../loading.svelte';
  import { absoluteTime } from '../time';
  import LightboxHistogram from './LightboxHistogram.svelte';

  let {
    root,
    path,
    entry,
    open,
    previewSrc,
    video = null,
  }: {
    root: number;
    path: string;
    entry: Entry;
    open: boolean;
    previewSrc: string;
    video?: HTMLVideoElement | null;
  } = $props();

  let data = $state<FileProperties | null>(null);
  let error = $state('');
  let request = 0;
  const loading = createDelayedLoading();

  $effect(() => {
    const active = open;
    const requestPath = path;
    const requestRoot = root;
    if (!active) {
      loading.stop();
      data = null;
      error = '';
      return;
    }
    const current = ++request;
    data = null;
    error = '';
    loading.start();
    void api
      .properties(requestRoot, requestPath)
      .then((value) => {
        if (current !== request) return;
        data = value;
      })
      .catch((reason: unknown) => {
        if (current !== request) return;
        error = reason instanceof Error ? reason.message : t($language, '详情加载失败');
      })
      .finally(() => {
        if (current === request) loading.stop();
      });
    return () => {
      loading.stop();
    };
  });

  onDestroy(() => {
    request += 1;
    loading.stop();
  });

  function formatSize(size: number | undefined | null): string {
    if (size === undefined || size === null) return '—';
    if (size < 1024) return `${size} B`;
    if (size < 1024 ** 2) return `${(size / 1024).toFixed(1)} KB`;
    if (size < 1024 ** 3) return `${(size / 1024 ** 2).toFixed(1)} MB`;
    return `${(size / 1024 ** 3).toFixed(1)} GB`;
  }

  function formatDate(seconds: number | undefined | null): string {
    if (!seconds) return '—';
    return absoluteTime(seconds, localeOf($language));
  }

  function exifLabel(key: string): string {
    const labels: Record<string, string> = {
      make: '制造商',
      model: '型号',
      lens: '镜头',
      taken_at: '拍摄时间',
      exposure: '曝光',
      f_number: '光圈',
      iso: 'ISO',
      focal_length: '焦距',
      orientation: '方向',
    };
    return t($language, labels[key] ?? key);
  }

  const exif = $derived(data?.image?.exif ?? null);

  const histogramAnimated = $derived(
    data?.image?.animated === true || /\.gif$/i.test(entry.name),
  );
  const histogramMime = $derived(
    imageHintsToMime(data?.image?.format ?? '', entry.name),
  );

  function imageHintsToMime(format: string, name: string): string {
    const normalized = format.toLowerCase();
    if (normalized === 'gif') return 'image/gif';
    if (normalized === 'webp') return 'image/webp';
    if (normalized === 'png') return 'image/png';
    if (normalized === 'jpeg' || normalized === 'jpg') return 'image/jpeg';
    if (normalized === 'avif') return 'image/avif';
    const extension = name.toLowerCase().split('.').pop() ?? '';
    if (extension === 'gif') return 'image/gif';
    if (extension === 'webp') return 'image/webp';
    if (extension === 'png' || extension === 'apng') return 'image/png';
    if (extension === 'jpg' || extension === 'jpeg') return 'image/jpeg';
    if (extension === 'avif') return 'image/avif';
    return '';
  }
</script>

{#if open}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <aside
    class="lightbox-details"
    data-fh-component="lightbox-details"
    aria-label={t($language, '详情')}
    onclick={(event) => event.stopPropagation()}
  >
    <header>
      <h2>{t($language, '详情')}</h2>
    </header>

    {#if loading.visible}
      <p class="state">{t($language, '加载中…')}</p>
    {:else if error}
      <p class="state error">{error}</p>
    {:else if data}
      <h3>{t($language, '直方图')}</h3>
      <LightboxHistogram
        src={previewSrc}
        {video}
        originalSrc={api.downloadUrl(root, path)}
        animated={histogramAnimated}
        mimeType={histogramMime}
      />

      <div class="badges">
        {#if data.image?.raw_preview}
          <span class="badge">{t($language, 'RAW 内嵌预览')}</span>
        {/if}
        {#if data.image?.server_preview === 'ffmpeg'}
          <span class="badge">{t($language, 'AVIF · ffmpeg')}</span>
        {/if}
        {#if data.image?.panorama}
          <span class="badge">{t($language, '全景')}</span>
        {/if}
      </div>

      <dl>
        <dt>{t($language, '名称')}</dt>
        <dd>{data.name}</dd>
        <dt>{t($language, '路径')}</dt>
        <dd class="path">{data.path || '/'}</dd>
        <dt>{t($language, '大小')}</dt>
        <dd>{formatSize(data.size)}</dd>
        <dt>{t($language, '修改时间')}</dt>
        <dd>{formatDate(data.modified)}</dd>
        <dt>{t($language, '创建时间')}</dt>
        <dd>{formatDate(data.created)}</dd>
        {#if data.image}
          <dt>{t($language, '图片尺寸')}</dt>
          <dd>
            {data.image.width && data.image.height
              ? `${data.image.width} × ${data.image.height}`
              : t($language, '未知尺寸')}
          </dd>
          <dt>{t($language, '格式')}</dt>
          <dd class="mono">{data.image.format.toUpperCase()}</dd>
          {#if data.image.color_space}
            <dt>{t($language, '颜色空间')}</dt>
            <dd>
              {data.image.has_alpha && data.image.color_space === 'RGB'
                ? 'RGBA'
                : data.image.color_space}
            </dd>
          {/if}
          {#if data.image.pages}
            <dt>{t($language, '页数')}</dt>
            <dd>{data.image.pages}</dd>
          {/if}
          {#if data.image.bit_depth}
            <dt>{t($language, '位深')}</dt>
            <dd>{data.image.bit_depth}</dd>
          {/if}
        {/if}
      </dl>

      {#if exif && Object.keys(exif).length > 0}
        <h3>{t($language, '相机')}</h3>
        <dl>
          {#each Object.entries(exif) as [key, value] (key)}
            <dt>{exifLabel(key)}</dt>
            <dd>{value}</dd>
          {/each}
        </dl>
      {/if}
    {:else}
      <p class="state">{entry.name}</p>
    {/if}
  </aside>
{/if}

<style>
  .lightbox-details > * {
    flex: 0 0 auto;
  }

  .lightbox-details {
    position: absolute;
    z-index: 2;
    top: 0;
    right: 0;
    bottom: 0;
    display: flex;
    width: 320px;
    flex-direction: column;
    gap: 14px;
    overflow: auto;
    padding: 70px 18px 22px;
    border-left: 1px solid rgb(255 255 255 / 12%);
    background: rgb(12 12 14 / 94%);
    color: var(--lightbox-fg);
  }

  header {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  h2 {
    margin: 0;
    flex: 1;
    font-size: var(--fs-15);
    font-weight: 600;
  }

  h3 {
    margin: 4px 0 0;
    color: rgb(255 255 255 / 64%);
    font-size: var(--fs-12);
    font-weight: 600;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }

  .badges {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .badge {
    padding: 2px 7px;
    border: 1px solid rgb(255 255 255 / 16%);
    border-radius: 999px;
    color: rgb(255 255 255 / 78%);
    font-size: var(--fs-11);
  }

  dl {
    display: grid;
    grid-template-columns: 82px minmax(0, 1fr);
    gap: 7px 10px;
    margin: 0;
    font-size: var(--fs-12);
  }

  dt {
    color: rgb(255 255 255 / 48%);
  }

  dd {
    min-width: 0;
    margin: 0;
    overflow-wrap: anywhere;
    color: rgb(255 255 255 / 88%);
  }

  .mono {
    font-family: var(--font-mono);
  }

  .path {
    font-family: var(--font-ui);
  }

  .state {
    margin: 8px 0;
    color: rgb(255 255 255 / 58%);
    font-size: var(--fs-12);
  }

  .state.error {
    color: var(--danger);
  }

  @media (max-width: 760px) {
    .lightbox-details {
      top: auto;
      left: 0;
      width: auto;
      max-height: 45vh;
      padding: 16px 18px 22px;
      border-top: 1px solid rgb(255 255 255 / 12%);
      border-left: 0;
      border-radius: 16px 16px 0 0;
    }
  }
</style>
