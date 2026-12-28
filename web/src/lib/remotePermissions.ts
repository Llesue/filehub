export type ShareMode = 'ro' | 'rw';

export interface GrantModeInfo {
  mode: ShareMode;
  root_read_only?: boolean;
}

/** Effective mode exposed by the server for a share grant. */
export function effectiveGrantMode(grant: GrantModeInfo): ShareMode {
  return grant.mode === 'rw' && !grant.root_read_only ? 'rw' : 'ro';
}

export interface RemoteGrantMode {
  mode: ShareMode;
  mounted: boolean;
  mount_id: number | null;
}

/** Look up the live upstream mode for a mounted remote grant. */
export function remoteMountGrantMode(
  grantsByGroup: Record<string, RemoteGrantMode[]>,
  mountId: number,
): ShareMode | null {
  for (const grants of Object.values(grantsByGroup)) {
    const grant = grants.find((item) => item.mounted && item.mount_id === mountId);
    if (grant) return grant.mode;
  }
  return null;
}
