import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import type { ChatApi, ImageContent, ImageRef } from './types';
import { invalidImage, maxImageBytes, sizeError, sizeLabel } from './imageData';
import { Icon } from './App';
import './images.css';

type Draft = { id: number; file: Blob; preview: Blob; name: string };
const oneOnly = '画像は1回につき1枚添付できます。';
const imageError = (err: unknown, fallback: string) => typeof err === 'string' ? err : fallback;

function useObjectURL(file?: Blob) {
  const [url, setURL] = useState('');
  useLayoutEffect(() => {
    if (!file) { setURL(''); return; }
    const src = URL.createObjectURL(file);
    setURL(src);
    return () => URL.revokeObjectURL(src);
  }, [file]);
  return url;
}

export function useImageDraft(api: ChatApi, scope: string, hidden: boolean, busy: boolean,
  onError: (s: string) => void, onReady: () => void) {
  const [image, setImage] = useState<Draft | null>(null);
  const [checking, setChecking] = useState(false);
  const [drag, setDrag] = useState(false);
  const picker = useRef<HTMLInputElement>(null);
  const sequence = useRef(0);
  const clear = useCallback(() => {
    sequence.current++;
    setChecking(false);
    setImage(null);
  }, []);

  useEffect(() => {
    clear();
    return () => { sequence.current++; };
  }, [scope, clear]);

  const attach = useCallback(async (files: File[]) => {
    setDrag(false);
    if (!files.length || hidden) return;
    if (busy || checking) { onError('処理が終わってから追加してください。'); return; }
    if (files.length !== 1 || image) { onError(oneOnly); return; }
    const file = files[0];
    if (file.size > maxImageBytes) { onError(sizeError); return; }
    if (!file.size) { onError(invalidImage); return; }
    const id = ++sequence.current;
    onError('');
    setChecking(true);
    try {
      // Capture an in-memory copy so a changing source file cannot alter the
      // attachment after the preview was shown. The name stays local.
      const bytes = await file.arrayBuffer();
      if (bytes.byteLength !== file.size || id !== sequence.current) return;
      const original = new Blob([bytes], { type: file.type });
      const preview = await api.prepareImage(original);
      if (id !== sequence.current) return;
      setImage({ id, file: api.demo ? preview : original, preview, name: file.name || 'クリップボード画像' });
      onReady();
    } catch (err) {
      if (id === sequence.current) onError(imageError(err, invalidImage));
    } finally {
      if (id === sequence.current) setChecking(false);
    }
  }, [api, busy, checking, hidden, image, onError, onReady]);

  useEffect(() => {
    let depth = 0;
    const hasFiles = (e: DragEvent) => e.dataTransfer?.types.includes('Files');
    const enter = (e: DragEvent) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      if (!hidden && !busy) { depth++; setDrag(true); }
    };
    const leave = (e: DragEvent) => {
      if (hasFiles(e) && --depth <= 0) { depth = 0; setDrag(false); }
    };
    const over = (e: DragEvent) => {
      // A URL or rich text drop must never navigate the embedded browser.
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = hasFiles(e) && !hidden && !busy ? 'copy' : 'none';
    };
    const drop = (e: DragEvent) => {
      e.preventDefault();
      depth = 0;
      setDrag(false);
      if (!hidden && e.dataTransfer && !document.querySelector('dialog[open]')) void attach(Array.from(e.dataTransfer.files));
    };
    const paste = (e: ClipboardEvent) => {
      if (hidden || e.defaultPrevented || !e.clipboardData || document.querySelector('dialog[open]')) return;
      const files = Array.from(e.clipboardData.files || []);
      if (!files.length) {
        for (const item of Array.from(e.clipboardData.items || [])) {
          const file = item.kind === 'file' && item.getAsFile();
          if (file) files.push(file);
        }
      }
      if (!files.length) return; // ordinary text paste stays native
      e.preventDefault();
      void attach(files);
    };
    window.addEventListener('dragenter', enter);
    window.addEventListener('dragover', over);
    window.addEventListener('dragleave', leave);
    window.addEventListener('drop', drop);
    window.addEventListener('paste', paste);
    return () => {
      window.removeEventListener('dragenter', enter);
      window.removeEventListener('dragover', over);
      window.removeEventListener('dragleave', leave);
      window.removeEventListener('drop', drop);
      window.removeEventListener('paste', paste);
    };
  }, [attach, hidden, busy]);

  const clearSent = useCallback((id?: number) => {
    if (id !== undefined) setImage(current => current?.id === id ? null : current);
  }, []);
  const remove = () => { clear(); onError(''); onReady(); };
  const preview = useObjectURL(image?.preview);
  return {
    image, checking, clearSent,
    overlay: drag && !hidden && <div className="drop-zone" role="status"><div><Icon name="plus" size={36}/><strong>画像を追加</strong><span>PNG・JPEG・WebP　1枚 8 MiB まで</span></div></div>,
    button: <>
      <input type="file" ref={picker} hidden aria-label="画像ファイル" accept="image/png,image/jpeg,image/webp" onChange={e => {
        const files = Array.from(e.currentTarget.files || []);
        e.currentTarget.value = '';
        void attach(files);
      }}/>
      <button type="button" className="attach-image" aria-label="画像を添付" title="画像を添付（Ctrl+V またはドロップ）"
        disabled={!!image || checking || busy} onClick={() => picker.current?.click()}><Icon name="plus" size={18}/></button>
    </>,
    tile: (checking || image) && <div className="attachment-tray">
      {image ? <div className="draft-image">
        <img alt="送信前の画像" src={preview || undefined} draggable={false}/>
        <span className="draft-name" title={image.name}><bdi>{image.name}</bdi></span>
        <span>{sizeLabel(image.file.size)}</span>
        <button type="button" aria-label="画像を取り消す" title="画像を取り消す" disabled={busy} onClick={remove}><Icon name="close" size={18}/></button>
      </div> : <div className="checking-image" role="status">画像を確認中… <button type="button" onClick={remove}>取り消す</button></div>}
    </div>,
  };
}

interface PhotoProps {
  api: ChatApi;
  reference: ImageRef;
  author: string;
}

function Viewer({ api, reference, author, preview, onClose }: PhotoProps & { preview: ImageContent; onClose(): void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [full, setFull] = useState<Blob>();
  const [actual, setActual] = useState(false);
  const [fitWidth, setFitWidth] = useState<number>();
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState('');
  const source = useObjectURL(full ?? preview.file);
  useLayoutEffect(() => {
    const modal = dialog.current!;
    modal.showModal();
    return () => modal.close();
  }, []);
  useEffect(() => {
    let cancelled = false;
    void api.loadImage(reference, true).then(data => {
      if (!cancelled) setFull(data.file);
    }).catch(err => { if (!cancelled) setFeedback(imageError(err, '元画像を開けません。')); });
    return () => { cancelled = true; };
  }, [api, reference]);
  async function save() {
    if (saving) return;
    setSaving(true);
    setFeedback('');
    try {
      if (await api.saveImage(reference)) setFeedback(api.demo ? 'ダウンロードを開始しました。' : '画像を保存しました。');
    } catch (err) { setFeedback(imageError(err, '保存できませんでした。')); }
    finally { setSaving(false); }
  }
  return createPortal(<dialog className="image-viewer" ref={dialog} aria-label="画像プレビュー"
    onCancel={e => { e.preventDefault(); onClose(); }} onClick={e => { if (e.target === e.currentTarget) onClose(); }}>
    <div className="viewer-tools">
      <strong>{author}</strong>
      {full && <span>{sizeLabel(full.size)}</span>}
      <button disabled={!full} aria-pressed={actual} onClick={() => setActual(v => !v)}>{actual ? '全体を表示' : '原寸表示'}</button>
      <button onClick={() => void save()} disabled={saving || !full} title="復号した画像を保存"><Icon name="download" size={18}/>{saving ? '保存中…' : '保存'}</button>
      <button className="viewer-close" aria-label="画像を閉じる" title="閉じる（Esc）" onClick={onClose}><Icon name="close" size={24}/></button>
    </div>
    <div className={'viewer-stage' + (actual ? ' actual-size' : '')} onClick={e => { if (e.target === e.currentTarget) onClose(); }}>
      {source && <img draggable={false} src={source} alt="拡大した画像" width={actual ? undefined : fitWidth}
        onLoad={e => setFitWidth(e.currentTarget.naturalWidth * 2)}
        onClick={() => full && setActual(v => !v)}/>}
    </div>
    <div className="viewer-caption">
      {preview.body && <p>{preview.body}</p>}
      <span role="status">{feedback || (!full ? '元画像を読み込み中…' : '')}</span>
    </div>
  </dialog>, document.body);
}

export function ChatImage({ api, messageId, imageId, author, connected, onResize }: ImageRef & {
  api: ChatApi; author: string; connected: boolean; onResize(): void;
}) {
  const reference = useMemo(() => ({ messageId, imageId }), [messageId, imageId]);
  const root = useRef<HTMLDivElement>(null);
  const [near, setNear] = useState(() => typeof IntersectionObserver === 'undefined');
  const [preview, setPreview] = useState<ImageContent>();
  const [reservedHeight, setReservedHeight] = useState<number>();
  const [problem, setProblem] = useState('');
  const [viewer, setViewer] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const src = useObjectURL(preview?.file);
  useEffect(() => {
    if (!root.current || viewer || typeof IntersectionObserver === 'undefined') return;
    const node = root.current;
    // Start nearby, but keep a wider margin when evicting. Long scrolls must
    // not retain a decoded copy and an object URL for every image in history.
    const observer = new IntersectionObserver(([entry]) => {
      if (entry?.isIntersecting) {
        setNear(true);
      } else if (preview) {
        setReservedHeight(node.offsetHeight);
        setNear(false);
        setPreview(undefined);
      }
    }, { root: node.closest('.message-scroll'), rootMargin: preview ? '1200px' : '240px' });
    observer.observe(node);
    return () => observer.disconnect();
  }, [viewer, preview]);
  useEffect(() => {
    if (!near || preview) return;
    let cancelled = false;
    setProblem('');
    void api.loadImage(reference, false).then(result => {
      if (!cancelled) setPreview(result);
    }).catch(err => {
      if (!cancelled) setProblem(imageError(err, '画像を読み込めませんでした。'));
    });
    return () => { cancelled = true; };
  }, [api, reference, near, attempt, connected, preview]);
  useLayoutEffect(onResize, [preview, problem, onResize]);
  return <div className="chat-image" ref={root} style={{ minHeight: problem ? undefined : reservedHeight }}>
    {preview ? <>
      {preview.body && <p className="message-body">{preview.body}</p>}
      <button className="image-preview" title="クリックで拡大" aria-label={author + ' の画像を拡大'} onClick={() => setViewer(true)}>
        {src && <img src={src} alt={author + ' の画像'} draggable={false}
          onLoad={() => { setReservedHeight(undefined); onResize(); }}/>}
      </button>
      {viewer && <Viewer api={api} reference={reference} author={author} preview={preview} onClose={() => setViewer(false)}/>}
    </> : problem ? <div className="image-failed"><span>{problem}</span><button onClick={() => setAttempt(n => n + 1)}>画像を再読み込み</button></div>
    : <div className="image-loading"><Icon name="lock" size={18}/>画像を読み込み中…</div>}
  </div>;
}
