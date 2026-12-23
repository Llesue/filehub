import { writable } from 'svelte/store';

export interface Branding {
  name: string;
  iconUrl: string | null;
  version: number;
  customCssVersion: number;
  loaded: boolean;
}

const initial: Branding = {
  name: 'FileHub',
  iconUrl: null,
  version: 0,
  customCssVersion: 0,
  loaded: false,
};

export const branding = writable<Branding>(initial);

export function brandMark(name: string): string {
  const trimmed = name.trim();
  return (trimmed.charAt(0) || 'F').toUpperCase();
}

export async function loadBranding(): Promise<void> {
  try {
    const response = await fetch('/api/v1/branding', {
      credentials: 'include',
      headers: { Accept: 'application/json' },
    });
    if (!response.ok) return;
    const data = (await response.json()) as {
      name?: string;
      version?: number;
      icon_url?: string | null;
      custom_css_version?: number;
    };
    const next: Branding = {
      name: data.name?.trim() || 'FileHub',
      iconUrl: data.icon_url ?? null,
      version: data.version ?? 0,
      customCssVersion: data.custom_css_version ?? 0,
      loaded: true,
    };
    branding.set(next);
    void applyFavicon(next.iconUrl);
  } catch (error) {
    console.warn('failed to load branding', error);
  }
}

let faviconGeneration = 0;

function roundedRectPath(
  context: CanvasRenderingContext2D,
  x: number,
  y: number,
  width: number,
  height: number,
  radius: number,
): void {
  context.beginPath();
  if (typeof context.roundRect === 'function') {
    context.roundRect(x, y, width, height, radius);
    return;
  }
  const r = Math.min(radius, width / 2, height / 2);
  context.moveTo(x + r, y);
  context.arcTo(x + width, y, x + width, y + height, r);
  context.arcTo(x + width, y + height, x, y + height, r);
  context.arcTo(x, y + height, x, y, r);
  context.arcTo(x, y, x + width, y, r);
  context.closePath();
}

async function applyFavicon(iconUrl: string | null): Promise<void> {
  const generation = ++faviconGeneration;
  let link = document.querySelector<HTMLLinkElement>('link[rel="icon"]');
  if (!link) {
    link = document.createElement('link');
    link.rel = 'icon';
    document.head.appendChild(link);
  }
  link.type = iconUrl ? 'image/png' : 'image/svg+xml';
  link.href = iconUrl ?? '/favicon.svg';
  if (!iconUrl) return;

  try {
    const image = new Image();
    image.decoding = 'async';
    image.src = iconUrl;
    await image.decode();
    if (generation !== faviconGeneration || !image.naturalWidth || !image.naturalHeight) {
      return;
    }

    const size = 128;
    const canvas = document.createElement('canvas');
    canvas.width = size;
    canvas.height = size;
    const context = canvas.getContext('2d');
    if (!context) return;

    roundedRectPath(context, 0, 0, size, size, size * 0.16);
    context.clip();
    const scale = Math.max(size / image.naturalWidth, size / image.naturalHeight);
    const width = image.naturalWidth * scale;
    const height = image.naturalHeight * scale;
    context.drawImage(image, (size - width) / 2, (size - height) / 2, width, height);
    link.href = canvas.toDataURL('image/png');
  } catch (error) {
    console.warn('failed to render rounded favicon', error);
  }
}
