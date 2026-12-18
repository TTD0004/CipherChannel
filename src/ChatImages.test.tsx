import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from './App';
import { createDemoApi } from './demo';
import { maxImageBytes, packImage, unpackImage } from './imageData';
import type { ChatApi, ImageContent, SendResult, Snapshot } from './types';

let sequence = 0;
const revoke = vi.fn();
const testImage = () => new File([new Uint8Array([137,80,78,71,0,3])], '秘密の写真.png', { type: 'image/png' });
const post = { id: '500', image_id: 'manifest-A', logical_message_id: 'logical-1',
  author_id: '100000000000000002', display_name: 'Haru', timestamp: '2026-12-18T09:00:00Z', own: false };
const ref = { messageId: post.id, imageId: post.image_id };
const send = () => screen.getByRole('button', { name: '送信' });
const input = () => screen.getByRole('textbox', { name: 'メッセージ' });
const fileInput = () => screen.getByLabelText('画像ファイル');
const attach = () => fireEvent.change(fileInput(), { target: { files: [testImage()] } });
const preview = () => screen.findByAltText('送信前の画像');

beforeEach(() => {
  revoke.mockClear();
  localStorage.clear();
  vi.stubGlobal('URL', class extends URL {
    static createObjectURL() { return 'blob:local-image-' + ++sequence; }
    static revokeObjectURL = revoke;
  });
});
afterEach(() => vi.unstubAllGlobals());

async function setup(hasImage = false) {
  const demo = createDemoApi();
  const state = await demo.snapshot();
  if (hasImage) state.messages.push(post);
  let listener: (s: Snapshot) => void = () => {};
  const api: ChatApi = {
    ...demo,
    demo: false,
    snapshot: async () => structuredClone(state),
    subscribe: async handler => { listener = handler; return () => {}; },
    prepareImage: vi.fn(async (file: Blob) => file),
    sendMessage: vi.fn(demo.sendMessage),
    sendImage: vi.fn(async () => ({ status: 'sent' as const, logical_message_id: 'logical-1' })),
    loadImage: vi.fn(async () => ({ body: '説明 <script>alert(1)</script>', file: testImage() })),
    saveImage: vi.fn(async () => true),
    retrySend: vi.fn(async () => ({ status: 'sent' as const, logical_message_id: 'logical-1' })),
  };
  const { unmount } = render(<App api={api}/>);
  await screen.findByRole('textbox', { name: 'メッセージ' });
  const update = (next: Snapshot) => act(() => listener(structuredClone(next)));
  return { api, state, update, unmount };
}

describe('image drafts', () => {
  it.each(['picker','drop','paste','clipboard-item'])('stages one %s image, waits for send, and transmits no file name', async source => {
    const { api } = await setup();
    const file = testImage();
    if (source === 'picker') attach();
    if (source === 'drop') {
      fireEvent.dragEnter(input(), { dataTransfer: { types: ['Files'], files: [file] } });
      expect(screen.getByText('画像を追加')).toBeInTheDocument();
      fireEvent.drop(input(), { dataTransfer: { types: ['Files'], files: [file] } });
    }
    if (source === 'paste') fireEvent.paste(input(), { clipboardData: { files: [file] } });
    if (source === 'clipboard-item') fireEvent.paste(input(), { clipboardData: { files: [], items: [{ kind: 'file', getAsFile: () => file }] } });
    const tile = await preview();
    expect(api.sendImage).not.toHaveBeenCalled();
    expect(api.sendMessage).not.toHaveBeenCalled();
    expect(tile.getAttribute('src')).toMatch(/^blob:/);
    expect(send()).toBeEnabled();
    fireEvent.keyDown(input(), { key: 'Enter' });
    await waitFor(() => expect(api.sendImage).toHaveBeenCalledTimes(1));
    const [data] = vi.mocked(api.sendImage).mock.calls[0];
    expect(data.body).toBe('');
    expect(data.file.size).toBe(file.size);
    expect(data.file).not.toHaveProperty('name');
    expect(screen.queryByAltText('送信前の画像')).toBeNull();
    expect(revoke).toHaveBeenCalled();
    expect(localStorage).toHaveLength(0);
  });

  it('keeps text and format on removal and never falls back to a text post on photo failure', async () => {
    const { api } = await setup();
    vi.mocked(api.sendImage).mockRejectedValueOnce('送信できませんでした');
    fireEvent.change(screen.getByLabelText('Discordの投稿形式'), { target: { value: 'english' } });
    const caption = '日本語😊\n'.repeat(140);
    fireEvent.change(input(), { target: { value: caption } });
    attach();
    await preview();
    expect(screen.queryByText('件に分けて送信', { exact: false })).toBeNull();
    fireEvent.click(send());
    await screen.findByText('送信できませんでした');
    expect(vi.mocked(api.sendImage).mock.calls[0][0].body).toBe(caption);
    expect(input()).toHaveValue(caption);
    expect(api.sendMessage).not.toHaveBeenCalled();
    fireEvent.click(screen.getByLabelText('画像を取り消す'));
    expect(screen.getByLabelText('Discordの投稿形式')).toHaveValue('english');
    expect(input()).toHaveValue(caption);
    expect(screen.queryByAltText('送信前の画像')).toBeNull();
  });

  it('blocks oversized or multiple files and keeps the composer editable when attachment permission is missing', async () => {
    const { api, state, update } = await setup();
    fireEvent.paste(input(), { clipboardData: { files: [testImage(),testImage()] } });
    expect(screen.getByRole('alert')).toHaveTextContent('1枚');
    fireEvent.drop(input(), { dataTransfer: { files: [{ size: maxImageBytes+1 }] } });
    expect(screen.getByRole('alert')).toHaveTextContent('8 MiB');
    expect(api.prepareImage).not.toHaveBeenCalled();
    vi.mocked(api.prepareImage).mockRejectedValueOnce('画像を読み込めません');
    attach();
    await screen.findByText('画像を読み込めません');
    expect(screen.queryByAltText('送信前の画像')).toBeNull();
    update({ ...state, config: { ...state.config, can_attach_files: false } });
    attach();
    await preview();
    expect(screen.getByRole('alert')).toHaveTextContent('ファイルを添付');
    fireEvent.change(input(), { target: { value: 'テキスト' } });
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(api.sendImage).not.toHaveBeenCalled();
    expect(send()).toBeDisabled();
    fireEvent.click(screen.getByLabelText('画像を取り消す'));
    expect(send()).toBeEnabled();
  });

  it('retains drafts offline, respects IME and the caption limit, and keeps later edits during posting', async () => {
    const { api, state, update } = await setup();
    update({ ...state, connection: { status: 'disconnected' } });
    attach();
    await preview();
    expect(send()).toBeDisabled();
    update(state);
    fireEvent.change(input(), { target: { value: 'a'.repeat(16_385) } });
    expect(send()).toBeDisabled();
    fireEvent.change(input(), { target: { value: '送信文' } });
    fireEvent.keyDown(input(), { key: 'Enter', isComposing: true });
    fireEvent.keyDown(input(), { key: 'Enter', shiftKey: true });
    expect(api.sendImage).not.toHaveBeenCalled();
    let confirm!: (s: SendResult) => void;
    vi.mocked(api.sendImage).mockImplementationOnce(() => new Promise(resolve => { confirm = resolve; }));
    fireEvent.click(send());
    fireEvent.change(input(), { target: { value: '次の文' } });
    await act(async () => confirm({ status: 'sent', logical_message_id: 'abc' }));
    expect(input()).toHaveValue('次の文');
    expect(screen.queryByAltText('送信前の画像')).toBeNull();
  });

  it('retains an unknown image until an explicit retry confirms its logical ID', async () => {
    const { api, state, update } = await setup();
    vi.mocked(api.sendImage).mockResolvedValueOnce({ status: 'unknown', logical_message_id: 'logical-1' });
    attach();
    await preview();
    fireEvent.click(send());
    await screen.findByRole('alert');
    expect(send()).toBeDisabled();
    update({ ...state, pending: [{ logical_message_id: 'logical-1', status: 'unknown', created_at: 'today', can_retry: true }] });
    fireEvent.click(screen.getByText('同じ投稿を再試行'));
    await waitFor(() => expect(screen.queryByAltText('送信前の画像')).toBeNull());
    expect(api.retrySend).toHaveBeenCalledWith('logical-1');
    expect(api.sendImage).toHaveBeenCalledTimes(1);
  });

  it('does not attach from the settings form, navigate via drop, or swallow normal text paste', async () => {
    const { api } = await setup();
    expect(fireEvent.paste(input(), { clipboardData: { files: [], items: [{kind:'string'}] } })).toBe(true);
    expect(fireEvent.drop(input(), { dataTransfer: { files: [], types: ['text/uri-list'] } })).toBe(false);
    fireEvent.click(screen.getByLabelText('接続設定を開く'));
    fireEvent.paste(document, { clipboardData: { files: [testImage()] } });
    expect(api.prepareImage).not.toHaveBeenCalled();
  });
});

describe('verified attachment rendering', () => {
  it('loads only near the viewport, releases distant previews and keeps the viewer alive', async () => {
    let intersect!: (visible: boolean) => void;
    const disconnect = vi.fn();
    vi.stubGlobal('IntersectionObserver', class {
      constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
        intersect = isIntersecting => callback([{ isIntersecting }]);
      }
      observe() {}
      disconnect = disconnect;
    });
    const { api } = await setup(true);
    expect(api.loadImage).not.toHaveBeenCalled();
    act(() => intersect(true));
    const thumb = await screen.findByAltText('Haru の画像');
    const url = thumb.getAttribute('src');
    act(() => intersect(false));
    expect(screen.queryByAltText('Haru の画像')).toBeNull();
    expect(revoke).toHaveBeenCalledWith(url);
    act(() => intersect(true));
    fireEvent.click(await screen.findByAltText('Haru の画像'));
    await waitFor(() => expect(screen.getByText('原寸表示')).toBeEnabled());
    const image = screen.getByAltText('拡大した画像');
    Object.defineProperty(image, 'naturalWidth', { value: 128 });
    fireEvent.load(image);
    expect(image).toHaveAttribute('width','256');
    fireEvent.click(image);
    expect(image).not.toHaveAttribute('width');
    expect(disconnect).toHaveBeenCalled();
    expect(api.loadImage).toHaveBeenCalledTimes(3);
  });

  it('renders local previews, keeps captions as text and saves only on explicit request', async () => {
    const { api, state, update } = await setup(true);
    const thumb = await screen.findByRole('button', {name:'Haru の画像を拡大'});
    expect(api.loadImage).toHaveBeenCalledWith(ref, false);
    expect(screen.getByText('説明 <script>alert(1)</script>')).toBeVisible();
    expect(document.querySelector('.chat-image script')).toBeNull();
    expect(api.saveImage).not.toHaveBeenCalled();
    fireEvent.click(thumb);
    await waitFor(() => expect(screen.getByText('原寸表示')).toBeEnabled());
    expect(api.loadImage).toHaveBeenCalledWith(ref, true);
    fireEvent.click(screen.getByText('原寸表示'));
    expect(screen.getByText('全体を表示')).toHaveAttribute('aria-pressed','true');
    fireEvent.click(screen.getByText('保存'));
    await screen.findByText('画像を保存しました。');
    expect(api.saveImage).toHaveBeenCalledWith(ref);
    update({ ...state, messages: state.messages.filter(m => m.id !== post.id) });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByAltText('Haru の画像')).toBeNull();
    expect(revoke).toHaveBeenCalled();
  });

  it('discards stale replies on edits and does not load images with failed verification', async () => {
    const { api, state, update } = await setup();
    let late!: (s: ImageContent) => void;
    vi.mocked(api.loadImage).mockImplementationOnce(() => new Promise(resolve => { late = resolve; }));
    update({ ...state, messages: [post] });
    await waitFor(() => expect(api.loadImage).toHaveBeenCalledTimes(1));
    update({ ...state, messages: [{...post, error:'署名エラー', image_id:'changed'}] });
    await act(async () => late({ file:testImage(),body:'古い説明' }));
    expect(screen.getByText('署名エラー')).toBeInTheDocument();
    expect(screen.queryByText('古い説明')).toBeNull();
    expect(api.loadImage).toHaveBeenCalledTimes(1);
  });

  it('allows manual reloading after an error without repeated background requests', async () => {
    const { api, state, update } = await setup();
    vi.mocked(api.loadImage).mockRejectedValueOnce('画像の署名を検証できません。');
    update({ ...state, messages: [post] });
    const retry = await screen.findByText('画像を再読み込み');
    update({ ...state, messages: [{...post}] });
    expect(api.loadImage).toHaveBeenCalledTimes(1);
    fireEvent.click(retry);
    await screen.findByAltText('Haru の画像');
    expect(api.loadImage).toHaveBeenCalledTimes(2);
  });
});

it('uses big-endian UTF-8 caption lengths and bounded raw image IPC', async () => {
  const body = '字😊';
  const packet = await packImage({ body, file: testImage() });
  expect([...packet.slice(0,2)]).toEqual([0,7]);
  const response = new Uint8Array([1,...packet]);
  const unpacked = unpackImage(response.buffer);
  expect(unpacked.body).toBe(body);
  expect(unpacked.file.type).toBe('image/png');
  expect(unpacked.file.size).toBe(testImage().size);
  expect(response.every(x => x === 0)).toBe(true);
  expect(() => unpackImage(new Uint8Array([0,0,0,5]).buffer)).toThrow();
  expect(() => unpackImage(new Uint8Array([1,0,9,5]).buffer)).toThrow();
  await expect(packImage({ body: 'x'.repeat(16_385), file: testImage() })).rejects.toThrow();
});
