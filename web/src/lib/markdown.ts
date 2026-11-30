/**
 * Resolve a relative Markdown image path to a FileHub download URL.
 *
 * Returns null for absolute URLs, data/blob URLs, anchors and paths that
 * escape the current root. The caller keeps the original src in those cases.
 */
export function resolveMarkdownImage(
  src: string,
  rootId: number,
  markdownPath: string,
): string | null {
  const value = src.trim();
  if (!value || value.startsWith('#') || value.startsWith('/')) return null;
  if (/^[a-z][a-z0-9+.-]*:/i.test(value) || value.startsWith('//')) return null;

  const rawPath = value.split(/[?#]/, 1)[0] ?? '';
  if (!rawPath) return null;

  const base = markdownPath.includes('/')
    ? markdownPath.slice(0, markdownPath.lastIndexOf('/'))
    : '';
  const parts = [...base.split('/').filter(Boolean), ...rawPath.split('/').filter(Boolean)];
  const resolved: string[] = [];
  for (const part of parts) {
    if (part === '.') continue;
    if (part === '..') {
      if (resolved.length === 0) return null;
      resolved.pop();
      continue;
    }
    resolved.push(part);
  }
  if (resolved.length === 0) return null;

  const path = resolved.map((part) => encodeURIComponent(part)).join('/');
  return `/api/v1/download?root=${rootId}&path=${path}&inline=true`;
}
