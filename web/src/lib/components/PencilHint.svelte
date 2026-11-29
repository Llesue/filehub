<script lang="ts">
  import Icon from './Icon.svelte';

  let { size = 12 }: { size?: number } = $props();
</script>

<span class="pencil-hint"><Icon name="pencil" {size} /></span>
