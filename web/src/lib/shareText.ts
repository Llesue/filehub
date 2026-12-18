import { classifyFile } from './fileKind';

export interface ShareRelativeTarget {
  path: string;
  hash: string;
}

export function isMarkdownFileName(name: string): boolean {
  return /\.(md|markdown)$/i.test(name);
}

export function isTextShareFile(name: string, mimeType?: string | null): boolean {
  return classifyFile(name, false, mimeType) === 'text';
}

/**
 * Resolve a relative Markdown target inside a shared directory.
 * The result is relative to the share root; parent traversal is clamped so
 * public previews can never escape the shared directory.
 */
export function resolveShareRelativeTarget(
  src: string,
  filePath: string,
): ShareRelativeTarget | null {
  const value = src.trim();
  if (!value || value.startsWith('#') || value.startsWith('/')) return null;
  if (/^[a-z][a-z0-9+.-]*:/i.test(value) || value.startsWith('//')) return null;
  const [beforeHash, ...hashRest] = value.split('#');
  const hash = hashRest.length > 0 ? `#${hashRest.join('#')}` : '';
  const rawPath = (beforeHash ?? '').split('?', 1)[0] ?? '';
  if (!rawPath) return null;
  let decodedPath: string;
  try {
    decodedPath = decodeURIComponent(rawPath);
  } catch {
    decodedPath = rawPath;
  }
  const base = filePath.includes('/') ? filePath.slice(0, filePath.lastIndexOf('/')) : '';
  const parts = [...base.split('/'), ...decodedPath.split('/')];
  const resolved: string[] = [];
  for (const part of parts) {
    if (!part || part === '.') continue;
    if (part === '..') {
      resolved.pop();
      continue;
    }
    resolved.push(part);
  }
  if (resolved.length === 0) return null;
  return { path: resolved.join('/'), hash };
}
