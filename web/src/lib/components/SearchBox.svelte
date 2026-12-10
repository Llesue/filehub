<script lang="ts">
  import Icon from './Icon.svelte';
  import { language, t } from '../i18n';

  let {
    query = $bindable(''),
    input = $bindable(null),
    disabled = false,
    onsubmit,
    oninput,
  }: {
    query?: string;
    input?: HTMLInputElement | null;
    disabled?: boolean;
    onsubmit: () => void;
    oninput: () => void;
  } = $props();
</script>

<form
  class="search"
  onsubmit={(event) => {
    event.preventDefault();
    onsubmit();
  }}
>
  <button type="submit" class="search-submit" aria-label={t($language, '搜索')}>
    <Icon name="search" size={18} />
  </button>
  <input
    bind:this={input}
    bind:value={query}
    aria-label={t($language, '搜索文件或目录')}
    placeholder={t($language, '搜索文件或目录')}
    {disabled}
    {oninput}
  />
</form>

<style>
  .search {
    display: flex;
    flex: 1;
    align-items: center;
    gap: 8px;
    max-width: 640px;
    height: 40px;
    padding: 0 12px;
    border-radius: var(--radius-pill);
    background: var(--surface-2);
    color: var(--text-2);
  }

  .search-submit {
    display: grid;
    flex: 0 0 auto;
    padding: 0;
    border: 0;
    background: transparent;
    color: inherit;
    place-items: center;
  }

  .search:focus-within {
    background: var(--surface);
    box-shadow: 0 0 0 2px var(--accent-soft);
  }

  .search input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: 0;
    background: transparent;
  }

  .search input::placeholder {
    color: var(--text-2);
    opacity: 0.8;
  }

  @media (max-width: 900px) {
    .search {
      max-width: none;
    }
  }

  @media (max-width: 520px) {
    .search {
      min-width: 0;
      padding: 0 10px;
    }
  }
</style>
