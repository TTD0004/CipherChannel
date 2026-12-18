import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { createDemoApi } from './demo';
import type { ChatApi, ImportPreview, SendResult, Snapshot, TransferExport } from './types';

const nativeApi: ChatApi = {
  demo: false,
  snapshot: () => invoke<Snapshot>('get_snapshot'),
  subscribe: handler => listen<Snapshot>('state_changed', event => handler(event.payload)),
  connect: (token, channelInput, displayName) => invoke('connect', { token, channelInput, displayName }),
  disconnect: () => invoke('disconnect'),
  deleteToken: () => invoke('delete_token'),
  createRoom: () => invoke('create_room'),
  rotateKey: () => invoke('rotate_key'),
  loadOlder: () => invoke('load_older'),
  exportProfile: () => invoke<string>('export_profile'),
  registerProfile: (profileJson, fingerprint) => invoke('register_profile', { profileJson, fingerprint }),
  exportTransfer: kind => invoke<TransferExport>('export_transfer', { kind }),
  previewImport: (dataBase64, passphrase) => invoke<ImportPreview>('preview_import', { dataBase64, passphrase }),
  applyImport: (previewId, fingerprints, activateKey) => invoke('apply_import', { previewId, fingerprints, activateKey }),
  sendMessage: (body, format) => invoke<SendResult>('send_message', { body, format }),
  retrySend: logicalMessageId => invoke<SendResult>('retry_send', { logicalMessageId }),
};

// The browser preview never accepts a real token or talks to Discord.
export const api: ChatApi = isTauri() ? nativeApi : createDemoApi();
