# 開発への参加

変更前に README のセットアップを行い、実 Bot を使わずにテストを実行してください。

```powershell
pnpm install --frozen-lockfile
pnpm typecheck
pnpm test
pnpm build
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo test --manifest-path src-tauri/Cargo.toml --locked
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings
```

暗号・信頼登録・同期・永続化を変更する場合は、成功例だけでなく拒否すべき入力と競合のテストを追加してください。独自の暗号アルゴリズムは追加しないでください。

依存の更新は lockfile と一緒に提出してください。UIの変更には、個人情報を含まないデモ画面と、IME・失敗時の下書き保持の確認結果を添えてください。

実トークン、解除コード、個人バックアップ、実データベースはコミットしないでください。README等に記載する手順は実行済みと未実施を区別してください。

貢献した内容は本リポジトリの MIT License で提供するものとします。
