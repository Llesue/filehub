export interface EditorViewport {
  width: number;
  height: number;
}

export const AUTO_DOCK_MIN_VIEWPORT_WIDTH = 900;
const MODAL_MAX_WIDTH = 900;
const MODAL_OVERLAY_PADDING = 24;
const MODAL_HEADER_HEIGHT = 52;
const MODAL_FOOTER_HEIGHT = 52;
const MODAL_MAX_HEIGHT = 720;
const MODAL_HEIGHT_RATIO = 0.8;
const EDITOR_FONT_SIZE = 14.5;
const EDITOR_LINE_HEIGHT = EDITOR_FONT_SIZE * 1.6;
const EDITOR_VERTICAL_PADDING = 32;
const EDITOR_GUTTER_WIDTH = 60;
const ASCII_ADVANCE = EDITOR_FONT_SIZE * 0.6;
const WIDE_ADVANCE = EDITOR_FONT_SIZE * 1.08;

export interface EditorModalMetrics {
  panelWidth: number;
  contentWidth: number;
  contentHeight: number;
}

export function editorModalMetrics(viewport: EditorViewport): EditorModalMetrics {
  const panelWidth = Math.min(
    MODAL_MAX_WIDTH,
    Math.max(0, viewport.width - MODAL_OVERLAY_PADDING * 2),
  );
  const panelHeight = Math.min(
    Math.max(0, viewport.height) * MODAL_HEIGHT_RATIO,
    MODAL_MAX_HEIGHT,
  );
  return {
    panelWidth,
    contentWidth: Math.max(120, panelWidth - EDITOR_GUTTER_WIDTH),
    contentHeight: Math.max(0, panelHeight - MODAL_HEADER_HEIGHT - MODAL_FOOTER_HEIGHT),
  };
}

function isWideCodePoint(codePoint: number): boolean {
  return (
    (codePoint >= 0x1100 && codePoint <= 0x115f) ||
    (codePoint >= 0x2e80 && codePoint <= 0xa4cf) ||
    (codePoint >= 0xac00 && codePoint <= 0xd7a3) ||
    (codePoint >= 0xf900 && codePoint <= 0xfaff) ||
    (codePoint >= 0xfe10 && codePoint <= 0xfe6f) ||
    (codePoint >= 0xff00 && codePoint <= 0xffe6) ||
    (codePoint >= 0x1f300 && codePoint <= 0x1faff)
  );
}

function lineVisualWidth(line: string): number {
  let width = 0;
  for (const character of line) {
    if (character === '\t') {
      width += ASCII_ADVANCE * 4;
      continue;
    }
    const codePoint = character.codePointAt(0) ?? 0;
    width += isWideCodePoint(codePoint) ? WIDE_ADVANCE : ASCII_ADVANCE;
  }
  return width;
}

export function estimatePlainTextHeight(content: string, contentWidth: number): number {
  const usableWidth = Math.max(60, contentWidth);
  let height = EDITOR_VERTICAL_PADDING;
  for (const line of content.split('\n')) {
    const width = lineVisualWidth(line);
    const wrapped = width <= 0 ? 1 : Math.max(1, Math.ceil(width / usableWidth));
    height += wrapped * EDITOR_LINE_HEIGHT;
  }
  return height;
}

export function shouldAutoDockPlainText(
  content: string,
  viewport: EditorViewport,
): boolean {
  if (viewport.width <= AUTO_DOCK_MIN_VIEWPORT_WIDTH) return false;
  const metrics = editorModalMetrics(viewport);
  if (metrics.panelWidth <= 0 || metrics.contentHeight <= 0) return false;
  return estimatePlainTextHeight(content, metrics.contentWidth) > metrics.contentHeight;
}
