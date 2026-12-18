import { useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { Icon, connectionLabels, errorText } from './App';
import type { ChatApi, ImportPreview, Snapshot, TransferExport } from './types';
import './settings.css';

type Tab = 'connection' | 'profiles' | 'room';
interface Props {
  api: ChatApi; snapshot: Snapshot; tab: Tab; onTab: (tab: Tab) => void;
  onSnapshot: (snapshot: Snapshot) => void; onClose: () => void;
}
export function Settings({ api, snapshot, tab, onTab, onSnapshot, onClose }: Props) {
  const dialog = useRef<HTMLDialogElement>(null);
  const scrollArea = useRef<HTMLDivElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [token, setToken] = useState('');
  const [channel, setChannel] = useState(snapshot.config.channel_id || '');
  const [displayName, setDisplayName] = useState(snapshot.config.display_name || '');
  const [profileJson, setProfileJson] = useState('');
  const [fingerprint, setFingerprint] = useState('');
  const [publicJson, setPublicJson] = useState('');
  const [transfer, setTransfer] = useState<TransferExport | null>(null);
  const [revealCode, setRevealCode] = useState(false);
  const [importData, setImportData] = useState('');
  const [importName, setImportName] = useState('');
  const [passphrase, setPassphrase] = useState('');
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [trusted, setTrusted] = useState<string[]>([]);
  const [activate, setActivate] = useState(false);
  const [restoreIdentity, setRestoreIdentity] = useState(false);
  const [deleteConfirm, setDeleteConfirm] = useState(false);

  useEffect(() => {
    const element = dialog.current;
    returnFocus.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    // Native modal dialogs keep Tab focus inside the settings screen.
    if (element && !element.open) element.showModal();
    return () => {
      if (element?.open) element.close();
      if (returnFocus.current?.isConnected) returnFocus.current.focus({ preventScroll: true });
    };
  }, []);
  useEffect(() => { if (scrollArea.current) scrollArea.current.scrollTop = 0; }, [tab]);
  useEffect(() => { setError(''); setNotice(''); setTransfer(null); setRevealCode(false); setToken(''); setPassphrase(''); }, [tab]);
  async function action(work: () => Promise<void>) {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try { await work(); } catch (reason) { setError(errorText(reason)); }
    finally { setBusy(false); }
  }
  function connect(event: FormEvent) {
    event.preventDefault();
    void action(async () => {
      const request = api.connect(token || null, channel.trim(), displayName.trim());
      setToken('');
      onSnapshot(await request);
      setNotice('Bot とチャンネルを確認しました。次にルームの作成または招待の読み込みを行ってください。');
    });
  }
  async function exportFile(kind: 'invite' | 'backup') {
    const value = await api.exportTransfer(kind);
    setTransfer(value); setRevealCode(false);
    // Native builds save via the backend's dedicated save dialog.
    if (!value.saved) {
      const binary = Uint8Array.from(atob(value.data_base64), item => item.charCodeAt(0));
      const url = URL.createObjectURL(new Blob([binary], { type: 'application/octet-stream' }));
      const link = document.createElement('a');
      link.href = url; link.download = value.filename; link.click();
      setTimeout(() => URL.revokeObjectURL(url), 30_000);
    }
    setNotice('暗号化ファイルを保存しました。解除コードを別の経路で安全に共有・保管してください。');
  }
  async function readFile(file?: File) {
    setPreview(null); setImportData(''); setImportName('');
    if (!file) return;
    if (!file.name.toLowerCase().endsWith('.age') || file.size > 1_048_576) throw new Error('1 MB 以下の .age ファイルを選択してください。');
    const bytes = new Uint8Array(await file.arrayBuffer());
    let binary = '';
    for (let offset = 0; offset < bytes.length; offset += 8192) binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
    setImportData(btoa(binary)); setImportName(file.name);
  }
  function previewFile(event: FormEvent) {
    event.preventDefault();
    void action(async () => {
      const request = api.previewImport(importData, passphrase);
      setPassphrase('');
      const value = await request;
      setPreview(value); setTrusted([]); setActivate(false); setRestoreIdentity(false);
    });
  }
  const pageTitles: Record<Tab, string> = { connection: '接続', profiles: 'メンバーと信頼', room: '鍵とバックアップ' };
  return <dialog className="settings-dialog" ref={dialog} onCancel={event => { event.preventDefault(); onClose(); }} aria-labelledby="settings-title">
    <aside className="settings-sidebar">
      <div className="settings-sidebar-inner">
        <div className="settings-nav-label">CipherChannel</div>
        <nav className="settings-tabs" aria-label="設定項目">
          <button className={tab === 'connection' ? 'selected' : ''} aria-current={tab === 'connection' ? 'page' : undefined} onClick={() => onTab('connection')}><Icon name="settings" size={18}/><span>接続</span></button>
          <button className={tab === 'profiles' ? 'selected' : ''} aria-current={tab === 'profiles' ? 'page' : undefined} onClick={() => onTab('profiles')}><Icon name="users" size={18}/><span>メンバーと信頼</span></button>
          <button className={tab === 'room' ? 'selected' : ''} aria-current={tab === 'room' ? 'page' : undefined} onClick={() => onTab('room')}><Icon name="key" size={18}/><span>鍵とバックアップ</span></button>
        </nav>
        <div className="settings-nav-divider"/>
        <div className="settings-sidebar-account">
          <div className="settings-account-avatar" aria-hidden="true">{Array.from(snapshot.config.display_name || 'C')[0]}</div>
          <div><strong>{snapshot.config.display_name || '未設定'}</strong><span>個人プロフィール</span></div>
        </div>
      </div>
    </aside>
    <div className="settings-content-scroll" ref={scrollArea}>
      <div className="settings-content">
        <header className="settings-header"><h2 id="settings-title">{pageTitles[tab]}</h2></header>
        <div className="settings-body">
      {error && <div className="inline-error" role="alert">{error}</div>}
      {notice && <div className="success-notice" role="status">{notice}</div>}
      {api.demo && <div className="info-box"><strong>ブラウザーデモ</strong><p>実際の Bot トークンは入力しないでください。画像はこのページ内だけで扱います。暗号化、招待、バックアップ、Discord への接続はデスクトップアプリで利用できます。</p></div>}
      {tab === 'connection' && <>
        <details className="setup-guide" open={!snapshot.config.token_registered}>
          <summary><span className="step-number">1</span>自分専用の Discord Bot を準備する</summary>
          <ol>
            <li>ブラウザーで <code>discord.com/developers/applications</code> を開き、「新しいアプリケーション」から自分専用のアプリを作成します。</li>
            <li>左の「Bot」で、メッセージコンテンツの読み取り（<strong>Message Content Intent</strong>）をオンにして「変更を保存」を押します。</li>
            <li>「OAuth2」→「OAuth2 URLジェネレーター」の「スコープ」で <code>bot</code> を選びます。</li>
            <li>「Botの権限」で次の項目にチェックを入れます。管理者権限は不要です。
              <ul>
                <li>一般権限（左）で<strong>「チャンネルを表示」</strong></li>
                <li>テキストの権限（中央）で<strong>「メッセージを送る」「メッセージ履歴を読む」</strong></li>
                <li>画像を送る場合だけ、同じ列で<strong>「ファイルを添付」</strong></li>
              </ul>
            </li>
            <li>「生成されたURL」をブラウザーで開いて共通のサーバーに追加します。追加済みなら、使うテキストチャンネルの歯車 →「権限」で Bot の権限を確認します。</li>
            <li>「Bot」→「トークン」で取得した値を下の「Bot トークン」に入力します。参加者ごとに別の Bot を使い、トークンは誰にも送らないでください。</li>
          </ol>
          <p>「Bot」ページ下部のチェック欄は権限の数値を確認するためのものです。サーバーの権限を変えたら再接続し、友人の Bot の投稿を読めるか確認してください。</p>
        </details>
        {snapshot.config.can_attach_files === false && <p className="image-permission-note">このチャンネルではテキストと画像の受信、テキスト送信ができます。画像を送るにはBotに「ファイルを添付」を許可して再接続してください。</p>}
        <form onSubmit={connect}><fieldset disabled={busy}><div className="section-heading"><span className="step-number">2</span><div><h3>Bot を接続する</h3><p>接続確認ではチャンネルに投稿しません。</p></div></div>
          <label>表示名<input value={displayName} onChange={event => setDisplayName(event.target.value)} placeholder="あなたの表示名" maxLength={64} required/></label>
          <label>Bot トークン <span className="field-note">{snapshot.config.token_registered ? '登録済み · 変更時だけ入力' : '未登録'}</span><input type="password" value={token} onChange={event => setToken(event.target.value)} placeholder={api.demo ? 'デモでは入力できません' : snapshot.config.token_registered ? '登録済みトークンを使用' : 'Bot トークンを入力'} autoComplete="off" spellCheck={false} disabled={api.demo}/></label>
          <p className="field-help">Windows のユーザー範囲の秘密保護で保存します。送信後、入力欄は消去されます。</p>
          <label>チャンネル ID または URL<input value={channel} onChange={event => setChannel(event.target.value)} placeholder="https://discord.com/channels/サーバーID/チャンネルID" autoComplete="off" spellCheck={false} required/></label>
          <p className="field-help">Discord の「ユーザー設定」→「詳細設定」→「開発者モード」をオンにし、チャンネルを右クリックして ID をコピーします。URL は ID の抽出にだけ使います。</p>
          <button className="primary-button" type="submit" disabled={!api.demo && !token && !snapshot.config.token_registered}>{busy ? '接続を確認中…' : '保存して接続を確認'}<Icon name="chevron" size={16}/></button>
        </fieldset></form>
        <div className="setting-section"><h3>現在の接続</h3><dl className="metadata"><dt>状態</dt><dd>{connectionLabels[snapshot.connection.status]}</dd><dt>Bot</dt><dd>{snapshot.config.bot_name || '未設定'}<small>{snapshot.config.bot_id}</small></dd><dt>チャンネル</dt><dd>{snapshot.config.channel_name || '—'}<small>{snapshot.config.channel_id}</small></dd></dl><div className="button-row"><button className="secondary-button" disabled={busy || snapshot.connection.status === 'disconnected'} onClick={() => void action(async () => { onSnapshot(await api.disconnect()); setNotice('接続を閉じました。'); })}>切断する</button>{snapshot.config.token_registered && <button className="text-danger" onClick={() => setDeleteConfirm(!deleteConfirm)}>トークンを削除</button>}</div>{deleteConfirm && <div className="warning-box"><p>接続を閉じ、保存済みの Bot トークンを削除します。署名鍵とルーム鍵は保持されます。</p><button className="danger-button" disabled={busy} onClick={() => void action(async () => { onSnapshot(await api.deleteToken()); setDeleteConfirm(false); setNotice('Bot トークンを削除しました。'); })}>トークンを削除して切断</button></div>}</div>
        <button className="next-step" onClick={() => onTab('room')}>次へ：ルームを作成・招待を読み込む <Icon name="chevron" size={17}/></button>
      </>}
      {tab === 'profiles' && <>
        <div className="section-heading"><Icon name="shield" size={26}/><div><h3>公開プロフィールの確認</h3><p>通話や対面など、ファイルと別の経路で指紋を確認してください。</p></div></div>
        <div className="setting-section first"><h3>あなたの公開プロフィール</h3>{snapshot.own_profile ? <><p className="field-help">Bot ID・公開鍵・指紋・表示名のみを共有します。</p><dl className="metadata"><dt>Bot ID</dt><dd className="mono">{snapshot.own_profile.bot_id}</dd><dt>公開鍵の指紋</dt><dd className="fingerprint">{snapshot.own_profile.fingerprint}</dd></dl><button className="secondary-button" disabled={busy} onClick={() => void action(async () => setPublicJson(await api.exportProfile()))}>共有用プロフィールを表示</button>{publicJson && <label className="json-label">共有用 JSON（秘密情報を含みません）<textarea className="code-area" value={publicJson} readOnly rows={7} onFocus={event => event.target.select()}/></label>}</> : <p>最初に Bot を接続してください。</p>}</div>
        <div className="setting-section"><h3>相手のプロフィールを登録</h3><form onSubmit={event => { event.preventDefault(); void action(async () => { onSnapshot(await api.registerProfile(profileJson, fingerprint.trim())); setProfileJson(''); setFingerprint(''); setNotice('確認した公開プロフィールを信頼登録しました。'); }); }}><fieldset disabled={busy}><label>受け取った公開プロフィール JSON<textarea className="code-area" value={profileJson} onChange={event => setProfileJson(event.target.value)} rows={5} placeholder="公開プロフィールの JSON を貼り付け" required spellCheck={false}/></label><label>別経路で確認した公開鍵の指紋<input value={fingerprint} onChange={event => setFingerprint(event.target.value)} placeholder="相手に確認した指紋を入力" autoComplete="off" required spellCheck={false}/></label><p className="field-help">既存 Bot の公開鍵変更は自動承認しません。指紋を確認して明示的に登録してください。</p><button className="primary-button" type="submit" disabled={!profileJson.trim() || !fingerprint.trim()}><Icon name="shield" size={17}/>確認したプロフィールを信頼する</button></fieldset></form></div>
        <div className="setting-section"><h3>信頼済みメンバー <span className="subtle">{snapshot.trusted_profiles.length}</span></h3>{snapshot.trusted_profiles.length === 0 ? <p className="field-help">登録済みの相手はまだいません。</p> : <div className="trusted-list">{snapshot.trusted_profiles.map(profile => <div className="trusted-profile" key={profile.bot_id}><div className="avatar avatar-peer">{Array.from(profile.display_name)[0]}</div><div><strong>{profile.display_name}</strong><small>Bot {profile.bot_id}</small><code>{profile.fingerprint}</code></div><Icon name="shield" size={17}/></div>)}</div>}</div>
      </>}
      {tab === 'room' && <>
        <div className="section-heading"><Icon name="key" size={25}/><div><h3>{snapshot.config.room_id ? 'ルーム鍵を管理する' : 'ルームを作成・参加する'}</h3><p>鍵の受け渡しは、信頼できる別の経路で行います。</p></div></div>
        <div className="setting-section first"><h3>現在のルーム</h3><dl className="metadata"><dt>ルーム ID</dt><dd className="mono">{snapshot.config.room_id || 'まだ参加していません'}</dd><dt>送信用の鍵 ID</dt><dd className="mono">{snapshot.config.active_key_id || '未設定'}</dd></dl>{snapshot.config.room_id && <p className="field-help">初版は 1 つのルームを使用します。ルームを作成済みの場合は、下の「ルーム鍵を更新する」から鍵を管理してください。</p>}<button className="secondary-button" disabled={busy || !snapshot.config.channel_id || !!snapshot.config.room_id} onClick={() => void action(async () => { onSnapshot(await api.createRoom()); setNotice('ルームを作成しました。招待ファイルを出力し、友人へ別経路で渡してください。'); })}><Icon name="plus" size={16}/>新しいルームを作成</button></div>
        <div className="setting-section"><h3>招待ファイルの出力</h3><p className="field-help">招待にはルーム鍵と公開プロフィールが含まれます。Bot トークンと個人の署名秘密鍵は含みません。</p><button className="primary-button" disabled={busy || !snapshot.config.room_id || api.demo} onClick={() => void action(() => exportFile('invite'))}><Icon name="download" size={17}/>暗号化した招待を保存</button></div>
        <div className="setting-section"><h3>招待・個人バックアップを読み込む</h3><form onSubmit={previewFile}><fieldset disabled={busy}><label className="file-label">暗号化ファイル (.age / 最大 1 MB)<input type="file" accept=".age" onChange={event => { const file = event.target.files?.[0]; event.target.value = ''; void action(() => readFile(file)); }} disabled={api.demo}/></label>{importName && <p className="selected-file">{importName}</p>}<label>解除コード<input type="password" value={passphrase} onChange={event => setPassphrase(event.target.value)} autoComplete="off" spellCheck={false} disabled={api.demo}/></label><button className="secondary-button" type="submit" disabled={!importData || !passphrase || api.demo}>復号して内容を確認</button></fieldset></form>
          {preview && <div className="import-preview"><p className="field-help">まだ設定は変更されていません</p><h4>{preview.kind === 'backup' ? '個人バックアップ' : 'ルーム招待'}の確認</h4><dl className="metadata"><dt>ルーム</dt><dd className="mono">{preview.room_id}</dd><dt>チャンネル</dt><dd className="mono">{preview.channel_id}</dd><dt>鍵 ID</dt><dd className="mono">{preview.active_key_id}</dd></dl>{preview.kind === 'invite' ? <><p className="field-help">復号できたことだけでは相手の本人確認になりません。別経路で確認できた指紋だけを選んでください。</p>{preview.profiles.map(profile => <label className="profile-confirm" key={profile.bot_id}><input type="checkbox" checked={trusted.includes(profile.fingerprint)} onChange={event => setTrusted(values => event.target.checked ? [...values, profile.fingerprint] : values.filter(item => item !== profile.fingerprint))}/><span><strong>{profile.display_name} · {profile.bot_id}</strong><code>{profile.fingerprint}</code><small>この指紋を別経路で確認しました</small></span></label>)}<label className="checkbox-label"><input type="checkbox" checked={activate} onChange={event => setActivate(event.target.checked)}/>この鍵を送信用に指定する（古い招待の場合は選ばないでください）</label></> : <><p className="field-help">バックアップに保存された信頼済みプロフィールと送信用の鍵をまとめて復元します。以下は復元される信頼済みメンバーです。</p>{preview.profiles.map(profile => <div className="profile-confirm" key={profile.bot_id}><Icon name="shield" size={17}/><span><strong>{profile.display_name} · {profile.bot_id}</strong><code>{profile.fingerprint}</code></span></div>)}</>}{preview.kind === 'backup' && <label className="checkbox-label warning-text"><input type="checkbox" checked={restoreIdentity} onChange={event => setRestoreIdentity(event.target.checked)}/>現在の個人署名鍵と信頼済みプロフィールをバックアップの内容に置き換えることを確認しました。保存済みの Bot トークンは削除されるため、復元後に必ず再入力します。</label>}<button className="primary-button" disabled={busy || (preview.kind === 'backup' && !restoreIdentity)} onClick={() => void action(async () => { onSnapshot(await api.applyImport(preview.preview_id, trusted, activate)); setPreview(null); setImportData(''); setImportName(''); setNotice('確認した内容を適用しました。'); })}>確認した内容を適用</button></div>}
        </div>
        {transfer && <div className="export-result"><div><Icon name="lock" size={19}/><strong>解除コードを安全に保管してください</strong><button className="icon-button" aria-label="解除コードを消去" onClick={() => setTransfer(null)}><Icon name="close" size={17}/></button></div><p>ファイルと解除コードを別経路で渡してください。この画面を閉じるとコードは消えます。</p><input aria-label="エクスポート解除コード" type={revealCode ? 'text' : 'password'} value={transfer.passphrase} readOnly autoComplete="off" onFocus={event => event.target.select()}/><label className="checkbox-label"><input type="checkbox" checked={revealCode} onChange={event => setRevealCode(event.target.checked)}/>解除コードを表示する</label></div>}
        <div className="setting-section"><h3>ルーム鍵を更新する</h3><p className="field-help">新しいランダム鍵へ切り替えます。旧鍵は履歴用に保持されます。更新後の招待は、参加を続けるメンバーだけに別経路で渡してください。</p><button className="secondary-button" disabled={busy || !snapshot.config.room_id} onClick={() => void action(async () => { onSnapshot(await api.rotateKey()); setNotice('送信用の鍵を更新しました。新しい招待をメンバーへ渡してください。'); })}>新しい鍵に更新</button></div>
        <div className="setting-section"><h3>個人バックアップ</h3><p className="field-help">あなたの署名秘密鍵、現在と過去のルーム鍵、信頼済みプロフィールを保存します。Bot トークンは含みません。<strong>このファイルは友人に渡さないでください。</strong></p><button className="secondary-button" disabled={busy || !snapshot.config.room_id || api.demo} onClick={() => void action(() => exportFile('backup'))}><Icon name="download" size={17}/>個人バックアップを保存</button></div>
        <div className="info-box muted-info"><p>共有鍵方式には前方秘匿性がありません。漏れた鍵で対応する過去の暗号文も読めます。鍵を失うと復号できず、相手に渡った平文や鍵を撤回することもできません。</p></div>
      </>}
        </div>
        <footer className="settings-footer"><Icon name="lock" size={14}/><span>秘密情報はこの端末で管理します</span></footer>
      </div>
    </div>
    <div className="settings-close-rail">
      <button className="settings-close-button" onClick={onClose} aria-label="設定を閉じる" title="設定を閉じる (Esc)"><Icon name="close" size={22}/></button>
      <span aria-hidden="true">ESC</span>
    </div>
  </dialog>;
}
