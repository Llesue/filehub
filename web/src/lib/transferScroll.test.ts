import { describe, expect, it } from 'vitest';
import { isScrolledToBottom } from './transferScroll';

describe('transfer list scroll follow', () => {
  it('follows new rows while the list is at the bottom', () => {
    expect(
      isScrolledToBottom({ scrollHeight: 400, scrollTop: 220, clientHeight: 180 }),
    ).toBe(true);
  });

  it('accepts a small subpixel gap from rounding', () => {
    expect(
      isScrolledToBottom({ scrollHeight: 400, scrollTop: 216, clientHeight: 180 }),
    ).toBe(true);
    expect(
      isScrolledToBottom({ scrollHeight: 400, scrollTop: 215, clientHeight: 180 }),
    ).toBe(false);
  });

  it('stops following when the user scrolls up', () => {
    expect(
      isScrolledToBottom({ scrollHeight: 400, scrollTop: 40, clientHeight: 180 }),
    ).toBe(false);
  });

  it('treats a non-scrollable list as being at the bottom', () => {
    expect(
      isScrolledToBottom({ scrollHeight: 180, scrollTop: 0, clientHeight: 180 }),
    ).toBe(true);
  });
});
