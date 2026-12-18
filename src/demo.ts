import type { ChatApi, PublicProfile, Snapshot } from './types';
import { postPlan } from './messageFormat';

const me: PublicProfile = { bot_id: '100000000000000001', display_name: 'あなた', public_key: 'DEMO-PUBLIC-KEY', signing_key_id: 'demo-signing-key', fingerprint: 'DEMO 7D12 8F3A 59CE 1234 9876 ABCD 4545' };
const friend: PublicProfile = { bot_id: '100000000000000002', display_name: 'Haru', public_key: 'DEMO-FRIEND-PUBLIC-KEY', signing_key_id: 'demo-friend-key', fingerprint: 'DEMO F413 2BA9 0CC1 4321 6789 DCBA 2121' };

export function createDemoApi(): ChatApi {
  let state: Snapshot = {
    view_revision: '1',
    connection: { status: 'connected' },
    config: { token_registered: false, bot_id: me.bot_id, bot_name: 'あなたの Bot', channel_id: '100000000000000003', channel_name: 'general', room_id: 'demo-room-7d12', active_key_id: 'demo-key-01', display_name: me.display_name },
    own_profile: me, trusted_profiles: [friend], has_more: true, pending: [],
    messages: [
      { id: '1', author_id: friend.bot_id, display_name: 'Haru', timestamp: '2026-10-22T09:30:00+09:00', body: '接続を確認しました。', own: false },
      { id: '2', author_id: me.bot_id, display_name: 'あなた', timestamp: '2026-10-22T09:31:00+09:00', body: '招待ファイルを読み込みました。', own: true },
      { id: '3', author_id: friend.bot_id, display_name: 'Haru', timestamp: '2026-10-22T09:32:00+09:00', body: '公開プロフィールの指紋を確認しました。', own: false },
    ],
  };
  const handlers = new Set<(value: Snapshot) => void>();
  const snapshot = () => structuredClone(state);
  const emit = () => { state.view_revision = (BigInt(state.view_revision || '0') + 1n).toString(); const value = snapshot(); handlers.forEach(handler => handler(value)); return value; };
  return {
    demo: true,
    snapshot: async () => snapshot(),
    subscribe: async handler => { handlers.add(handler); return () => { handlers.delete(handler); }; },
    connect: async (_token, channelInput, displayName) => { state = { ...state, connection: { status: 'connected' }, config: { ...state.config, channel_id: channelInput || state.config.channel_id, display_name: displayName || 'あなた' } }; return emit(); },
    disconnect: async () => { state.connection = { status: 'disconnected' }; return emit(); },
    deleteToken: async () => { state.connection = { status: 'disconnected' }; state.config.token_registered = false; return emit(); },
    createRoom: async () => { state.config.room_id = 'demo-room-' + crypto.randomUUID().slice(0, 8); state.config.active_key_id = 'demo-key-01'; return emit(); },
    rotateKey: async () => { state.config.active_key_id = 'demo-key-' + crypto.randomUUID().slice(0, 8); return emit(); },
    loadOlder: async () => { state.has_more = false; state.messages.unshift({ id: '0', author_id: friend.bot_id, display_name: 'Haru', timestamp: '2026-10-22T09:29:00+09:00', body: '履歴を読み込みました。', own: false }); return emit(); },
    exportProfile: async () => JSON.stringify(me, null, 2),
    registerProfile: async (profileJson, fingerprint) => { const value = JSON.parse(profileJson) as PublicProfile; if (!value.bot_id || !value.public_key || value.fingerprint !== fingerprint) throw new Error('公開プロフィールと指紋が一致しません。'); state.trusted_profiles = [...state.trusted_profiles.filter(item => item.bot_id !== value.bot_id), value]; return emit(); },
    exportTransfer: async () => { throw new Error('招待とバックアップの暗号化はデスクトップアプリで利用できます。'); },
    previewImport: async () => { throw new Error('ファイルの復号はデスクトップアプリで利用できます。'); },
    applyImport: async () => { throw new Error('インポートはデスクトップアプリで利用できます。'); },
    sendMessage: async (body, format) => {
      if (state.connection.status !== 'connected') throw new Error('切断中です。下書きは保持されています。');
      const { count } = postPlan(body, format);
      if (!count) throw new Error('本文はUTF-8で16,384バイトまでです。短くしてください。');
      const id = crypto.randomUUID();
      state.messages.push({ id, author_id: me.bot_id, display_name: state.config.display_name, timestamp: new Date().toISOString(), body, own: true, logical_message_id: id, parts_total: count, parts_received: count });
      state.pending.push({ logical_message_id: id, status: 'sent', created_at: new Date().toISOString(), can_retry: false });
      emit();
      return { logical_message_id: id, status: 'sent' };
    },
    retrySend: async () => { throw new Error('再試行できる投稿がありません。'); },
  };
}
