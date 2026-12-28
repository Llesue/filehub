export interface ScrollViewport {
  scrollHeight: number;
  scrollTop: number;
  clientHeight: number;
}

/** Whether the list is close enough to the bottom to follow new rows. */
export function isScrolledToBottom(viewport: ScrollViewport, threshold = 4): boolean {
  return viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight <= threshold;
}
