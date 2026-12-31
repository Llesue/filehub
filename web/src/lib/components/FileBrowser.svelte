<script lang="ts">
  import FileTypeIcon from './FileTypeIcon.svelte';
  import Icon from './Icon.svelte';
  import { splitFileName } from '../filename';
  import { language, t } from '../i18n';
  import type { BrowserItem, BrowserView } from '../browser';

  type SortField = 'relevance' | 'name' | 'size' | 'modified';

  interface Props {
    items: BrowserItem[];
    total?: number;
    view?: BrowserView;
    sortField?: SortField;
    sortOrder?: 'asc' | 'desc';
    selectedKeys?: string[];
    marqueeKeys?: string[];
    dropTargetKey?: string | null;
    dropValid?: boolean;
    readOnly?: boolean;
    refreshing?: boolean;
    dragEnabled?: boolean;
    actions?: 'browser' | 'search';
    showPath?: boolean;
    remoteRoot?: boolean;
    thumbnailsEnabled?: boolean;
    showThumbnails?: boolean;
    realtime?: boolean;
    thumbVersions?: Record<string, number>;
    thumbFailures?: Record<string, boolean>;
    virtualStart?: number;
    virtualEnd?: number;
    virtualPadTop?: number;
    virtualPadBottom?: number;
    thumbUrl: (
      rootId: number,
      path: string,
      width: number,
      version: number,
      wait: boolean,
    ) => string;
    sizeLabel?: (item: BrowserItem) => string;
    sizeStale?: (item: BrowserItem) => boolean;
    sizeTitle?: (item: BrowserItem) => string;
    relativeDate?: (seconds: number) => string;
    absoluteDate?: (seconds: number) => string;
    symlinkTitle?: (item: BrowserItem) => string;
    readOnlyTitle?: () => string;
    isDragSource?: (item: BrowserItem) => boolean;
    onSort?: (field: SortField) => void;
    onSelect?: (event: MouseEvent, item: BrowserItem) => void;
    onToggle?: (item: BrowserItem) => void;
    onOpen?: (item: BrowserItem) => void;
    onMenu?: (event: MouseEvent, item: BrowserItem) => void;
    onContextMenu?: (event: MouseEvent, item: BrowserItem) => void;
    onDelete?: (item: BrowserItem) => void;
    onPlay?: (item: BrowserItem) => void;
    onDragStart?: (event: DragEvent, item: BrowserItem) => void;
    onDragEnd?: () => void;
    onDragOver?: (event: DragEvent, item: BrowserItem) => void;
    onDragLeave?: (event: DragEvent, item: BrowserItem) => void;
    onDrop?: (event: DragEvent, item: BrowserItem) => void;
    onThumbError?: (event: Event, item: BrowserItem) => void;
    table?: HTMLTableElement | null;
    grid?: HTMLElement | null;
  }

  let {
    items,
    total = 0,
    view = 'list',
    sortField = 'name',
    sortOrder = 'asc',
    selectedKeys = [],
    marqueeKeys = [],
    dropTargetKey = null,
    dropValid = true,
    readOnly = false,
    refreshing = false,
    dragEnabled = true,
    actions = 'browser',
    showPath = false,
    remoteRoot = false,
    thumbnailsEnabled = false,
    showThumbnails = true,
    realtime = false,
    thumbVersions = {},
    thumbFailures = {},
    virtualStart = 0,
    virtualEnd = 0,
    virtualPadTop = 0,
    virtualPadBottom = 0,
    thumbUrl,
    sizeLabel = () => '',
    sizeStale = () => false,
    sizeTitle = () => '',
    relativeDate = () => '',
    absoluteDate = () => '',
    symlinkTitle = () => '',
    readOnlyTitle = () => '',
    isDragSource = () => false,
    onSort = () => {},
    onSelect = () => {},
    onToggle = () => {},
    onOpen = () => {},
    onMenu = () => {},
    onContextMenu = () => {},
    onDelete = () => {},
    onPlay = () => {},
    onDragStart = () => {},
    onDragEnd = () => {},
    onDragOver = () => {},
    onDragLeave = () => {},
    onDrop = () => {},
    onThumbError = () => {},
    table = $bindable(null),
    grid = $bindable(null),
  }: Props = $props();

  const VIRTUAL_THRESHOLD = 300;
  const VIRTUAL_ROW_HEIGHT = 49;

  function isSelected(item: BrowserItem): boolean {
    return selectedKeys.includes(item.key);
  }

  function dragKey(item: BrowserItem): string {
    return `${item.rootId}:${item.path}`;
  }

  function thumbKey(item: BrowserItem): string {
    return `${item.rootId}:${item.path}`;
  }

  function isDropTarget(item: BrowserItem): boolean {
    return item.isDir && dropTargetKey === dragKey(item);
  }

  function handleListKeydown(event: KeyboardEvent, item: BrowserItem): void {
    if (event.key === 'Enter') {
      event.preventDefault();
      onOpen(item);
    } else if (event.key === ' ') {
      event.preventDefault();
      onToggle(item);
    }
  }

  function handleCardKeydown(event: KeyboardEvent, item: BrowserItem): void {
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      onOpen(item);
    }
  }
</script>

{#if view === 'list'}
  <div class="browser" class:refreshing>
    <table class="file-table" class:with-path={showPath} bind:this={table} data-fh-component="file-table">
      <thead>
        <tr>
          <th class="check"></th>
          <th
            class:active={sortField === 'name'}
            aria-sort={sortField === 'name'
              ? sortOrder === 'asc'
                ? 'ascending'
                : 'descending'
              : 'none'}
          >
            <button type="button" class="sort-button" onclick={() => onSort('name')}>
              {t($language, '名称')}{sortField === 'name'
                ? sortOrder === 'asc'
                  ? ' ↑'
                  : ' ↓'
                : ''}
            </button>
          </th>
          <th
            class="size"
            aria-sort={sortField === 'size'
              ? sortOrder === 'asc'
                ? 'ascending'
                : 'descending'
              : 'none'}
          >
            <button type="button" class="sort-button" onclick={() => onSort('size')}>
              {t($language, '大小')}{sortField === 'size'
                ? sortOrder === 'asc'
                  ? ' ↑'
                  : ' ↓'
                : ''}
            </button>
          </th>
          <th
            class="modified"
            aria-sort={sortField === 'modified'
              ? sortOrder === 'asc'
                ? 'ascending'
                : 'descending'
              : 'none'}
          >
            <button type="button" class="sort-button" onclick={() => onSort('modified')}>
              {t($language, '修改时间')}{sortField === 'modified'
                ? sortOrder === 'asc'
                  ? ' ↑'
                  : ' ↓'
                : ''}
            </button>
          </th>
          <th class="actions"></th>
        </tr>
      </thead>
      <tbody>
        {#if total > VIRTUAL_THRESHOLD && virtualStart > 0}
          <tr class="virtual-spacer" aria-hidden="true">
            <td colspan="5" style:height={`${virtualStart * VIRTUAL_ROW_HEIGHT}px`}></td>
          </tr>
        {/if}
        {#each items as item (item.key)}
          {@const parts = splitFileName(item.name, { isDir: item.isDir })}
          <tr
            data-entry-name={item.name}
            data-fh-component="file-row"
            class:selected={isSelected(item)}
            class:hidden-entry={item.hidden}
            class:drag-source={isDragSource(item)}
            class:drop-target={isDropTarget(item)}
            class:drop-invalid={isDropTarget(item) && !dropValid}
            class:marquee-selected={marqueeKeys.includes(item.key)}
            tabindex="0"
            aria-selected={isSelected(item)}
            draggable={dragEnabled}
            onkeydown={(event) => handleListKeydown(event, item)}
            onclick={(event) => onSelect(event, item)}
            ondblclick={() => onOpen(item)}
            oncontextmenu={(event) => onContextMenu(event, item)}
            ondragstart={(event) => dragEnabled && onDragStart(event, item)}
            ondragend={onDragEnd}
            ondragover={(event) => onDragOver(event, item)}
            ondragleave={(event) => onDragLeave(event, item)}
            ondrop={(event) => item.isDir && onDrop(event, item)}
          >
            <td class="check" onclick={(event) => event.stopPropagation()}>
              <input
                type="checkbox"
                aria-label={t($language, '选择 {name}', { name: item.name })}
                checked={isSelected(item)}
                onchange={() => onToggle(item)}
              />
            </td>
            <td class="name">
              <span class="file-icon">
                <FileTypeIcon name={item.name} isDir={item.isDir} size={22} />
              </span>
              <span class="name-main">
                <span class="file-name">
                  {#if item.sourceKind === 'remote' && item.sourceLabel}
                    <span
                      class="root-mark"
                      role="img"
                      aria-label={item.sourceLabel}
                      title={item.sourceLabel}
                    >
                      <Icon name="globe" size={12} />
                    </span>
                  {/if}
                  {#if item.isSymlink && !remoteRoot}
                    <span
                      class="symlink-mark"
                      class:bad={item.symlinkState !== 'ok'}
                      title={symlinkTitle(item)}
                    >
                      <Icon name={item.symlinkState === 'ok' ? 'link' : 'unlink'} size={14} />
                    </span>
                  {:else if !item.isDir &&
                    !item.isSymlink &&
                    (item.hardlinkCount ?? 1) > 1}
                    <span
                      class="symlink-mark"
                      title={`${t($language, '硬链接')} · ${item.hardlinkCount} ${t(
                        $language,
                        '个链接',
                      )}`}
                    >
                      <Icon name="link" size={14} />
                    </span>
                  {/if}
                  {#if item.readable === false}
                    <span class="perm-badge">{t($language, '无权限')}</span>
                  {:else if item.writable === false}
                    <span
                      class="perm-badge perm-badge--icon"
                      role="img"
                      aria-label={readOnlyTitle()}
                      title={readOnlyTitle()}
                    >
                      <Icon name="lock" size={11} />
                    </span>
                  {/if}
                  {#if item.shared}
                    <span class="shared-mark" title={t($language, '已共享给远程实例')}
                      ><Icon name="share" size={14} /></span
                    >
                  {/if}
                  <span class="name-stem">{parts.stem}</span><span class="name-ext"
                    >{parts.ext}</span
                  >
                </span>
                {#if showPath && item.pathLabel}
                  <span class="browser-subline">
                    <span class="browser-path" title={item.pathLabel}>{item.pathLabel}</span>
                  </span>
                {/if}
              </span>
            </td>
            <td class="size" class:size-stale={sizeStale(item)} title={sizeTitle(item)}
              >{sizeLabel(item)}</td
            >
            <td class="modified" title={absoluteDate(item.modified)}
              >{relativeDate(item.modified)}</td
            >
            <td class="actions">
              {#if actions === 'browser' && item.isAudio}
                <button
                  type="button"
                  class="row-action action-play"
                  aria-label={t($language, '播放')}
                  title={t($language, '播放')}
                  onclick={(event) => {
                    event.stopPropagation();
                    onPlay(item);
                  }}
                >
                  <Icon name="play" size={16} />
                </button>
              {/if}
              <button
                type="button"
                class="row-action action-more"
                aria-label={t($language, '更多操作')}
                title={t($language, '更多操作')}
                onclick={(event) => onMenu(event, item)}
              >
                <Icon name="more" size={16} />
              </button>
              {#if actions === 'browser'}
                <button
                  type="button"
                  class="row-action action-delete"
                  aria-label={t($language, '删除 {name}', { name: item.name })}
                  title={t($language, '删除')}
                  disabled={readOnly || item.canDelete === false}
                  onclick={(event) => {
                    event.stopPropagation();
                    onDelete(item);
                  }}
                >
                  <Icon name="trash" size={16} />
                </button>
              {/if}
            </td>
          </tr>
        {/each}
        {#if total > VIRTUAL_THRESHOLD && virtualEnd < total}
          <tr class="virtual-spacer" aria-hidden="true">
            <td
              colspan="5"
              style:height={`${(total - virtualEnd) * VIRTUAL_ROW_HEIGHT}px`}
            ></td>
          </tr>
        {/if}
      </tbody>
    </table>
  </div>
{:else if view === 'thumb'}
  <div class="browser">
    <div
      class="file-grid"
      bind:this={grid}
      style={`--virtual-pad-top:${virtualPadTop}px;--virtual-pad-bottom:${virtualPadBottom}px`}
    >
      {#each items as item (item.key)}
        {@const parts = splitFileName(item.name, { isDir: item.isDir })}
        {@const thumbId = thumbKey(item)}
        <div
          class="file-card"
          data-entry-name={item.name}
          data-fh-component="file-row"
          class:selected={isSelected(item)}
          class:hidden-entry={item.hidden}
          class:drag-source={isDragSource(item)}
          class:drop-target={isDropTarget(item)}
          class:drop-invalid={isDropTarget(item) && !dropValid}
          class:marquee-selected={marqueeKeys.includes(item.key)}
          role="button"
          tabindex="0"
          draggable={dragEnabled}
          onclick={(event) => onSelect(event, item)}
          ondblclick={() => onOpen(item)}
          oncontextmenu={(event) => onContextMenu(event, item)}
          ondragstart={(event) => dragEnabled && onDragStart(event, item)}
          ondragend={onDragEnd}
          ondragover={(event) => onDragOver(event, item)}
          ondragleave={(event) => onDragLeave(event, item)}
          ondrop={(event) => item.isDir && onDrop(event, item)}
          onkeydown={(event) => handleCardKeydown(event, item)}
        >
          <input
            class="card-check"
            type="checkbox"
            aria-label={t($language, '选择 {name}', { name: item.name })}
            checked={isSelected(item)}
            onclick={(event) => event.stopPropagation()}
            onchange={() => onToggle(item)}
          />
          <button
            type="button"
            class="card-menu"
            aria-label={t($language, '更多操作')}
            title={t($language, '更多操作')}
            onclick={(event) => onMenu(event, item)}
          >
            <Icon name="more" size={16} />
          </button>
          <div class="card-icon">
            <FileTypeIcon name={item.name} isDir={item.isDir} size={40} />
            {#if thumbnailsEnabled && showThumbnails && !item.isDir && item.hasPreview && !thumbFailures[thumbId]}
              <img
                class="thumb-image"
                src={thumbUrl(
                  item.rootId,
                  item.path,
                  320,
                  thumbVersions[thumbId] ?? 0,
                  !realtime,
                )}
                alt=""
                loading="lazy"
                decoding="async"
                fetchpriority="low"
                onerror={(event) => onThumbError(event, item)}
              />
            {/if}
            {#if item.panorama}
              <span
                class="pano-badge"
                aria-label={t($language, '360° 全景')}
                title={t($language, '360° 全景')}>360°</span
              >
            {/if}
          </div>
          <span class="card-name">
            {#if item.sourceKind === 'remote' && item.sourceLabel}
              <span
                class="root-mark"
                role="img"
                aria-label={item.sourceLabel}
                title={item.sourceLabel}
              >
                <Icon name="globe" size={12} />
              </span>
            {/if}
            {#if item.isSymlink && !remoteRoot}
              <span
                class="symlink-mark"
                class:bad={item.symlinkState !== 'ok'}
                title={symlinkTitle(item)}
              >
                <Icon name={item.symlinkState === 'ok' ? 'link' : 'unlink'} size={14} />
              </span>
            {:else if !item.isDir && !item.isSymlink && (item.hardlinkCount ?? 1) > 1}
              <span
                class="symlink-mark"
                title={`${t($language, '硬链接')} · ${item.hardlinkCount} ${t(
                  $language,
                  '个链接',
                )}`}
              >
                <Icon name="link" size={14} />
              </span>
            {/if}
            {#if item.readable === false}
              <span class="perm-badge">{t($language, '无权限')}</span>
            {:else if item.writable === false}
              <span
                class="perm-badge perm-badge--icon"
                role="img"
                aria-label={readOnlyTitle()}
                title={readOnlyTitle()}
              >
                <Icon name="lock" size={11} />
              </span>
            {/if}
            {#if item.shared}
              <span class="shared-mark" title={t($language, '已共享给远程实例')}
                ><Icon name="share" size={14} /></span
              >
            {/if}
            <span class="name-stem">{parts.stem}</span><span class="name-ext">{parts.ext}</span>
          </span>
          {#if showPath && item.pathLabel}
            <span class="browser-path" title={item.pathLabel}>{item.pathLabel}</span>
          {/if}
          <span class="card-meta">
            <span title={absoluteDate(item.modified)}
              ><span class:size-stale={sizeStale(item)} title={sizeTitle(item)}
                >{sizeLabel(item)}</span
              >
              · {relativeDate(item.modified)}</span
            >
          </span>
        </div>
      {/each}
    </div>
  </div>
{:else}
  <div class="browser">
    <div
      class="tile-grid"
      bind:this={grid}
      style={`--virtual-pad-top:${virtualPadTop}px;--virtual-pad-bottom:${virtualPadBottom}px`}
    >
      {#each items as item (item.key)}
        {@const parts = splitFileName(item.name, { isDir: item.isDir })}
        {@const thumbId = thumbKey(item)}
        <div
          class="file-tile"
          data-entry-name={item.name}
          data-fh-component="file-row"
          class:selected={isSelected(item)}
          class:hidden-entry={item.hidden}
          class:drag-source={isDragSource(item)}
          class:drop-target={isDropTarget(item)}
          class:drop-invalid={isDropTarget(item) && !dropValid}
          class:marquee-selected={marqueeKeys.includes(item.key)}
          role="button"
          tabindex="0"
          draggable={dragEnabled}
          onclick={(event) => onSelect(event, item)}
          ondblclick={() => onOpen(item)}
          oncontextmenu={(event) => onContextMenu(event, item)}
          ondragstart={(event) => dragEnabled && onDragStart(event, item)}
          ondragend={onDragEnd}
          ondragover={(event) => onDragOver(event, item)}
          ondragleave={(event) => onDragLeave(event, item)}
          ondrop={(event) => item.isDir && onDrop(event, item)}
          onkeydown={(event) => handleCardKeydown(event, item)}
        >
          <input
            class="card-check"
            type="checkbox"
            aria-label={t($language, '选择 {name}', { name: item.name })}
            checked={isSelected(item)}
            onclick={(event) => event.stopPropagation()}
            onchange={() => onToggle(item)}
          />
          <button
            type="button"
            class="card-menu"
            aria-label={t($language, '更多操作')}
            title={t($language, '更多操作')}
            onclick={(event) => onMenu(event, item)}
          >
            <Icon name="more" size={16} />
          </button>
          <div class="tile-icon">
            <FileTypeIcon name={item.name} isDir={item.isDir} size={34} />
            {#if thumbnailsEnabled && showThumbnails && !item.isDir && item.hasPreview && !thumbFailures[thumbId]}
              <img
                class="thumb-image"
                src={thumbUrl(
                  item.rootId,
                  item.path,
                  320,
                  thumbVersions[thumbId] ?? 0,
                  !realtime,
                )}
                alt=""
                loading="lazy"
                decoding="async"
                fetchpriority="low"
                onerror={(event) => onThumbError(event, item)}
              />
            {/if}
            {#if item.panorama}
              <span
                class="pano-badge"
                aria-label={t($language, '360° 全景')}
                title={t($language, '360° 全景')}>360°</span
              >
            {/if}
          </div>
          <span class="tile-info">
            <span class="tile-name">
              {#if item.sourceKind === 'remote' && item.sourceLabel}
                <span
                  class="root-mark"
                  role="img"
                  aria-label={item.sourceLabel}
                  title={item.sourceLabel}
                >
                  <Icon name="globe" size={12} />
                </span>
              {/if}
              {#if item.isSymlink && !remoteRoot}
                <span
                  class="symlink-mark"
                  class:bad={item.symlinkState !== 'ok'}
                  title={symlinkTitle(item)}
                >
                  <Icon name={item.symlinkState === 'ok' ? 'link' : 'unlink'} size={14} />
                </span>
              {:else if !item.isDir && !item.isSymlink && (item.hardlinkCount ?? 1) > 1}
                <span
                  class="symlink-mark"
                  title={`${t($language, '硬链接')} · ${item.hardlinkCount} ${t(
                    $language,
                    '个链接',
                  )}`}
                >
                  <Icon name="link" size={14} />
                </span>
              {/if}
              {#if item.readable === false}
                <span class="perm-badge">{t($language, '无权限')}</span>
              {:else if item.writable === false}
                <span
                  class="perm-badge perm-badge--icon"
                  role="img"
                  aria-label={readOnlyTitle()}
                  title={readOnlyTitle()}
                >
                  <Icon name="lock" size={11} />
                </span>
              {/if}
              {#if item.shared}
                <span class="shared-mark" title={t($language, '已共享给远程实例')}
                  ><Icon name="share" size={14} /></span
                >
              {/if}
              <span class="name-stem">{parts.stem}</span><span class="name-ext">{parts.ext}</span>
            </span>
            {#if showPath && item.pathLabel}
              <span class="browser-path" title={item.pathLabel}>{item.pathLabel}</span>
            {/if}
            <span class="tile-meta">
              <span title={absoluteDate(item.modified)}
                ><span class:size-stale={sizeStale(item)} title={sizeTitle(item)}
                  >{sizeLabel(item)}</span
                >
                · {relativeDate(item.modified)}</span
              >
            </span>
          </span>
        </div>
      {/each}
    </div>
  </div>
{/if}
