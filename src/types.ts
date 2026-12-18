export interface PublicProfile {
  bot_id: string;
  display_name: string;
  public_key: string;
  fingerprint: string;
  signing_key_id: string;
}
export type ConnectionStatus = 'disconnected' | 'connecting' | 'connected' | 'reconnecting' | 'configuration_error';
export interface ViewMessage {
  parts_received?: number;
  parts_total?: number;
  id: string;
  image_id?: string | null;
  author_id: string;
  display_name: string;
  timestamp: string;
  body?: string | null;
  error?: string | null;
  logical_message_id?: string | null;
  own: boolean;
}
export type SendStatus = 'queued' | 'sending' | 'sent' | 'failed' | 'unknown';
export type MessageFormat = 'standard' | 'japanese' | 'english';
export interface PendingMessage {
  parts_sent?: number;
  parts_total?: number;
  logical_message_id: string;
  status: SendStatus;
  error?: string | null;
  created_at: string;
  can_retry: boolean;
}
export interface Snapshot {
  view_revision?: string;
  connection: { status: ConnectionStatus; error?: string | null };
  config: {
    can_attach_files?: boolean | null;
    standard_post_bytes?: number | null;
    token_registered: boolean;
    bot_id?: string | null;
    bot_name?: string | null;
    channel_id?: string | null;
    channel_name?: string | null;
    room_id?: string | null;
    active_key_id?: string | null;
    display_name: string;
  };
  own_profile?: PublicProfile | null;
  trusted_profiles: PublicProfile[];
  messages: ViewMessage[];
  pending: PendingMessage[];
  has_more: boolean;
}
export interface TransferExport { data_base64: string; passphrase: string; filename: string; saved?: boolean }
export interface ImportPreview {
  preview_id: string;
  kind: 'invite' | 'backup';
  room_id: string;
  channel_id: string;
  profiles: PublicProfile[];
  active_key_id: string;
}
export interface SendResult { logical_message_id: string; status: Exclude<SendStatus, 'sending' | 'queued'>; error?: string | null }
export interface ImageContent { body: string; file: Blob }
export interface ImageRef { messageId: string; imageId: string }
export interface ChatApi {
  readonly demo: boolean;
  snapshot(): Promise<Snapshot>;
  subscribe(handler: (snapshot: Snapshot) => void): Promise<() => void>;
  connect(token: string | null, channelInput: string, displayName: string): Promise<Snapshot>;
  disconnect(): Promise<Snapshot>;
  deleteToken(): Promise<Snapshot>;
  createRoom(): Promise<Snapshot>;
  rotateKey(): Promise<Snapshot>;
  loadOlder(): Promise<Snapshot>;
  exportProfile(): Promise<string>;
  registerProfile(profileJson: string, fingerprint: string): Promise<Snapshot>;
  exportTransfer(kind: 'invite' | 'backup'): Promise<TransferExport>;
  previewImport(dataBase64: string, passphrase: string): Promise<ImportPreview>;
  applyImport(previewId: string, fingerprints: string[], activateKey: boolean): Promise<Snapshot>;
  sendMessage(body: string, format: MessageFormat): Promise<SendResult>;
  prepareImage(file: Blob): Promise<Blob>;
  sendImage(image: ImageContent): Promise<SendResult>;
  loadImage(ref: ImageRef, full: boolean): Promise<ImageContent>;
  saveImage(ref: ImageRef): Promise<boolean>;
  retrySend(logicalMessageId: string): Promise<SendResult>;
}
