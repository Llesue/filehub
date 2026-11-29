<script lang="ts">
  import Icon from './Icon.svelte';

  let {
    expanded,
    label,
    controls,
    onToggle,
  }: {
    expanded: boolean;
    label: string;
    controls?: string;
    onToggle: () => void;
  } = $props();
</script>

<button
  type="button"
  class="collapse-toggle"
  aria-expanded={expanded}
  aria-label={label}
  aria-controls={controls}
  title={label}
  onclick={onToggle}
>
  <span class="collapse-icon" class:open={expanded}><Icon name="chevrons-down" size={16} /></span>
</button>

<style>
  .collapse-toggle {
    display: grid;
    width: 32px;
    height: 32px;
    flex: 0 0 auto;
    padding: 0;
    place-items: center;
    border: 0;
    border-radius: 50%;
    background: transparent;
    color: var(--text-2);
    cursor: pointer;
  }

  .collapse-toggle:hover,
  .collapse-toggle:focus-visible {
    background: var(--hover);
    color: var(--text);
  }

  .collapse-icon {
    display: grid;
    transition: transform var(--motion-base) var(--ease);
  }

  .collapse-icon.open {
    transform: rotate(180deg);
  }

  @media (prefers-reduced-motion: reduce) {
    .collapse-icon {
      transition: none;
    }
  }
</style>
