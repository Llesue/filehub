import { describe, expect, it } from 'vitest';
import {
  editorModalMetrics,
  estimatePlainTextHeight,
  shouldAutoDockPlainText,
} from './editorAutoDock';

describe('editor auto dock', () => {
  it('computes modal content metrics from the viewport', () => {
    expect(editorModalMetrics({ width: 1280, height: 800 })).toEqual({
      panelWidth: 900,
      contentWidth: 840,
      contentHeight: 536,
    });
    expect(editorModalMetrics({ width: 960, height: 1000 })).toEqual({
      panelWidth: 900,
      contentWidth: 840,
      contentHeight: 616,
    });
    expect(editorModalMetrics({ width: 920, height: 600 }).panelWidth).toBe(872);
  });

  it('keeps short files in the modal and auto-docks long files on desktop', () => {
    const short = Array.from({ length: 8 }, (_, index) => `line ${index}`).join('\n');
    const long = Array.from({ length: 40 }, (_, index) => `line ${index}`).join('\n');
    const viewport = { width: 1280, height: 800 };
    expect(shouldAutoDockPlainText(short, viewport)).toBe(false);
    expect(shouldAutoDockPlainText(long, viewport)).toBe(true);
  });

  it('accounts for wrapped long lines and wide characters', () => {
    const viewport = { width: 1280, height: 800 };
    const oneLine = 'a'.repeat(840 * 25);
    expect(estimatePlainTextHeight(oneLine, 840)).toBeGreaterThan(536);
    expect(shouldAutoDockPlainText(oneLine, viewport)).toBe(true);
    const chinese = '中文内容'.repeat(400);
    expect(shouldAutoDockPlainText(chinese, viewport)).toBe(true);
  });

  it('never auto-docks on narrow screens', () => {
    const long = Array.from({ length: 200 }, (_, index) => `line ${index}`).join('\n');
    expect(shouldAutoDockPlainText(long, { width: 900, height: 800 })).toBe(false);
    expect(shouldAutoDockPlainText(long, { width: 640, height: 800 })).toBe(false);
  });
});
