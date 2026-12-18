import { maxBodyBytes } from './messageFormat';
import type { ImageContent } from './types';

export const maxImageBytes = 8 * 1024 * 1024;
export const imageTypes = ['image/png', 'image/jpeg', 'image/webp'];
export const invalidImage = '静止画のPNG・JPEG・WebPを選択してください。';
export const sizeError = '画像は1枚8 MiBまでです。';

export async function packImage({ body, file }: ImageContent) {
  if (!file.size || file.size > maxImageBytes) throw new Error(sizeError);
  const caption = new TextEncoder().encode(body);
  if (caption.length > maxBodyBytes) throw new Error('説明文はUTF-8で16,384バイトまでです。');
  const data = new Uint8Array(2 + caption.length + file.size);
  new DataView(data.buffer).setUint16(0, caption.length, false);
  data.set(caption, 2);
  data.set(new Uint8Array(await file.arrayBuffer()), 2 + caption.length);
  return data;
}

// Tauri uses raw binary IPC. The single format byte comes from the Rust decoder.
export function unpackImage(response: ArrayBuffer): ImageContent {
  if (response.byteLength < 4) throw new Error(invalidImage);
  const data = new DataView(response);
  const type = imageTypes[data.getUint8(0) - 1];
  const n = data.getUint16(1, false);
  const fileSize = response.byteLength - n - 3;
  if (!type || n > maxBodyBytes || fileSize < 1 || fileSize > maxImageBytes) throw new Error(invalidImage);
  const body = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(new Uint8Array(response, 3, n));
  const file = new Blob([new Uint8Array(response, 3 + n)], { type });
  new Uint8Array(response).fill(0);
  return { body, file };
}

export function sizeLabel(bytes: number) {
  return bytes < 1024 * 1024
    ? Math.max(1, Math.round(bytes / 1024)).toLocaleString('ja-JP') + ' KiB'
    : (bytes / (1024 * 1024)).toFixed(1) + ' MiB';
}
