import type { MessageFormat } from './types';

const preferenceKey = 'cipherchannel.messageFormat';
export const maxBodyBytes = 16_384;
const utf8 = new TextEncoder();

// Mirrors the tested packet sizes in crypto/multipart.rs. Rust independently
// encodes and checks all posts before dispatch. The fallback CC1 size assumes
// two 18-digit IDs for the browser demo. Native uses the actual header length.
export function postPlan(body: string, format: MessageFormat, standardLimit?: number | null) {
  const bytes = utf8.encode(body).length;
  const singleLimit = { standard: standardLimit ?? 1118, japanese: 463, english: 295 }[format];
  const capacity = { standard: 1309, japanese: 477, english: 309 }[format];
  if (bytes > maxBodyBytes) return { bytes, count: 0, characters: 0, words: 0 };
  const count = bytes <= singleLimit ? 1 : Math.max(2, Math.ceil((bytes + 16) / capacity));
  if (count === 1 && format === 'standard') return { bytes, count, characters: 0, words: 0 };
  const packet = count === 1 ? bytes + 202 : 188 + Math.ceil((bytes + 16) / count);
  const characters = format === 'standard' ? 4 + Math.ceil(packet * 4 / 3)
    : format === 'japanese' ? 4 + packet * 3 : 12 + packet * 4;
  return { bytes, count, characters, words: format === 'standard' ? 0 : packet + (format === 'japanese' ? 1 : 2) };
}
export function parseFormat(value: string | null): MessageFormat {
  return value === 'japanese' || value === 'english' ? value : 'standard';
}

export function readFormat(): MessageFormat {
  try { return parseFormat(localStorage.getItem(preferenceKey)); }
  catch { return 'standard'; }
}

// No draft, key, packet or account information is persisted by the composer.
export function rememberFormat(format: MessageFormat) {
  try { localStorage.setItem(preferenceKey, format); }
  catch { /* The choice remains usable for this session if storage is unavailable. */ }
}
