import { SvelteMap } from 'svelte/reactivity';

/**
 * Last latency measured by an explicit "test link" action, keyed by mount
 * group. Hovering a remote directory only reads this map; it never sends a
 * request on its own.
 */
export const remoteLatency = new SvelteMap<string, number>();
