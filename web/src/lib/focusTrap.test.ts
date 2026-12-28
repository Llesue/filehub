import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { focusTrap } from './focusTrap';

type Listener = (event: { target: unknown }) => void;

class FakeElement {
  readonly children: FakeElement[] = [];
  readonly attributes = new Map<string, string>();
  readonly listeners = new Map<string, Set<Listener>>();
  parent: FakeElement | null = null;
  visible = true;
  isConnected = true;

  constructor(
    readonly ownerDocument: FakeDocument,
    readonly focusable: boolean,
  ) {}

  appendChild(child: FakeElement): void {
    child.parent = this;
    this.children.push(child);
  }

  contains(target: unknown): boolean {
    if (target === this) return true;
    return (
      target instanceof FakeElement && this.children.some((child) => child.contains(target))
    );
  }

  hasAttribute(name: string): boolean {
    return this.attributes.has(name);
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, value);
  }

  getClientRects(): unknown[] {
    return this.visible ? [{}] : [];
  }

  addEventListener(type: string, listener: Listener): void {
    const set = this.listeners.get(type) ?? new Set<Listener>();
    set.add(listener);
    this.listeners.set(type, set);
  }

  removeEventListener(type: string, listener: Listener): void {
    this.listeners.get(type)?.delete(listener);
  }

  focus(): void {
    const active = this.ownerDocument.activeElement;
    if (active === this) return;
    this.ownerDocument.activeElement = this;
    this.ownerDocument.dispatch('focusin', { target: this });
  }

  querySelector(selector: string): FakeElement | null {
    if (selector !== '[autofocus]') return null;
    return this.descendants().find((element) => element.hasAttribute('autofocus')) ?? null;
  }

  querySelectorAll(): FakeElement[] {
    return this.descendants().filter((element) => element.focusable);
  }

  private descendants(): FakeElement[] {
    return this.children.flatMap((child) => [child, ...child.descendants()]);
  }
}

class FakeDocument {
  activeElement: FakeElement | null = null;
  private readonly listeners = new Map<string, Set<Listener>>();

  addEventListener(type: string, listener: Listener): void {
    const set = this.listeners.get(type) ?? new Set<Listener>();
    set.add(listener);
    this.listeners.set(type, set);
  }

  removeEventListener(type: string, listener: Listener): void {
    this.listeners.get(type)?.delete(listener);
  }

  dispatch(type: string, event: { target: unknown }): void {
    for (const listener of [...(this.listeners.get(type) ?? [])]) listener(event);
  }

  createElement(focusable: boolean): FakeElement {
    return new FakeElement(this, focusable);
  }
}

describe('focusTrap nesting', () => {
  let document: FakeDocument;

  beforeEach(() => {
    vi.useFakeTimers();
    document = new FakeDocument();
    vi.stubGlobal('document', document);
    vi.stubGlobal('Node', FakeElement);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('keeps focus in a nested trap and restores the outer trap when it closes', () => {
    const trigger = document.createElement(true);
    const outerInput = document.createElement(true);
    const outerDialog = document.createElement(false);
    outerDialog.appendChild(outerInput);
    document.activeElement = trigger;

    const outer = focusTrap(outerDialog as unknown as HTMLElement);
    vi.runAllTimers();
    expect(document.activeElement).toBe(outerInput);

    const innerInput = document.createElement(true);
    const innerDialog = document.createElement(false);
    innerDialog.appendChild(innerInput);
    const inner = focusTrap(innerDialog as unknown as HTMLElement);
    vi.runAllTimers();
    expect(document.activeElement).toBe(innerInput);

    trigger.focus();
    expect(document.activeElement).toBe(innerInput);

    inner.destroy();
    expect(document.activeElement).toBe(outerInput);

    outer.destroy();
    expect(document.activeElement).toBe(trigger);
  });
});
