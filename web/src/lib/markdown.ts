/**
 * Resolve a relative Markdown image path to a FileHub download URL.
 *
 * `marked` percent-encodes URLs before they reach us, so the path is decoded
 * exactly once before resolving. `..` segments never escape the root: extra
 * parents at the root are ignored instead of rejecting the whole image.
 *
 * Returns null for absolute URLs, data/blob URLs, anchors and paths that
 * resolve to the root itself. The caller keeps the original src in those cases.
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

  const decodedPath = decodePath(rawPath);
  const base = markdownPath.includes('/')
    ? markdownPath.slice(0, markdownPath.lastIndexOf('/'))
    : '';
  const parts = [...base.split('/'), ...decodedPath.split('/')];
  const resolved: string[] = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') {
      // Clamp at the root; `pop` on an empty array is a no-op.
      resolved.pop();
      continue;
    }
    resolved.push(part);
  }
  if (resolved.length === 0) return null;

  const path = resolved.map((part) => encodeURIComponent(part)).join('/');
  return `/api/v1/download?root=${rootId}&path=${path}&inline=true`;
}

function decodePath(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    // A literal '%' is legal in a filename even though it is not a valid
    // escape. Keep the original text so the segment is encoded again below.
    return value;
  }
}
