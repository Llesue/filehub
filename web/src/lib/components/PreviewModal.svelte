<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import { api, type Entry } from '../api';
  import { audioState, setAudioPlaying } from '../audio';
  import Icon from './Icon.svelte';
  import FileName from './FileName.svelte';
  import LightboxDetails from './LightboxDetails.svelte';
  import LightboxFilmstrip from './LightboxFilmstrip.svelte';
  import PanoramaViewer from './PanoramaViewer.svelte';
  import PreviewLoadMark from './PreviewLoadMark.svelte';
  import TileCacheNotice from './TileCacheNotice.svelte';
  import { TileCompositor, type TileManifestData } from '../gpu/tiles';
  import { webGpuAllowed } from '../gpu/device';
  import { createLoadTracker } from '../loading.svelte';
  import { language, t } from '../i18n';
  import { classifyFile } from '../fileKind';
  import { focusTrap } from '../focusTrap';
  import type { AudioInfo } from '../api';

  let {
    root,
    currentPath,
    items,
    index,
    onClose,
    onIndexChange,
    srcFor,
    thumbSrcFor,
    downloadHref,
    previewEdge = 2048,
    onEditSource,
    onShare,
    onDelete,
    onMouseSideButton,
    canShare = true,
    canDelete = true,
    canRotate = false,
    canCrop = true,
    autoPanorama = true,
    csrf,
  }: {
    root: number;
    currentPath: string;
    items: Entry[];
    index: number;
    onClose: () => void;
    onIndexChange: (index: number) => void;
    srcFor?: (entry: Entry) => string;
    thumbSrcFor?: (entry: Entry) => string;
    downloadHref?: (entry: Entry) => string;
    previewEdge?: number;
    onEditSource?: (entry: Entry) => void;
    onShare?: (entry: Entry) => void;
    onDelete?: (entry: Entry) => void;
    onMouseSideButton?: () => void;
    canShare?: boolean;
    canDelete?: boolean;
    canRotate?: boolean;
    canCrop?: boolean;
    autoPanorama?: boolean;
    csrf?: string;
  } = $props();

  let current = $derived(items[index]);
  let detailsOpen = $state(false);
  let rotateVersion = $state(0);
  let rotateBusy = $state(false);
  let rotateError = $state('');
  let cropUrl = $state('');
  let cropRect = $state<{ left: number; top: number; width: number; height: number } | null>(null);
  let cropBaseOffsetX = 0;
  let cropBaseOffsetY = 0;
  let cropBaseZoom = 1;
  let cropToken = 0;
  let cropTimer: ReturnType<typeof setTimeout> | null = null;
  let cropVersion = $state(0);
  let tileNotice = $state('');
  let tilePolling = false;
  let tilePollDone = false;
  let tilePollTimer: ReturnType<typeof setTimeout> | null = null;
  let tilePollToken = 0;
  let tileCanvas = $state<HTMLCanvasElement | null>(null);
  let tilesActive = $state(false);
  let tileRenderActive = $state(false);
  let tileCompositor: TileCompositor | null = null;
  let tileActivationToken = 0;
  let tileRenderFrame = 0;
  let page = $state(0);
  let pageCount = $state(0);
  const PREVIEW_URL_REVISION = 1;

  let panoramaActive = $state(false);
  let panoramaDismissed = $state(false);
  let animated = $state(false);
  let rotatable = $state(false);
  let hasAlpha = $state(false);
  let pageToken = 0;
  const loadTracker = createLoadTracker();
  let baseLoadToken = 0;
  let trackedPreviewSource = '';
  let cropLoadToken = 0;
  let originalLoadToken = 0;
  let rotateLoadToken = 0;
  let panoramaLoadToken = 0;
  let zoom = $state(1);
  let zoomAnimating = $state(false);
  let zoomAnimationTimer: ReturnType<typeof setTimeout> | null = null;
  let actualSize = $state(false);
  let offsetX = $state(0);
  let offsetY = $state(0);
  let cropStyle = $derived(
    cropRect
      ? `left:${cropRect.left + (offsetX - cropBaseOffsetX)}px;top:${cropRect.top + (offsetY - cropBaseOffsetY)}px;width:${cropRect.width}px;height:${cropRect.height}px`
      : '',
  );
  let showOriginal = $state(false);
  let inverted = $state(false);
  let imageFallback = $state(false);
  let previewFailed = $state(false);
  let failureText = $state('');
  let hiResLoaded = $state(false);
  let originalReady = $state(false);
  let originalLoading = $state(false);
  let blurPhase = $state<'visible' | 'fading' | 'hidden'>('visible');
  let frameRatio = $state(1);
  let frameReady = $state(false);
  let naturalWidth = $state(0);
  let naturalHeight = $state(0);
  let layoutVersion = $state(0);
  let previewImgEl = $state<HTMLImageElement | null>(null);
  let videoEl = $state<HTMLVideoElement | null>(null);
  let blurCanvas = $state<HTMLCanvasElement | null>(null);
  let blurImageLoaded = $state(false);
  let sizeResolved = $state(false);
  let blurFallback = $state(false);
  let prepareToken = 0;
  let sizeTimer: ReturnType<typeof setTimeout> | null = null;
  let blurSourceImage: HTMLImageElement | null = null;
  let infoWidth = 0;
  let infoHeight = 0;
  let fadeBlurTimer: ReturnType<typeof setTimeout> | null = null;
  let hideBlurTimer: ReturnType<typeof setTimeout> | null = null;
  let svgUrl = $state('');
  let svgAbort: AbortController | null = null;
  let dragging = $state(false);
  let dragged = false;
  let dragStart = { x: 0, y: 0, offsetX: 0, offsetY: 0 };
  let videoWasOpen = false;
  let resumeAudio = false;
  let videoVolume = 0.8;
  let videoMuted = false;
  try {
    const rawVolume = localStorage.getItem('filehub.video.volume');
    const storedVolume = rawVolume === null ? Number.NaN : Number(rawVolume);
    if (Number.isFinite(storedVolume) && storedVolume >= 0 && storedVolume <= 1) {
      videoVolume = storedVolume;
    }
    videoMuted = localStorage.getItem('filehub.video.muted') === '1';
  } catch (error) {
    console.warn('could not read video volume', error);
  }

  function applyVideoVolume(event: Event): void {
    const video = event.currentTarget as HTMLVideoElement;
    video.volume = videoVolume;
    video.muted = videoMuted;
  }

  function rememberVideoVolume(event: Event): void {
    const video = event.currentTarget as HTMLVideoElement;
    videoVolume = video.volume;
    videoMuted = video.muted;
    try {
      localStorage.setItem('filehub.video.volume', String(videoVolume));
      localStorage.setItem('filehub.video.muted', videoMuted ? '1' : '0');
    } catch (error) {
      console.warn('could not persist video volume', error);
    }
  }

  $effect(() => {
    const videoOpen = current ? isVideo(current.name) : false;
    if (videoOpen && !videoWasOpen) {
      if ($audioState?.playing) {
        resumeAudio = true;
        setAudioPlaying(false);
      }
    } else if (!videoOpen && videoWasOpen && resumeAudio) {
      resumeAudio = false;
      if ($audioState) setAudioPlaying(true);
    }
    videoWasOpen = videoOpen;
  });

  onDestroy(() => {
    stopZoomAnimation();
    stopTilePolling();
    disposeVirtualTiles();
    prepareToken += 1;
    transcodeToken += 1;
    audioInfoToken += 1;
    transcodeAbort?.abort();
    transcodeAbort = null;
    if (tapTimer) {
      window.clearTimeout(tapTimer);
      tapTimer = null;
    }
    clearSizeTimer();
    clearBlurTimers();
    clearSvg();
    blurSourceImage = null;
    if (resumeAudio) setAudioPlaying(true);
  });
  let entryPath = $derived(
    current ? (currentPath ? `${currentPath}/${current.name}` : current.name) : '',
  );
  let isSvgPreview = $derived(current ? isSvgName(current.name) : false);
  let isGifPreview = $derived(current ? /\.gif$/i.test(current.name) : false);
  let isImagePreview = $derived(
    current ? !isVideo(current.name) && !isAudio(current.name) && !isPdf(current.name) : false,
  );
  let isMediaDocument = $derived(
    current ? isVideo(current.name) || isAudio(current.name) || isPdf(current.name) : false,
  );
  let canRotateCurrent = $derived(
    !!current &&
      canRotate &&
      !rotateBusy &&
      !panoramaActive &&
      rotatable &&
      current.writable !== false &&
      /\.(jpe?g|tiff?)$/i.test(current.name),
  );
  let panoramaAvailable = $derived(
    !isSvgPreview && !isGifPreview && naturalWidth > 0 && frameRatio >= 1.94 && frameRatio <= 2.06,
  );
  let url = $derived(
    current ? (srcFor ? srcFor(current) : api.previewUrl(root, entryPath, rotateVersion)) : '',
  );
  let audioInfo = $state<AudioInfo | null>(null);
  let audioInfoToken = 0;
  let transcodeToken = 0;
  let transcodeAbort: AbortController | null = null;
  let transcodeBusy = $state(false);
  let transcodeError = $state('');
  let transcodedUrl = $state('');
  let playUrl = $derived(transcodedUrl || url);
  let warningTrack = $derived(
    audioInfo?.ffmpeg && audioInfo.tracks.length > 0
      ? audioInfo.default_track !== null
        ? audioInfo.tracks[audioInfo.default_track]
        : audioInfo.tracks[0]
      : undefined,
  );

  $effect(() => {
    const entry = current;
    transcodeToken += 1;
    transcodeAbort?.abort();
    transcodeAbort = null;
    transcodeBusy = false;
    transcodedUrl = '';
    transcodeError = '';
    audioInfo = null;
    const token = ++audioInfoToken;
    if (!entry || !isVideo(entry.name) || !csrf) return;
    void api
      .audioInfo(root, entryPath)
      .then((info) => {
        if (token === audioInfoToken) audioInfo = info;
      })
      .catch(() => {
        if (token === audioInfoToken) audioInfo = null;
      });
  });

  async function startTranscode(): Promise<void> {
    if (!current || !csrf || transcodeBusy) return;
    const token = ++transcodeToken;
    const controller = new AbortController();
    transcodeAbort?.abort();
    transcodeAbort = controller;
    const requestRoot = root;
    const requestPath = entryPath;
    transcodeBusy = true;
    transcodeError = '';
    const track = audioInfo?.default_track ?? warningTrack?.index ?? 0;
    try {
      const result = await api.transcodeAudio(requestRoot, requestPath, track, csrf);
      if (token !== transcodeToken) return;
      if (result.ready) {
        transcodedUrl = api.transcodedUrl(requestRoot, requestPath, track);
        return;
      }
      if (!result.job_id) throw new Error(t($language, '转码失败'));
      for (let attempt = 0; attempt < 600; attempt += 1) {
        if (token !== transcodeToken || controller.signal.aborted) return;
        if (document.visibilityState === 'hidden') {
          await new Promise((resolve) => setTimeout(resolve, 1000));
          continue;
        }
        const job = await api.job(result.job_id, controller.signal);
        if (token !== transcodeToken) return;
        if (job.status === 'completed') {
          transcodedUrl = api.transcodedUrl(requestRoot, requestPath, track);
          return;
        }
        if (job.status === 'failed') throw new Error(job.error ?? t($language, '转码失败'));
        if (job.status === 'cancelled') throw new Error(t($language, '操作已取消'));
        await new Promise((resolve) => setTimeout(resolve, 750));
      }
      if (token === transcodeToken) throw new Error(t($language, '转码失败'));
    } catch (error) {
      if (token !== transcodeToken || controller.signal.aborted) return;
      transcodeError = error instanceof Error ? error.message : t($language, '转码失败');
    } finally {
      if (transcodeAbort === controller) transcodeAbort = null;
      if (token === transcodeToken) transcodeBusy = false;
    }
  }
  let lowResUrl = $derived(
    current
      ? thumbSrcFor
        ? thumbSrcFor(current)
        : api.thumbUrl(root, entryPath, 1024, rotateVersion + PREVIEW_URL_REVISION, true, page)
      : '',
  );
  let previewSrc = $derived(
    current
      ? isSvgPreview
        ? svgUrl
        : imageFallback || isGifPreview || animated
          ? url
          : thumbSrcFor
            ? thumbSrcFor(current)
            : api.previewThumbUrl(root, entryPath, previewEdge, rotateVersion + PREVIEW_URL_REVISION, page)
      : '',
  );
  let panoramaSrc = $derived(
    current
      ? api.previewThumbUrl(root, entryPath, Math.max(previewEdge, 8192), rotateVersion + PREVIEW_URL_REVISION, page, true)
      : '',
  );

  $effect(() => {
    const source = previewSrc;
    const panorama = panoramaActive;
    if (!isImagePreview || !source || panorama) {
      if (panorama) trackedPreviewSource = '';
      loadTracker.cancel('base', baseLoadToken);
      return;
    }
    if (source !== trackedPreviewSource) {
      trackedPreviewSource = source;
      loadTracker.reset();
      baseLoadToken = loadTracker.begin('base');
      // A cached preview can finish before this effect runs, so the load event
      // would have settled the previous token. Settle the new token as well.
      const image = frameEl?.querySelector<HTMLImageElement>('.preview-hi');
      if (image?.complete && image.naturalWidth > 0) {
        loadTracker.settle('base', baseLoadToken, true);
        if (!hiResLoaded) applyHiResLoad(image);
      }
    }
  });

  $effect(() => {
    const entry = current;
    const requestPath = entryPath;
    const token = ++pageToken;
    if (!entry || !isImagePreview) {
      page = 0;
      pageCount = 0;
      return;
    }
    void api
      .properties(root, requestPath)
      .then((value) => {
        if (token !== pageToken) return;
        pageCount = value.image?.pages ?? 1;
        animated = value.image?.animated === true;
        rotatable = value.image?.rotatable === true;
        hasAlpha = value.image?.has_alpha === true;
        page = 0;
      })
      .catch(() => {
        if (token !== pageToken) return;
        pageCount = 1;
        page = 0;
      });
  });

  $effect(() => {
    const stage = stageEl;
    if (!stage) return;
    let lastWidth = stage.clientWidth;
    let lastHeight = stage.clientHeight;
    let lastFrameWidth = frameEl?.offsetWidth ?? 0;
    let scheduled = 0;
    const apply = () => {
      scheduled = 0;
      const width = stage.clientWidth;
      const height = stage.clientHeight;
      const nextFrameWidth = frameEl?.offsetWidth ?? lastFrameWidth;
      if (
        lastFrameWidth > 0 &&
        Math.abs(nextFrameWidth - lastFrameWidth) > 0.5 &&
        zoom > 1.01 &&
        !mobile &&
        !dragging &&
        !pinching
      ) {
        const scale = lastFrameWidth / nextFrameWidth;
        const nextZoom =
          actualSize && naturalWidth > 0 ? naturalWidth / nextFrameWidth : zoom * scale;
        const zoomScale = nextZoom / zoom;
        clearCropForZoom();
        zoom = nextZoom;
        offsetX *= zoomScale;
        offsetY *= zoomScale;
      }
      if (width !== lastWidth || height !== lastHeight) layoutVersion += 1;
      lastWidth = width;
      lastHeight = height;
      lastFrameWidth = nextFrameWidth;
    };
    const scheduleApply = () => {
      if (scheduled) cancelAnimationFrame(scheduled);
      scheduled = requestAnimationFrame(apply);
    };
    if (typeof ResizeObserver === 'undefined') {
      window.addEventListener('resize', scheduleApply);
      scheduleApply();
      return () => {
        window.removeEventListener('resize', scheduleApply);
        if (scheduled) cancelAnimationFrame(scheduled);
      };
    }
    const observer = new ResizeObserver(scheduleApply);
    observer.observe(stage);
    return () => {
      observer.disconnect();
      if (scheduled) cancelAnimationFrame(scheduled);
    };
  });

  $effect(() => {
    const frame = frameEl;
    const stage = stageEl;
    const natural = naturalWidth;
    const ratio = frameRatio;
    const currentZoom = zoom;
    const panX = offsetX;
    const panY = offsetY;
    // The pan offset changes the visible source rectangle.
    void panX;
    void panY;
    const version = rotateVersion + cropVersion;
    const pageIndex = page;
    const source = previewSrc;
    const preview = previewImgEl;
    const virtualActive = tileRenderActive;
    const sourceHeight = naturalHeight;
    const layout = layoutVersion;
    void layout;
    const moving = dragging || pinching;
    const frameWidth = frame?.offsetWidth ?? 0;
    // A fit view can already be 100% (or smaller) on large screens. In that
    // case the 2048 preview is not enough, so request an original-source crop
    // even though zoom is still 1. Keep larger images on the preview path.
    const nativeCrop =
      !animated &&
      !isGifPreview &&
      natural > previewEdge &&
      naturalHeight > 0 &&
      frameWidth > 0 &&
      natural <= frameWidth * 1.05 &&
      natural * naturalHeight <= 50_000_000;
    cropToken += 1;
    if (
      !frame ||
      !stage ||
      !source ||
      !canCrop ||
      !isImagePreview ||
      isSvgPreview ||
      isGifPreview ||
      panoramaActive ||
      mobile ||
      !natural ||
      !ratio ||
      !hiResLoaded ||
      (currentZoom <= 1.05 && !nativeCrop) ||
      moving ||
      virtualActive ||
      (current && /\.avif$/i.test(current.name))
    ) {
      loadTracker.cancel('crop', cropLoadToken);
      if (
        !virtualActive &&
        currentZoom > 1.05 &&
        moving &&
        Math.abs(currentZoom - cropBaseZoom) < 0.001
      ) {
        // Panning keeps the current sharp crop and translates it with the
        // frame; only the next request is deferred.
        return;
      }
      cropUrl = '';
      cropRect = null;
      return;
    }
    if (cropTimer) clearTimeout(cropTimer);
    cropTimer = setTimeout(() => {
      cropTimer = null;
      const frameRect = frame.getBoundingClientRect();
      const stageRect = stage.getBoundingClientRect();
      const naturalHeight = sourceHeight > 0 ? sourceHeight : natural / ratio;
      if (natural <= 0 || naturalHeight <= 0) return;
      // `object-fit: contain` can letterbox the preview inside the frame;
      // crop from the painted image rect, not the frame box.
      let contentLeft = frameRect.left;
      let contentTop = frameRect.top;
      let contentWidth = frameRect.width;
      let contentHeight = frameRect.height;
      if (preview && preview.naturalWidth > 0 && preview.naturalHeight > 0) {
        const scale = Math.min(
          frameRect.width / preview.naturalWidth,
          frameRect.height / preview.naturalHeight,
        );
        contentWidth = preview.naturalWidth * scale;
        contentHeight = preview.naturalHeight * scale;
        contentLeft = frameRect.left + (frameRect.width - contentWidth) / 2;
        contentTop = frameRect.top + (frameRect.height - contentHeight) / 2;
      }
      const left = Math.max(contentLeft, stageRect.left);
      const right = Math.min(contentLeft + contentWidth, stageRect.right);
      const top = Math.max(contentTop, stageRect.top);
      const bottom = Math.min(contentTop + contentHeight, stageRect.bottom);
      if (right - left < 8 || bottom - top < 8) return;
      const scaleX = natural / contentWidth;
      const scaleY = naturalHeight / contentHeight;
      const x = Math.floor((left - contentLeft) * scaleX);
      const y = Math.floor((top - contentTop) * scaleY);
      const w = Math.ceil((right - left) * scaleX);
      const h = Math.ceil((bottom - top) * scaleY);
      if (w < 8 || h < 8) return;
      const dpr = window.devicePixelRatio || 1;
      // Keep the crop at screen density. When the zoom cap leaves the visible
      // source region wider than the viewport, this goes below 1 instead of
      // asking the server for a crop above its output limit.
      const scale = Math.min(4, Math.max(0.05, ((right - left) * dpr) / w));
      const url = api.cropUrl(root, entryPath, x, y, w, h, scale, version, pageIndex, !mobile);
      if (!mobile && (currentZoom > 1.05 || nativeCrop)) startTilePolling();
      if (url === cropUrl && cropRect) return;
      const token = ++cropToken;
      const loadToken = loadTracker.begin('crop');
      cropLoadToken = loadToken;
      const image = new Image();
      image.onload = () => {
        if (token !== cropToken) return;
        loadTracker.settle('crop', loadToken, true);
        cropRect = {
          left: left - stageRect.left,
          top: top - stageRect.top,
          width: right - left,
          height: bottom - top,
        };
        cropBaseOffsetX = offsetX;
        cropBaseOffsetY = offsetY;
        cropBaseZoom = zoom;
        cropUrl = url;
      };
      image.onerror = () => {
        if (token !== cropToken) return;
        loadTracker.cancel('crop', loadToken);
        cropUrl = '';
        cropRect = null;
      };
      image.src = url;
    }, 250);
    return () => {
      if (cropTimer) {
        clearTimeout(cropTimer);
        cropTimer = null;
      }
    };
  });

  $effect(() => {
    const entry = current;
    untrack(() => {
      if (!entry || !isSvgName(entry.name)) {
        clearSvg();
        return;
      }
      if (entry.size > 10 * 1024 * 1024) {
        clearSvg();
        previewFailed = true;
        failureText = t($language, '文件过大，无法预览');
        return;
      }
      loadSvg();
    });
  });

  $effect(() => {
    const entry = current;
    untrack(() => preparePreview(entry));
  });

  function clearSizeTimer(): void {
    if (sizeTimer !== null) {
      clearTimeout(sizeTimer);
      sizeTimer = null;
    }
  }

  function clearBlurTimers(): void {
    if (fadeBlurTimer !== null) {
      clearTimeout(fadeBlurTimer);
      fadeBlurTimer = null;
    }
    if (hideBlurTimer !== null) {
      clearTimeout(hideBlurTimer);
      hideBlurTimer = null;
    }
  }

  function preparePreview(entry: Entry | undefined): void {
    stopTilePolling();
    disposeVirtualTiles();
    tileNotice = '';
    cropVersion += 1;
    prepareToken += 1;
    trackedPreviewSource = '';
    const token = prepareToken;
    clearSizeTimer();
    clearBlurTimers();
    blurSourceImage = null;
    blurImageLoaded = false;
    sizeResolved = false;
    frameReady = false;
    blurFallback = false;
    naturalWidth = 0;
    frameRatio = 1;
    actualSize = false;
    showOriginal = false;
    inverted = false;
    animated = false;
    rotatable = false;
    hasAlpha = false;
    imageFallback = false;
    previewFailed = false;
    failureText = '';
    panoramaActive = false;
    panoramaDismissed = false;
    rotateError = '';
    hiResLoaded = false;
    originalReady = false;
    originalLoading = false;
    blurPhase = 'visible';
    infoWidth = 0;
    infoHeight = 0;
    if (!entry) return;
    if (isSvgPreview || isVideo(entry.name) || isAudio(entry.name) || isPdf(entry.name)) {
      sizeResolved = true;
      return;
    }

    const image = new Image();
    image.decoding = 'async';
    image.onload = () => {
      if (token !== prepareToken) return;
      if (image.naturalWidth > 0 && image.naturalHeight > 0) {
        frameRatio = image.naturalWidth / image.naturalHeight;
      }
      blurSourceImage = image;
      blurImageLoaded = true;
      maybeRevealFrame();
    };
    image.onerror = () => {
      if (token !== prepareToken) return;
      blurImageLoaded = true;
      maybeRevealFrame();
    };
    image.src = lowResUrl;

    const finishSize = (): void => {
      if (token !== prepareToken) return;
      clearSizeTimer();
      sizeResolved = true;
      if (frameReady && infoWidth > 0 && infoHeight > 0) {
        const infoRatio = infoWidth / infoHeight;
        if (Math.abs(infoRatio / frameRatio - 1) <= 0.02) {
          naturalWidth = infoWidth;
          naturalHeight = infoHeight;
        }
      }
      maybeRevealFrame();
    };
    if (root > 0) {
      api
        .imageInfo(root, entryPath)
        .then((info) => {
          if (token !== prepareToken) return;
          infoWidth = info.display_width ?? info.width ?? 0;
          infoHeight = info.display_height ?? info.height ?? 0;
          finishSize();
        })
        .catch(() => finishSize());
      sizeTimer = setTimeout(finishSize, 200);
    } else {
      finishSize();
    }
  }

  function isPanoramaRatio(ratio: number): boolean {
    return ratio >= 1.94 && ratio <= 2.06;
  }

  function maybeRevealFrame(): void {
    if (frameReady || !sizeResolved) return;
    if (!blurImageLoaded && !hiResLoaded) return;
    const infoRatio = infoWidth > 0 && infoHeight > 0 ? infoWidth / infoHeight : 0;
    if (Math.abs(frameRatio - 1) < 0.001 && infoRatio > 0 && Math.abs(infoRatio - 1) > 0.01) {
      frameRatio = infoRatio;
    }
    const ratioMatchesFrame = infoRatio > 0 && Math.abs(infoRatio / frameRatio - 1) <= 0.02;
    if (
      autoPanorama &&
      !panoramaDismissed &&
      !panoramaActive &&
      !isSvgPreview &&
      !isGifPreview &&
      isPanoramaRatio(ratioMatchesFrame ? infoRatio : frameRatio)
    ) {
      enterPanorama();
      return;
    }
    if (infoWidth > 0 && infoHeight > 0) {
      // EXIF rotation can make the header ratio differ from the rendered
      // thumbnail. Only apply the natural-size cap when both agree.
      naturalWidth = ratioMatchesFrame ? infoWidth : 0;
      naturalHeight = ratioMatchesFrame ? infoHeight : 0;
    }
    if (blurSourceImage) drawBlurredThumb(blurSourceImage);
    frameReady = true;
  }

  function drawBlurredThumb(image: HTMLImageElement): void {
    const canvas = blurCanvas;
    const sourceWidth = image.naturalWidth;
    const sourceHeight = image.naturalHeight;
    if (!canvas || sourceWidth <= 0 || sourceHeight <= 0) return;
    const ratio = sourceWidth / sourceHeight;
    const cap = naturalWidth > 0 ? naturalWidth : Number.POSITIVE_INFINITY;
    const displayWidth = Math.max(
      1,
      Math.min(window.innerWidth * 0.92, window.innerHeight * 0.78 * ratio, cap),
    );
    // Blur a bounded-size copy: the layer is only visible for ~300ms and is
    // stretched to the frame, so a 2048px source adds no visible quality.
    const baseWidth = Math.min(sourceWidth, 512);
    const baseHeight = Math.max(1, Math.round((sourceHeight * baseWidth) / sourceWidth));
    const radius = Math.min(48, Math.max(2, (18 * baseWidth) / displayWidth));
    const pad = Math.ceil(radius * 3);

    const padded = document.createElement('canvas');
    padded.width = baseWidth + pad * 2;
    padded.height = baseHeight + pad * 2;
    const paddedContext = padded.getContext('2d');
    if (!paddedContext) return;
    paddedContext.drawImage(image, pad, pad, baseWidth, baseHeight);
    paddedContext.drawImage(image, 0, 0, 1, sourceHeight, 0, pad, pad, baseHeight);
    paddedContext.drawImage(
      image,
      sourceWidth - 1,
      0,
      1,
      sourceHeight,
      pad + baseWidth,
      pad,
      pad,
      baseHeight,
    );
    paddedContext.drawImage(image, 0, 0, sourceWidth, 1, pad, 0, baseWidth, pad);
    paddedContext.drawImage(
      image,
      0,
      sourceHeight - 1,
      sourceWidth,
      1,
      pad,
      pad + baseHeight,
      baseWidth,
      pad,
    );
    paddedContext.drawImage(image, 0, 0, 1, 1, 0, 0, pad, pad);
    paddedContext.drawImage(image, sourceWidth - 1, 0, 1, 1, pad + baseWidth, 0, pad, pad);
    paddedContext.drawImage(image, 0, sourceHeight - 1, 1, 1, 0, pad + baseHeight, pad, pad);
    paddedContext.drawImage(
      image,
      sourceWidth - 1,
      sourceHeight - 1,
      1,
      1,
      pad + baseWidth,
      pad + baseHeight,
      pad,
      pad,
    );

    canvas.width = baseWidth;
    canvas.height = baseHeight;
    const context = canvas.getContext('2d');
    if (!context) return;
    context.filter = `blur(${radius}px)`;
    if (!context.filter.includes('blur')) {
      blurFallback = true;
      return;
    }
    context.drawImage(padded, -pad, -pad);
    context.filter = 'none';
  }

  function handleHiResLoad(event: Event): void {
    const image = event.currentTarget as HTMLImageElement;
    if (image.getAttribute('src') !== previewSrc) return;
    applyHiResLoad(image);
  }

  function applyHiResLoad(image: HTMLImageElement): void {
    if (image.getAttribute('src') !== previewSrc) return;
    loadTracker.settle('base', baseLoadToken, true);
    if (isSvgPreview) {
      if (image.naturalWidth > 0 && image.naturalHeight > 0) {
        frameRatio = image.naturalWidth / image.naturalHeight;
        naturalWidth = image.naturalWidth;
        naturalHeight = image.naturalHeight;
      }
      frameReady = true;
    } else if (image.naturalWidth > 0 && image.naturalHeight > 0) {
      const imageRatio = image.naturalWidth / image.naturalHeight;
      if (
        !blurImageLoaded ||
        (Math.abs(frameRatio - 1) < 0.001 && Math.abs(imageRatio - 1) > 0.01)
      ) {
        frameRatio = imageRatio;
      }
      if (naturalWidth === 0) {
        naturalWidth = image.naturalWidth;
        naturalHeight = image.naturalHeight;
      } else if (naturalHeight === 0) {
        naturalHeight = Math.max(
          1,
          Math.round((naturalWidth * image.naturalHeight) / Math.max(1, image.naturalWidth)),
        );
      }
    }
    hiResLoaded = true;
    maybeRevealFrame();
    if (
      autoPanorama &&
      !panoramaDismissed &&
      !isSvgPreview &&
      !isGifPreview &&
      !panoramaActive &&
      image.naturalWidth > 0 &&
      image.naturalHeight > 0
    ) {
      const ratio = image.naturalWidth / image.naturalHeight;
      if (isPanoramaRatio(ratio)) enterPanorama();
    }
    clearBlurTimers();
    if (isSvgPreview) {
      blurPhase = 'hidden';
      return;
    }
    // Keep the blurred layer under the 80ms fade, then fade it out. The node
    // stays mounted so removing it can never re-present a stale blur frame.
    fadeBlurTimer = setTimeout(() => {
      blurPhase = 'fading';
      fadeBlurTimer = null;
    }, 100);
    hideBlurTimer = setTimeout(() => {
      blurPhase = 'hidden';
      hideBlurTimer = null;
    }, 220);
  }

  function handleHiResError(event: Event): void {
    const image = event.currentTarget as HTMLImageElement;
    if (image.getAttribute('src') !== previewSrc) return;
    loadTracker.fail('base', baseLoadToken);
    clearBlurTimers();
    hiResLoaded = false;
    blurPhase = 'visible';
    if (showOriginal || imageFallback || isSvgPreview) {
      previewFailed = true;
      failureText = t($language, '无法显示该图片');
    } else {
      // The thumbnail failed; let the original download have a chance. The
      // status mark keeps loading until that attempt settles.
      imageFallback = true;
    }
  }

  function toggleDetails(): void {
    detailsOpen = !detailsOpen;
    try {
      localStorage.setItem('filehub.preview.details', detailsOpen ? '1' : '0');
    } catch (error) {
      console.warn('could not persist lightbox details preference', error);
    }
  }

  function exitPanorama(): void {
    loadTracker.cancel('pano', panoramaLoadToken);
    panoramaActive = false;
    panoramaDismissed = true;
  }

  function enterPanorama(): void {
    panoramaDismissed = false;
    disposeVirtualTiles();
    panoramaLoadToken = loadTracker.begin('pano');
    panoramaActive = true;
  }

  function togglePanorama(): void {
    if (panoramaActive) {
      exitPanorama();
    } else {
      enterPanorama();
    }
  }

  async function rotateImage(direction: 'cw' | 'ccw'): Promise<void> {
    if (!current || !canRotateCurrent || rotateBusy || !csrf) return;
    rotateBusy = true;
    rotateError = '';
    rotateLoadToken = loadTracker.begin('rotate');
    try {
      await api.rotateImage(root, entryPath, direction, csrf);
      rotateVersion += 1;
      stopTilePolling();
      tilePollDone = false;
      tileNotice = '';
      disposeVirtualTiles();
      resetTransform();
      showOriginal = false;
      originalReady = false;
      loadTracker.settle('rotate', rotateLoadToken, true);
    } catch (error) {
      loadTracker.fail('rotate', rotateLoadToken);
      rotateError = error instanceof Error ? error.message : t($language, '旋转失败');
    } finally {
      rotateBusy = false;
    }
  }

  function changePage(delta: number): void {
    if (pageCount <= 1) return;
    const next = Math.min(pageCount - 1, Math.max(0, page + delta));
    if (next === page) return;
    page = next;
    resetView();
  }

  function stopZoomAnimation(): void {
    if (zoomAnimationTimer) {
      clearTimeout(zoomAnimationTimer);
      zoomAnimationTimer = null;
    }
    zoomAnimating = false;
  }

  function startZoomAnimation(): void {
    zoomAnimating = true;
    if (zoomAnimationTimer) clearTimeout(zoomAnimationTimer);
    zoomAnimationTimer = setTimeout(() => {
      zoomAnimating = false;
      zoomAnimationTimer = null;
    }, 320);
  }

  function resetTransform(): void {
    stopZoomAnimation();
    zoom = 1;
    offsetX = 0;
    offsetY = 0;
    actualSize = false;
    pinching = false;
    dragging = false;
  }

  function clearCropForZoom(): void {
    if (!cropRect && !cropUrl) return;
    cropRect = null;
    cropUrl = '';
    cropToken += 1;
  }

  function resetView(): void {
    stopTilePolling();
    tileNotice = '';
    loadTracker.reset();
    disposeVirtualTiles();
    panoramaActive = false;
    cropUrl = '';
    cropRect = null;
    cropBaseZoom = 1;
    cropToken += 1;
    clearBlurTimers();
    resetTransform();
    showOriginal = false;
    imageFallback = false;
    previewFailed = false;
    failureText = '';
    hiResLoaded = false;
    originalReady = false;
    originalLoading = false;
    blurPhase = 'visible';
    naturalWidth = 0;
    naturalHeight = 0;
    frameReady = false;
  }

  function toggleActualSize(point?: { clientX: number; clientY: number }): void {
    if (!isImagePreview) return;
    if (actualSize) {
      startZoomAnimation();
      clearCropForZoom();
      offsetX = 0;
      offsetY = 0;
      zoom = 1;
      actualSize = false;
      stopTilePolling();
      tileNotice = '';
      return;
    }
    const frame = frameEl;
    const layoutWidth = frame?.offsetWidth ?? 0;
    if (!frame || layoutWidth <= 0 || naturalWidth <= 0) return;
    const target = Math.max(1, naturalWidth / layoutWidth);
    if (target <= 1.01) return;
    const rect = frame.getBoundingClientRect();
    const centerX = rect.left + rect.width / 2;
    const centerY = rect.top + rect.height / 2;
    // Keep the double-clicked point under the cursor when zooming in.
    const ratio = target / Math.max(zoom, 0.0001);
    startZoomAnimation();
    clearCropForZoom();
    offsetX = point ? offsetX + (point.clientX - centerX - offsetX) * (1 - ratio) : 0;
    offsetY = point ? offsetY + (point.clientY - centerY - offsetY) * (1 - ratio) : 0;
    zoom = target;
    actualSize = true;
    startTilePolling();
  }

  function toggleOriginal(): void {
    // The preview thumbnail stays mounted underneath; the full image is a
    // separate layer. Toggling therefore keeps the current zoom/pan and never
    // blanks the frame while the original is still loading.
    showOriginal = !showOriginal;
    originalLoading = showOriginal && !originalReady;
    if (showOriginal && !originalReady) {
      originalLoadToken = loadTracker.begin('original');
    } else {
      loadTracker.cancel('original', originalLoadToken);
    }
  }

  function handleOriginalLoad(): void {
    originalLoading = false;
    originalReady = true;
    loadTracker.settle('original', originalLoadToken, true);
  }

  function handleOriginalError(): void {
    originalLoading = false;
    loadTracker.fail('original', originalLoadToken);
    if (showOriginal) {
      previewFailed = true;
      failureText = t($language, '无法显示该图片');
    }
  }

  function clearSvg(): void {
    if (svgAbort) {
      svgAbort.abort();
      svgAbort = null;
    }
    if (svgUrl) {
      URL.revokeObjectURL(svgUrl);
      svgUrl = '';
    }
  }

  function loadSvg(): void {
    clearSvg();
    const controller = new AbortController();
    svgAbort = controller;
    fetch(url, { signal: controller.signal, credentials: 'same-origin' })
      .then((response) => {
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        return response.blob();
      })
      .then((blob) => {
        if (controller.signal.aborted) return;
        svgUrl = URL.createObjectURL(blob);
        svgAbort = null;
      })
      .catch(() => {
        if (controller.signal.aborted) return;
        svgAbort = null;
        previewFailed = true;
        failureText = t($language, '无法显示该图片');
      });
  }

  let touchStartX = 0;
  let touchStartY = 0;
  let mobile = $state(false);
  let showOriginalControl = $derived(
    isImagePreview &&
      !isSvgPreview &&
      !isGifPreview &&
      (!canCrop || mobile || /\.avif$/i.test(current?.name ?? '')),
  );

  let chromeHidden = $state(false);
  let tapTimer: number | null = null;
  let lastTap = 0;
  let lastTapX = 0;
  let lastTapY = 0;
  let frameEl = $state<HTMLElement | null>(null);
  let stageEl = $state<HTMLElement | null>(null);
  let pinchCenterX = 0;
  let pinchCenterY = 0;
  let pinching = $state(false);
  let pinchStartDistance = 0;
  let pinchStartZoom = 1;
  let pinchStartOffsetX = 0;
  let pinchStartOffsetY = 0;
  let pinchStartMidX = 0;
  let pinchStartMidY = 0;

  function pinchMetrics(touches: TouchList): { distance: number; midX: number; midY: number } {
    const a = touches[0];
    const b = touches[1];
    if (!a || !b) return { distance: 0, midX: 0, midY: 0 };
    return {
      distance: Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY),
      midX: (a.clientX + b.clientX) / 2,
      midY: (a.clientY + b.clientY) / 2,
    };
  }

  onMount(() => {
    const previous = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    return () => {
      document.body.style.overflow = previous;
    };
  });

  onMount(() => {
    mobile = window.matchMedia('(pointer: coarse)').matches;
    try {
      detailsOpen = localStorage.getItem('filehub.preview.details') === '1';
    } catch (error) {
      console.warn('could not read lightbox details preference', error);
    }
  });

  onMount(() => {
    let pointerButton: number | null = null;
    const activate = (button: number): void => {
      onMouseSideButton?.();
      if (button === 3) {
        if (index > 0) previous();
        else onClose();
      } else if (index < items.length - 1) {
        next();
      }
    };
    const onPointerDown = (event: PointerEvent): void => {
      if (event.button !== 3 && event.button !== 4) return;
      pointerButton = event.button;
      event.preventDefault();
      event.stopPropagation();
      activate(event.button);
    };
    const onMouseUp = (event: MouseEvent): void => {
      if (event.button !== 3 && event.button !== 4) return;
      const handled = pointerButton === event.button;
      pointerButton = null;
      event.preventDefault();
      event.stopPropagation();
      if (!handled) activate(event.button);
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('mouseup', onMouseUp, true);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('mouseup', onMouseUp, true);
    };
  });

  function onStageClick(event?: MouseEvent): void {
    if (panoramaActive) return;
    if (!mobile) {
      if (dragged) {
        dragged = false;
        return;
      }
      onClose();
      return;
    }
    if (dragged || pinching) {
      dragged = false;
      return;
    }
    const now = Date.now();
    if (now - lastTap <= 300) {
      if (tapTimer) {
        window.clearTimeout(tapTimer);
        tapTimer = null;
      }
      lastTap = 0;
      toggleActualSize({ clientX: lastTapX, clientY: lastTapY });
      return;
    }
    lastTap = now;
    lastTapX = event?.clientX ?? 0;
    lastTapY = event?.clientY ?? 0;
    if (tapTimer) window.clearTimeout(tapTimer);
    tapTimer = window.setTimeout(() => {
      tapTimer = null;
      lastTap = 0;
      chromeHidden = !chromeHidden;
    }, 280);
  }

  function onTouchStart(event: TouchEvent): void {
    if (!isImagePreview || panoramaActive) return;
    if (event.touches.length === 2) {
      const metrics = pinchMetrics(event.touches);
      const rect = frameEl?.getBoundingClientRect();
      // The rect already includes the current translate, so subtract it to
      // recover the untransformed layout center. Using the translated center
      // makes pinch anchors drift after the image has been panned.
      pinchCenterX = (rect ? rect.left + rect.width / 2 : window.innerWidth / 2) - offsetX;
      pinchCenterY = (rect ? rect.top + rect.height / 2 : window.innerHeight / 2) - offsetY;
      if (tapTimer) {
        window.clearTimeout(tapTimer);
        tapTimer = null;
      }
      pinching = true;
      dragging = false;
      pinchStartDistance = Math.max(1, metrics.distance);
      pinchStartZoom = zoom;
      pinchStartOffsetX = offsetX;
      pinchStartOffsetY = offsetY;
      pinchStartMidX = metrics.midX;
      pinchStartMidY = metrics.midY;
      return;
    }
    const touch = event.touches[0];
    if (!touch || pinching) return;
    touchStartX = touch.clientX;
    touchStartY = touch.clientY;
  }

  function onTouchMove(event: TouchEvent): void {
    if (!isImagePreview || panoramaActive || !pinching || event.touches.length !== 2) return;
    event.preventDefault();
    stopZoomAnimation();
    const metrics = pinchMetrics(event.touches);
    const maxZoom = Math.max(8, naturalWidth / Math.max(1, frameEl?.offsetWidth ?? 1));
    const target = Math.min(
      maxZoom,
      Math.max(0.2, pinchStartZoom * (metrics.distance / pinchStartDistance)),
    );
    if (Math.abs(target - zoom) > 0.0001) clearCropForZoom();
    const ratio = target / pinchStartZoom;
    zoom = target;
    actualSize = false;
    offsetX =
      metrics.midX - pinchCenterX - (pinchStartMidX - pinchCenterX - pinchStartOffsetX) * ratio;
    offsetY =
      metrics.midY - pinchCenterY - (pinchStartMidY - pinchCenterY - pinchStartOffsetY) * ratio;
  }

  function onTouchEnd(event: TouchEvent): void {
    if (!isImagePreview) return;
    if (pinching) {
      if (event.touches.length < 2) {
        pinching = false;
        dragged = true;
      }
      return;
    }
    const touch = event.changedTouches[0];
    if (!touch) return;
    const dx = touch.clientX - touchStartX;
    const dy = touch.clientY - touchStartY;
    if (Math.abs(dx) < 60 || Math.abs(dy) > 50) return;
    if (dx > 0) previous();
    else next();
  }

  function previous(): void {
    if (index > 0) {
      resetView();
      onIndexChange(index - 1);
    }
  }

  function next(): void {
    if (index < items.length - 1) {
      resetView();
      onIndexChange(index + 1);
    }
  }

  function startDrag(event: PointerEvent): void {
    if (panoramaActive) return;
    stopZoomAnimation();
    // Side buttons are navigation, not a drag gesture.
    if (event.button !== 0) return;
    event.preventDefault();
    dragging = true;
    dragged = false;
    dragStart = { x: event.clientX, y: event.clientY, offsetX, offsetY };
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  }

  function drag(event: PointerEvent): void {
    if (!dragging) return;
    const dx = event.clientX - dragStart.x;
    const dy = event.clientY - dragStart.y;
    if (Math.abs(dx) > 4 || Math.abs(dy) > 4) dragged = true;
    offsetX = dragStart.offsetX + dx;
    offsetY = dragStart.offsetY + dy;
  }

  function endDrag(): void {
    dragging = false;
  }

  function onKeydown(event: KeyboardEvent): void {
    const mediaTarget =
      event.target instanceof HTMLVideoElement || event.target instanceof HTMLAudioElement;
    const typing =
      event.target instanceof HTMLElement &&
      (event.target.tagName === 'INPUT' ||
        event.target.tagName === 'TEXTAREA' ||
        event.target.tagName === 'SELECT' ||
        event.target.isContentEditable);
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === 'i') {
      event.preventDefault();
      inverted = !inverted;
      return;
    }
    if (panoramaActive) {
      if (event.key === 'Escape' || event.key === 'p' || event.key === 'P') {
        event.preventDefault();
        exitPanorama();
      }
      return;
    }
    if ((event.key === 'i' || event.key === 'I') && !typing && !mediaTarget) {
      event.preventDefault();
      toggleDetails();
      return;
    }
    if (event.key === 'Escape') {
      // Let the browser leave native video fullscreen on the first Escape.
      if (document.fullscreenElement) return;
      event.preventDefault();
      if (detailsOpen) {
        detailsOpen = false;
        try {
          localStorage.setItem('filehub.preview.details', '0');
        } catch (error) {
          console.warn('could not persist lightbox details preference', error);
        }
        return;
      }
      onClose();
      return;
    }
    if ((event.key === 'PageUp' || event.key === 'PageDown') && pageCount > 1 && !typing) {
      event.preventDefault();
      changePage(event.key === 'PageUp' ? -1 : 1);
      return;
    }
    if ((event.key === 'r' || event.key === 'R') && canRotateCurrent && !typing && !mediaTarget) {
      event.preventDefault();
      void rotateImage(event.shiftKey ? 'ccw' : 'cw');
      return;
    }
    if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
      if (mediaTarget && !event.altKey) return;
      event.preventDefault();
      if (event.key === 'ArrowLeft') previous();
      else next();
      return;
    }
    if (event.key === '0' && !mediaTarget) {
      event.preventDefault();
      resetTransform();
    }
  }

  function zoomBy(event: WheelEvent): void {
    if (!isImagePreview || panoramaActive) return;
    event.preventDefault();
    stopZoomAnimation();
    const factor = event.deltaY < 0 ? 1.15 : 0.87;
    const maxZoom = Math.max(8, naturalWidth / Math.max(1, frameEl?.offsetWidth ?? 1));
    const next = Math.min(maxZoom, Math.max(0.2, zoom * factor));
    if (Math.abs(next - zoom) < 0.0001) return;
    clearCropForZoom();
    const frame = frameEl;
    if (frame) {
      // `getBoundingClientRect()` includes the current translate, so recover
      // the untransformed layout center first. Then keep the content point
      // under the cursor fixed while changing the scale.
      const rect = frame.getBoundingClientRect();
      const centerX = rect.left + rect.width / 2 - offsetX;
      const centerY = rect.top + rect.height / 2 - offsetY;
      const ratio = next / zoom;
      offsetX = event.clientX - centerX - (event.clientX - centerX - offsetX) * ratio;
      offsetY = event.clientY - centerY - (event.clientY - centerY - offsetY) * ratio;
    }
    zoom = next;
    actualSize = false;
    if (next > 1.05) startTilePolling();
  }

  function stopTilePolling(): void {
    tilePollToken += 1;
    tilePolling = false;
    tilePollDone = false;
    if (tilePollTimer) {
      clearTimeout(tilePollTimer);
      tilePollTimer = null;
    }
  }

  function startTilePolling(): void {
    if (mobile || tilePolling || tilePollDone || !current || !isImagePreview) return;
    tilePolling = true;
    const token = ++tilePollToken;
    const requestRoot = root;
    const requestPath = entryPath;
    const requestPage = page;
    let attempts = 0;
    const tick = async (): Promise<void> => {
      if (token !== tilePollToken) return;
      if (document.visibilityState === 'hidden') {
        tilePollTimer = setTimeout(() => void tick(), 2000);
        return;
      }
      attempts += 1;
      if (attempts > 90) {
        tilePolling = false;
        tilePollDone = true;
        tileNotice = '';
        return;
      }
      try {
        const state = await api.tileStatus(requestRoot, requestPath, requestPage, true);
        if (token !== tilePollToken) return;
        if (state.ready) {
          tilePolling = false;
          tilePollDone = true;
          tileNotice = '';
          cropVersion += 1;
          void activateVirtualTiles();
          return;
        }
        if (state.state === 'building' || state.state === 'missing') {
          tileNotice = 'building';
        } else if (state.state === 'deferred') {
          tileNotice = 'deferred';
        } else if (state.state === 'failed') {
          tilePolling = false;
          tilePollDone = true;
          tileNotice = 'failed';
          return;
        } else {
          tilePolling = false;
          tilePollDone = true;
          tileNotice = '';
          return;
        }
        tilePollTimer = setTimeout(() => void tick(), 1200);
      } catch {
        if (token !== tilePollToken) return;
        tilePollTimer = setTimeout(() => void tick(), 2500);
      }
    };
    void tick();
  }

  function disposeVirtualTiles(): void {
    tileActivationToken += 1;
    if (tileRenderFrame) {
      cancelAnimationFrame(tileRenderFrame);
      tileRenderFrame = 0;
    }
    tileCompositor?.dispose();
    tileCompositor = null;
    tilesActive = false;
    tileRenderActive = false;
    if (tileCanvas) tileCanvas.style.clipPath = '';
  }

  function fallbackFromVirtualTiles(): void {
    disposeVirtualTiles();
  }

  function virtualTilesEligible(): boolean {
    return Boolean(
      current &&
        canCrop &&
        isImagePreview &&
        !isSvgPreview &&
        !isGifPreview &&
        !animated &&
        !panoramaActive &&
        !mobile &&
        !/\.avif$/i.test(current.name),
    );
  }

  async function activateVirtualTiles(): Promise<void> {
    if (!webGpuAllowed()) return;
    if (!virtualTilesEligible() || !tileCanvas || tileCompositor) return;
    const token = ++tileActivationToken;
    const requestRoot = root;
    const requestPath = entryPath;
    const requestPage = page;
    const requestVersion = rotateVersion;
    let manifest: Awaited<ReturnType<typeof api.tileManifest>>;
    try {
      manifest = await api.tileManifest(requestRoot, requestPath, requestPage, true);
    } catch {
      return;
    }
    if (token !== tileActivationToken || !virtualTilesEligible() || !tileCanvas) return;
    if (
      manifest.state !== 'ready' ||
      !manifest.width ||
      !manifest.height ||
      !manifest.tile_size ||
      !manifest.cols ||
      !manifest.rows
    ) {
      return;
    }
    const compositor = await TileCompositor.create(tileCanvas, {
      urlFor: (x, y) => api.tileUrl(requestRoot, requestPath, x, y, requestPage, requestVersion),
      onUpdate: () => {
        if (token === tileActivationToken) requestTileRender();
      },
      onLost: () => {
        if (token === tileActivationToken) fallbackFromVirtualTiles();
      },
    });
    if (!compositor) return;
    if (token !== tileActivationToken || !virtualTilesEligible() || tileCompositor) {
      compositor.dispose();
      return;
    }
    const manifestData: TileManifestData = {
      width: manifest.width,
      height: manifest.height,
      tile_size: manifest.tile_size,
      cols: manifest.cols,
      rows: manifest.rows,
      format: manifest.format,
      alpha: manifest.alpha,
    };
    tileCompositor = compositor;
    compositor.setManifest(manifestData);
    tilesActive = true;
    requestTileRender();
  }

  function requestTileRender(): void {
    if (!tilesActive || !tileCompositor || tileRenderFrame) return;
    tileRenderFrame = requestAnimationFrame(() => {
      tileRenderFrame = 0;
      const compositor = tileCompositor;
      const stage = stageEl;
      const frame = frameEl;
      if (!compositor || !stage || !frame || !tilesActive) return;
      const stageRect = stage.getBoundingClientRect();
      const frameRect = frame.getBoundingClientRect();
      if (
        stageRect.width <= 0 ||
        stageRect.height <= 0 ||
        frameRect.width <= 0 ||
        frameRect.height <= 0
      ) {
        return;
      }
      let contentLeft = frameRect.left;
      let contentTop = frameRect.top;
      let contentWidth = frameRect.width;
      let contentHeight = frameRect.height;
      const preview = previewImgEl;
      if (preview && preview.naturalWidth > 0 && preview.naturalHeight > 0) {
        const scale = Math.min(
          frameRect.width / preview.naturalWidth,
          frameRect.height / preview.naturalHeight,
        );
        contentWidth = preview.naturalWidth * scale;
        contentHeight = preview.naturalHeight * scale;
        contentLeft = frameRect.left + (frameRect.width - contentWidth) / 2;
        contentTop = frameRect.top + (frameRect.height - contentHeight) / 2;
      }
      const contentRect = {
        x: contentLeft - stageRect.left,
        y: contentTop - stageRect.top,
        width: contentWidth,
        height: contentHeight,
      };
      // The tile canvas covers the whole stage for simple NDC math, but must
      // only be visible over the image itself. Clipping it to the content
      // rect prevents transparent WebGPU canvas compositing artifacts from
      // showing up as vertical lines in the lightbox background.
      const clipLeft = Math.max(0, contentRect.x);
      const clipTop = Math.max(0, contentRect.y);
      const clipRight = Math.min(stageRect.width, contentRect.x + contentRect.width);
      const clipBottom = Math.min(stageRect.height, contentRect.y + contentRect.height);
      if (tileCanvas) {
        if (clipRight > clipLeft && clipBottom > clipTop) {
          tileCanvas.style.clipPath = `inset(${clipTop}px ${Math.max(
            0,
            stageRect.width - clipRight,
          )}px ${Math.max(0, stageRect.height - clipBottom)}px ${clipLeft}px)`;
        } else {
          tileCanvas.style.clipPath = 'inset(50%)';
        }
      }
      const drawn = compositor.render({
        canvasWidth: stageRect.width,
        canvasHeight: stageRect.height,
        rect: contentRect,
      });
      if (drawn && !tileRenderActive) tileRenderActive = true;
      if (zoomAnimating && tilesActive) requestTileRender();
    });
  }

  $effect(() => {
    const active = tilesActive;
    const viewKey = `${zoom}:${offsetX}:${offsetY}:${layoutVersion}:${frameRatio}:${naturalWidth}:${naturalHeight}:${page}:${rotateVersion}`;
    void viewKey;
    if (!active) return;
    requestTileRender();
  });

  $effect(() => {
    if (
      tilesActive &&
      (panoramaActive || animated || isGifPreview || isSvgPreview || !isImagePreview)
    ) {
      disposeVirtualTiles();
    }
  });

  function isVideo(name: string): boolean {
    return classifyFile(name) === 'video';
  }

  function isAudio(name: string): boolean {
    return classifyFile(name) === 'audio';
  }

  function isPdf(name: string): boolean {
    return classifyFile(name) === 'pdf';
  }

  function isSvgName(name: string): boolean {
    return /\.svg$/i.test(name);
  }
</script>

<svelte:window onkeydown={onKeydown} onpointermove={drag} onpointerup={endDrag} />

<div
  class="lightbox"
  class:mobile
  class:media-nav={isMediaDocument}
  class:details-open={detailsOpen}
  class:video-open={isVideo(current?.name ?? '')}
  class:chrome-hidden={chromeHidden}
  class:inverted
  data-load-phase={loadTracker.phase}
  data-load-visible={loadTracker.visible}
  role="presentation"
  use:focusTrap
  onclick={onClose}
>
  {#if tileNotice === 'building' || tileNotice === 'deferred' || tileNotice === 'failed'}
    <TileCacheNotice state={tileNotice} />
  {/if}
  <header class="lightbox-bar" role="presentation" onclick={(event) => event.stopPropagation()}>
    <strong class="lightbox-title"><FileName name={current?.name ?? ''} /></strong>
    <div class="lightbox-actions">
      {#if loadTracker.visible || loadTracker.success || loadTracker.error}
        <PreviewLoadMark
          visible={loadTracker.visible}
          success={loadTracker.success}
          error={loadTracker.error}
        />
      {/if}
      {#if current}
        {#if onShare}
          <button
            type="button"
            class="lightbox-icon"
            aria-label={t($language, '分享文件')}
            title={t($language, '分享文件')}
            disabled={!canShare}
            onclick={() => onShare?.(current)}
          >
            <Icon name="share" size={20} />
          </button>
        {/if}
        {#if isImagePreview}
          <button
            type="button"
            class="lightbox-icon"
            class:active={actualSize}
            aria-label={actualSize ? t($language, '适应窗口') : t($language, '100% 实际大小')}
            title={actualSize ? t($language, '适应窗口') : t($language, '100% 实际大小')}
            onclick={() => toggleActualSize()}
          >
            <Icon name="search" size={20} />
          </button>
        {/if}
        {#if isSvgPreview && onEditSource && current.writable !== false}
          <button
            type="button"
            class="lightbox-icon"
            aria-label={t($language, '编辑源码')}
            title={t($language, '编辑源码')}
            onclick={() => onEditSource?.(current)}
          >
            <Icon name="pencil" size={20} />
          </button>
        {/if}
        {#if showOriginalControl}
          <button
            type="button"
            class="lightbox-icon"
            class:active={showOriginal}
            class:loading={originalLoading}
            aria-label={originalLoading
              ? t($language, '加载原图…')
              : showOriginal
                ? t($language, '显示预览图')
                : t($language, '显示原图')}
            title={originalLoading
              ? t($language, '加载原图…')
              : showOriginal
                ? t($language, '显示预览图')
                : t($language, '显示原图')}
            onclick={toggleOriginal}
          >
            <Icon name="image" size={20} />
          </button>
        {/if}
        <a
          class="lightbox-icon"
          href={downloadHref ? downloadHref(current) : api.downloadUrl(root, entryPath)}
          download={current.name}
          aria-label={t($language, '下载')}
          title={t($language, '下载')}
        >
          <Icon name="download" size={20} />
        </a>
        {#if panoramaAvailable}
          <button
            type="button"
            class="lightbox-icon panorama-toggle"
            class:active={panoramaActive}
            aria-label={t($language, '全景')}
            title={t($language, '全景')}
            aria-pressed={panoramaActive}
            onclick={(event) => {
              event.stopPropagation();
              togglePanorama();
            }}
          >
            360°
          </button>
        {/if}
        {#if pageCount > 1}
          <span class="page-indicator">{page + 1} / {pageCount}</span>
          <button
            type="button"
            class="lightbox-icon"
            aria-label={t($language, '上一页')}
            title={t($language, '上一页')}
            disabled={page <= 0}
            onclick={(event) => {
              event.stopPropagation();
              changePage(-1);
            }}
          >
            <Icon name="chevron-left" size={20} />
          </button>
          <button
            type="button"
            class="lightbox-icon"
            aria-label={t($language, '下一页')}
            title={t($language, '下一页')}
            disabled={page >= pageCount - 1}
            onclick={(event) => {
              event.stopPropagation();
              changePage(1);
            }}
          >
            <Icon name="chevron-right" size={20} />
          </button>
        {/if}
        {#if canRotateCurrent}
          <button
            type="button"
            class="lightbox-icon"
            aria-label={t($language, '旋转')}
            title={t($language, '旋转（Shift 反向）')}
            disabled={rotateBusy}
            onclick={(event) => {
              event.stopPropagation();
              void rotateImage(event.shiftKey ? 'ccw' : 'cw');
            }}
          >
            <Icon name="rotate-cw" size={20} />
          </button>
        {/if}
        <button
          type="button"
          class="lightbox-icon"
          class:active={detailsOpen}
          aria-label={t($language, '详情')}
          title={t($language, '详情')}
          aria-pressed={detailsOpen}
          onclick={(event) => {
            event.stopPropagation();
            toggleDetails();
          }}
        >
          <Icon name="info" size={20} />
        </button>
        {#if onDelete}
          <button
            type="button"
            class="lightbox-icon"
            aria-label={t($language, '删除')}
            title={t($language, '删除')}
            disabled={!canDelete || current.can_delete === false}
            onclick={() => onDelete?.(current)}
          >
            <Icon name="trash" size={20} />
          </button>
        {/if}
      {/if}
      <button
        type="button"
        class="lightbox-icon"
        aria-label={t($language, '关闭预览')}
        title={t($language, '关闭预览')}
        onclick={onClose}
      >
        <Icon name="close" size={22} />
      </button>
    </div>
    {#if rotateError}<span class="rotate-error">{rotateError}</span>{/if}
  </header>

  <button
    type="button"
    class="lightbox-nav-button prev"
    aria-label={t($language, '上一项')}
    title={t($language, '上一项')}
    disabled={index <= 0}
    onclick={(event) => {
      event.stopPropagation();
      previous();
    }}
  >
    <Icon name="chevron-left" size={28} />
  </button>
  <button
    type="button"
    class="lightbox-nav-button next"
    aria-label={t($language, '下一项')}
    title={t($language, '下一项')}
    disabled={index >= items.length - 1}
    onclick={(event) => {
      event.stopPropagation();
      next();
    }}
  >
    <Icon name="chevron-right" size={28} />
  </button>

  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="lightbox-stage"
    bind:this={stageEl}
    ontouchstart={onTouchStart}
    ontouchmove={onTouchMove}
    ontouchend={onTouchEnd}
    ontouchcancel={onTouchEnd}
    role="presentation"
    onclick={(event) => {
      event.stopPropagation();
      onStageClick(event);
    }}
    onwheel={zoomBy}
  >
    {#if current}
      {#if isVideo(current.name)}
        <video
          bind:this={videoEl}
          src={playUrl}
          controls
          autoplay
          playsinline
          onclick={(event) => event.stopPropagation()}
          onloadedmetadata={applyVideoVolume}
          onvolumechange={rememberVideoVolume}><track kind="captions" /></video
        >
        {#if csrf && warningTrack && !warningTrack.supported}
          <div
            class="audio-warning"
            role="presentation"
            onclick={(event) => event.stopPropagation()}
          >
            <span
              >{t($language, '默认音轨 {codec} 浏览器无法播放声音。', {
                codec: warningTrack.codec.toUpperCase(),
              })}</span
            >
            <button type="button" disabled={transcodeBusy} onclick={() => void startTranscode()}>
              {transcodeBusy ? t($language, '转码中…') : t($language, '转码播放')}
            </button>
            {#if downloadHref}
              <a href={downloadHref(current)}>{t($language, '下载文件')}</a>
            {/if}
            {#if transcodeError}<span class="audio-error">{transcodeError}</span>{/if}
          </div>
        {/if}
      {:else if isAudio(current.name)}
        <audio src={url} controls autoplay onclick={(event) => event.stopPropagation()}></audio>
      {:else if isPdf(current.name)}
        <iframe class="lightbox-document" src={url} title={current.name}></iframe>
      {:else if previewFailed}
        <div class="preview-failure" role="alert" onclick={(event) => event.stopPropagation()}>
          <p>{failureText || t($language, '图片过大，无法预览')}</p>
          <a href={downloadHref ? downloadHref(current) : api.downloadUrl(root, entryPath)} download
            >{t($language, '下载原图')}</a
          >
        </div>
      {:else}
        <div
          class="preview-frame"
          bind:this={frameEl}
          class:ready={frameReady}
          class:natural={naturalWidth > 0 && !isSvgPreview}
          class:alpha-fit={hasAlpha && /\.png$/i.test(current?.name ?? '')}
          class:zoom-animating={zoomAnimating}
          class:panorama-hidden={panoramaActive}
          style={`--ratio:${frameRatio};--natural:${naturalWidth}px;transform:translate(${offsetX}px, ${offsetY}px) scale(${zoom})`}
        >
          {#if !isSvgPreview}
            <canvas
              bind:this={blurCanvas}
              class="preview-blur"
              class:fallback-blur={blurFallback}
              class:fading={blurPhase === 'fading'}
              class:hidden-blur={blurPhase === 'hidden'}
              aria-hidden="true"
            ></canvas>
          {/if}
          {#if previewSrc}
            <img
              bind:this={previewImgEl}
              class="preview-hi"
              class:loaded={hiResLoaded}
              src={previewSrc}
              alt={current.name}
              onclick={(event) => {
                event.stopPropagation();
                if (mobile) onStageClick(event);
                else if (dragged) dragged = false;
              }}
              ondblclick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                toggleActualSize({ clientX: event.clientX, clientY: event.clientY });
              }}
              onpointerdown={startDrag}
              onpointerup={endDrag}
              onpointercancel={endDrag}
              onload={handleHiResLoad}
              onerror={handleHiResError}
            />
          {/if}
          {#if current && !isSvgPreview && !isGifPreview && (showOriginal || originalReady)}
            <img
              class="preview-original"
              class:visible={showOriginal && originalReady}
              src={url}
              alt={current.name}
              draggable="false"
              onload={handleOriginalLoad}
              onerror={handleOriginalError}
            />
          {/if}
        </div>
        {#if panoramaActive && previewSrc}
          <div class="panorama-shell">
            <PanoramaViewer
              src={panoramaSrc || previewSrc}
              alt={current.name}
              onExit={exitPanorama}
              onLoad={() => loadTracker.settle('pano', panoramaLoadToken, true)}
            />
          </div>
        {/if}
      {/if}
      {#if !panoramaActive && cropUrl && isImagePreview && !isSvgPreview && !isGifPreview}
        <img class="preview-crop" style={cropStyle} src={cropUrl} alt="" aria-hidden="true" />
      {/if}
      {#if !panoramaActive && isImagePreview && !isSvgPreview && !isGifPreview}
        <canvas
          bind:this={tileCanvas}
          class="preview-tile-canvas"
          class:visible={tileRenderActive}
          aria-hidden="true"
        ></canvas>
      {/if}
    {/if}
  </div>

  {#if current && !(mobile && detailsOpen)}
    <LightboxFilmstrip
      {root}
      path={currentPath}
      {items}
      {index}
      {onIndexChange}
      rightInset={detailsOpen && !mobile ? 320 : 0}
    />
  {/if}

  {#if current}
    <LightboxDetails
      {root}
      path={entryPath}
      entry={current}
      open={detailsOpen}
      {previewSrc}
      video={videoEl}
    />
  {/if}
</div>

<style>
  .lightbox-actions {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  .page-indicator {
    padding: 0 4px;
    color: rgb(255 255 255 / 62%);
    font-size: var(--fs-11);
    font-variant-numeric: tabular-nums;
  }

  .rotate-error {
    max-width: 30vw;
    overflow: hidden;
    color: var(--danger);
    font-size: var(--fs-11);
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .lightbox-icon {
    display: grid;
    width: 36px;
    height: 36px;
    flex: 0 0 auto;
    padding: 0;
    border: 0;
    border-radius: 8px;
    background: transparent;
    color: rgb(255 255 255 / 82%);
    text-decoration: none;
    place-items: center;
    transition:
      background var(--motion-fast) var(--ease),
      color var(--motion-fast) var(--ease),
      opacity var(--motion-fast) var(--ease);
  }

  .lightbox-icon:hover,
  .lightbox-icon.active {
    background: rgb(255 255 255 / 16%);
    color: rgb(255 255 255);
  }

  .lightbox-icon:focus-visible {
    outline: 2px solid rgb(255 255 255 / 70%);
    outline-offset: 1px;
  }

  .lightbox-icon:disabled {
    opacity: 0.35;
    cursor: not-allowed;
    pointer-events: auto;
  }

  .lightbox-icon.loading {
    animation: lightbox-pulse 1s ease-in-out infinite;
  }

  @keyframes lightbox-pulse {
    50% {
      opacity: 0.45;
    }
  }

  .lightbox-nav-button {
    position: absolute;
    top: 50%;
    z-index: 2;
    display: grid;
    width: 52px;
    height: 52px;
    padding: 0;
    border: 1px solid rgb(255 255 255 / 16%);
    border-radius: 50%;
    background: rgb(0 0 0 / 28%);
    color: rgb(255 255 255 / 72%);
    cursor: pointer;
    opacity: 0.5;
    place-items: center;
    transform: translateY(-50%);
    transition:
      opacity var(--motion-fast) var(--ease),
      background var(--motion-fast) var(--ease),
      color var(--motion-fast) var(--ease);
  }

  .lightbox-nav-button.prev {
    left: 18px;
  }

  .lightbox-nav-button.next {
    right: 18px;
  }

  .lightbox-nav-button:hover,
  .lightbox-nav-button:focus-visible {
    background: rgb(0 0 0 / 56%);
    color: rgb(255 255 255);
    opacity: 1;
  }

  .lightbox-nav-button:focus-visible {
    outline: 2px solid rgb(255 255 255 / 70%);
    outline-offset: 2px;
  }

  .lightbox-nav-button:disabled {
    opacity: 0.16;
    cursor: default;
    pointer-events: auto;
  }

  @media (max-width: 640px) {
    .lightbox .lightbox-bar {
      padding: max(8px, env(safe-area-inset-top, 8px)) 8px 34px;
    }

    .lightbox-actions {
      gap: 2px;
      margin-left: auto;
    }

    .lightbox-icon {
      width: 34px;
      height: 34px;
    }

    .lightbox-nav-button {
      display: none;
    }

    .lightbox.media-nav .lightbox-nav-button {
      display: grid;
      width: 36px;
      height: 36px;
    }

    .lightbox.media-nav .lightbox-nav-button.prev {
      left: 8px;
    }

    .lightbox.media-nav .lightbox-nav-button.next {
      right: 8px;
    }

    .lightbox.chrome-hidden .lightbox-nav-button {
      opacity: 0;
      pointer-events: none;
    }
  }

  @media (max-width: 420px) {
    .lightbox-title {
      display: none;
    }
  }

  .lightbox {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    z-index: 80;
    display: flex;
    flex-direction: column;
    background: rgb(8 8 10);
    color: var(--lightbox-fg);
  }

  .lightbox-bar,
  .lightbox-stage {
    position: relative;
    z-index: 1;
  }

  .lightbox-bar {
    transition: opacity var(--motion-base) var(--ease);
  }

  .lightbox.chrome-hidden .lightbox-bar {
    opacity: 0;
    pointer-events: none;
  }

  .lightbox.mobile .lightbox-stage {
    padding: 0;
  }

  .lightbox.video-open .lightbox-stage {
    padding-bottom: calc(72px + env(safe-area-inset-bottom, 0px));
  }

  .lightbox.mobile .preview-frame {
    width: 100vw;
    max-width: none;
    max-height: none;
    border-radius: 0;
  }

  .lightbox.mobile .preview-frame.alpha-fit {
    width: 50vw;
    max-width: 50vw;
  }

  .lightbox.mobile .preview-frame .preview-hi {
    width: 100%;
    max-width: none;
    max-height: none;
    height: auto;
  }

  .lightbox-bar {
    position: absolute;
    top: 0;
    right: 0;
    left: 0;
    z-index: 3;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 14px 18px 54px;
    background: linear-gradient(180deg, rgb(0 0 0 / 30%), transparent);
    color: var(--lightbox-fg);
    text-shadow: 0 1px 2px rgb(0 0 0 / 75%);
    pointer-events: none;
  }

  .lightbox-title {
    overflow: hidden;
    max-width: 50vw;
    min-width: 0;
    flex: 1;
    font-size: var(--fs-14);
    font-weight: 500;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .lightbox-actions {
    flex: 0 0 auto;
    margin-left: auto;
    pointer-events: auto;
  }

  .preview-failure {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 12px;
    padding: 24px;
    color: var(--lightbox-fg);
    text-align: center;
  }

  .preview-failure a {
    padding: 6px 14px;
    border: 1px solid rgb(255 255 255 / 24%);
    border-radius: var(--radius-sm);
    color: inherit;
  }

  .lightbox-stage {
    position: relative;
    display: grid;
    flex: 1;
    min-height: 0;
    overflow: hidden;
    place-items: center;
    padding: 18px;
  }

  .panorama-shell {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    z-index: 1;
  }

  .panorama-toggle {
    width: auto;
    min-width: 42px;
    padding: 0 6px;
    font-size: var(--fs-11);
    font-weight: 600;
  }

  .lightbox.details-open .lightbox-stage {
    margin-right: 320px;
    padding-right: 0;
    padding-left: 0;
  }

  .lightbox.details-open .lightbox-nav-button.next {
    right: 320px;
  }

  .lightbox-stage .preview-crop {
    position: absolute;
    z-index: 2;
    max-width: none;
    max-height: none;
    background: #000;
    cursor: default;
    object-fit: fill;
    pointer-events: none;
  }

  .lightbox-stage .preview-tile-canvas {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    z-index: 3;
    width: 100%;
    height: 100%;
    opacity: 0;
    visibility: hidden;
    pointer-events: none;
    transition:
      opacity var(--motion-fast) var(--ease),
      visibility var(--motion-fast) var(--ease);
  }

  .lightbox-stage .preview-tile-canvas.visible {
    opacity: 1;
    visibility: visible;
  }

  @media (max-width: 760px) {
    .lightbox.details-open .lightbox-stage {
      margin-right: 0;
      padding-right: 18px;
      padding-left: 18px;
      padding-bottom: 46vh;
    }

    .lightbox.details-open .lightbox-nav-button.next {
      right: 18px;
    }

    .lightbox.details-open .panorama-shell {
      bottom: 45vh;
    }
  }

  @media (max-width: 760px) {
    .lightbox.video-open.details-open .lightbox-stage {
      padding-bottom: 46vh;
    }
  }

  .lightbox.inverted .preview-hi,
  .lightbox.inverted .preview-crop,
  .lightbox.inverted .preview-tile-canvas,
  .lightbox.inverted .preview-original,
  .lightbox.inverted .preview-blur,
  .lightbox.inverted :global(.panorama-viewer canvas),
  .lightbox.inverted :global(.panorama-viewer .fallback-image) {
    filter: invert(1);
  }

  .lightbox.inverted .preview-blur.fallback-blur {
    filter: invert(1) blur(18px);
  }

  .preview-frame {
    position: relative;
    display: block;
    width: min(100%, calc(78vh * var(--ratio, 1)));
    max-width: 100%;
    max-height: 78vh;
    aspect-ratio: var(--ratio, 1);
    overflow: hidden;
    background-color: transparent;
    cursor: grab;
    transform-origin: center;
    visibility: hidden;
  }

  .preview-frame.natural {
    width: min(100%, calc(78vh * var(--ratio, 1)), var(--natural, 100%));
  }

  .preview-frame.alpha-fit {
    width: min(50%, calc(39vh * var(--ratio, 1)));
    max-width: 50%;
  }

  .preview-frame.natural.alpha-fit {
    width: min(50%, calc(39vh * var(--ratio, 1)), calc(var(--natural, 100%) * 0.5));
    max-width: 50%;
  }

  .preview-frame.ready {
    visibility: visible;
  }

  .preview-frame.panorama-hidden {
    visibility: hidden;
    pointer-events: none;
  }

  .preview-frame.zoom-animating {
    transition: transform 280ms cubic-bezier(0.22, 1, 0.36, 1);
  }

  @media (prefers-reduced-motion: reduce) {
    .preview-frame.zoom-animating {
      transition: none;
    }
  }

  .preview-frame:active {
    cursor: grabbing;
  }

  /* The sharp image must paint above the persistent blur node. Without the
     explicit z-index the absolutely positioned blur canvas paints over the
     static img, so the compositor can flash a blur-only frame mid-fade. */
  .preview-frame .preview-blur {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    display: block;
    width: 100%;
    height: 100%;
    z-index: 0;
    max-width: none;
    max-height: none;
    pointer-events: none;
    opacity: 1;
  }

  .preview-frame .preview-blur.fallback-blur {
    filter: blur(18px);
  }

  .preview-frame .preview-blur.fading {
    opacity: 0;
    transition: opacity var(--motion-fast) var(--ease);
  }

  .preview-frame .preview-blur.hidden-blur {
    opacity: 0;
    visibility: hidden;
  }

  .preview-frame .preview-hi {
    position: relative;
    z-index: 1;
    display: block;
    width: 100%;
    height: 100%;
    max-width: none;
    max-height: none;
    object-fit: contain;
    opacity: 0;
    transition: opacity var(--motion-fast) var(--ease);
  }

  .preview-frame .preview-hi.loaded {
    opacity: 1;
  }

  .preview-frame .preview-original {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    z-index: 2;
    display: block;
    width: 100%;
    height: 100%;
    object-fit: contain;
    opacity: 0;
    pointer-events: none;
    transition: opacity var(--motion-fast) var(--ease);
  }

  .preview-frame .preview-original.visible {
    opacity: 1;
  }

  .lightbox-stage img {
    max-width: 92vw;
    max-height: 78vh;
    cursor: grab;
    object-fit: contain;
    touch-action: none;
    user-select: none;
  }

  .lightbox-stage img:active {
    cursor: grabbing;
  }

  .lightbox-stage video {
    min-width: 0;
    min-height: 0;
    width: auto;
    height: auto;
    max-width: 100%;
    max-height: 100%;
    object-fit: contain;
  }

  .lightbox-stage audio {
    width: min(640px, 90vw);
  }

  .lightbox-document {
    width: 100%;
    height: 100%;
    max-width: 100%;
    max-height: 100%;
    border: 0;
    background: var(--surface);
  }

  .audio-warning {
    position: absolute;
    bottom: 24px;
    left: 50%;
    display: flex;
    max-width: min(680px, calc(100% - 32px));
    flex-wrap: wrap;
    align-items: center;
    gap: 10px;
    padding: 10px 14px;
    border: 1px solid var(--border);
    border-radius: 10px;
    background: var(--surface);
    color: var(--text);
    font-size: var(--fs-13);
    transform: translateX(-50%);
    box-shadow: var(--shadow);
  }

  .audio-warning button,
  .audio-warning a {
    padding: 4px 10px;
    border: 1px solid var(--border);
    border-radius: 6px;
    background: var(--surface-2);
    color: var(--text);
    font: inherit;
    text-decoration: none;
  }

  .audio-warning button:disabled {
    opacity: 0.6;
  }

  .audio-error {
    color: var(--danger);
  }
</style>
