import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import App from './App';
import { createDemoApi } from './demo';
import { postPlan } from './messageFormat';
import type { ChatApi, SendResult, Snapshot } from './types';

beforeEach(() => localStorage.clear());

async function fixture() {
  const demo = createDemoApi();
  const initial = await demo.snapshot();
  let receiver: (value: Snapshot) => void = () => {};
  const api: ChatApi = {
    ...demo, demo: false,
    snapshot: vi.fn(async () => structuredClone(initial)),
    subscribe: vi.fn(async handler => { receiver = handler; return () => {}; }),
    sendMessage: vi.fn(async () => ({ logical_message_id: 'request-1', status: 'sent' as const })),
  };
  const { unmount } = render(<App api={api}/>);
  await screen.findByRole('textbox', { name: 'メッセージ' });
  return { api, initial, unmount, update: (snapshot: Snapshot) => act(() => receiver(snapshot)), input: screen.getByRole('textbox', { name: 'メッセージ' }) };
}

describe('Discord post format', () => {
  const picker = () => screen.getByRole('combobox', { name: 'Discordの投稿形式' });
  const choose = (value: string) => fireEvent.change(picker(), { target: { value } });
  const length = () => screen.getByLabelText('Discord投稿の長さ');

  it.each([
    ['japanese', 'ことのは', '218語 · 655 / 2,000文字'],
    ['english', 'cipher words', '219語 · 880 / 2,000文字'],
  ])('sends with %s and shows the complete size', async (format, marker, size) => {
    const { api, input } = await fixture();
    expect(picker()).toHaveValue('standard');
    choose(format);
    expect(screen.getByText(new RegExp(marker))).toBeInTheDocument();
    expect(length()).toHaveTextContent('v0.2.0');
    fireEvent.change(input, { target: { value: 'こんにちは' } });
    expect(length()).toHaveTextContent(size);
    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(api.sendMessage).toHaveBeenCalledWith('こんにちは', format));
    await waitFor(() => expect(input).toHaveValue(''));
    expect(picker()).toHaveValue(format);
  });

  it.each([
    ['japanese', '字'.repeat(154) + 'a', '1,999', '1,288'],
    ['english', '字'.repeat(98) + 'a', '2,000', '1,388'],
  ])('switches %s to two posts at one byte above the single limit', async (format, max, withinLimit, largest) => {
    const { api, input } = await fixture();
    const send = screen.getByRole('button', { name: '送信' });
    choose(format);
    fireEvent.change(input, { target: { value: max } });
    expect(length()).toHaveTextContent(withinLimit + ' / 2,000');
    expect(send).toBeEnabled();
    fireEvent.change(input, { target: { value: max + 'b' } });
    expect(length()).toHaveTextContent('2件に分けて送信');
    expect(length()).toHaveTextContent('1件最大' + largest + '文字');
    expect(length()).toHaveTextContent('v0.3.0');
    expect(send).toBeEnabled();
    expect(api.sendMessage).not.toHaveBeenCalled();
    choose('standard');
    expect(input).toHaveValue(max + 'b');
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(send).toBeEnabled();
    choose(format);
    fireEvent.click(send);
    await waitFor(() => expect(api.sendMessage).toHaveBeenCalledWith(max + 'b', format));
    expect(api.sendMessage).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(input).toHaveValue(''));
  });

  it('uses the real CC1 header limit and sends a long draft to Rust only once', async () => {
    const { api, initial, input, update } = await fixture();
    update({ ...initial, config: { ...initial.config, standard_post_bytes: 1116 } });
    fireEvent.change(input, { target: { value: 'a'.repeat(1116) } });
    expect(screen.queryByText(/件に分けて送信/)).not.toBeInTheDocument();
    fireEvent.change(input, { target: { value: 'a'.repeat(1117) } });
    expect(length()).toHaveTextContent('2件に分けて送信');
    const body = 'あ'.repeat(1000);
    fireEvent.change(input, { target: { value: body } });
    for (const [format, parts] of [['japanese', 7], ['english', 10], ['standard', 3]] as const) {
      choose(format);
      expect(length()).toHaveTextContent(parts + '件に分けて送信');
      expect(input).toHaveValue(body);
    }
    fireEvent.keyDown(input, { key: 'Enter' });
    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(input).toHaveValue(''));
    expect(api.sendMessage).toHaveBeenCalledExactlyOnceWith(body, 'standard');
  });

  it.each([['standard', 13, 1309], ['japanese', 35, 477], ['english', 54, 309]] as const)(
    'previews exact %s boundaries and blocks only above the application limit', async (format, atLimit, capacity) => {
      const { api, input } = await fixture();
      choose(format);
      const full = 'a'.repeat(capacity * 2 - 16);
      expect(postPlan(full, format)).toMatchObject({ count: 2, characters: format === 'japanese' ? 1999 : 2000 });
      expect(postPlan(full + 'x', format).count).toBe(3);
      const max = '🌙'.repeat(4096);
      fireEvent.change(input, { target: { value: max } });
      expect(length()).toHaveTextContent(atLimit + '件に分けて送信');
      expect(screen.getByRole('button', { name: '送信' })).toBeEnabled();
      fireEvent.change(input, { target: { value: max + 'a' } });
      expect(length()).toHaveTextContent('16,385 / 16,384バイト');
      expect(screen.getByRole('alert')).toHaveTextContent('16,384');
      expect(screen.getByRole('button', { name: '送信' })).toBeDisabled();
      fireEvent.keyDown(input, { key: 'Enter' });
      expect(input).toHaveValue(max + 'a');
      expect(api.sendMessage).not.toHaveBeenCalled();
    });

  it('keeps a partially sent draft, hides incomplete content and retries only the original group', async () => {
    const { api, initial, input, update } = await fixture();
    choose('english');
    const body = '長いテキスト\n'.repeat(32);
    const id = 'parts-id';
    vi.mocked(api.sendMessage).mockResolvedValueOnce({ logical_message_id: id, status: 'unknown' });
    api.retrySend = vi.fn(async () => ({ logical_message_id: id, status: 'sent' as const }));
    fireEvent.change(input, { target: { value: body } });
    fireEvent.keyDown(input, { key: 'Enter' });
    await screen.findByRole('alert');
    const part = { ...initial.messages[1], id: '123', logical_message_id: id, body: 'NOT_YET_COMPLETE', parts_received: 1, parts_total: 3 };
    update({ ...initial, messages: [part], pending: [{ logical_message_id: id, status: 'unknown', created_at: '2026-12-18T00:00:00Z', can_retry: true, parts_sent: 1, parts_total: 3 }] });
    expect(screen.getByText(/1 \/ 3件送信済み/)).toBeInTheDocument();
    expect(screen.getByText(/すべてそろうと表示/)).toBeInTheDocument();
    expect(screen.queryByText('NOT_YET_COMPLETE')).not.toBeInTheDocument();
    expect(input).toHaveValue(body);
    choose('standard');
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(api.sendMessage).toHaveBeenCalledExactlyOnceWith(body, 'english');
    fireEvent.click(screen.getByRole('button', { name: '残りを再試行' }));
    await waitFor(() => expect(input).toHaveValue(''));
    expect(api.retrySend).toHaveBeenCalledExactlyOnceWith(id);
    update({ ...initial, messages: [{ ...part, body: '復元したメッセージ', parts_received: 3 }] });
    expect(screen.getAllByText('復元したメッセージ')).toHaveLength(1);
    expect(screen.queryByText(/すべてそろうと表示/)).not.toBeInTheDocument();
  });

  it('clears the draft on late confirmation of the complete message, never an earlier piece', async () => {
    const { api, initial, input, update } = await fixture();
    const id = 'late-group';
    const body = '前半\n後半'.repeat(200);
    vi.mocked(api.sendMessage).mockResolvedValueOnce({ logical_message_id: id, status: 'unknown' });
    fireEvent.change(input, { target: { value: body } });
    fireEvent.keyDown(input, { key: 'Enter' });
    await screen.findByRole('alert');
    const part = { ...initial.messages[1], logical_message_id: id, body: null, parts_received: 1, parts_total: 2 };
    update({ ...initial, messages: [part] });
    expect(input).toHaveValue(body);
    update({ ...initial, messages: [{ ...part, parts_received: 2, body }] });
    await waitFor(() => expect(input).toHaveValue(''));
  });

  it('retains just the format across an app restart and ignores unknown preferences', async () => {
    const first = await fixture();
    choose('japanese');
    fireEvent.change(first.input, { target: { value: '下書きは保存しない🔒\n' } });
    expect(length()).toHaveTextContent('235語 · 706 / 2,000文字');
    expect(localStorage.length).toBe(1);
    const key = localStorage.key(0)!;
    expect(localStorage.getItem(key)).toBe('japanese');
    first.unmount();
    const second = await fixture();
    expect(picker()).toHaveValue('japanese');
    expect(second.input).toHaveValue('');
    second.unmount();
    localStorage.setItem(key, 'invalid');
    await fixture();
    expect(picker()).toHaveValue('standard');
  });
});

describe('chat input safety', () => {
  it('does not send on IME confirmation, keyCode 229, or immediately after composition end', async () => {
    const { api, input } = await fixture();
    fireEvent.change(input, { target: { value: '日本語を変換中' } });
    fireEvent.compositionStart(input);
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
    fireEvent.compositionEnd(input);
    fireEvent.keyDown(input, { key: 'Enter' });
    fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 });
    expect(api.sendMessage).not.toHaveBeenCalled();
  });

  it('sends on Enter and clears the draft only after confirmed success', async () => {
    const { api, input } = await fixture();
    fireEvent.change(input, { target: { value: 'こんにちは 🔑\n2行目' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => expect(api.sendMessage).toHaveBeenCalledWith('こんにちは 🔑\n2行目', 'standard'));
    await waitFor(() => expect(input).toHaveValue(''));
  });

  it('keeps a failed draft and explains the error', async () => {
    const { api, input } = await fixture();
    vi.mocked(api.sendMessage).mockRejectedValueOnce(new Error('完成した暗号文が投稿上限を超えています。短くしてください。'));
    fireEvent.change(input, { target: { value: '保持する本文' } });
    fireEvent.click(screen.getByRole('button', { name: '送信' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('投稿上限');
    expect(input).toHaveValue('保持する本文');
  });

  it('keeps edits typed while an earlier request is in flight', async () => {
    const { api, input } = await fixture();
    let resolve!: (result: SendResult) => void;
    vi.mocked(api.sendMessage).mockReturnValueOnce(new Promise(value => { resolve = value; }));
    fireEvent.change(input, { target: { value: '最初の本文' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    fireEvent.change(input, { target: { value: '次の下書き' } });
    await act(async () => resolve({ status: 'sent', logical_message_id: 'first' }));
    expect(input).toHaveValue('次の下書き');
  });

  it('does not send whitespace or Shift+Enter', async () => {
    const { api, input } = await fixture();
    fireEvent.change(input, { target: { value: ' \n  ' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    fireEvent.change(input, { target: { value: '改行する' } });
    fireEvent.keyDown(input, { key: 'Enter', shiftKey: true });
    expect(api.sendMessage).not.toHaveBeenCalled();
  });

  it('keeps an unknown submission and suppresses creating another request for that draft', async () => {
    const { api, input, initial, update } = await fixture();
    vi.mocked(api.sendMessage).mockResolvedValueOnce({ status: 'unknown', logical_message_id: 'unknown-1' });
    fireEvent.change(input, { target: { value: '結果を確認する本文' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    await screen.findByRole('alert');
    expect(input).toHaveValue('結果を確認する本文');
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(api.sendMessage).toHaveBeenCalledTimes(1);
    update({ ...initial, pending: [{ logical_message_id: 'unknown-1', status: 'sent', created_at: new Date().toISOString(), can_retry: false }] });
    await waitFor(() => expect(input).toHaveValue(''));
  });

  it('retains an offline draft across settings navigation', async () => {
    const { api, input, initial, update } = await fixture();
    update({ ...initial, connection: { status: 'disconnected' } });
    fireEvent.change(input, { target: { value: 'オフラインの下書き' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(api.sendMessage).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: '送信' })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: '接続設定を開く' }));
    fireEvent.click(screen.getByRole('button', { name: '設定を閉じる' }));
    expect(input).toHaveValue('オフラインの下書き');
  });
});

describe('trusted display and connection state', () => {
  it('groups the Japanese Portal permissions and marks attachment access as optional for chat', async () => {
    const { initial, update } = await fixture();
    update({ ...initial, config: { ...initial.config, token_registered: false } });
    fireEvent.click(screen.getByRole('button', { name: '接続設定を開く' }));
    const guide = screen.getByText(/自分専用の Discord Bot を準備する/).closest('details')!;
    expect(guide).toHaveAttribute('open');
    expect(guide).toHaveTextContent('OAuth2 URLジェネレーター');
    expect(guide).toHaveTextContent('変更を保存');
    const permissions = within(guide).getByText(/「Botの権限」で/);
    expect(permissions).toHaveTextContent(/一般権限.*「チャンネルを表示」/);
    expect(permissions).toHaveTextContent(/テキストの権限.*「メッセージを送る」「メッセージ履歴を読む」/);
    expect(permissions).toHaveTextContent(/画像を送る場合だけ.*「ファイルを添付」/);
  });

  it('renders message content as text without HTML or remote images', async () => {
    const { initial, update } = await fixture();
    const payload = '<img src="https://example.invalid/tracker" onerror="alert(1)"><script>secret()</script>';
    update({ ...initial, messages: [{ id: 'html', author_id: '2', display_name: '相手', timestamp: new Date().toISOString(), body: payload, own: false }] });
    expect(screen.getByText(payload)).toBeInTheDocument();
    expect(document.querySelector('img')).toBeNull();
    expect(document.querySelector('script')).toBeNull();
  });

  it('shows unknown key and signature failures without displaying their unverified bodies', async () => {
    const { initial, update } = await fixture();
    update({ ...initial, connection: { status: 'configuration_error', error: 'Botに「メッセージを送る」を許可してください。' }, messages: [
      { id: 'bad', author_id: '2', display_name: '偽名', timestamp: new Date().toISOString(), body: '未検証本文', error: '署名が一致しません。本文を表示しません。', own: false },
      { id: 'key', author_id: '3', display_name: '不明', timestamp: new Date().toISOString(), error: '未知の鍵です。新しい招待を読み込んでください。', own: false },
    ] });
    expect(screen.getByText('署名が一致しません。本文を表示しません。')).toBeInTheDocument();
    expect(screen.getByText('未知の鍵です。新しい招待を読み込んでください。')).toBeInTheDocument();
    expect(screen.queryByText('未検証本文')).not.toBeInTheDocument();
    expect(screen.queryByText('偽名')).not.toBeInTheDocument();
    expect(screen.getByText(/「メッセージを送る」を許可/)).toBeInTheDocument();
  });

  it('clears the token field immediately when dispatched, even if connection fails', async () => {
    const { api } = await fixture();
    let reject!: (reason: Error) => void;
    api.connect = vi.fn(() => new Promise<Snapshot>((_resolve, rejected) => { reject = rejected; }));
    fireEvent.click(screen.getByRole('button', { name: '接続設定を開く' }));
    const field = screen.getByLabelText(/Bot トークン/);
    fireEvent.change(field, { target: { value: 'TEST_ONLY_NOT_A_REAL_TOKEN' } });
    fireEvent.click(screen.getByRole('button', { name: '保存して接続を確認' }));
    expect(field).toHaveValue('');
    expect(api.connect).toHaveBeenCalledWith('TEST_ONLY_NOT_A_REAL_TOKEN', expect.any(String), expect.any(String));
    await act(async () => reject(new Error('トークンが無効です。')));
    expect(await screen.findByRole('alert')).toHaveTextContent('トークンが無効');
    expect(field).toHaveValue('');
  });

  it('never renders arbitrary secret-bearing error objects', async () => {
    const { api, input } = await fixture();
    vi.mocked(api.sendMessage).mockRejectedValueOnce({ token: 'SECRET_MARKER', body: 'PRIVATE_BODY' });
    fireEvent.change(input, { target: { value: '送信' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    await screen.findByRole('alert');
    expect(document.body.textContent).not.toContain('SECRET_MARKER');
    expect(document.body.textContent).not.toContain('PRIVATE_BODY');
  });
});



describe('history scrolling', () => {
  it('does not jump to the bottom when new messages arrive while reading older history', async () => {
    const { initial, update } = await fixture();
    const viewport = document.querySelector('.message-scroll') as HTMLDivElement;
    Object.defineProperty(viewport, 'scrollHeight', { configurable: true, value: 1200 });
    Object.defineProperty(viewport, 'clientHeight', { configurable: true, value: 400 });
    viewport.scrollTop = 120;
    fireEvent.scroll(viewport);
    update({ ...initial, messages: [...initial.messages, { id: 'new', author_id: '2', display_name: '相手', timestamp: new Date().toISOString(), body: '新着', own: false }] });
    expect(viewport.scrollTop).toBe(120);
    expect(screen.getByRole('button', { name: '新しいメッセージ ↓' })).toBeInTheDocument();
  });

  it('preserves the visible position when earlier messages are prepended', async () => {
    const { initial, api } = await fixture();
    const viewport = document.querySelector('.message-scroll') as HTMLDivElement;
    let height = 1200;
    Object.defineProperty(viewport, 'scrollHeight', { configurable: true, get: () => height });
    Object.defineProperty(viewport, 'clientHeight', { configurable: true, value: 400 });
    viewport.scrollTop = 50;
    fireEvent.scroll(viewport);
    api.loadOlder = vi.fn(async () => {
      height = 1500;
      return { ...initial, messages: [{ id: 'older', author_id: '2', display_name: '相手', timestamp: '2026-10-21T09:00:00+09:00', body: '以前の会話', own: false }, ...initial.messages] };
    });
    fireEvent.click(screen.getByRole('button', { name: '以前のメッセージを読み込む' }));
    await screen.findByText('以前の会話');
    expect(viewport.scrollTop).toBe(350);
  });
});


describe('transfer trust and restore confirmation', () => {
  async function openPreview(kind: 'invite' | 'backup') {
    const fixtureValue = await fixture();
    const { api, initial } = fixtureValue;
    const profile = initial.trusted_profiles[0];
    api.previewImport = vi.fn(async () => ({ preview_id: 'preview-1', kind, room_id: 'restored-room', channel_id: '100000000000000003', profiles: [profile], active_key_id: 'old-key' }));
    api.applyImport = vi.fn(async () => initial);
    fireEvent.click(screen.getByRole('button', { name: '招待・ルーム鍵' }));
    const file = { name: kind + '.age', size: 4, arrayBuffer: async () => new Uint8Array([1, 2, 3, 4]).buffer };
    fireEvent.change(screen.getByLabelText(/暗号化ファイル/), { target: { files: [file] } });
    await screen.findByText(kind + '.age');
    const passphrase = screen.getByLabelText(/^解除コード$/);
    fireEvent.change(passphrase, { target: { value: 'TEST_ONLY_UNLOCK_CODE' } });
    fireEvent.click(screen.getByRole('button', { name: '復号して内容を確認' }));
    await screen.findByRole('heading', { name: kind === 'invite' ? 'ルーム招待の確認' : '個人バックアップの確認' });
    expect(passphrase).toHaveValue('');
    return { ...fixtureValue, profile };
  }

  it('never trusts invitation profiles or activates an imported old key by default', async () => {
    const { api } = await openPreview('invite');
    expect(screen.getByRole('checkbox', { name: /この指紋を別経路で確認しました/ })).not.toBeChecked();
    expect(screen.getByRole('checkbox', { name: /この鍵を送信用に指定する/ })).not.toBeChecked();
    fireEvent.click(screen.getByRole('button', { name: '確認した内容を適用' }));
    await waitFor(() => expect(api.applyImport).toHaveBeenCalledWith('preview-1', [], false));
  });

  it('only registers explicitly confirmed invitation fingerprints', async () => {
    const { api, profile } = await openPreview('invite');
    fireEvent.click(screen.getByRole('checkbox', { name: /この指紋を別経路で確認しました/ }));
    fireEvent.click(screen.getByRole('button', { name: '確認した内容を適用' }));
    await waitFor(() => expect(api.applyImport).toHaveBeenCalledWith('preview-1', [profile.fingerprint], false));
  });

  it('requires explicit backup identity replacement and explains full trust restoration', async () => {
    const { api } = await openPreview('backup');
    expect(screen.queryByRole('checkbox', { name: /この指紋を別経路で確認しました/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('checkbox', { name: /この鍵を送信用に指定する/ })).not.toBeInTheDocument();
    expect(screen.getByText(/以下は復元される信頼済みメンバー/)).toBeInTheDocument();
    const apply = screen.getByRole('button', { name: '確認した内容を適用' });
    expect(apply).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox', { name: /復元後に必ず再入力/ }));
    fireEvent.click(apply);
    await waitFor(() => expect(api.applyImport).toHaveBeenCalledWith('preview-1', [], false));
  });

  it('does not allow an existing room to be silently replaced', async () => {
    await fixture();
    fireEvent.click(screen.getByRole('button', { name: '招待・ルーム鍵' }));
    expect(screen.getByRole('button', { name: '新しいルームを作成' })).toBeDisabled();
    expect(screen.queryByRole('checkbox', { name: /別のルーム/ })).not.toBeInTheDocument();
  });
});


describe('safe retry', () => {
  it('retries a failed submission with the original logical request instead of making new ciphertext', async () => {
    const { api, initial, input, update } = await fixture();
    vi.mocked(api.sendMessage).mockResolvedValueOnce({ status: 'failed', logical_message_id: 'original-request', error: '送信に失敗しました。' });
    api.retrySend = vi.fn(async () => ({ status: 'sent' as const, logical_message_id: 'original-request' }));
    fireEvent.change(screen.getByRole('combobox', { name: 'Discordの投稿形式' }), { target: { value: 'english' } });
    fireEvent.change(input, { target: { value: '失敗しても同じ要求を使う' } });
    fireEvent.keyDown(input, { key: 'Enter' });
    await screen.findByRole('alert');
    update({ ...initial, pending: [{ logical_message_id: 'original-request', status: 'failed', created_at: new Date().toISOString(), can_retry: true }] });
    fireEvent.change(screen.getByRole('combobox', { name: 'Discordの投稿形式' }), { target: { value: 'japanese' } });
    expect(screen.getByRole('button', { name: '送信' })).toBeDisabled();
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(api.sendMessage).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: '同じ投稿を再試行' }));
    await waitFor(() => expect(api.retrySend).toHaveBeenCalledWith('original-request'));
    await waitFor(() => expect(input).toHaveValue(''));
    expect(api.sendMessage).toHaveBeenCalledTimes(1);
  });
});



describe('monotonic snapshots', () => {
  it('does not revive deleted plaintext when an older startup response arrives after a deletion event', async () => {
    const demo = createDemoApi();
    const initial = await demo.snapshot();
    let deliver: ((snapshot: Snapshot) => void) | undefined;
    let finishSnapshot!: (snapshot: Snapshot) => void;
    const api: ChatApi = {
      ...demo, demo: false,
      subscribe: async handler => { deliver = handler; return () => {}; },
      snapshot: () => new Promise<Snapshot>(resolve => { finishSnapshot = resolve; }),
    };
    render(<App api={api}/>);
    await waitFor(() => expect(finishSnapshot).toBeDefined());
    act(() => deliver!({ ...initial, view_revision: '9007199254740994', messages: [] }));
    await screen.findByRole('textbox', { name: 'メッセージ' });
    await act(async () => finishSnapshot({
      ...initial, view_revision: '9007199254740993',
      messages: [{ id: 'deleted', author_id: '2', display_name: '相手', timestamp: new Date().toISOString(), body: '削除された本文を復活させない', own: false }],
    }));
    expect(screen.queryByText('削除された本文を復活させない')).not.toBeInTheDocument();
  });

  it('ignores an older history response that arrives after a newer deletion snapshot', async () => {
    const { initial, api, update } = await fixture();
    let resolve!: (snapshot: Snapshot) => void;
    api.loadOlder = vi.fn(() => new Promise<Snapshot>(finish => { resolve = finish; }));
    fireEvent.click(screen.getByRole('button', { name: '以前のメッセージを読み込む' }));
    update({ ...initial, view_revision: '10', messages: [] });
    await act(async () => resolve({
      ...initial, view_revision: '9',
      messages: [{ id: 'stale', author_id: '2', display_name: '相手', timestamp: new Date().toISOString(), body: '古い履歴の削除済み本文', own: false }],
    }));
    expect(screen.queryByText('古い履歴の削除済み本文')).not.toBeInTheDocument();
  });
});



describe('chat navigation', () => {
  it('opens and closes the member list without losing the draft', async () => {
    const { input } = await fixture();
    fireEvent.change(input, { target: { value: '一覧を開閉しても保持する' } });
    const show = screen.queryByRole('button', { name: 'メンバー一覧を表示' });
    if (show) fireEvent.click(show);
    expect(screen.getByRole('complementary', { name: 'メンバー一覧' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'メンバー一覧を非表示' }));
    expect(screen.queryByRole('complementary', { name: 'メンバー一覧' })).not.toBeInTheDocument();
    expect(input).toHaveValue('一覧を開閉しても保持する');
  });

  it('counts each bot once and never labels trusted peers as online', async () => {
    const { initial, update } = await fixture();
    update({ ...initial, trusted_profiles: [...initial.trusted_profiles, initial.own_profile!, initial.trusted_profiles[0]] });
    const show = screen.queryByRole('button', { name: 'メンバー一覧を表示' });
    if (show) fireEvent.click(show);
    const panel = screen.getByRole('complementary', { name: 'メンバー一覧' });
    expect(within(panel).getByRole('heading', { name: 'メンバー — 2' })).toBeInTheDocument();
    expect(within(panel).getByRole('heading', { name: '信頼済み — 1' })).toBeInTheDocument();
    expect(within(panel).getAllByRole('button', { name: /Haru/ })).toHaveLength(1);
    expect(within(panel).queryByText(/オンライン/)).not.toBeInTheDocument();
  });

  it('opens the implemented room and invitation settings from the rail plus button', async () => {
    await fixture();
    fireEvent.click(screen.getByRole('button', { name: 'ルームの作成・招待を開く' }));
    expect(screen.getByRole('heading', { name: '現在のルーム' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '暗号化した招待を保存' })).toBeInTheDocument();
  });
});
