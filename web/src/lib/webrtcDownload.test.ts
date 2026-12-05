import { describe, expect, it } from 'vitest';
import { TransferFile, type FileHandle, type WritableFileStream } from './webrtcDownload';

class MemoryWritable implements WritableFileStream {
  chunks: Uint8Array[] = [];
  closed = false;
  aborted = false;
  failNext = false;

  async write(data: BufferSource): Promise<void> {
    if (this.failNext) {
      this.failNext = false;
      throw new Error('disk write failed');
    }
    const chunk =
      data instanceof Uint8Array
        ? data.slice()
        : new Uint8Array(data as ArrayBuffer).slice();
    this.chunks.push(chunk);
  }

  async close(): Promise<void> {
    this.closed = true;
  }

  async abort(): Promise<void> {
    this.aborted = true;
  }
}

class MemoryHandle implements FileHandle {
  writable = new MemoryWritable();

  async createWritable(): Promise<WritableFileStream> {
    this.writable = new MemoryWritable();
    return this.writable;
  }
}

describe('TransferFile', () => {
  it('keeps the exact resumable offset across writes', async () => {
    const handle = new MemoryHandle();
    const file = new TransferFile(handle, handle.writable);
    await file.write(new Uint8Array(4));
    await file.write(new Uint8Array(3));
    expect(file.offset).toBe(7);
    expect(file.isUncertain).toBe(false);
  });

  it('marks a failed write as uncertain and resets the position', async () => {
    const handle = new MemoryHandle();
    const file = new TransferFile(handle, handle.writable);
    await file.write(new Uint8Array(5));
    handle.writable.failNext = true;
    await expect(file.write(new Uint8Array(2))).rejects.toThrow('disk write failed');
    expect(file.offset).toBe(5);
    expect(file.isUncertain).toBe(true);

    await file.reset();
    expect(file.offset).toBe(0);
    expect(file.isUncertain).toBe(false);
  });
});
