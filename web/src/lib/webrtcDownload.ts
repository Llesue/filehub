import {
  finishProgress,
  hideProgress,
  setProgressTransport,
  startProgress,
  updateProgress,
} from './progress';
import { storageGet, storageRemove, storageSet } from './storage';

interface SaveFilePickerOptions {
  suggestedName?: string;
}

export interface WritableFileStream {
  write(data: BufferSource): Promise<void>;
  close(): Promise<void>;
  abort(reason?: string): Promise<void>;
}

export interface FileHandle {
  createWritable(): Promise<WritableFileStream>;
}

type ShowSaveFilePicker = (options?: SaveFilePickerOptions) => Promise<FileHandle>;

/**
 * Tracks the exact file position across HTTP/RTC switches. A failed network
 * read is resumable from `offset`; a failed write is uncertain and must be
 * restarted from zero.
 */
export class TransferFile {
  private writable: WritableFileStream;
  private written = 0;
  private uncertain = false;

  constructor(
    private readonly handle: FileHandle,
    writable: WritableFileStream,
  ) {
    this.writable = writable;
  }

  get offset(): number {
    return this.written;
  }

  get isUncertain(): boolean {
    return this.uncertain;
  }

  async write(chunk: Uint8Array<ArrayBuffer>): Promise<void> {
    try {
      await this.writable.write(chunk);
      this.written += chunk.byteLength;
    } catch (error) {
      this.uncertain = true;
      throw error;
    }
  }

  async close(): Promise<void> {
    await this.writable.close();
  }

  async abort(): Promise<void> {
    await this.writable.abort().catch(() => undefined);
    this.written = 0;
    this.uncertain = false;
  }

  async reset(): Promise<void> {
    await this.abort();
    this.writable = await this.handle.createWritable();
  }
}

interface JsonObject {
  [key: string]: unknown;
}

function isObject(value: unknown): value is JsonObject {
  return typeof value === 'object' && value !== null;
}

function toJson(value: unknown): JsonObject {
  if (!isObject(value)) throw new Error('invalid JSON frame');
  return value;
}

function abortError(): DOMException {
  return new DOMException('aborted', 'AbortError');
}

function waitSocketOpen(
  socket: WebSocket,
  timeoutMs: number,
  signal?: AbortSignal,
): Promise<void> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(abortError());
      return;
    }
    if (socket.readyState === WebSocket.OPEN) {
      resolve();
      return;
    }
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error('websocket timeout'));
    }, timeoutMs);
    function cleanup(): void {
      clearTimeout(timer);
      socket.removeEventListener('open', onOpen);
      socket.removeEventListener('error', onError);
      socket.removeEventListener('close', onClose);
      signal?.removeEventListener('abort', onAbort);
    }
    function finish(error?: unknown): void {
      if (settled) return;
      settled = true;
      cleanup();
      if (error !== undefined) reject(error);
      else resolve();
    }
    function onOpen(): void {
      finish();
    }
    function onError(): void {
      finish(new Error('websocket failed'));
    }
    function onClose(): void {
      finish(new Error('websocket closed'));
    }
    function onAbort(): void {
      finish(abortError());
    }
    socket.addEventListener('open', onOpen);
    socket.addEventListener('error', onError);
    socket.addEventListener('close', onClose);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

function nextSocketJson(
  socket: WebSocket,
  timeoutMs: number,
  signal?: AbortSignal,
): Promise<JsonObject> {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(abortError());
      return;
    }
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error('signaling timeout'));
    }, timeoutMs);
    function cleanup(): void {
      clearTimeout(timer);
      socket.removeEventListener('message', onMessage);
      socket.removeEventListener('error', onError);
      socket.removeEventListener('close', onClose);
      signal?.removeEventListener('abort', onAbort);
    }
    function onMessage(event: MessageEvent<string>): void {
      if (settled) return;
      settled = true;
      cleanup();
      try {
        resolve(toJson(JSON.parse(event.data)));
      } catch (error) {
        reject(error);
      }
    }
    function onError(): void {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error('signaling failed'));
    }
    function onClose(): void {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error('signaling closed'));
    }
    function onAbort(): void {
      if (settled) return;
      settled = true;
      cleanup();
      reject(abortError());
    }
    socket.addEventListener('message', onMessage);
    socket.addEventListener('error', onError);
    socket.addEventListener('close', onClose);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

class ChannelQueue {
  private items: Array<string | ArrayBuffer> = [];
  private waiters: Array<(value: string | ArrayBuffer) => void> = [];
  private closed = false;

  push(value: string | ArrayBuffer): void {
    const waiter = this.waiters.shift();
    if (waiter) {
      waiter(value);
    } else {
      this.items.push(value);
    }
  }

  close(): void {
    this.closed = true;
    for (const waiter of this.waiters.splice(0)) {
      waiter('');
    }
  }

  async next(timeoutMs: number, signal?: AbortSignal): Promise<string | ArrayBuffer> {
    if (this.items.length > 0) return this.items.shift()!;
    if (this.closed) throw new Error('data channel closed');
    if (signal?.aborted) throw abortError();
    return new Promise((resolve, reject) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | null = null;
      const cleanup = (): void => {
        if (timer !== null) {
          clearTimeout(timer);
          timer = null;
        }
        signal?.removeEventListener('abort', onAbort);
      };
      const onValue = (value: string | ArrayBuffer): void => {
        if (settled) return;
        settled = true;
        cleanup();
        if (value === '') reject(new Error('data channel closed'));
        else resolve(value);
      };
      const onAbort = (): void => {
        if (settled) return;
        settled = true;
        cleanup();
        const index = this.waiters.indexOf(onValue);
        if (index >= 0) this.waiters.splice(index, 1);
        reject(abortError());
      };
      timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        cleanup();
        const index = this.waiters.indexOf(onValue);
        if (index >= 0) this.waiters.splice(index, 1);
        reject(new Error('data channel timeout'));
      }, timeoutMs);
      signal?.addEventListener('abort', onAbort, { once: true });
      this.waiters.push(onValue);
    });
  }
}

function waitIceGathering(peer: RTCPeerConnection, timeoutMs: number): Promise<void> {
  if (peer.iceGatheringState === 'complete') return Promise.resolve();
  return new Promise((resolve) => {
    const timer = setTimeout(done, timeoutMs);
    function done(): void {
      clearTimeout(timer);
      peer.removeEventListener('icegatheringstatechange', check);
      resolve();
    }
    function check(): void {
      if (peer.iceGatheringState === 'complete') done();
    }
    peer.addEventListener('icegatheringstatechange', check);
  });
}

function waitChannelOpen(
  channel: RTCDataChannel,
  timeoutMs: number,
  signal?: AbortSignal,
): Promise<void> {
  if (signal?.aborted) return Promise.reject(abortError());
  if (channel.readyState === 'open') return Promise.resolve();
  return new Promise((resolve, reject) => {
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error('data channel timeout'));
    }, timeoutMs);
    function cleanup(): void {
      clearTimeout(timer);
      channel.removeEventListener('open', onOpen);
      channel.removeEventListener('close', onClose);
      channel.removeEventListener('error', onError);
      signal?.removeEventListener('abort', onAbort);
    }
    function finish(error?: unknown): void {
      if (settled) return;
      settled = true;
      cleanup();
      if (error !== undefined) reject(error);
      else resolve();
    }
    function onOpen(): void {
      finish();
    }
    function onClose(): void {
      finish(new Error('data channel closed'));
    }
    function onError(): void {
      finish(new Error('data channel failed'));
    }
    function onAbort(): void {
      finish(abortError());
    }
    channel.addEventListener('open', onOpen);
    channel.addEventListener('close', onClose);
    channel.addEventListener('error', onError);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

function iceServers(stun: string[]): RTCIceServer[] {
  return stun.filter(Boolean).map((url) => ({ urls: url }));
}

async function writeFallback(
  url: string,
  writable: WritableFileStream,
  size: number,
  detail: string,
): Promise<void> {
  const response = await fetch(url);
  if (!response.ok || !response.body) throw new Error('download failed');
  const contentLength = response.headers.get('content-length');
  if (contentLength !== null && size > 0 && Number(contentLength) !== size) {
    throw new Error('download size mismatch');
  }
  const reader = response.body.getReader();
  let received = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    if (size > 0 && received + value.byteLength > size) {
      await reader.cancel().catch(() => undefined);
      throw new Error('download size mismatch');
    }
    await writable.write(value);
    received += value.byteLength;
    updateProgress(0, detail, 1, received, size);
  }
  if (size > 0 && received !== size) throw new Error('download size mismatch');
  await writable.close();
  finishProgress();
}

export interface WebRtcDownloadOptions {
  rootId: number;
  path: string;
  name: string;
  size: number;
  csrf: string;
  fallbackUrl: string;
  title: string;
  onFallback?: () => void;
}

/**
 * Try a direct browser-to-instance data channel. The save picker is opened
 * synchronously so the call keeps the click's user activation. Returns false
 * only when the browser cannot handle the flow and the caller should use the
 * normal HTTP download.
 */
export async function downloadViaWebRtc(options: WebRtcDownloadOptions): Promise<boolean> {
  const picker = (window as unknown as { showSaveFilePicker?: ShowSaveFilePicker })
    .showSaveFilePicker;
  if (!picker || typeof RTCPeerConnection !== 'function') return false;

  let handle: FileHandle;
  let writable: WritableFileStream;
  try {
    handle = await picker.call(window, { suggestedName: options.name });
    writable = await handle.createWritable();
  } catch (error) {
    if (error instanceof DOMException && error.name === 'AbortError') return true;
    return false;
  }

  startProgress(options.title, 1, options.name);
  updateProgress(0, options.name, 1, 0, options.size);

  let socket: WebSocket | null = null;
  let peer: RTCPeerConnection | null = null;
  try {
    const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
    socket = new WebSocket(`${scheme}//${location.host}/api/v1/rtc`);
    socket.binaryType = 'arraybuffer';
    await waitSocketOpen(socket, 8000);
    socket.send(
      JSON.stringify({
        type: 'init',
        csrf: options.csrf,
        root: options.rootId,
        path: options.path,
      }),
    );
    const ready = await nextSocketJson(socket, 8000);
    if (ready.type !== 'ready') throw new Error('rtc init rejected');
    const stun = Array.isArray(ready.stun)
      ? ready.stun.filter((value): value is string => typeof value === 'string')
      : [];

    peer = new RTCPeerConnection({ iceServers: iceServers(stun) });
    const channel = peer.createDataChannel('filehub-browser', { ordered: true });
    channel.binaryType = 'arraybuffer';
    const queue = new ChannelQueue();
    channel.addEventListener('message', (event: MessageEvent<string | ArrayBuffer>) => {
      queue.push(event.data);
    });
    channel.addEventListener('close', () => queue.close());
    channel.addEventListener('error', () => queue.close());

    const offer = await peer.createOffer();
    await peer.setLocalDescription(offer);
    await waitIceGathering(peer, 4000);
    if (!peer.localDescription) throw new Error('no local description');
    socket.send(JSON.stringify({ type: 'offer', sdp: peer.localDescription }));
    const answer = await nextSocketJson(socket, 10000);
    if (answer.type !== 'answer' || !isObject(answer.sdp)) throw new Error('rtc rejected');
    await peer.setRemoteDescription(answer.sdp as unknown as RTCSessionDescriptionInit);
    await waitChannelOpen(channel, 10000);

    channel.send(JSON.stringify({ type: 'read', offset: 0 }));
    const open = await queue.next(15000);
    if (typeof open !== 'string') throw new Error('invalid open frame');
    const openValue = toJson(JSON.parse(open));
    if (openValue.type === 'error') throw new Error('read rejected');
    if (openValue.type !== 'open') throw new Error('invalid open frame');
    const expected =
      typeof openValue.size === 'number' ? openValue.size : options.size;

    let received = 0;
    for (;;) {
      const message = await queue.next(60000);
      if (typeof message === 'string') {
        const value = toJson(JSON.parse(message));
        if (value.type === 'end') break;
        if (value.type === 'error') throw new Error('stream rejected');
        continue;
      }
      const chunk = new Uint8Array(message);
      await writable.write(chunk);
      received += chunk.byteLength;
      updateProgress(0, options.name, 1, received, expected);
      if (expected > 0 && received >= expected) break;
    }
    if (expected > 0 && received !== expected) throw new Error('short stream');
    await writable.close();
    finishProgress();
    return true;
  } catch {
    options.onFallback?.();
    try {
      // A failed WebRTC stream may have written a prefix into the file.
      // Abort the old writable, then open a fresh one to truncate it before
      // the HTTP retry.
      await writable.abort().catch(() => undefined);
      writable = await handle.createWritable();
      await writeFallback(options.fallbackUrl, writable, options.size, options.name);
      return true;
    } catch {
      hideProgress();
      await writable.abort().catch(() => undefined);
      return false;
    }
  } finally {
    peer?.close();
    socket?.close();
  }
}

export interface WebRtcUploadOptions {
  rootId: number;
  path: string;
  file: File;
  csrf: string;
  title: string;
  uploadId?: string;
  signal?: AbortSignal;
  onFallback?: () => void;
}

function waitForChannelBuffer(
  channel: RTCDataChannel,
  timeoutMs = 30_000,
  signal?: AbortSignal,
): Promise<void> {
  if (signal?.aborted) return Promise.reject(abortError());
  if (channel.readyState !== 'open') return Promise.reject(new Error('data channel closed'));
  if (channel.bufferedAmount < 2 * 1024 * 1024) return Promise.resolve();
  return new Promise((resolve, reject) => {
    let settled = false;
    const timer = setTimeout(() => finish(new Error('data channel buffer timeout')), timeoutMs);
    function cleanup(): void {
      clearTimeout(timer);
      channel.removeEventListener('bufferedamountlow', onLow);
      channel.removeEventListener('close', onClose);
      channel.removeEventListener('error', onError);
      signal?.removeEventListener('abort', onAbort);
    }
    function finish(error?: unknown): void {
      if (settled) return;
      settled = true;
      cleanup();
      if (error !== undefined) reject(error);
      else resolve();
    }
    function onLow(): void {
      finish();
    }
    function onClose(): void {
      finish(new Error('data channel closed'));
    }
    function onError(): void {
      finish(new Error('data channel failed'));
    }
    function onAbort(): void {
      finish(abortError());
    }
    channel.addEventListener('bufferedamountlow', onLow, { once: true });
    channel.addEventListener('close', onClose);
    channel.addEventListener('error', onError);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

/**
 * Upload a file over a browser-to-instance data channel. Returns false when
 * WebRTC is unavailable or negotiation fails so the caller can enqueue the
 * normal HTTP upload.
 */
function uploadResumeKey(options: WebRtcUploadOptions): string {
  return [
    'filehub.rtc-upload',
    options.rootId,
    options.path,
    options.file.name,
    options.file.size,
    options.file.lastModified,
  ].join(':');
}

export async function uploadViaWebRtc(options: WebRtcUploadOptions): Promise<boolean> {
  if (typeof RTCPeerConnection !== 'function') return false;
  const signal = options.signal;
  if (signal?.aborted) return false;
  const resumeKey = uploadResumeKey(options);
  const previousUpload = options.uploadId ?? storageGet(resumeKey);
  startProgress(options.title, 1, options.file.name, 'webrtc', 'connect');
  updateProgress(0, options.file.name, 1, 0, options.file.size);

  let socket: WebSocket | null = null;
  let peer: RTCPeerConnection | null = null;
  let finished = false;
  try {
    const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
    socket = new WebSocket(`${scheme}//${location.host}/api/v1/rtc`);
    socket.binaryType = 'arraybuffer';
    await waitSocketOpen(socket, 8000, signal);
    socket.send(
      JSON.stringify({
        type: 'init',
        mode: 'upload',
        csrf: options.csrf,
        root: options.rootId,
        path: options.path,
        filename: options.file.name,
        size: options.file.size,
        mtime: Math.floor(options.file.lastModified / 1000),
        upload_id: previousUpload ?? undefined,
      }),
    );
    const ready = await nextSocketJson(socket, 8000, signal);
    if (ready.type === 'error') {
      if (previousUpload) storageRemove(resumeKey);
      hideProgress();
      return false;
    }
    if (ready.type !== 'ready') throw new Error('rtc upload rejected');
    const stun = Array.isArray(ready.stun)
      ? ready.stun.filter((value): value is string => typeof value === 'string')
      : [];

    peer = new RTCPeerConnection({ iceServers: iceServers(stun) });
    const channel = peer.createDataChannel('filehub-browser', { ordered: true });
    channel.binaryType = 'arraybuffer';
    channel.bufferedAmountLowThreshold = 512 * 1024;
    const queue = new ChannelQueue();
    channel.addEventListener('message', (event: MessageEvent<string | ArrayBuffer>) => {
      queue.push(event.data);
    });
    channel.addEventListener('close', () => queue.close());
    channel.addEventListener('error', () => queue.close());

    const offer = await peer.createOffer();
    await peer.setLocalDescription(offer);
    await waitIceGathering(peer, 4000);
    if (signal?.aborted) throw abortError();
    if (!peer.localDescription) throw new Error('no local description');
    socket.send(JSON.stringify({ type: 'offer', sdp: peer.localDescription }));
    const answer = await nextSocketJson(socket, 10000, signal);
    if (answer.type !== 'answer' || !isObject(answer.sdp)) throw new Error('rtc rejected');
    await peer.setRemoteDescription(answer.sdp as unknown as RTCSessionDescriptionInit);
    await waitChannelOpen(channel, 10000, signal);
    setProgressTransport('webrtc', 'selected');

    const readyUpload = await queue.next(15000, signal);
    if (typeof readyUpload !== 'string') throw new Error('invalid upload ready');
    const readyValue = toJson(JSON.parse(readyUpload));
    if (readyValue.type !== 'ready_upload') throw new Error('upload not ready');
    const uploadId =
      typeof readyValue.upload_id === 'string' ? readyValue.upload_id : '';
    if (uploadId) storageSet(resumeKey, uploadId);
    let offset =
      typeof readyValue.offset === 'number' && readyValue.offset >= 0
        ? Math.min(readyValue.offset, options.file.size)
        : 0;
    updateProgress(0, options.file.name, 1, offset, options.file.size);

    const chunk = 64 * 1024;
    while (offset < options.file.size) {
      if (signal?.aborted) throw abortError();
      const buffer = await options.file.slice(offset, offset + chunk).arrayBuffer();
      await waitForChannelBuffer(channel, 30_000, signal);
      if (signal?.aborted) throw abortError();
      channel.send(buffer);
      offset = Math.min(options.file.size, offset + buffer.byteLength);
      updateProgress(0, options.file.name, 1, offset, options.file.size);
    }
    channel.send(JSON.stringify({ type: 'end' }));

    for (;;) {
      const message = await queue.next(120000, signal);
      if (typeof message !== 'string') continue;
      const value = toJson(JSON.parse(message));
      if (value.type === 'complete') {
        finished = true;
        storageRemove(resumeKey);
        finishProgress();
        return true;
      }
      if (value.type === 'error') throw new Error('upload rejected');
    }
  } catch (error) {
    if (signal?.aborted) {
      hideProgress();
      return false;
    }
    options.onFallback?.();
    if (!finished) hideProgress();
    void error;
    return false;
  } finally {
    peer?.close();
    socket?.close();
  }
}

export interface BestDownloadOptions {
  title: string;
  name: string;
  size: number;
  fallbackUrl: string;
  rootId?: number;
  path?: string;
  csrf?: string;
  shareToken?: string;
  shareTicket?: string;
  sharePath?: string;
}

interface RtcStream {
  peer: RTCPeerConnection;
  socket: WebSocket;
  channel: RTCDataChannel;
  queue: ChannelQueue;
  expected: number;
  mode: 'local' | 'remote';
  grant?: number;
  remotePath?: string;
}

async function openRtcDownload(options: BestDownloadOptions, offset: number): Promise<RtcStream> {
  const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
  let url: string;
  if (options.shareToken) {
    const query = new URLSearchParams();
    if (options.sharePath !== undefined) query.set('path', options.sharePath);
    if (options.shareTicket) query.set('ticket', options.shareTicket);
    url = `${scheme}//${location.host}/api/v1/public/shares/${encodeURIComponent(options.shareToken)}/rtc?${query.toString()}`;
  } else {
    url = `${scheme}//${location.host}/api/v1/rtc`;
  }
  const socket = new WebSocket(url);
  socket.binaryType = 'arraybuffer';
  let peer: RTCPeerConnection | null = null;
  try {
    await waitSocketOpen(socket, 8000);
    if (!options.shareToken) {
      socket.send(
        JSON.stringify({
          type: 'init',
          csrf: options.csrf,
          root: options.rootId,
          path: options.path,
        }),
      );
    } else {
      socket.send(JSON.stringify({ type: 'init' }));
    }
    const ready = await nextSocketJson(socket, 10000);
    if (ready.type === 'error') throw new Error('rtc init rejected');
    if (ready.type !== 'ready') throw new Error('rtc init failed');
    const stun = Array.isArray(ready.stun)
      ? ready.stun.filter((value): value is string => typeof value === 'string')
      : [];
    const mode = ready.mode === 'remote' ? 'remote' : 'local';
    const grant = typeof ready.grant === 'number' ? ready.grant : undefined;
    const remotePath = typeof ready.path === 'string' ? ready.path : undefined;

    peer = new RTCPeerConnection({ iceServers: iceServers(stun) });
    const channel = peer.createDataChannel('filehub-browser', { ordered: true });
    channel.binaryType = 'arraybuffer';
    const queue = new ChannelQueue();
    channel.addEventListener('message', (event: MessageEvent<string | ArrayBuffer>) => {
      queue.push(event.data);
    });
    channel.addEventListener('close', () => queue.close());
    channel.addEventListener('error', () => queue.close());

    const offer = await peer.createOffer();
    await peer.setLocalDescription(offer);
    await waitIceGathering(peer, 4000);
    if (!peer.localDescription) throw new Error('no local description');
    socket.send(JSON.stringify({ type: 'offer', sdp: peer.localDescription }));
    const answer = await nextSocketJson(socket, 10000);
    if (answer.type !== 'answer' || !isObject(answer.sdp)) throw new Error('rtc rejected');
    await peer.setRemoteDescription(answer.sdp as unknown as RTCSessionDescriptionInit);
    await waitChannelOpen(channel, 10000);

    if (mode === 'remote') {
      if (grant === undefined || remotePath === undefined) throw new Error('rtc grant missing');
      channel.send(JSON.stringify({ type: 'read', grant, path: remotePath, offset }));
    } else {
      channel.send(JSON.stringify({ type: 'read', offset }));
    }
    const open = await queue.next(15000);
    if (typeof open !== 'string') throw new Error('invalid open frame');
    const openValue = toJson(JSON.parse(open));
    if (openValue.type === 'error') throw new Error('read rejected');
    if (openValue.type !== 'open') throw new Error('invalid open frame');
    const expected =
      typeof openValue.size === 'number' ? openValue.size : Math.max(0, options.size - offset);
    return { peer, socket, channel, queue, expected, mode, grant, remotePath };
  } catch (error) {
    peer?.close();
    socket.close();
    throw error;
  }
}

function closeRtc(stream: RtcStream | null): void {
  if (!stream) return;
  try {
    stream.channel.close();
  } catch {
    // already closed
  }
  stream.peer.close();
  stream.socket.close();
}

async function pumpHttp(
  url: string,
  file: TransferFile,
  total: number,
  maxBytes: number | null,
  detail: string,
): Promise<{ rate: number }> {
  const start = file.offset;
  const headers: Record<string, string> = {};
  if (start > 0) headers.Range = `bytes=${start}-`;
  const response = await fetch(url, { headers });
  if (!response.ok || !response.body) throw new Error('download failed');
  const reader = response.body.getReader();
  let skip = response.status === 200 ? start : 0;
  let received = 0;
  const started = performance.now();
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    let chunk = value;
    if (skip > 0) {
      if (chunk.byteLength <= skip) {
        skip -= chunk.byteLength;
        continue;
      }
      chunk = chunk.slice(skip);
      skip = 0;
    }
    await file.write(chunk);
    received += chunk.byteLength;
    updateProgress(0, detail, 1, file.offset, total);
    if (maxBytes !== null && received >= maxBytes) {
      await reader.cancel();
      break;
    }
    if (total > 0 && file.offset >= total) break;
  }
  const seconds = (performance.now() - started) / 1000;
  return {
    rate: seconds > 0 ? received / seconds : 0,
  };
}

async function pumpRtc(
  stream: RtcStream,
  file: TransferFile,
  total: number,
  warmup: number,
  maxBytes: number | null,
  detail: string,
): Promise<{ rate: number }> {
  let received = 0;
  let measured = 0;
  let measureStart = 0;
  for (;;) {
    const message = await stream.queue.next(60000);
    if (typeof message === 'string') {
      const value = toJson(JSON.parse(message));
      if (value.type === 'end') break;
      if (value.type === 'error') throw new Error('stream rejected');
      continue;
    }
    const chunk = new Uint8Array(message);
    await file.write(chunk);
    received += chunk.byteLength;
    updateProgress(0, detail, 1, file.offset, total);
    if (received <= warmup) continue;
    if (measureStart === 0) measureStart = performance.now();
    measured += chunk.byteLength;
    if (maxBytes !== null && received >= maxBytes) break;
    if (total > 0 && file.offset >= total) break;
  }
  const seconds = measureStart > 0 ? (performance.now() - measureStart) / 1000 : 0;
  return {
    rate: seconds > 0 ? measured / seconds : 0,
  };
}

/**
 * Download through the fastest measured path. HTTP is always the baseline:
 * the first probe window is read over HTTP, and WebRTC is only opened when
 * HTTP is slow. WebRTC must then beat the HTTP sample by 1.3x; otherwise the
 * partial file is resumed over HTTP. If File System Access is unavailable the
 * caller keeps the native browser download.
 */
export async function downloadWithBestTransport(options: BestDownloadOptions): Promise<boolean> {
  const picker = (window as unknown as { showSaveFilePicker?: ShowSaveFilePicker })
    .showSaveFilePicker;
  if (!picker || typeof RTCPeerConnection !== 'function') return false;

  let handle: FileHandle;
  let writable: WritableFileStream;
  try {
    handle = await picker.call(window, { suggestedName: options.name });
    writable = await handle.createWritable();
  } catch (error) {
    if (error instanceof DOMException && error.name === 'AbortError') return true;
    return false;
  }

  startProgress(options.title, 1, options.name);
  updateProgress(0, options.name, 1, 0, options.size);
  setProgressTransport(null, 'probe');

  const file = new TransferFile(handle, writable);
  let stream: RtcStream | null = null;
  let usedRtc = false;
  const complete = async (): Promise<boolean> => {
    if (options.size > 0 && file.offset !== options.size) {
      throw new Error('download size mismatch');
    }
    await file.close();
    finishProgress();
    return true;
  };

  try {
    if (options.size === 0) {
      await file.close();
      finishProgress();
      return true;
    }
    const probe = Math.min(8 * 1024 * 1024, Math.max(2 * 1024 * 1024, Math.floor(options.size / 8)));
    let httpRate = 0;
    setProgressTransport('http', 'probe');
    try {
      const sampled = await pumpHttp(
        options.fallbackUrl,
        file,
        options.size,
        probe,
        options.name,
      );
      httpRate = sampled.rate;
    } catch {
      // HTTP failed before the probe; WebRTC may still work. Keep any complete
      // chunks already written, but restart if the write itself failed.
      httpRate = 0;
      if (file.isUncertain) await file.reset();
    }

    const httpFast = httpRate >= 30 * 1024 * 1024;
    const small = options.size < 32 * 1024 * 1024;
    if (file.offset >= options.size || httpFast || small) {
      setProgressTransport('http', 'selected');
      if (file.offset < options.size) {
        await pumpHttp(options.fallbackUrl, file, options.size, null, options.name);
      }
      return await complete();
    }

    usedRtc = true;
    setProgressTransport('webrtc', 'connect');
    stream = await openRtcDownload(options, file.offset);
    setProgressTransport('webrtc', 'probe');
    const warmup = Math.min(1024 * 1024, Math.floor(options.size / 16));
    const sampled = await pumpRtc(
      stream,
      file,
      options.size,
      warmup,
      warmup + probe,
      options.name,
    );
    const advantage = httpRate > 0 ? httpRate * 1.3 : 0;
    const direct =
      sampled.rate >= 10 * 1024 * 1024 && (httpRate === 0 || sampled.rate >= advantage);
    if (direct) {
      setProgressTransport('webrtc', 'selected');
      if (file.offset < options.size) {
        await pumpRtc(stream, file, options.size, 0, null, options.name);
      }
      closeRtc(stream);
      stream = null;
      return await complete();
    }

    closeRtc(stream);
    stream = null;
    setProgressTransport('http', 'fallback', 'webrtc_not_faster');
    if (file.offset < options.size) {
      await pumpHttp(options.fallbackUrl, file, options.size, null, options.name);
    }
    return await complete();
  } catch {
    closeRtc(stream);
    setProgressTransport('http', 'fallback', usedRtc ? 'webrtc_failed' : 'http_failed');
    try {
      if (file.isUncertain) await file.reset();
      if (file.offset < options.size) {
        await pumpHttp(options.fallbackUrl, file, options.size, null, options.name);
      }
      return await complete();
    } catch {
      hideProgress();
      await file.abort().catch(() => undefined);
      return false;
    }
  }
}
