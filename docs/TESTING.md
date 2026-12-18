# 検証手順と実施記録

自動テストはBotトークンなしで動作し、Discordへ投稿しません。実Botを使う確認は、各利用者が自分のPC上で設定し、明示的に送信してください。トークン・ルーム鍵・招待の解除コードを、チャット、Issue、CI設定、ログへ貼り付けないでください。

## 再現環境

- Windows 11 x64、Microsoft C++ Build ToolsとWindows SDK、WebView2 Runtime。
- Node.js `24.19.0`、pnpm `11.19.0`。
- Rust `1.99.0`、`x86_64-pc-windows-msvc`。リポジトリの`rust-toolchain.toml`を使用します。
- 依存関係は`pnpm-lock.yaml`と`src-tauri/Cargo.lock`で固定します。

リポジトリのルートからPowerShellで実行します。各コマンドが成功してから次へ進んでください。

```powershell
npm install --global pnpm@11.19.0
rustup toolchain install 1.99.0 --profile minimal --component rustfmt --component clippy --target x86_64-pc-windows-msvc
pnpm install --frozen-lockfile
pnpm typecheck
pnpm test
pnpm build
cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check
cargo test --manifest-path src-tauri/Cargo.toml --locked
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings
pnpm run build:windows:exe
```

インストーラーまで作る場合は `pnpm run build:windows` を実行します。NSIS成果物は `src-tauri/target/release/bundle/nsis/` に作成されます。署名用証明書を設定していないビルドは未署名です。

両方のコマンドは `package.json` 内で Tauri に `-- --locked` を渡します。PowerShell が区切りの `--` を取り除くのを防ぎ、Cargo がロックファイルを変更しないようにします。

テスト名だけを確認するには次を使います。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked -- --list
pnpm test --reporter=verbose
```

## 自動テストが確認する境界

| 領域 | ソース | 確認内容 |
| --- | --- | --- |
| 配送暗号 | `src-tauri/src/crypto.rs` | 日本語・絵文字・改行の往復、ヘッダー・nonce・暗号文・署名の改ざん、元ヘッダーバイト列の認証、誤鍵・未知鍵・未登録送信者、別Bot・チャンネル・ルーム、未対応版、重複JSONフィールド、過大入力、完成済み2000文字境界 |
| Discord境界 | `src-tauri/src/discord.rs` | 固定ホストURLのみ受理、ID精度の保持、平文送信の拒否、nonce長、`enforce_nonce`、mentions無効化、認証・Intentエラーと例外の秘匿 |
| 単語形式 | `src-tauri/src/crypto/words/tests.rs` | 各256語の辞書の順序とハッシュ、ひらがな・英単語の相互通信、鍵更新、語の変更や辞書の差し替え、不正な空白や辞書外の語の拒否、本文463・295バイトの境界 |
| 分割投稿 | `src-tauri/src/crypto/multipart/tests.rs` | 3形式の単独投稿と複数投稿の境界、本文16,384バイト、各投稿の長さ、逆順・重複・欠落・他メッセージの混入、位置・件数・署名・暗号文の変更、全体の認証後にのみ復号 |
| 画像の配送と検証 | `src-tauri/src/crypto/photo/tests.rs`、`src-tauri/src/discord/image_tests.rs` | 署名・添付の改変、鍵の世代、投稿者とチャンネル、URL 制限、通常添付の除外、ローカルの模擬 HTTP サーバーで Serenity の実際の multipart 送信と応答処理 |
| 画像の復号・表示・保存 | `src-tauri/src/media/tests.rs`、`src-tauri/src/application/images/tests.rs`、`src-tauri/src/cache.rs` | 3形式の静止画、アニメーション拒否、サイズ・UTF-8 境界、2個の模擬 Bot、取得中の削除、編集、再起動、再試行、DB と WAL の平文検査、原本の保存と上書き防止 |
| 画像の UI | `src/ChatImages.test.tsx` | 選択・ドロップ・貼り付け・取消、権限不足、オフライン、説明文と IME、送信結果不明、遅延読み込み、プレビュー解放、拡大と保存、バイナリ IPC |
| キャッシュ | `src-tauri/src/cache.rs` | CC1専用DBからの移行、単語形式を含む履歴と再送待ちの保持、本文欠落の部分更新、編集と古いRESTの競合、通常投稿へ変更後の復活防止、永続削除記録、再起動時の結果不明化、DB/WALへの平文マーカー漏出防止 |
| 同期・送信 | `src-tauri/src/sync.rs` | 別Botの投稿、REST/Gatewayの両到着順、351件の履歴から350件の切断中投稿を補完、失敗時にcheckpointを進めない、取得中の新着・編集・削除、一括削除、古い表示履歴の再照合、HTTP応答喪失、同一暗号文・nonceの明示再送、期限後の再送拒否、429/401/403/切断時の自動再送防止 |
| 秘密保存 | `src-tauri/src/secrets.rs` | DPAPI保護と改ざん拒否、保護失敗時の平文保存禁止、原子的置換失敗で元データ保持、公開鍵指紋と明示的信頼、秘密鍵形式、旧鍵の保持 |
| 招待・バックアップ | `src-tauri/src/transfer.rs` | 招待にトークン・署名秘密鍵を含めない、誤コード・改ざん・切断・kind不一致、サイズ・scryptコスト上限、取り込み失敗の非破壊性、招待の信頼確認、旧招待による送信鍵巻き戻し禁止、旧鍵を含むバックアップ復元 |
| 日本語UI | `src/App.test.tsx` | IME確定・keyCode 229・変換終了直後の誤送信防止、Enter/Shift+Enter、空入力、送信失敗・結果不明・編集中・画面移動時の下書き保持、安全なテキスト表示、署名・鍵エラー、トークン入力の即時消去、安全なエラー表示 |

DPAPIの実テストはWindowsで実行します。他のOSでOS秘密保護が利用できない場合、成功したWindows検証として数えません。テストは模擬データを使用し、実プロフィールを読み取る必要はありません。

同期テストの351件ケースはモックです。実チャンネルへ大量投稿してレート制限を引き起こす必要はありません。実際の429やネットワーク障害の再現は通常利用と別の検証環境で行い、自動テスト結果と区別して記録してください。

## 2台のWindows PC・2個のBotによる確認

準備はREADMEのBot作成手順に従います。PC AのBot AとPC BのBot Bは別のBotであり、それぞれのトークンは本人だけが入力します。同じ通常のサーバーテキストチャンネルへ両Botを参加させ、実効権限`VIEW_CHANNEL`、`READ_MESSAGE_HISTORY`、`SEND_MESSAGES`を付けます。両BotのDeveloper PortalでMessage Content Intentを有効にします。

1. 両PCでアプリを起動し、各自のBot認証とチャンネル確認を行います。この段階でチャンネルに投稿が増えないことを確認します。表示されたBot IDが異なることも確認します。
2. Aでルームを作り、暗号化した招待ファイルを出力します。Bへファイルと解除コードを別の経路で渡します。Bは自分のトークンを登録済みのアプリで招待を読み込みます。
3. 公開プロフィールのBot ID・名前・指紋を双方が別経路で確認し、明示的に信頼登録します。Bの公開プロフィールもAへ渡します。招待を開けただけでは相手を本人と確認したことになりません。
4. 両PCで「Discord表示」を「標準」にします。Aから「こんにちは👋」と改行を含むメッセージを1件送信し、BでAの信頼済み名前・日時・本文を確認します。Bからも返信してAで確認します。Discord公式画面には両Botの`CC1.`暗号文が見えることを確認します。自分のBotのエコーだけではMessage Content Intentの確認になりません。
   - 両方が v0.2.0 以降なら、Aを「ひらがな」、Bを「英単語」に変えます。それぞれ「こんにちは」を入力し、Aは218語・655文字、Bは219語・880文字になることを確認して送ります。
   - Discord公式画面の先頭は順に`ことのは`、`cipher words`です。アプリでは両方の投稿が「こんにちは」と読めること、再起動後にも標準を含む3種類が正しく読めることを確認します。
   - 両方が v0.3.0 以降なら、Bを「英単語」にし、日本語の「あ」を100文字入力します。2件に分けて送信すると表示されることを確認し、1回だけ送信します。Discordに2件の単語列が届き、AとBのアプリでは改変なく1件に復元されることを確認します。続いてAを「ひらがな」にして、155文字の「あ」で同様に確認します。
   - 「標準」で「あ」を400文字入力し、2件に分かれることを確認します。先頭と末尾の文字を変えて送信し、順番を確認します。権限のある管理者が検証用の2件目を削除した場合、アプリから本文が消え、残った投稿の受信件数のみが表示されることを確認します。
5. 信頼登録前の別BotのCC1・CC2投稿や、Discordの通常投稿が、正当なチャット本文として表示されないことを確認します。未検証の本文を表示しないまま鍵・署名の問題が説明されることを確認します。
6. Aを終了し、Bから数件送信します。Discordに暗号文が残ることを確認した後、Aを再起動します。追加投稿が欠落・重複なく表示され、以前の履歴も読めることを確認します。
7. Aで過去履歴を追加読み込みし、上へスクロールしたままBから新着を送ります。Aが強制的に最下部へ移動しないことを確認します。表示済みの検証用投稿をDiscordの権限ある管理者が削除した場合、再接続後に本文が残らないことも確認します。編集・bulk deleteの網羅はモックテストで行います。
8. Aでネットワークを一時的に切断します。接続状態が変わり、オフラインの入力がメモリーに残ること、復帰だけで勝手に投稿されないことを確認します。送信結果が不明なら、先に履歴を照合します。同じ操作の再送は同じ暗号文とnonceを使い、2分を過ぎた不明投稿は再送できないことを確認します。
9. Aで鍵更新を行い、新しい招待をBへ別経路で渡します。新鍵の送信と旧鍵の履歴復号を確認します。その後、古い招待を再取り込みしても送信用の鍵が黙って以前へ戻らないことを確認します。
10. 個人バックアップを出力し、別の検証用Windowsユーザーまたは別PCで復元します。Botトークンは再入力が必要なこと、旧鍵と信頼済みプロフィールが復元されることを確認します。元の稼働プロフィールは上書きせず、検証用環境を使います。
11. 日本語IMEで変換候補をEnter確定しても送信されないこと、Shift+Enterで改行できること、上限超過で入力が失われないことを確認します。
12. アプリの終了後にCipherChannelのプロセスとGateway接続が残らないことを確認します。インストーラーを作成した場合は、検証用PCでインストール・初回起動・終了・アンインストールを確認します。

設定不備も専用の検証Botで確認できます。Message Content Intentを無効にして再接続すると設定エラーになること、チャンネル権限上書きで必要権限を拒否すると権限エラーになること、無効なトークンで認証エラーになることを確認し、無限再試行しないことを観察します。空の履歴だけを根拠にIntent不備と判定しないでください。

### 画像を2台で確認する手順（v0.4.0 以降）

1. 両PCを v0.4.0 以降にそろえ、上記の信頼登録とテキスト送受信を済ませます。対象チャンネルで両Botに `ATTACH_FILES` を許可して再接続します。個人情報を含まないテスト用の静止画を使います。
2. PC Aで「＋」からPNGを選びます。送信前に「×」で取り消し、Discordに投稿がないことを確認します。次にドラッグ＆ドロップして説明文を添え、Enterで送ります。PC Bでプレビューと説明文を確認します。
3. Discord公式画面に `cipher.bin` が1件届き、元の画像・ファイル名・入力した説明文が公開されていないことを確かめます。PC Bでプレビューをクリックし、原寸表示とEscを確認します。保存した画像と送信元のファイルで `Get-FileHash -Algorithm SHA256` の結果を比較します。
4. PC BからJPEGとWebPを1枚ずつ送って確認します。Windowsの画面切り取りをCtrl+Vで貼り付け、説明なしで送る操作も試します。送信操作前に投稿されないことを確認します。
5. PC Aをオフラインにし、取得済みの画像を開きます。PC B側でテスト用投稿を削除し、PC Aが再接続して同期すると画像と説明が消えることを確認します。
6. PC AのBotだけ `ATTACH_FILES` を拒否して再接続します。画像の送信時に案内が出て下書きが保持され、画像を取り消すとテキストを送信できること、PC Bからの画像が表示できることを確認します。検証後は権限を戻します。

## CI

[Windows CI](../.github/workflows/ci.yml)は`main`・`master`へのpush、pull request、手動起動で動作します。実Bot認証情報は使いません。GitHub提供の`windows-2025`はWindows Server 2025であり、Windows 11実機のUI検証を代替しません。[公式runner構成](https://github.com/actions/runner-images/blob/main/images/windows/Windows2025-Readme.md)

通常実行は型検査、フロントエンドテスト・ビルド、Rust整形・テスト・Clippy、Windows実行ファイルのビルドを行います。手動起動時だけ`installer`を有効にすると未署名NSISインストーラーを作り、成果物を14日間保持します。GitHub Releaseへの公開処理はありません。

Actionsは公式リポジトリの公開タグを`git ls-remote`で照合し、完全なコミットSHAへ固定しています。権限は`contents: read`で、checkoutの認証情報をGit設定に保存しません。`pull_request_target`を使わず、fork PRへアプリの秘密情報を渡しません。[GitHubの安全な利用指針](https://docs.github.com/en/actions/reference/security/secure-use)

## 2026年10月22日の実行記録

2026年10月22日、Windows 11 Home x64（OSビルド `10.0.26200`）の作業ツリーで実行しました。Gitコミット・GitHubへの公開は行っていません。Discord風のレール・チャンネル一覧・メンバー一覧・全画面設定へ更新した後、フロントエンド検証と配布用ビルドを再実行しています。暗号・保存・通信処理のRustソースはこのデザイン変更では変更していません。

| 検証 | 結果 | 実施内容・範囲 |
| --- | --- | --- |
| フロントエンド型検査 | 成功 | `pnpm typecheck` |
| フロントエンドテスト | 成功 | `pnpm test`、23件成功 |
| Vite本番ビルド | 成功 | `pnpm build`、同梱するUI資材を生成 |
| Rust整形 | 成功 | `cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check` |
| Rust Clippy | 成功 | `cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings` |
| Rustテスト | 成功 | `cargo test --manifest-path src-tauri/Cargo.toml --locked`、43件成功・失敗0件・無視0件。Windows DPAPIの実呼び出しを含む |
| Windows実行ファイル | 成功 | `src-tauri/target/release/cipherchannel.exe`、MSVC x64リリースビルド |
| NSISインストーラー | 成功 | `pnpm tauri build --bundles nsis -- --locked`。成果物は `src-tauri/target/release/bundle/nsis/CipherChannel_0.1.0_x64-setup.exe`。未署名 |
| Windows 11起動スモークテスト | 成功 | 実行ファイルを起動し、7秒後の生存、CipherChannelウィンドウの生成、応答状態を確認。Bot未設定で実行 |
| ブラウザーUI確認 | 成功 | Microsoft Edgeで1365×900、1180×810、820×620、600×800を確認。ページのはみ出し・例外なし。メンバー一覧開閉、チャンネル折り畳み、送信、設定タブとEsc終了、下書き保持、入力欄の伸縮と200px上限、未設定状態の導線を確認 |
| ネイティブUIの全操作確認 | 未実施 | Windows上の起動確認と、ブラウザープレビューでの操作確認を実施。WebView2での手動通し操作とは区別する |
| インストール・アンインストール | 未実施 | インストーラー生成まで。上記の検証用PC手順で確認する |
| 2PC・2Bot相互通信 | 未実施 | 実Botトークンは提供・使用していない。Discord同期・送信はモックで検証 |
| GitHub Actions実行 | 未実施 | workflow作成と公式ActionsのコミットSHA照合まで。リモートへ公開していない |
| npm依存関係の脆弱性照会 | 結果取得不可 | `pnpm audit --prod --audit-level high` はnpmのsecurity endpointへの通信がタイムアウトし、終了コード1。脆弱性なしとは判定していない |
| 独立したセキュリティ監査 | 未実施 | 自動テストやビルド成功は監査を意味しない |

ブラウザーの確認はデモデータを使用しました。ネイティブ起動では実Botに接続せず、ウィンドウとプロセスの応答を検査しました。終了処理とGateway切断の実環境確認は、上記2PC手順に含めています。

アプリケーション層では、通常の設定取得に秘密情報が含まれないこと、破損した秘密ストアを上書きしないこと、同じlogical_message_idに異なる正当な暗号文がある場合に両方の本文を隠すこともテストしています。UIは古いsnapshotが後着した場合に無視し、削除済み本文が再表示されないことを検証しています。追加の3件では、メンバー一覧の開閉中の下書き保持、Bot IDの重複除外とオンライン状態を推測表示しないこと、レールから招待設定への導線を確認しています。

## 2026年11月15日の公開前再確認

Windows環境で次を再実行し、成功しました。

- フロントエンド型検査: `pnpm typecheck`。
- UIテスト: `pnpm test`、23件成功。
- Rustテスト: `cargo test --manifest-path src-tauri/Cargo.toml --locked`、43件成功。
- Rust整形: `cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check`。

GitHub Actionsで固定したコミットSHAを各Actionの公式リポジトリと再照合しました。公開対象のソース48ファイルを点検し、実トークン・秘密鍵・解除コード・個人の絶対パスは検出されませんでした。

## 2026年12月18日の v0.2.0 検証

Windows x64 上で単語形式を含む検証を行いました。今回使用した pnpm は 11.25.0 です。

- `pnpm typecheck` と `pnpm test` が成功し、UIテスト28件が通りました。語数・投稿文字数・上限超過時の送信停止・下書きの維持・設定の保存・再試行時の形式保持を含みます。
- `cargo test --manifest-path src-tauri/Cargo.toml --locked` の52件が成功しました。信頼済みの別Botとの暗号化・復号、1語の変更の検出、3形式混在の履歴、旧DBからの移行、モック通信による再送を含みます。Clippy も全ターゲットで成功しました。
- Edgeの一時プロファイルでローカルデモを開き、幅1,365・1,180・1,051・820・600・390ピクセルで表示と上限超過時の操作を確認しました。
- `pnpm tauri build --bundles nsis -- --locked` でフロントエンド、Windows x64 実行ファイル、未署名の `CipherChannel_0.2.0_x64-setup.exe` を生成し、バージョンを確認しました。
- この検証では、実際のDiscordへの投稿、2台のPCを使う通信、インストールとアンインストールは行っていません。

## 2026年12月18日の v0.3.0 検証

- Windows x64 で `cargo test --manifest-path src-tauri/Cargo.toml --locked` が65件、`vitest run` が34件成功しました。`tsc --noEmit`、Rust の整形検査、全ターゲットの Clippy にも合格しました。
- モックを使って、3件中2件目での通信断、再起動後の手動再試行、遅れて届く Gateway 通知、履歴からの送信確認を検証しました。確認済みの位置は再送せず、未確認の位置は元の暗号文と要求 nonce を使います。最後の位置の検査や DB 保存に失敗した場合は、先頭の投稿も送信されません。
- v0.1.0 と v0.2.0 のキャッシュ移行、旧形式の再試行、異なる形式を含む履歴、100件のページ境界、1件の削除後の本文非表示を検証しました。
- Edge の一時プロファイルでブラウザーデモを開き、幅 1,365・1,180・1,051・820・600・390 ピクセルで3形式の分割件数、上限、送信操作を確認しました。複数行と絵文字を含む下書きが送信後に1件として表示されました。
- `pnpm tauri build --bundles nsis -- --locked` で Windows x64 実行ファイルと未署名の `CipherChannel_0.3.0_x64-setup.exe` を生成し、両方のファイルのバージョンを確認しました。
- 実際の Discord への投稿、2台の実機間の通信、インストールとアンインストールは未実施です。

## 2026年12月18日の v0.4.0 検証

- ローカルのビルド環境は Node.js 24.22.3、pnpm 11.25.0、Rust 1.99.0 です。CI では上記の固定バージョンを使用します。
- Windows x64 で Rust 87件、Vitest 48件が成功しました。TypeScript の型検査、Rust の整形検査、全ターゲットの Clippy も通りました。
- 実トークンを使わず、2個の模擬 Bot で信頼確認、画像と説明文の復号、応答喪失と再試行、再起動後のオフライン表示、削除と編集、原本の保存を確認しました。ループバックのテストでは Serenity が実際に送る暗号文・添付名・署名付き情報・要求 nonce を照合しました。
- Edge の一時プロファイルで1,365・1,180・1,051・820・600・390ピクセル幅のブラウザーデモを検証しました。画像の選択、模擬ドロップ・貼り付け、取消、画像だけの投稿、説明付きの投稿、拡大と原寸表示、Esc、保存後のバイト一致を確認しました。連続投稿時の最下部追従、過去ログ閲覧時の位置維持、表示範囲外のプレビュー解放と復帰、既存のテキスト3形式も確認しました。
- 別途、ローカルの検証専用ビルドを一時プロフィールと非表示の WebView2 で起動しました。Discord 通信を模擬し、画面の貼り付けイベント、Tauri のバイナリ IPC、Rust の暗号化・復号、プレビューと拡大表示を確認しました。上限試験では PNG の末尾にデータを追加した8 MiBのファイルと16,384バイトの説明文が復号後に完全一致しました。
- `pnpm run build:windows` で Windows x64 実行ファイルと未署名の `CipherChannel_0.4.0_x64-setup.exe` を生成し、両方の製品バージョンが 0.4.0 であることを確認しました。
- 実際の Discord サーバー・CDN と2台の実機を使った送受信、Windowsのクリップボードやエクスプローラーからの手動操作、保存ダイアログの手動操作、インストールとアンインストールは未実施です。

## 既知の制約と残る確認

- 間接依存の `proc-macro-error2 2.0.1` に、将来のRustで拒否される可能性がある警告が出ています。内容はprivateな `proc_macro` の再エクスポートです。固定したRust 1.99.0ではビルド・テスト・Clippyが成功しています。ツールチェーン更新時に再確認してください。詳細は `src-tauri` で `cargo report future-incompatibilities` を実行して確認できます。
- 表示時はlogical_message_idの全履歴重複検査のためキャッシュ内の暗号文を走査・検証します。非常に大量の履歴に対する性能測定は未実施です。
- 大量の表示履歴をDiscordと再照合すると、レート制限に従って時間がかかります。実ネットワークの権限・Intent・接続状態はモックの結果だけでは保証できません。
- インストーラーにはコード署名を設定していません。一般配布時の署名証明書とリリース運用は別途用意してください。
