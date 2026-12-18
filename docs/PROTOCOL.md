# CipherChannel 配送形式・信頼モデル（CC1 / CC2 / CC3 / CC4）

## 配送形式

Discordへの接続時に要求する[ゲートウェイインテント](https://docs.discord.com/developers/events/gateway)は `GUILDS`、`GUILD_MESSAGES`、`MESSAGE_CONTENT` です。[Botの設定手順](../README.md#各自のbotを用意する)では、最後の項目を「メッセージコンテンツ」と案内しています。

Discord の `content` は[1件につき最大 2,000 文字](https://docs.discord.com/developers/resources/message#create-message)です。短文は従来の CC1 または CC2 で送ります。1件に収まらない長文には CC3 を使います。送信前に Rust 側で各投稿の識別子や区切りも含めて検査します。本文の上限は UTF-8 で 16,384 バイトです。超過時は下書きを保持し、形式変更、切り詰め、添付への退避は行いません。

標準形式は `CC1.` または `CC3.`、単語形式は `ことのは ` または `cipher words ` で始まります。単語形式の識別子は末尾の半角空白を含みます。受信時は版と辞書 ID も検査します。送信設定は受信処理に影響しません。v0.1.0 は CC1、v0.2.0 は CC1 と CC2、v0.3.0 は CC1～CC3 に対応します。v0.4.0 はこれらに加え、画像専用の CC4 を扱えます。

### CC1（標準）

ASCII で次の順に並べます。

~~~
CC1.<header_b64url>.<nonce_b64url>.<ciphertext_and_tag_b64url>.<signature_b64url>
~~~

各要素はパディングなしの canonical Base64url。余分な要素、非 ASCII、非 canonical 符号化、上限超過は拒否します。ヘッダーは UTF-8 JSON オブジェクトで次のフィールドのみを持ち、重複フィールドも拒否します。

| フィールド | 型・意味 |
|---|---|
| protocol_version | 整数 1 |
| room_id | OS 乱数 16 バイトの Base64url |
| key_id | 鍵世代ごとの独立した OS 乱数 16 バイトの Base64url |
| channel_id | Discord ID の十進文字列（u64 範囲、先頭ゼロなし） |
| sender_bot_id | 実際の投稿 Bot ID と照合する十進文字列 |
| signing_key_id | Ed25519 公開鍵 32 バイトの SHA-256、Base64url |
| logical_message_id | 投稿前に生成する OS 乱数 16 バイトの Base64url |

ヘッダー元バイト列は最大 1,024 バイト。送信者名、公開鍵、Discord message ID はヘッダーに含めません。表示名は信頼済み公開プロフィールから取得します。

本文は UTF-8、暗号は RustCrypto の XChaCha20-Poly1305、鍵は 32 バイト、nonce は暗号化ごとに新しい 24 バイトの OS 乱数です。Poly1305 認証タグは暗号文末尾の 16 バイトです。AEAD の AAD はヘッダーの**元バイト列**です。

Ed25519 の署名対象は次の連結です。u32be は 4 バイトの unsigned big-endian 長さ、|| はバイト連結です。

~~~
UTF8("CipherChannel/CC1/message-signature\0")
|| u32be(header.length) || header
|| u32be(nonce.length) || nonce
|| u32be(ciphertext_and_tag.length) || ciphertext_and_tag
~~~

\0 は末尾の NUL 1 バイトです。署名は 64 バイト。検証は ed25519-dalek の verify_strict を使います。JSON を再シリアライズした値では検証しません。

### CC2（ひらがな・英単語）

v0.2.0 から利用できる単語形式です。暗号化、鍵、乱数、署名アルゴリズム、信頼登録は CC1 と共通です。ヘッダーを固定長の 98 バイトにし、署名対象の先頭を `UTF8("CipherChannel/CC2/message-signature\0")` に変更します。署名対象の各部分の順序と長さプレフィックスは CC1 と同じです。受信したヘッダーの元バイト列を署名検証と AAD の両方に使います。

| バイト位置（先頭を 0 とする） | 内容 |
| --- | --- |
| 0 | protocol_version = 2 |
| 1 | 辞書 ID。ひらがなは 1、英単語は 2 |
| 2–17 | room_id の 16 バイト |
| 18–33 | key_id の 16 バイト |
| 34–41 | channel_id を u64 のビッグエンディアンで格納 |
| 42–49 | sender_bot_id を u64 のビッグエンディアンで格納 |
| 50–81 | signing_key_id の 32 バイト |
| 82–97 | logical_message_id の 16 バイト |

配送用バイト列は次の順です。`N` は本文の UTF-8 バイト数です。

~~~
nonce[24] || ciphertext_and_tag[N+16] || signature[64] || header[98]
~~~

識別子の後に、各バイトの値を添字として[固定辞書](../src-tauri/src/crypto/vocabulary.rs)の 0～255 番目の語を並べ、語と語の間には半角空白を 1 個置きます。たとえば `00 01 ff`（16 進数）の 3 バイトには、ひらがなで `あい あお わに`、英単語で `ace act zoo` が対応します。末尾には空白を置きません。辞書外の語、空白の過不足、改行、未対応の版、識別子と辞書 ID の不一致を拒否します。辞書の順序と内容は公開後に変更できません。

| 識別子（空白の手前まで） | 語数（識別子を含む） | 投稿全体の文字数 | 本文の上限 |
| --- | ---: | ---: | ---: |
| `ことのは` | `203 + N` | `4 + 3 × (202 + N)` | 463 バイト（投稿 1,999 文字） |
| `cipher words` | `204 + N` | `12 + 4 × (202 + N)` | 295 バイト（投稿 2,000 文字） |

辞書は公開されており、誰でも単語から暗号文と公開ヘッダーのバイト列を再構成できます。本文の正確なバイト数も分かります。単語列は秘密鍵の生成や復元には使用しません。固定メタデータに対応する語が複数の投稿で繰り返されることがあります。

### CC3（分割投稿）

本文全体を UTF-8 に変換し、新しい logical_message_id と 24 バイトの OS 乱数 nonce を生成します。本文を **1回だけ** XChaCha20-Poly1305 で暗号化し、末尾の認証タグを含む暗号文を分割します。分割ごとに独立した Ed25519 署名と Discord 要求 nonce を付けます。各投稿には同じ暗号 nonce を載せます。別の暗号化処理では新しい nonce を生成します。

共通ヘッダー `H` は、投稿の総数を表す 1 バイトと上記の 98 バイトのバイナリーヘッダーの連結です。protocol_version は 3、形式 ID は標準が 0、ひらがなが 1、英単語が 2 です。計 99 バイトの `H` 全体を AAD に使います。

本文の UTF-8 バイト数を `N`、暗号文の総バイト数を `L = N + 16` とします。分割数は `K = max(2, ceil(L / 容量))`、1件の分割幅は `ceil(L / K)` バイトです。先頭からこの幅で切り出し、最後の投稿だけ残りのバイト数にします。標準形式では CC1 の JSON ヘッダーの長さを使って分割の要否を決めるため、CC3 の容量が大きくても分割時は必ず 2 件以上になります。

| 形式 | 1投稿の暗号文の容量 | 最大投稿数 | 1投稿の文字数（断片が S バイトのとき） |
| --- | ---: | ---: | --- |
| 標準 | 1,309 バイト | 13 | `4 + ceil(4 × (188 + S) / 3)` |
| ひらがな | 477 バイト | 35 | `4 + 3 × (188 + S)` |
| 英単語 | 309 バイト | 54 | `12 + 4 × (188 + S)` |

分割位置 `i` は 0 以上 K 未満の 1 バイトです。署名対象と配送用パケットを次に示します。`\0` は NUL 1 バイトです。

~~~
part = i[1] || ciphertext_slice[S]
signed = UTF8("CipherChannel/CC3/part-signature\0")
      || u32be(99) || H
      || u32be(24) || nonce
      || u32be(1 + S) || part
packet = nonce[24] || part || signature[64] || H[99]
~~~

標準形式では `CC3.` に続けてパケット全体をパディングなしの Base64url にします。単語形式では CC2 と同じ識別子と辞書でパケット全体を表現します。末尾から 98 バイト目の版が 3 なら CC3 のパケットとして読み取ります。

### CC4（画像と説明文）

1枚の静止画と任意の説明文を1件の添付として配送します。[Discord のファイルアップロード](https://docs.discord.com/developers/reference#uploading-files)に従い、`files[0]` にファイル名 `cipher.bin` の暗号文を、`payload_json` の `attachments[0].description` に署名付きの情報を指定します。メッセージの `content` は送信時に省略し、受信時には空文字列であることを検査します。メンションは無効です。元のファイル名は送信しません。画像を送る Bot には [「ファイルを添付」権限（`ATTACH_FILES`）](https://docs.discord.com/developers/topics/permissions) が必要です。

#### バイト列

- `H` は CC2 と同じ配置の98バイトのヘッダーです。先頭2バイトは版の `04` と辞書を使わないことを示す `00` です。
- `N` は毎回新しく生成する24バイトの暗号 nonce です。要求 nonce は別に生成します。
- `T` は説明文の UTF-8 バイト列（0～16,384バイト）、`F` は元画像（1～8,388,608バイト）です。`u16be` は2バイトの符号なしビッグエンディアン整数です。

~~~
P = u16be(T.length) || T || F
C = XChaCha20-Poly1305.seal(room_key, N, P, aad = H)
D = u32be(C.length) || SHA256(C)
signed = UTF8("CipherChannel/CC4/image-signature\0")
      || u32be(98) || H || u32be(24) || N || u32be(36) || D
S = Ed25519.sign(signing_secret, signed)
description = "CC4." || base64url_no_pad(H || N || D || S)
~~~

`C` の末尾は16バイトの認証タグです。ファイルには `C` だけを入れます。長さは19～8,405,010バイトです。署名は64バイトで、符号化前の `H || N || D || S` は222バイト、識別子を含めた `description` は300文字です。署名対象に暗号文全体の長さとダイジェストを含めることで、添付ファイル取得前に送信者の署名を検査できます。

#### 取得と表示

1. ファイルが1個であり、ファイル名・説明欄の構文・サイズが一致することを確認します。通常の添付や、`CC4.` で始まる文字列だけを本文に貼り付けた投稿は取り込みません。
2. ルーム、チャンネル、実際の投稿者 ID、登録鍵による Ed25519 署名、鍵世代、論理 ID の競合を検査します。表示対象の画像は投稿 ID と `base64url_no_pad(SHA256(S))` の組で参照します。画面の状態通知に画像、説明文、添付 URL は含めません。
3. 表示範囲に近づいたときに暗号文キャッシュを参照します。キャッシュにない場合は [Discord REST で投稿を再取得](https://docs.discord.com/developers/resources/message#get-channel-message)し、投稿・送信者・添付情報が一致することを確かめます。[期限付きの添付 URL](https://docs.discord.com/developers/reference#signed-attachment-cdn-urls) は永続化しません。
4. ダウンロードは Bot トークンを持たない別の HTTPS クライアントで行います。許可する宛先は `https://cdn.discordapp.com/attachments/{channel_id}/{attachment_id}/cipher.bin` とそのクエリーだけです。リダイレクトは追跡せず、署名済みのサイズで読み取りを制限します。
5. ファイルのバイト数と SHA-256 を照合し、`H` を AAD として復号・認証します。説明文の UTF-8 と画像本体を検査し、PNG、JPEG、WebP の静止画だけを受け入れます。各辺8,192ピクセル、合計2,400万画素、展開後の画素データ96 MiB が上限です。形式判定に拡張子やブラウザーの MIME 型は使いません。
6. プレビューは向きを補正して最大896×640ピクセルの PNG を端末内で生成します。元画像の表示と保存では改めて認証と画像の検査を行います。ファイル取得中の削除や変更を再確認し、古い結果を表示しません。保存先は Windows のダイアログで指定した新規ファイルに限ります。

### 共通の検証と保存

サイズ・構文・版、設定済み room/channel と実際の channel、実際の author ID、信頼済み公開鍵による署名を各投稿で確認します。署名検証を通った投稿だけを logical_message_id でまとめます。同一位置の同一パケットは1回だけ数えます。形式、共通ヘッダー、暗号 nonce が一致しない場合や、同一位置の内容が競合する場合はそのグループの本文を表示しません。

分割したテキストがすべてそろったら、位置順に並べて分割幅、合計長、総数を再検査します。受信時のヘッダー元バイト列を AAD とし、key_id に対応する鍵で全体を認証・復号した後に UTF-8 として表示します。欠落中は件数のみを表示します。未検証の投稿、断片の平文、部分的な復号結果は表示しません。古い時刻だけを理由に拒否しません。

v0.3.0 は SQLite の `user_version` 0 または 1 から 2 へ、`messages` と `pending` を 1 トランザクションで移行します。以前の投稿と送信要求は単独の投稿として扱い、元の文字列、要求 nonce、同期位置、削除記録を維持します。新しい送信は全件をまとめて保存し、`(logical_id, part_index)` を主キーとします。送信中の強制終了後は試行中の位置を結果不明とし、未送信の位置は待機状態に保ちます。

v0.4.0 は `user_version` 0・1・2 から 3 へ直接移行できます。v0.3.0 の分割位置・総数・送信済み状態も維持します。移行後は旧版で開けません。CC4 の場合、`messages.content` と `pending.ciphertext` には添付の署名付き情報が入り、`image_blobs` に対応する暗号文を保存します。送信要求とファイルは同じトランザクションで保存します。起動時と画像追加時に直近16件を残し、送信中・再試行可能なファイルも保持します。削除・編集で対応する最後の投稿がなくなるとキャッシュから除去します。明示的な再試行には、元の要求 nonce、署名付き情報、暗号化ファイルを使います。

## 投稿の識別と同期

Discord message ID で REST、Gateway、自分の送信応答を統合します。画面の1件に対応するすべての投稿 ID を照合し、一部が削除・変更されたら再評価します。履歴の境界で先頭の分割投稿が欠けているときは、接続時や履歴の追加読み込み時に、最大1ページを追加で取得します。

Discord の nonce / enforce_nonce 用の要求識別子は投稿ごとに生成する 22 文字です。確認が取れない投稿があれば後続を止めます。明示的な再試行は作成から 120 秒以内に限ります。保存済みの送信要求の署名、送信者、復号結果を再確認し、結果不明時には直近 100 件も照合します。確認済みの位置を飛ばし、残りにはそれぞれ最初と同一の要求識別子と content を使います。Discord 上での複数投稿は一括処理ではなく、送信途中の投稿が残ることがあります。無期限の重複防止は保証しません。

## 公開プロフィールと信頼

公開プロフィールは Bot ID、表示名、Ed25519 公開鍵、SHA-256 指紋、signing_key_id だけです。指紋の表示形式は大文字 hex 32 組を「:」で区切ったものです。鍵本体から指紋と signing_key_id を再計算し、弱い公開鍵も拒否します。

信頼登録には別経路で確認した指紋との完全一致が必要です。既存 Bot ID に異なる鍵を黙って上書きできません。招待ファイルの復号成功は所有者本人の証明ではなく、招待に含まれるプロフィールは別途確認・信頼登録するまで未登録のままです。自分自身の署名公開鍵はローカル秘密鍵から導出します。

## 秘密ストア

Bot トークン、署名秘密鍵、全ルーム鍵、旧鍵、信頼設定は一つの設定を Windows ユーザー範囲 DPAPI で保護して保存します。CRYPTPROTECT_LOCAL_MACHINE は指定せず、CRYPTPROTECT_UI_FORBIDDEN を使用します。固定のアプリ用途識別子を additional entropy として渡します。

保護完了後に暗号化済みバイトだけを同じディレクトリの一時ファイルへ書き、ファイルを sync して atomic replacement します。OS 保護失敗時にファイルを作らず、平文保存へフォールバックしません。既存ストアの復号・検証失敗を「設定なし」と見なして新規鍵に置き換えません。非 Windows では DPAPI 保存を拒否します。

秘密型は Debug を実装しません。秘密鍵、トークン、復号バッファ、解除コードは可能な範囲で zeroize します。表示用の本文は Rust と WebView のメモリーに存在し、OS のページング、他の同一ユーザープロセス、メモリーダンプまで防ぐ保証はありません。SQLite には暗号文と必要な配送メタデータだけを保存します。

## age 招待と個人バックアップ

バイナリ age v1 のパスフレーズ暗号化を既存ライブラリで使います。解除コードはアプリが OS 乱数 32 バイト（256 ビット）から生成します。ファイルとコードは別経路で共有します。ファイルには解除コードを保存しません。

| 項目 | 招待 | 個人バックアップ |
|---|---|---|
| kind | cipherchannel-room-invite | cipherchannel-personal-backup |
| schema_version | 1 | 1 |
| 内容 | room_id、channel_id、現在の key_id・鍵、公開プロフィール | 自分の署名秘密鍵・Bot ID・表示名、全ルーム鍵・旧鍵・有効鍵、信頼済みプロフィール |
| Bot トークン | 含めない | 含めない。復元先で再入力 |
| 署名秘密鍵 | 含めない | 含める |
| 使い道 | 友人とのルーム参加・鍵更新 | 本人のみの復元 |

別々の Rust 型により、個人バックアップを友人向け招待として出力・解釈できません。

取り込み上限は暗号化ファイル 1 MiB、復号後 512 KiB、scrypt の log2(N) は 16。出力の log2(N) は 15。解除コードの入力は 256 バイトまでです。age の set_max_work_factor を復号前に設定します。末尾まで正常に認証されたことと、種類・版・ID・鍵長・プロフィール・重複フィールドの検証を終えてから候補設定を作ります。平文の一時ファイルは作りません。候補の DPAPI 保存が成功してからメモリー設定を差し替えます。

同じルームへの鍵追加では旧鍵を保持し、有効な送信鍵の変更には明示操作が必要です。古い招待の取り込みだけで有効鍵を巻き戻しません。同じ鍵 ID に違う鍵が来た場合は拒否します。鍵更新は独立した新しい鍵・ID を生成し、参加を続ける人だけへ新しい招待を別経路で渡します。

## 境界と制約

Discord には投稿 Bot、チャンネル、時刻、暗号文の長さなどが見えます。Bot トークンを持つ攻撃者による取得・削除など、配送基盤の妨害は防げません。ルーム共有鍵の漏えいによりその世代の過去履歴も読めるため、前方秘匿性はありません。既に渡した平文や鍵は撤回できません。署名は共有鍵を知る参加者同士の送信者の区別に使います。

これは少人数向け MVP で、独立したセキュリティ監査済み製品とは主張しません。暗号アルゴリズム、署名、scrypt、age、DPAPI を独自実装しません。

## 実装で参照した一次資料

- [RustCrypto chacha20poly1305 0.10.1](https://docs.rs/chacha20poly1305/0.10.1/chacha20poly1305/)
- [ed25519-dalek 2.2.0 verify_strict](https://docs.rs/ed25519-dalek/2.2.0/ed25519_dalek/struct.VerifyingKey.html#method.verify_strict)
- [age](https://docs.rs/age/0.11.5/age/)（0.11 系 API と採用版の配布ソースを確認）
- [Windows CryptProtectData](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata)
- [tempfile atomic persist](https://docs.rs/tempfile/latest/tempfile/struct.NamedTempFile.html#method.persist)
- [Serenity CreateAttachment](https://docs.rs/serenity/0.12.5/serenity/builder/struct.CreateAttachment.html)
- [reqwest ClientBuilder](https://docs.rs/reqwest/0.12.28/reqwest/struct.ClientBuilder.html)
- [image Limits](https://docs.rs/image/0.25.10/image/struct.Limits.html)
- [Tauri バイナリ IPC](https://v2.tauri.app/develop/calling-rust/) と [WebView2 のドラッグ＆ドロップ設定](https://v2.tauri.app/reference/config/#dragdropenabled)
