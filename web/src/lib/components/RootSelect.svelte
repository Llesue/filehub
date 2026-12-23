<script lang="ts">
  import { type RemoteMount, type Root } from '../api';
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import RootBadge from './RootBadge.svelte';

  let {
    roots,
    rootId,
    mounts,
    label,
    showLabel = true,
    rootName,
    onchange,
  }: {
    roots: Root[];
    rootId: number;
    mounts?: Record<number, RemoteMount>;
    label?: string;
    showLabel?: boolean;
    rootName?: (root: Root) => string;
    onchange: (rootId: number) => void;
  } = $props();

  const id = $props.id();
  let open = $state(false);
  let active = $state(0);
  let container = $state<HTMLDivElement | null>(null);
  let trigger = $state<HTMLButtonElement | null>(null);

  const selected = $derived(roots.find((root) => root.id === rootId) ?? roots[0] ?? null);
  const selectedLabel = $derived(
    selected ? (rootName?.(selected) ?? selected.alias) : '',
  );
  const listId = `${id}-listbox`;

  function optionId(index: number): string {
    return `${id}-option-${roots[index]?.id ?? index}`;
  }

  function openMenu(): void {
    if (roots.length === 0) return;
    const index = roots.findIndex((root) => root.id === rootId);
    active = index >= 0 ? index : 0;
    open = true;
    requestAnimationFrame(scrollActive);
  }

  function closeMenu(focus = false): void {
    open = false;
    if (focus) trigger?.focus();
  }

  function move(delta: number): void {
    if (roots.length === 0) return;
    active = (active + delta + roots.length) % roots.length;
    scrollActive();
  }

  function scrollActive(): void {
    document.getElementById(optionId(active))?.scrollIntoView({ block: 'nearest' });
  }

  function choose(root: Root | undefined): void {
    if (!root) return;
    closeMenu(true);
    if (root.id !== rootId) onchange(root.id);
  }

  function onTriggerKeydown(event: KeyboardEvent): void {
    if (!open) {
      if (
        event.key === 'ArrowDown' ||
        event.key === 'ArrowUp' ||
        event.key === 'Enter' ||
        event.key === ' '
      ) {
        event.preventDefault();
        openMenu();
      }
      return;
    }
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        move(1);
        break;
      case 'ArrowUp':
        event.preventDefault();
        move(-1);
        break;
      case 'Home':
        event.preventDefault();
        active = 0;
        scrollActive();
        break;
      case 'End':
        event.preventDefault();
        active = roots.length - 1;
        scrollActive();
        break;
      case 'Enter':
      case ' ':
        event.preventDefault();
        choose(roots[active]);
        break;
      case 'Escape':
        event.preventDefault();
        event.stopPropagation();
        closeMenu(true);
        break;
      case 'Tab':
        closeMenu();
        break;
      default:
        break;
    }
  }

  $effect(() => {
    if (!open) return;
    const onPointer = (event: PointerEvent) => {
      if (!container || !(event.target instanceof Node)) return;
      if (!container.contains(event.target)) open = false;
    };
    window.addEventListener('pointerdown', onPointer, true);
    return () => window.removeEventListener('pointerdown', onPointer, true);
  });
</script>

<div class="root-select" bind:this={container}>
  {#if showLabel}
    <span class="root-label">{label ?? t($language, '存储目录')}</span>
  {/if}
  <button
    bind:this={trigger}
    type="button"
    role="combobox"
    class="root-trigger"
    aria-haspopup="listbox"
    aria-expanded={open}
    aria-controls={open ? listId : undefined}
    aria-activedescendant={open ? optionId(active) : undefined}
    aria-label={label ?? t($language, '选择存储目录')}
    onclick={() => (open ? closeMenu() : openMenu())}
    onkeydown={onTriggerKeydown}
  >
    {#if selected}
      <RootBadge root={selected} mount={mounts?.[selected.id]} />
    {/if}
    <span class="root-name" title={selectedLabel}>
      {selectedLabel || t($language, '选择目录')}
    </span>
    <span class="chevron" class:open>
      <Icon name="chevron-down" size={16} />
    </span>
  </button>
  {#if open}
    <div class="root-menu" role="listbox" id={listId} aria-label={label ?? t($language, '存储目录')}>
      {#each roots as root, index (root.id)}
        <button
          type="button"
          role="option"
          tabindex="-1"
          id={optionId(index)}
          aria-selected={root.id === rootId}
          class:active={index === active}
          onmouseenter={() => (active = index)}
          onclick={() => choose(root)}
        >
          <RootBadge root={root} mount={mounts?.[root.id]} />
          <span class="root-name">{rootName?.(root) ?? root.alias}</span>
          {#if root.read_only}
            <span class="root-tag">{t($language, '只读')}</span>
          {/if}
        </button>
      {/each}
    </div>
  {/if}
</div>

<style>
  .root-select {
    position: relative;
    display: grid;
    gap: 6px;
    color: var(--text-2);
    font-size: var(--fs-13);
  }

  .root-label {
    line-height: 1.2;
  }

  .root-trigger {
    display: flex;
    width: 100%;
    height: 36px;
    align-items: center;
    gap: 8px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    color: var(--text);
    text-align: left;
  }

  .root-trigger:hover {
    background: var(--hover);
  }

  .root-trigger:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  .root-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .chevron {
    display: flex;
    flex: 0 0 auto;
    color: var(--text-2);
    transition: transform 120ms ease;
  }

  .chevron.open {
    transform: rotate(180deg);
  }

  .root-menu {
    position: absolute;
    top: calc(100% + 4px);
    right: 0;
    left: 0;
    z-index: var(--z-picker);
    display: grid;
    max-height: 280px;
    gap: 2px;
    overflow: auto;
    padding: 4px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
    box-shadow: var(--shadow-2);
  }

  .root-menu button {
    display: flex;
    width: 100%;
    min-height: 36px;
    align-items: center;
    gap: 8px;
    padding: 4px 8px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--text);
    text-align: left;
  }

  .root-menu button.active {
    background: var(--hover);
  }

  .root-menu button[aria-selected='true'] {
    background: var(--accent-soft);
    background: color-mix(in srgb, var(--accent) 16%, transparent);
  }

  .root-tag {
    flex: 0 0 auto;
    padding: 1px 6px;
    border: 1px solid var(--border);
    border-radius: 999px;
    color: var(--text-2);
    font-size: var(--fs-11);
  }
</style>
