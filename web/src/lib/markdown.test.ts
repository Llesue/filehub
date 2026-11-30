import { describe, expect, it } from 'vitest';
import { resolveMarkdownImage } from './markdown';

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

  it('encodes spaces and Chinese names', () => {
    expect(resolveMarkdownImage('截图 1.png', 3, 'readme.md')).toBe(
      '/api/v1/download?root=3&path=%E6%88%AA%E5%9B%BE%201.png&inline=true',
    );
  });

  it('leaves absolute URLs and data URIs alone', () => {
    expect(resolveMarkdownImage('https://example.com/a.png', 3, 'readme.md')).toBeNull();
    expect(resolveMarkdownImage('data:image/png;base64,abc', 3, 'readme.md')).toBeNull();
    expect(resolveMarkdownImage('/api/v1/download?root=3&path=a.png', 3, 'readme.md')).toBeNull();
    expect(resolveMarkdownImage('#anchor', 3, 'readme.md')).toBeNull();
  });

  it('rejects paths that escape the root', () => {
    expect(resolveMarkdownImage('../../etc/passwd', 3, 'docs/readme.md')).toBeNull();
    expect(resolveMarkdownImage('..', 3, 'readme.md')).toBeNull();
  });
});
