import { describe, expect, it } from 'vitest';
import { isMarkdownFileName, isTextShareFile, resolveShareRelativeTarget } from './shareText';

describe('share text helpers', () => {
  it('detects text and markdown share files', () => {
    expect(isTextShareFile('notes.md', 'text/markdown')).toBe(true);
    expect(isTextShareFile('config.yaml')).toBe(true);
    expect(isTextShareFile('photo.png', 'image/png')).toBe(false);
    expect(isMarkdownFileName('README.md')).toBe(true);
    expect(isMarkdownFileName('note.txt')).toBe(false);
  });

  it('resolves relative targets inside the shared directory', () => {
    expect(resolveShareRelativeTarget('other.md', 'docs/readme.md')).toEqual({
      path: 'docs/other.md',
      hash: '',
    });
    expect(resolveShareRelativeTarget('../images/a.png#top', 'docs/readme.md')).toEqual({
      path: 'images/a.png',
      hash: '#top',
    });
    expect(resolveShareRelativeTarget('%E4%B8%AD%E6%96%87.txt', 'readme.md')).toEqual({
      path: '中文.txt',
      hash: '',
    });
  });

  it('clamps traversal at the share root and rejects external targets', () => {
    expect(resolveShareRelativeTarget('../../secret.txt', 'docs/readme.md')).toEqual({
      path: 'secret.txt',
      hash: '',
    });
    expect(resolveShareRelativeTarget('https://example.com/a.png', 'readme.md')).toBeNull();
    expect(resolveShareRelativeTarget('/etc/passwd', 'readme.md')).toBeNull();
    expect(resolveShareRelativeTarget('#section', 'readme.md')).toBeNull();
    expect(resolveShareRelativeTarget('../', 'readme.md')).toBeNull();
  });
});
