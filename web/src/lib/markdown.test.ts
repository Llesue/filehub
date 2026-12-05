import { marked } from 'marked';
import { describe, expect, it } from 'vitest';
import { resolveMarkdownImage } from './markdown';

function imageSrc(markdown: string): string {
  const html = String(marked.parse(markdown));
  const match = /<img src="([^"]+)"/.exec(html);
  if (!match?.[1]) throw new Error(`no image in ${html}`);
  return match[1];
}

describe('resolveMarkdownImage', () => {
  it('resolves a relative path next to the markdown file', () => {
    expect(resolveMarkdownImage('pic/screen.png', 3, 'docs/readme.md')).toBe(
      '/api/v1/download?root=3&path=docs/pic/screen.png&inline=true',
    );
  });

  it('resolves a sibling and parent path', () => {
    expect(resolveMarkdownImage('./shot.png', 3, 'docs/readme.md')).toBe(
      '/api/v1/download?root=3&path=docs/shot.png&inline=true',
    );
    expect(resolveMarkdownImage('../assets/shot.png', 3, 'docs/readme.md')).toBe(
      '/api/v1/download?root=3&path=assets/shot.png&inline=true',
    );
  });

  it('accepts the percent-encoding that marked emits', () => {
    expect(
      resolveMarkdownImage(
        imageSrc('![pic](<../目录/图片 1.png>)'),
        3,
        'readme.md',
      ),
    ).toBe(
      '/api/v1/download?root=3&path=%E7%9B%AE%E5%BD%95/%E5%9B%BE%E7%89%87%201.png&inline=true',
    );
    expect(
      resolveMarkdownImage('../%E7%9B%AE%E5%BD%95/%E5%9B%BE%E7%89%87%201.png', 3, 'readme.md'),
    ).toBe(
      '/api/v1/download?root=3&path=%E7%9B%AE%E5%BD%95/%E5%9B%BE%E7%89%87%201.png&inline=true',
    );
    expect(
      resolveMarkdownImage(imageSrc('![pic](../目录/图片.png)'), 3, 'docs/readme.md'),
    ).toBe(
      '/api/v1/download?root=3&path=%E7%9B%AE%E5%BD%95/%E5%9B%BE%E7%89%87.png&inline=true',
    );
  });

  it('clamps parent traversal at the root', () => {
    expect(resolveMarkdownImage('../../etc/passwd', 3, 'docs/readme.md')).toBe(
      '/api/v1/download?root=3&path=etc/passwd&inline=true',
    );
    expect(resolveMarkdownImage('../../../a.png', 3, 'readme.md')).toBe(
      '/api/v1/download?root=3&path=a.png&inline=true',
    );
    expect(
      resolveMarkdownImage('../%E5%9B%BE%E7%89%87.png', 3, 'readme.md'),
    ).toBe('/api/v1/download?root=3&path=%E5%9B%BE%E7%89%87.png&inline=true');
  });

  it('encodes literal percent signs once', () => {
    expect(resolveMarkdownImage('100%.png', 3, 'readme.md')).toBe(
      '/api/v1/download?root=3&path=100%25.png&inline=true',
    );
  });

  it('leaves absolute URLs and data URIs alone', () => {
    expect(resolveMarkdownImage('https://example.com/a.png', 3, 'readme.md')).toBeNull();
    expect(resolveMarkdownImage('data:image/png;base64,abc', 3, 'readme.md')).toBeNull();
    expect(resolveMarkdownImage('/api/v1/download?root=3&path=a.png', 3, 'readme.md')).toBeNull();
    expect(resolveMarkdownImage('#anchor', 3, 'readme.md')).toBeNull();
  });

  it('rejects paths that resolve to the root itself', () => {
    expect(resolveMarkdownImage('..', 3, 'readme.md')).toBeNull();
    expect(resolveMarkdownImage('../../', 3, 'docs/readme.md')).toBeNull();
  });
});

describe('marked table alignment', () => {
  it('keeps GFM alignment attributes for the preview CSS', () => {
    const html = String(marked.parse('| a | b | c |\n|:---:|:---:|---:|\n| 1 | 2 | 3 |'));
    expect(html).toContain('<th align="center">a</th>');
    expect(html).toContain('<th align="right">c</th>');
  });
});
