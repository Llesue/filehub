import { describe, expect, it } from 'vitest';
import { effectiveGrantMode, remoteMountGrantMode } from './remotePermissions';

describe('remote permissions', () => {
  it('keeps a writable grant read-write', () => {
    expect(effectiveGrantMode({ mode: 'rw', root_read_only: false })).toBe('rw');
  });

  it('forces read-only when the grant root is read-only', () => {
    expect(effectiveGrantMode({ mode: 'rw', root_read_only: true })).toBe('ro');
  });

  it('keeps an explicitly read-only grant read-only', () => {
    expect(effectiveGrantMode({ mode: 'ro', root_read_only: false })).toBe('ro');
  });

  it('finds the live upstream mode for a mounted grant', () => {
    const grants = {
      laptop: [
        { mode: 'ro' as const, mounted: true, mount_id: 7 },
        { mode: 'rw' as const, mounted: false, mount_id: null },
      ],
    };
    expect(remoteMountGrantMode(grants, 7)).toBe('ro');
    expect(remoteMountGrantMode(grants, 8)).toBeNull();
  });
});
