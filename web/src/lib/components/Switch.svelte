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

<span class="ui-switch" data-fh-component="switch" data-state={checked ? 'on' : 'off'}>
  <input
    type="checkbox"
    role="switch"
    checked={checked}
    {disabled}
    aria-label={label || undefined}
    title={label || undefined}
    onchange={(event) => onchange(event.currentTarget.checked)}
  />
  <span class="ui-switch-track" aria-hidden="true">
    <span class="ui-switch-thumb"></span>
  </span>
</span>
