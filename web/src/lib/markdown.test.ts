import { marked } from 'marked';
import { describe, expect, it } from 'vitest';
import {
  extractMarkdownOutline,
  renderMarkdown,
  resolveMarkdownImage,
  resolveMarkdownTarget,
  slugifyHeading,
  toggleMarkdownTaskItem,
} from './markdown';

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


describe('resolveMarkdownTarget', () => {
  it('resolves local links relative to the markdown file and keeps fragments', () => {
    expect(resolveMarkdownTarget('guide/intro.md#start', 3, 'docs/readme.md')).toEqual({
      rootId: 3,
      path: 'docs/guide/intro.md',
      url: '/api/v1/download?root=3&path=docs/guide/intro.md&inline=true',
      hash: '#start',
      directoryHint: false,
    });
    expect(resolveMarkdownTarget('../assets/', 3, 'docs/readme.md')).toMatchObject({
      path: 'assets',
      directoryHint: true,
    });
    expect(resolveMarkdownTarget('sub%20dir/', 3, 'readme.md')).toMatchObject({
      path: 'sub dir',
      directoryHint: true,
    });
  });

  it('ignores external, absolute and rootless targets', () => {
    expect(resolveMarkdownTarget('https://example.com/a', 3, 'docs/readme.md')).toBeNull();
    expect(resolveMarkdownTarget('mailto:a@example.com', 3, 'docs/readme.md')).toBeNull();
    expect(resolveMarkdownTarget('/absolute/path', 3, 'docs/readme.md')).toBeNull();
    expect(resolveMarkdownTarget('#section', 3, 'docs/readme.md')).toBeNull();
    expect(resolveMarkdownTarget('..', 3, 'readme.md')).toBeNull();
  });
});

describe('renderMarkdown extensions', () => {
  it('renders callouts with type and optional custom title', () => {
    const html = renderMarkdown('> [!NOTE]\n> hello\n> world\n\n> [!TIP] 自定义标题\n> body');
    expect(html).toContain('class="callout callout-note"');
    expect(html).toContain('data-callout="note"');
    expect(html).toContain('hello');
    expect(html).toContain('world');
    expect(html).toContain('class="callout callout-tip"');
    expect(html).toContain('自定义标题');
    expect(html).toContain('body');
  });

  it('renders highlight, insert, superscript and subscript without breaking strikethrough', () => {
    const html = renderMarkdown('==hi== ++add++ ^up^ ~down~ ~~gone~~');
    expect(html).toContain('<mark>hi</mark>');
    expect(html).toContain('<ins>add</ins>');
    expect(html).toContain('<sup>up</sup>');
    expect(html).toContain('<sub>down</sub>');
    expect(html).toContain('<del>gone</del>');
  });

  it('renders fenced code blocks and task lists', () => {
    const html = renderMarkdown('```ts\nconst a = 1;\n```\n\n- [ ] todo\n- [x] done');
    expect(html).toContain('<code class="language-ts">');
    expect(html).toContain('type="checkbox"');
  });
});

describe('markdown outline', () => {
  it('extracts levels, source lines and unique ids', () => {
    const source = [
      '# 开始',
      '',
      '## Setup',
      '### **Bold** heading',
      '```md',
      '# not a heading',
      '```',
      '## Setup',
    ].join('\n');
    expect(extractMarkdownOutline(source)).toEqual([
      { id: '开始', text: '开始', level: 1, line: 0 },
      { id: 'setup', text: 'Setup', level: 2, line: 2 },
      { id: 'bold-heading', text: 'Bold heading', level: 3, line: 3 },
      { id: 'setup-2', text: 'Setup', level: 2, line: 7 },
    ]);
  });

  it('strips extended inline syntax from heading text', () => {
    const source = '## ==高亮== ++插++ ^上^ ~下~ `code`';
    expect(extractMarkdownOutline(source)).toEqual([
      { id: '高亮-插-上-下-code', text: '高亮 插 上 下 code', level: 2, line: 0 },
    ]);
  });

  it('handles CRLF headings and slug collisions', () => {
    expect(extractMarkdownOutline('# A\r\n## A\r\n')).toHaveLength(2);
    const used = new Set<string>();
    expect(slugifyHeading('Hello, World!', used)).toBe('hello-world');
    expect(slugifyHeading('Hello, World!', used)).toBe('hello-world-2');
  });
});

describe('toggleMarkdownTaskItem', () => {
  it('toggles by rendered checkbox order and preserves other lines', () => {
    const source = '- [ ] one\n- [x] two\n- [ ] three';
    expect(toggleMarkdownTaskItem(source, 0)).toBe('- [x] one\n- [x] two\n- [ ] three');
    expect(toggleMarkdownTaskItem(source, 1)).toBe('- [ ] one\n- [ ] two\n- [ ] three');
    expect(toggleMarkdownTaskItem(source, 2)).toBe('- [ ] one\n- [x] two\n- [x] three');
  });

  it('skips task-like lines in fenced code and supports blockquote tasks and CRLF', () => {
    const source = '```md\n- [ ] code\n```\n> - [ ] quote\n1. [X] done';
    expect(toggleMarkdownTaskItem(source, 0)).toBe(
      '```md\n- [ ] code\n```\n> - [x] quote\n1. [X] done',
    );
    expect(toggleMarkdownTaskItem(source, 1)).toBe(
      '```md\n- [ ] code\n```\n> - [ ] quote\n1. [ ] done',
    );
    expect(toggleMarkdownTaskItem('- [ ] a\r\n- [ ] b', 0)).toBe('- [x] a\r\n- [ ] b');
  });

  it('returns null when the checkbox index does not exist', () => {
    expect(toggleMarkdownTaskItem('- [ ] one', 3)).toBeNull();
    expect(toggleMarkdownTaskItem('plain', 0)).toBeNull();
  });
});
