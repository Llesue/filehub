<script lang="ts">
  let {
    checked,
    onchange,
    disabled = false,
    label = '',
  }: {
    checked: boolean;
    onchange: (checked: boolean) => void;
    disabled?: boolean;
    label?: string;
  } = $props();
</script>

<input
  class="ui-checkbox"
  data-fh-component="checkbox"
  data-state={checked ? 'on' : 'off'}
  type="checkbox"
  checked={checked}
  {disabled}
  aria-label={label || undefined}
  title={label || undefined}
  onchange={(event) => onchange(event.currentTarget.checked)}
/>
