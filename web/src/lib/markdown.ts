import {
  Marked,
  type RendererThis,
  type TokenizerAndRendererExtension,
  type TokenizerThis,
  type Tokens,
} from 'marked';

/**
 * Resolve a relative Markdown path to a FileHub download URL.
 *
 * `marked` percent-encodes URLs before they reach us, so the path is decoded
 * exactly once before resolving. `..` segments never escape the root: extra
 * parents at the root are ignored instead of rejecting the whole image.
 *
 * Returns null for absolute URLs, data/blob URLs, anchors and paths that
 * resolve to the root itself. The caller keeps the original src in those cases.
 */
export interface MarkdownTarget {
  rootId: number;
  /** Decoded path relative to the root, normalized with `/`. */
  path: string;
  /** Inline download URL for the resolved target. */
  url: string;
  /** Original fragment including `#`, or an empty string. */
  hash: string;
  /** The source ended with `/` or `\`, hinting that it is a directory. */
  directoryHint: boolean;
}

export function resolveMarkdownTarget(
  src: string,
  rootId: number,
  markdownPath: string,
): MarkdownTarget | null {
  const value = src.trim();
  if (!value || value.startsWith('#') || value.startsWith('/')) return null;
  if (/^[a-z][a-z0-9+.-]*:/i.test(value) || value.startsWith('//')) return null;

  const [beforeHash, ...hashRest] = value.split('#');
  const hash = hashRest.length > 0 ? `#${hashRest.join('#')}` : '';
  const rawPath = (beforeHash ?? '').split('?', 1)[0] ?? '';
  if (!rawPath) return null;

  const directoryHint = /[\\/]$/.test(rawPath);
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

  const path = resolved.join('/');
  const encoded = resolved.map((part) => encodeURIComponent(part)).join('/');
  return {
    rootId,
    path,
    url: `/api/v1/download?root=${rootId}&path=${encoded}&inline=true`,
    hash,
    directoryHint,
  };
}

export function resolveMarkdownImage(
  src: string,
  rootId: number,
  markdownPath: string,
): string | null {
  return resolveMarkdownTarget(src, rootId, markdownPath)?.url ?? null;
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

function escapeHtml(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function inlineDelimiter(
  name: string,
  delimiter: string,
  tag: string,
  options: { rejectDouble?: boolean } = {},
): TokenizerAndRendererExtension {
  return {
    name,
    level: 'inline',
    start(this: TokenizerThis, src: string): number | undefined {
      const index = src.indexOf(delimiter);
      return index < 0 ? undefined : index;
    },
    tokenizer(this: TokenizerThis, src: string): Tokens.Generic | undefined {
      if (options.rejectDouble && src.startsWith(delimiter.repeat(2))) return undefined;
      const escaped = delimiter.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const match = new RegExp(`^${escaped}([^\\n]+?)${escaped}`).exec(src);
      if (!match || !match[1]?.trim()) return undefined;
      const text = match[1];
      return {
        type: name,
        raw: match[0],
        text,
        tokens: this.lexer.inlineTokens(text),
      };
    },
    renderer(this: RendererThis, token: Tokens.Generic): string {
      return `<${tag}>${this.parser.parseInline(token.tokens ?? [])}</${tag}>`;
    },
  };
}

function calloutExtension(): TokenizerAndRendererExtension {
  return {
    name: 'callout',
    level: 'block',
    start(this: TokenizerThis, src: string): number | undefined {
      const match =
        /(?:^|\n) {0,3}(> ?\[!(?:NOTE|TIP|IMPORTANT|WARNING|CAUTION|DANGER)\])/i.exec(src);
      if (!match) return undefined;
      return match.index + match[0].indexOf('>');
    },
    tokenizer(this: TokenizerThis, src: string): Tokens.Generic | undefined {
      const lines = src.split('\n');
      const first = lines[0] ?? '';
      const head =
        /^ {0,3}> ?\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION|DANGER)\][ \t]*(.*)$/i.exec(first);
      if (!head) return undefined;
      const type = (head[1] ?? 'note').toLowerCase();
      const title = (head[2] ?? '').trim();
      const bodyLines: string[] = [];
      let endLine = 1;
      for (; endLine < lines.length; endLine += 1) {
        const line = lines[endLine] ?? '';
        if (!/^ {0,3}>/.test(line)) break;
        bodyLines.push(line.replace(/^ {0,3}> ?/, ''));
      }
      const raw =
        lines.slice(0, endLine).join('\n') + (endLine < lines.length ? '\n' : '');
      const body = bodyLines.join('\n');
      const tokens = this.lexer.blockTokens(body, []);
      return {
        type: 'callout',
        raw,
        calloutType: type,
        title,
        tokens,
      };
    },
    renderer(this: RendererThis, token: Tokens.Generic): string {
      const type = String(token.calloutType ?? 'note');
      const rawTitle = typeof token.title === 'string' ? token.title : '';
      const title = rawTitle ? escapeHtml(rawTitle) : '';
      const tokens = Array.isArray(token.tokens) ? token.tokens : [];
      const body = this.parser.parse(tokens);
      return `<div class="callout callout-${type}" data-callout="${type}"><div class="callout-title">${title}</div><div class="callout-body">${body}</div></div>\n`;
    },
  };
}

const markdown = new Marked({
  gfm: true,
  breaks: false,
  extensions: [
    calloutExtension(),
    inlineDelimiter('highlight', '==', 'mark'),
    inlineDelimiter('insert', '++', 'ins'),
    inlineDelimiter('superscript', '^', 'sup'),
    inlineDelimiter('subscript', '~', 'sub', { rejectDouble: true }),
  ],
});

export function renderMarkdown(source: string): string {
  return String(markdown.parse(source));
}

export interface MarkdownHeading {
  id: string;
  text: string;
  level: number;
  line: number;
}

export function slugifyHeading(text: string, used: Set<string>): string {
  const base =
    text
      .toLowerCase()
      .replace(/[^\p{L}\p{N}\s-]/gu, '')
      .trim()
      .replace(/\s+/g, '-')
      .replace(/-+/g, '-') || 'section';
  let id = base;
  let suffix = 2;
  while (used.has(id)) {
    id = `${base}-${suffix}`;
    suffix += 1;
  }
  used.add(id);
  return id;
}

function stripInlineMarkdown(text: string): string {
  return text
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/`([^`]*)`/g, '$1')
    .replace(/(\*\*|__)(.*?)\1/g, '$2')
    .replace(/(\*|_)(.*?)\1/g, '$2')
    .replace(/~~(.*?)~~/g, '$1')
    .replace(/==(.*?)==/g, '$1')
    .replace(/\+\+(.*?)\+\+/g, '$1')
    .replace(/\^([^^]+)\^/g, '$1')
    .replace(/(^|[^~])~([^~]+)~(?=$|[^~])/g, '$1$2')
    .replace(/<[^>]+>/g, '')
    .trim();
}

export function extractMarkdownOutline(source: string): MarkdownHeading[] {
  const headings: MarkdownHeading[] = [];
  const used = new Set<string>();
  let fence: string | null = null;
  for (const [index, rawLine] of source.split('\n').entries()) {
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    const fenceMatch = /^ {0,3}(`{3,}|~{3,})/.exec(line);
    if (fenceMatch) {
      const marker = fenceMatch[1]?.slice(0, 1) ?? '`';
      if (fence === null) {
        fence = marker;
        continue;
      }
      if (fence === marker) {
        fence = null;
        continue;
      }
    }
    if (fence !== null) continue;
    const match = /^ {0,3}(#{1,6})(?:[ \t]+(.*?))?[ \t]*$/.exec(line);
    if (!match) continue;
    const level = match[1]?.length ?? 1;
    const rawText = (match[2] ?? '').replace(/[ \t]+#+[ \t]*$/, '');
    const text = stripInlineMarkdown(rawText);
    if (!text) continue;
    headings.push({
      id: slugifyHeading(text, used),
      text,
      level,
      line: index,
    });
  }
  return headings;
}

export function assignHeadingIds(root: ParentNode): void {
  const used = new Set<string>();
  for (const heading of root.querySelectorAll('h1,h2,h3,h4,h5,h6')) {
    const text = heading.textContent?.trim() ?? '';
    heading.id = slugifyHeading(text, used);
  }
}

export function toggleMarkdownTaskItem(source: string, index: number): string | null {
  const lines = source.split('\n');
  let count = 0;
  let fence: string | null = null;
  for (let lineIndex = 0; lineIndex < lines.length; lineIndex += 1) {
    const rawLine = lines[lineIndex] ?? '';
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    const fenceMatch = /^ {0,3}(`{3,}|~{3,})/.exec(line);
    if (fenceMatch) {
      const marker = fenceMatch[1]?.slice(0, 1) ?? '`';
      if (fence === null) fence = marker;
      else if (fence === marker) fence = null;
      continue;
    }
    if (fence !== null) continue;
    const match = /^((?:[ \t]*>[ \t]?)*[ \t]*(?:[-+*]|\d+[.)])[ \t]+\[)([ xX])(\])(.*)$/.exec(line);
    if (!match) continue;
    if (count === index) {
      const next = match[2] === ' ' ? 'x' : ' ';
      const suffix = rawLine.endsWith('\r') ? '\r' : '';
      lines[lineIndex] = `${match[1]}${next}${match[3]}${match[4]}${suffix}`;
      return lines.join('\n');
    }
    count += 1;
  }
  return null;
}
