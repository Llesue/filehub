/**
 * Shared WebGPU device management.
 *
 * Every GPU feature goes through here so the debug switch and device-loss
 * handling behave the same everywhere. Callers must still treat a missing
 * context as "use the fallback path"; nothing here throws for an unsupported
 * browser.
 */

export const WEBGPU_DISABLE_KEY = 'filehub.webgpu';

export interface GpuContext {
  adapter: GPUAdapter;
  device: GPUDevice;
  /** Resolves when the device is lost. */
  lost: Promise<GPUDeviceLostInfo>;
  readonly isLost: boolean;
}

let current: GpuContext | null = null;
let shared: Promise<GpuContext | null> | null = null;

/** Whether WebGPU is available and not disabled by the debug switch. */
export function webGpuAllowed(): boolean {
  if (typeof navigator === 'undefined' || !navigator.gpu) return false;
  try {
    if (typeof window !== 'undefined') {
      const params = new URLSearchParams(window.location.search);
      const param = params.get('gpu')?.toLowerCase();
      if (param === '0' || param === 'off' || param === 'false') return false;
      if (param === '1' || param === 'on' || param === 'true') return true;
    }
    if (typeof localStorage !== 'undefined') {
      const stored = localStorage.getItem(WEBGPU_DISABLE_KEY);
      if (stored === '0' || stored === 'off' || stored === 'false') return false;
    }
  } catch {
    // Private mode or a blocked storage accessor should never disable WebGPU
    // on its own; the API probe below still decides.
  }
  return true;
}

export function hasWebGpuApi(): boolean {
  return typeof navigator !== 'undefined' && Boolean(navigator.gpu);
}

async function createContext(): Promise<GpuContext | null> {
  if (!webGpuAllowed() || !navigator.gpu) return null;
  let adapter: GPUAdapter | null = null;
  try {
    adapter = await navigator.gpu.requestAdapter({ powerPreference: 'high-performance' });
  } catch (error) {
    console.warn('WebGPU requestAdapter failed', error);
  }
  if (!adapter) {
    try {
      adapter = await navigator.gpu.requestAdapter();
    } catch (error) {
      console.warn('WebGPU default requestAdapter failed', error);
    }
  }
  if (!adapter) return null;

  let device: GPUDevice;
  try {
    device = await adapter.requestDevice();
  } catch (error) {
    console.warn('WebGPU requestDevice failed', error);
    return null;
  }

  const context: GpuContext = {
    adapter,
    device,
    isLost: false,
    lost: Promise.resolve(null as unknown as GPUDeviceLostInfo),
  };
  let markLost: (info: GPUDeviceLostInfo) => void = () => undefined;
  context.lost = new Promise<GPUDeviceLostInfo>((resolve) => {
    markLost = resolve;
  });
  const lostState = context as { isLost: boolean };
  device.lost
    .then((info) => {
      lostState.isLost = true;
      if (current === context) {
        current = null;
        shared = null;
      }
      markLost(info);
    })
    .catch(() => {
      lostState.isLost = true;
      if (current === context) {
        current = null;
        shared = null;
      }
      markLost(null as unknown as GPUDeviceLostInfo);
    });
  device.onuncapturederror = (event) => {
    console.warn('WebGPU uncaptured error', event.error.message);
  };
  return context;
}

/** Returns a shared device, or null when WebGPU is unavailable. */
export function getGpuContext(): Promise<GpuContext | null> {
  if (!webGpuAllowed()) return Promise.resolve(null);
  if (current && !current.isLost) return Promise.resolve(current);
  if (!shared) {
    shared = createContext()
      .then((context) => {
        if (context) current = context;
        return context;
      })
      .catch((error) => {
        console.warn('WebGPU initialization failed', error);
        shared = null;
        return null;
      });
  }
  return shared;
}

/** Forget the cached device, e.g. after the debug switch was toggled. */
export function resetGpuContext(): void {
  current = null;
  shared = null;
}

/**
 * Subscribe to device loss. Returns an unsubscribe function so a disposed
 * component does not hold a reference to the callback.
 */
export function onDeviceLost(device: GPUDevice, callback: () => void): () => void {
  let active = true;
  void device.lost
    .then(() => {
      if (active) callback();
    })
    .catch(() => {
      if (active) callback();
    });
  return () => {
    active = false;
  };
}
