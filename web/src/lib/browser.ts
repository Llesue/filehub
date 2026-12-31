export type BrowserView = 'list' | 'thumb' | 'tile';

/**
 * Display model shared by the directory browser and search results.
 *
 * `key` is stable within the current result set: the file name inside one
 * directory, or `rootId:path` for search results. The component never
 * resolves paths or permissions itself; callers provide display-ready flags
 * and callbacks.
 */
export interface BrowserItem {
  key: string;
  rootId: number;
  path: string;
  name: string;
  isDir: boolean;
  size: number;
  modified: number;
  mimeType?: string | null;
  hasPreview: boolean;
  panorama?: boolean;
  hidden?: boolean;
  isSymlink?: boolean;
  symlinkState?: 'ok' | 'broken' | 'denied';
  symlinkTarget?: string | null;
  hardlinkCount?: number;
  readable?: boolean;
  writable?: boolean;
  canDelete?: boolean;
  shared?: boolean;
  isAudio?: boolean;
  /** Small secondary path line; only rendered when showPath is true. */
  pathLabel?: string;
  /** Root alias or "远程" marker; only rendered when showSource is true. */
  sourceLabel?: string;
  sourceKind?: 'local' | 'remote';
  degradedQuery?: boolean;
  /** Search relevance bucket, 0..3. */
  rank?: number;
}
