import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { KeyboardEvent, ReactNode } from 'react';
import { api as defaultApi } from './api';
import type { ChatApi, ConnectionStatus, MessageFormat, Snapshot, ViewMessage } from './types';
import { parseFormat, postPlan, readFormat, rememberFormat } from './messageFormat';
import { Settings } from './Settings';
import { ChatImage, useImageDraft } from './ChatImages';
import './chat.css';

export function Icon({ name, size = 20 }: { name: 'lock' | 'chat' | 'settings' | 'arrow' | 'chevron' | 'shield' | 'users' | 'close' | 'key' | 'plus' | 'download' | 'hash'; size?: number }) {
  const paths: Record<typeof name, ReactNode> = {
    lock: <><rect x="5" y="10" width="14" height="11" rx="3"/><path d="M8 10V7a4 4 0 0 1 8 0v3M12 14v3"/></>,
    chat: <path d="M20 11.5a7.5 7.5 0 0 1-7.5 7.5H5l-3 3V11.5A7.5 7.5 0 0 1 9.5 4h3a7.5 7.5 0 0 1 7.5 7.5Z"/>,
    settings: <><path d="m9 3-.6 2.3-2 .9L4.2 5.5 2.7 8l1.7 1.7-.2 2.3L2 13l1 3 2.5.1 1.5 1.7-.3 2.5 2.8 1.1 1.7-1.9 2.3-.1 1.8 1.7 2.5-1.5-.6-2.4 1-2 2.3-.7V11l-2.2-.9-.8-2.2.8-2.2-2.5-1.6-2 1.4-2.2-.4L12 3Z"/><circle cx="11" cy="12" r="3"/></>,
    arrow: <><path d="m5 12 14-7-5 14-3-6-6-1Z"/><path d="m11 13 8-8"/></>,
    chevron: <path d="m9 5 7 7-7 7"/>,
    shield: <><path d="m12 3 8 3v6c0 5-8 9-8 9S4 17 4 12V6l8-3Z"/><path d="m8 12 3 3 5-6"/></>,
    users: <><circle cx="9" cy="8" r="3"/><path d="M3 21v-3a6 6 0 0 1 12 0v3M16 5a3 3 0 0 1 0 6M17 15a5 5 0 0 1 4 5"/></>,
    close: <path d="m6 6 12 12M18 6 6 18"/>,
    key: <><circle cx="8" cy="8" r="4"/><path d="m11 11 10 10m-5-5 3-3m-6 0 3-3"/></>,
    plus: <path d="M12 5v14M5 12h14"/>,
    download: <><path d="M12 3v12m-5-5 5 5 5-5M4 17v4h16v-4"/></>,
    hash: <path d="M9 3 7 21M17 3l-2 18M4 8h17M3 16h17"/>,
  };
  return <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.65" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">{paths[name]}</svg>;
}

export const connectionLabels: Record<ConnectionStatus, string> = {
  connected: '接続済み', connecting: '接続中', reconnecting: '再接続中', disconnected: '切断', configuration_error: '設定を確認',
};
export function errorText(error: unknown): string {
  if (typeof error === 'string') return error;
  if (error instanceof Error) return error.message;
  // Never render arbitrary exception/configuration objects, which may contain secrets.
  return '操作を完了できませんでした。設定と接続状態を確認してください。';
}
const sendLabels = { queued: '送信待ち', sending: '送信中', sent: '送信済み', failed: '送信失敗', unknown: '送信結果を確認中' };
const time = (value: string) => {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '日時不明' : date.toLocaleTimeString('ja-JP', { hour: '2-digit', minute: '2-digit' });
};
const day = (value: string) => {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? '日時不明' : date.toLocaleDateString('ja-JP', { month: 'long', day: 'numeric', weekday: 'short' });
};

function Message({ message, status, api, connected, onResize }: {
  message: ViewMessage; status?: string; api: ChatApi; connected: boolean; onResize(): void;
}) {
  const incomplete = (message.parts_received ?? 1) < (message.parts_total ?? 1);
  return <article className={'message' + (message.error ? ' message-error' : '')}>
    <div className={'avatar ' + (message.own ? 'avatar-self' : 'avatar-peer')}>{message.error ? <Icon name="shield" /> : Array.from(message.display_name)[0] || '?'}</div>
    <div className="message-content">
      <div className="message-meta"><strong>{message.error ? '検証できないメッセージ' : message.display_name}</strong>{message.own && <span className="you-label">あなた</span>}<time dateTime={message.timestamp}>{time(message.timestamp)}</time></div>
      {message.error ? <p className="verification-error">{message.error}</p>
        : incomplete ? <p className="incomplete-message">分割メッセージを {message.parts_received} / {message.parts_total} 件受信。すべてそろうと表示します。</p>
        : message.image_id ? <ChatImage key={message.image_id} messageId={message.id} imageId={message.image_id}
            api={api} author={message.display_name} connected={connected} onResize={onResize}/>
        : <p className="message-body">{message.body}</p>}
      {message.own && !message.error && !incomplete && <span className="delivery-status">✓ {status || '送信済み'}</span>}
    </div>
  </article>;
}

export default function App({ api = defaultApi }: { api?: ChatApi }) {
  const [state, setState] = useState<Snapshot | null>(null);
  const acceptSnapshot = useCallback((incoming: Snapshot) => {
    setState(current => {
      const revision = (value: Snapshot) => /^\d+$/.test(value.view_revision || '') ? BigInt(value.view_revision!) : 0n;
      return current && revision(incoming) < revision(current) ? current : incoming;
    });
  }, []);
  const [loadError, setLoadError] = useState('');
  const [settings, setSettings] = useState<'connection' | 'profiles' | 'room' | null>(null);
  const [membersOpen, setMembersOpen] = useState(() => window.innerWidth > 1050);
  const [channelsExpanded, setChannelsExpanded] = useState(true);
  const [draft, setDraft] = useState('');
  const [format, setFormat] = useState<MessageFormat>(() => api.demo ? 'standard' : readFormat());
  const plan = postPlan(draft, format, state?.config.standard_post_bytes);
  const tooLong = plan.count === 0;
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState('');
  const [unresolvedDraft, setUnresolvedDraft] = useState<{ body: string; id: string; imageId?: number } | null>(null);
  const [retrying, setRetrying] = useState(false);
  const retryInFlight = useRef(false);
  const [olderLoading, setOlderLoading] = useState(false);
  const [newMessages, setNewMessages] = useState(false);
  const composing = useRef(false);
  const compositionEndAt = useRef(-Infinity);
  const sendInFlight = useRef(false);
  const scroll = useRef<HTMLDivElement>(null);
  const composerInput = useRef<HTMLTextAreaElement>(null);
  const followBottom = useRef(true);
  const previousLastId = useRef<string | undefined>(undefined);
  const anchor = useRef<{ firstId?: string; height: number; top: number } | null>(null);
  const focusComposer = useCallback(() => composerInput.current?.focus(), []);
  const onImageResize = useCallback(() => {
    if (followBottom.current && scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  }, []);
  const { image, checking, tile, button, overlay, clearSent } = useImageDraft(
    api, [state?.config.channel_id, state?.config.room_id].join('/'), !!settings || !state,
    sending || retrying, setSendError, focusComposer,
  );
  useLayoutEffect(() => {
    // The tray, wrapping captions and a newly decoded thumbnail can all change
    // the viewport after React has committed a message. Follow only readers
    // who were already at the bottom.
    const viewport = scroll.current;
    if (!viewport || typeof ResizeObserver === 'undefined') return;
    const resize = new ResizeObserver(onImageResize);
    resize.observe(viewport);
    const messages = viewport.querySelector('.messages');
    if (messages) resize.observe(messages);
    return () => resize.disconnect();
  }, [state !== null, onImageResize]);
  useLayoutEffect(onImageResize, [image, checking, onImageResize]);

  const resizeComposer = useCallback(() => {
    const element = composerInput.current;
    if (!element) return;
    element.style.height = 'auto';
    const contentHeight = element.scrollHeight;
    element.style.height = Math.min(200, Math.max(48, contentHeight)) + 'px';
    element.style.overflowY = contentHeight > 200 ? 'auto' : 'hidden';
  }, []);

  useLayoutEffect(resizeComposer, [draft, state !== null, membersOpen, resizeComposer]);

  useEffect(() => {
    const adaptMembers = () => {
      if (window.innerWidth <= 1050) setMembersOpen(false);
      resizeComposer();
    };
    window.addEventListener('resize', adaptMembers);
    return () => window.removeEventListener('resize', adaptMembers);
  }, [resizeComposer]);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    // Subscription is established first, so startup does not miss a state change.
    void (async () => {
      try {
        unlisten = await api.subscribe(value => { if (!cancelled) acceptSnapshot(value); });
        if (cancelled) { unlisten(); return; }
        const value = await api.snapshot();
        if (!cancelled) acceptSnapshot(value);
      } catch (error) { if (!cancelled) setLoadError(errorText(error)); }
    })();
    return () => { cancelled = true; unlisten?.(); };
  }, [api, acceptSnapshot]);

  useLayoutEffect(() => {
    const element = scroll.current;
    if (!element || !state) return;
    const firstId = state.messages[0]?.id;
    const lastId = state.messages.at(-1)?.id;
    if (anchor.current && firstId !== anchor.current.firstId) {
      element.scrollTop = anchor.current.top + element.scrollHeight - anchor.current.height;
      anchor.current = null;
    } else if (followBottom.current) {
      element.scrollTop = element.scrollHeight;
    } else if (lastId && previousLastId.current && lastId !== previousLastId.current) {
      setNewMessages(true);
    }
    previousLastId.current = lastId;
  }, [state]);

  useEffect(() => {
    if (!unresolvedDraft || !state) return;
    const result = state.pending.find(item => item.logical_message_id === unresolvedDraft.id);
    if (result?.status === 'sent' || state.messages.some(item => item.own && item.logical_message_id === unresolvedDraft.id && !item.error && (item.body != null || !!item.image_id) && (item.parts_received ?? 1) === (item.parts_total ?? 1))) {
      setDraft(current => current === unresolvedDraft.body ? '' : current);
      clearSent(unresolvedDraft.imageId);
      setUnresolvedDraft(null);
      setSendError('');
    }
  }, [state, unresolvedDraft, clearSent]);

  const canSend = !!state && state.connection.status === 'connected' && !!state.config.active_key_id && !!state.config.room_id;
  const missingPermission = !!image && state?.config.can_attach_files === false;
  const sameDraft = unresolvedDraft && (image ? image.id === unresolvedDraft.imageId
    : unresolvedDraft.imageId === undefined && unresolvedDraft.body === draft);
  const blocked = !canSend || (!image && !draft.trim()) || tooLong || sending || retrying || checking || missingPermission || !!sameDraft;
  function changeFormat(value: string) {
    const next = parseFormat(value);
    setFormat(next);
    if (!api.demo) rememberFormat(next);
  }
  async function send() {
    if (blocked || sendInFlight.current || retryInFlight.current) return;
    const body = draft;
    sendInFlight.current = true;
    setSending(true);
    setSendError('');
    try {
      const result = image ? await api.sendImage({ file: image.file, body }) : await api.sendMessage(body, format);
      if (result.status === 'sent') {
        setDraft(current => current === body ? '' : current);
        clearSent(image?.id);
      } else if (result.status === 'unknown') {
        setUnresolvedDraft({ body, id: result.logical_message_id, imageId: image?.id });
        setSendError(result.error || '送信結果を確認中です。本文を保持しています。同じ投稿を新規送信せず、履歴との照合を待ってください。');
      } else {
        setUnresolvedDraft({ body, id: result.logical_message_id, imageId: image?.id });
        setSendError(result.error || '送信に失敗しました。本文を保持しています。「同じ投稿を再試行」から再送してください。');
      }
    } catch (error) { setSendError(errorText(error)); }
    finally { sendInFlight.current = false; setSending(false); }
  }
  function keyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.key !== 'Enter' || event.shiftKey) return;
    if (composing.current || event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229 || performance.now() - compositionEndAt.current < 80) return;
    event.preventDefault();
    void send();
  }
  async function loadOlder() {
    if (!state || olderLoading) return;
    const element = scroll.current;
    if (element) anchor.current = { firstId: state.messages[0]?.id, height: element.scrollHeight, top: element.scrollTop };
    followBottom.current = false;
    setOlderLoading(true);
    try { acceptSnapshot(await api.loadOlder()); }
    catch (error) { setSendError(errorText(error)); anchor.current = null; }
    finally { setOlderLoading(false); }
  }
  async function retry(id: string) {
    if (retryInFlight.current || sendInFlight.current) return;
    retryInFlight.current = true;
    setRetrying(true);
    setSendError('');
    try {
      const result = await api.retrySend(id);
      if (result.status === 'sent' && unresolvedDraft?.id === id) {
        setDraft(current => current === unresolvedDraft.body ? '' : current);
        clearSent(unresolvedDraft.imageId);
        setUnresolvedDraft(null);
      } else if (result.error) setSendError(result.error);
    } catch (error) { setSendError(errorText(error)); }
    finally { retryInFlight.current = false; setRetrying(false); }
  }
  function latest() {
    followBottom.current = true;
    setNewMessages(false);
    if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  }

  if (!state) return <main className="startup"><div className="brand-mark"><Icon name="lock" size={28}/></div><h1>CipherChannel</h1><p role={loadError ? 'alert' : 'status'}>{loadError || 'ローカルプロフィールを読み込んでいます…'}</p></main>;
  const { config, connection } = state;
  const name = config.channel_name || (config.channel_id ? 'チャット' : '未設定');
  const trustedMembers = Array.from(new Map(state.trusted_profiles.filter(profile => profile.bot_id !== state.own_profile?.bot_id).map(profile => [profile.bot_id, profile])).values());
  const memberCount = trustedMembers.length + (state.own_profile ? 1 : 0);
  const unresolved = state.pending.filter(item => item.status !== 'sent');
  return <div className="app-shell">
    <nav className="server-rail" aria-label="ルーム切り替え">
      <button className="server-icon app-home" aria-label="CipherChannel チャットへ" title="CipherChannel" onClick={() => setSettings(null)}>C</button>
      <div className="rail-divider"/>
      <button className="server-icon selected-server" aria-label={name + ' のチャット'} title={name} onClick={() => setSettings(null)}><Icon name="lock" size={24}/></button>
      <button className="server-icon add-room" aria-label="ルームの作成・招待を開く" title="ルームの作成・招待" onClick={() => setSettings('room')}><Icon name="plus" size={25}/></button>
    </nav>
    <aside className="sidebar" aria-label="チャンネル">
      <button className="server-heading" onClick={() => setSettings('room')} title="ルーム設定"><span>CipherChannel</span><Icon name="chevron" size={17}/></button>
      <div className="channel-navigation">
        <button className="channel-category" aria-expanded={channelsExpanded} aria-controls="channel-list" onClick={() => setChannelsExpanded(value => !value)}><Icon name="chevron" size={12}/><span>テキストチャンネル</span></button>
        {channelsExpanded && <div id="channel-list"><button className="room-nav active" onClick={() => setSettings(null)}><Icon name="hash" size={22}/><span>{name}</span><Icon name="lock" size={14}/></button></div>}
        <div className="sidebar-section">
          <span className="section-label">ルーム管理</span>
          <button className="nav-item" onClick={() => setSettings('profiles')}><Icon name="users"/><span>メンバーと信頼</span><span className="nav-count">{memberCount}</span></button>
          <button className="nav-item" onClick={() => setSettings('room')}><Icon name="key"/><span>招待・ルーム鍵</span></button>
          <button className="nav-item" onClick={() => setSettings('connection')}><Icon name="settings"/><span>接続設定</span></button>
        </div>
      </div>
      <div className="sidebar-spacer"/>
      <div className="self-profile"><div className="avatar avatar-self">{Array.from(config.display_name || 'あなた')[0]}</div><div><strong>{config.display_name || 'あなた'}</strong><span className={'connection-mini ' + connection.status}><i/>{connectionLabels[connection.status]}</span></div><button className="icon-button" title="接続設定" aria-label="接続設定を開く" onClick={() => setSettings('connection')}><Icon name="settings" size={20}/></button></div>
    </aside>
    <main className="chat-workspace">
      <header className="chat-header">
        <Icon name="hash" size={24}/>
        <div className="header-title"><h1>{name}</h1><p>{config.channel_id ? 'チャンネル ' + config.channel_id : 'Bot とチャンネルを設定してください'}</p></div>
        <div className={'connection-badge ' + connection.status}><i/>{connectionLabels[connection.status]}</div>
        <button className={'header-icon ' + (membersOpen ? 'is-active' : '')} aria-label={membersOpen ? 'メンバー一覧を非表示' : 'メンバー一覧を表示'} aria-expanded={membersOpen} aria-controls="member-list" title="メンバー一覧" onClick={() => setMembersOpen(value => !value)}><Icon name="users" size={23}/></button>
        <button className="header-icon" aria-label="ルーム設定を開く" title="ルーム設定" onClick={() => setSettings('room')}><Icon name="settings" size={22}/></button>
      </header>
      {api.demo && <div className="demo-banner"><span>デモ</span>ブラウザープレビュー · Discord への送信・秘密情報の保存は行いません。</div>}
      {(connection.error || connection.status === 'disconnected' || connection.status === 'reconnecting') && <div className="connection-notice" role="status"><Icon name="shield" size={18}/><span>{connection.error || (connection.status === 'reconnecting' ? '接続を復旧しています。履歴を確認してから送信を再開します。' : '切断中です。入力した下書きは、このアプリを閉じるまで保持されます。')}</span><button onClick={() => setSettings('connection')}>設定を開く</button></div>}
      <div className="chat-body">
      <section className="chat-main" aria-label="チャット">
      <div className="message-scroll" ref={scroll} onScroll={() => {
        if (!scroll.current) return;
        const value = scroll.current;
        followBottom.current = value.scrollHeight - value.scrollTop - value.clientHeight < 64;
        if (followBottom.current) setNewMessages(false);
      }}>
        {!config.room_id && <section className="initial-setup"><h2>初回設定</h2><p>Bot を接続し、ルームを作成するか招待を読み込んでください。</p><button className="primary-button" onClick={() => setSettings(config.bot_id ? 'room' : 'connection')}>設定を開く <Icon name="chevron" size={17}/></button></section>}
        {state.has_more && <div className="load-history"><button onClick={() => void loadOlder()} disabled={olderLoading}>{olderLoading ? '履歴を読み込み中…' : '以前のメッセージを読み込む'}</button></div>}
        <section className="messages" aria-label="メッセージ一覧" aria-live="polite" aria-relevant="additions text">
          {state.messages.map((message, index) => <div key={message.id}>{(index === 0 || day(message.timestamp) !== day(state.messages[index - 1].timestamp)) && <div className="date-divider"><span>{day(message.timestamp)}</span></div>}<Message message={message} api={api} connected={connection.status === 'connected'} onResize={onImageResize} status={sendLabels[state.pending.find(item => item.logical_message_id === message.logical_message_id)?.status || 'sent']}/></div>)}
        </section>
      </div>
      <div className="composer-wrap">
        {newMessages && <button className="new-messages" onClick={latest}>新しいメッセージ ↓</button>}
        {unresolved.length > 0 && <div className="pending-list">{unresolved.map(item => {
          const split = (item.parts_total ?? 1) > 1;
          const active = (sending || retrying) && item.status === 'queued';
          return <div key={item.logical_message_id} className={'pending-item ' + item.status}>
            <span>{active ? '送信中' : sendLabels[item.status]}{split && ' · ' + item.parts_sent + ' / ' + item.parts_total + '件送信済み'}{item.error && ' · ' + item.error}</span>
            {item.can_retry && !active && <button disabled={retrying || sending || !canSend} onClick={() => void retry(item.logical_message_id)}>{split ? '残りを再試行' : '同じ投稿を再試行'}</button>}
          </div>;
        })}</div>}
        {sendError && <div className="inline-error" role="alert">{sendError}</div>}
        {tooLong && <div className="inline-error" id="post-limit-error" role="alert">本文はUTF-8で16,384バイトまでです。下書きを短くしてください。</div>}
        {missingPermission && <div className="inline-error" role="alert">Botに「ファイルを添付」権限を付けて再接続してください。画像を取り消すと本文だけ送れます。</div>}
        {tile}
        <form className={'composer' + (!canSend ? ' composer-disabled' : '')} onSubmit={event => { event.preventDefault(); void send(); }}>
          {button}
          <textarea ref={composerInput} aria-label="メッセージ" aria-invalid={tooLong} aria-describedby={tooLong ? 'post-limit-error' : undefined} placeholder={image ? '画像に説明を追加（任意）' : config.room_id ? '# ' + name + ' にメッセージを送る' : 'ルームの設定が完了すると送信できます'} rows={1} value={draft} onChange={event => setDraft(event.target.value)} onKeyDown={keyDown} onCompositionStart={() => { composing.current = true; }} onCompositionEnd={() => { composing.current = false; compositionEndAt.current = performance.now(); }} autoComplete="off" spellCheck={false}/>
          <div className="composer-tools"><button className="send-button" type="submit" disabled={blocked}>{sending ? '送信中' : '送信'}<Icon name="arrow" size={18}/></button></div>
        </form>
        <div className="composer-footnote">
          {image ? <div className="image-status" title="元の画像を送ります。写真に位置情報が含まれる場合は相手にも伝わります。"><Icon name="lock" size={13}/>
            {sending ? '画像を暗号化して送信中…' : '暗号化ファイルとして送信 · 受信は v0.4.0 以降'}
            {draft && <span>{plan.bytes.toLocaleString('ja-JP')} / 16,384 バイト</span>}</div> : <>
          <label className="post-format" title="単語形式は v0.2.0 以降、分割メッセージは v0.3.0 以降で読めます。">
            <Icon name="lock" size={13}/>Discord表示
            <select aria-label="Discordの投稿形式" value={format} disabled={sending || retrying} onChange={event => changeFormat(event.target.value)}>
              <option value="standard">標準</option>
              <option value="japanese">ひらがな</option>
              <option value="english">英単語</option>
            </select>
          </label>
          {tooLong ? <output className="post-size over-limit" aria-label="Discord投稿の長さ">{plan.bytes.toLocaleString('ja-JP')} / 16,384バイト</output>
          : plan.count > 1 ? <output className="post-size split-posts" aria-label="Discord投稿の長さ">
            <strong>{plan.count}件に分けて送信</strong>
            <span>1件最大{plan.characters.toLocaleString('ja-JP')}文字</span>
            <span>受信は v0.3.0 以降</span>
          </output> : format !== 'standard' ? <>
            {!draft && <div className="post-example">{format === 'japanese' ? '例　ことのは そら うみ つき ねこ …' : '例　cipher words sky sea sun cat …'}</div>}
            <output className="post-size" aria-label="Discord投稿の長さ">
              {draft ? plan.words + '語 · ' + plan.characters.toLocaleString('ja-JP') + ' / 2,000文字' : '受信には v0.2.0 以降が必要です'}
            </output>
          </> : <div className="composer-hint">{sending ? '暗号化して送信中…' : <><kbd>Enter</kbd> で送信　<kbd>Shift + Enter</kbd> で改行</>}</div>}
          </>}
        </div>
      </div>
      </section>
      {membersOpen && <aside className="members-panel" id="member-list" aria-label="メンバー一覧">
        <h2>メンバー — {memberCount}</h2>
        {state.own_profile && <button className="member-row" onClick={() => setSettings('profiles')} title="自分の公開プロフィール"><span className="avatar avatar-self">{Array.from(config.display_name || 'あなた')[0]}</span><span className="member-info"><strong>{config.display_name || 'あなた'}</strong><small>あなた</small></span></button>}
        <h3>信頼済み — {trustedMembers.length}</h3>
        {trustedMembers.map(profile => <button className="member-row" key={profile.bot_id} onClick={() => setSettings('profiles')} title={profile.display_name + ' の公開プロフィール'}><span className="avatar avatar-peer">{Array.from(profile.display_name)[0] || '?'}</span><span className="member-info"><strong>{profile.display_name}</strong><small>信頼済み</small></span><Icon name="shield" size={15}/></button>)}
        {trustedMembers.length === 0 && <p className="members-empty">登録された相手はいません。</p>}
        <button className="manage-members" onClick={() => setSettings('profiles')}>公開プロフィールを管理</button>
      </aside>}
      </div>
    </main>
    {overlay}
    {settings && <Settings api={api} snapshot={state} tab={settings} onTab={setSettings} onSnapshot={acceptSnapshot} onClose={() => setSettings(null)}/>}
  </div>;
}
