<script lang="ts">
  import { language, t } from '../i18n';
  import Switch from './Switch.svelte';

  let {
    value,
    onChange,
    disabled = false,
    label = '',
  }: {
    value: 'ro' | 'rw';
    onChange: (value: 'ro' | 'rw') => void;
    disabled?: boolean;
    label?: string;
  } = $props();

  let readWrite = $derived(value === 'rw');
</script>

<span class="ui-mode-switch" data-fh-component="mode-switch" data-state={readWrite ? 'rw' : 'ro'}>
  <span class="ui-mode-switch-label"
    >{readWrite ? t($language, '读写') : t($language, '只读')}</span
  >
  <Switch
    checked={readWrite}
    onchange={(checked) => onChange(checked ? 'rw' : 'ro')}
    {disabled}
    label={label || (readWrite ? t($language, '切换为只读') : t($language, '切换为读写'))}
  />
</span>
