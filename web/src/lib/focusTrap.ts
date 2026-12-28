const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

type Trap = { node: HTMLElement };

const activeTraps: Trap[] = [];

function topTrap(): Trap | undefined {
  return activeTraps[activeTraps.length - 1];
}

function visibleFocusable(node: HTMLElement): HTMLElement[] {
  return Array.from(node.querySelectorAll<HTMLElement>(FOCUSABLE)).filter((item) => {
    if (item.hasAttribute('disabled')) return false;
    if (item.getAttribute('aria-hidden') === 'true') return false;
    return item.getClientRects().length > 0;
  });
}

function focusFirst(node: HTMLElement): void {
  const target = node.querySelector<HTMLElement>('[autofocus]') ?? visibleFocusable(node)[0] ?? node;
  target.focus({ preventScroll: true });
}

export function focusTrap(node: HTMLElement) {
  const trap: Trap = { node };
  activeTraps.push(trap);
  const previous = document.activeElement as HTMLElement | null;
  const timer = setTimeout(() => {
    if (topTrap() !== trap) return;
    focusFirst(node);
  }, 0);

  const keydown = (event: KeyboardEvent) => {
    if (topTrap() !== trap || event.key !== 'Tab' || event.defaultPrevented) return;
    const items = visibleFocusable(node);
    if (items.length === 0) {
      event.preventDefault();
      node.focus({ preventScroll: true });
      return;
    }
    const first = items[0];
    const last = items[items.length - 1];
    if (!first || !last) return;
    const active = document.activeElement;
    const inside = active instanceof Node && node.contains(active);
    if (!inside || active === node) {
      event.preventDefault();
      (event.shiftKey ? last : first).focus();
      return;
    }
    if (event.shiftKey && active === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
    }
  };

  const focusin = (event: FocusEvent) => {
    // Only the innermost trap may pull focus back. Outer dialogs must leave
    // focus alone when a nested dialog or its controls are active.
    if (topTrap() !== trap) return;
    const target = event.target;
    if (target instanceof Node && !node.contains(target)) {
      focusFirst(node);
    }
  };

  if (!node.hasAttribute('tabindex')) node.setAttribute('tabindex', '-1');
  node.addEventListener('keydown', keydown);
  document.addEventListener('focusin', focusin);
  return {
    destroy() {
      clearTimeout(timer);
      node.removeEventListener('keydown', keydown);
      document.removeEventListener('focusin', focusin);
      const index = activeTraps.indexOf(trap);
      if (index >= 0) activeTraps.splice(index, 1);
      const top = topTrap();
      if (previous && previous.isConnected && (!top || top.node.contains(previous))) {
        previous.focus({ preventScroll: true });
      } else if (top) {
        focusFirst(top.node);
      }
    },
  };
}
