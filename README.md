<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.png">
  <img src="docs/images/logo-light.png" alt="pastetense" width="112">
</picture>

# pastetense

A lightweight clipboard history for macOS and Windows.<br>
macOS と Windows の軽量クリップボード履歴

[![CI](https://github.com/tainakanchu/pastetense/actions/workflows/ci.yml/badge.svg)](https://github.com/tainakanchu/pastetense/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tainakanchu/pastetense)](https://github.com/tainakanchu/pastetense/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

<img src="docs/images/screenshot.png" alt="pastetense panel" width="480">

</div>

## Features / 機能

- **Hotkey panel** at the cursor, paste straight into the app — `CmdOrCtrl+Shift+V`<br>ショートカットでカーソル付近に開き、元のアプリへそのまま貼り付け
- **Search** as you type, Japanese partial match included<br>インクリメンタル検索（日本語の部分一致も可）
- **Text and images**, formatting kept (HTML / RTF) — paste it with or without; pin what you reuse<br>テキストと画像を記録。書式も残し、書式付き / 書式なしを選んで貼り付け。よく使うものはピン留め
- **Holes, not secrets** — copies marked "don't record" (password managers), or made in apps you exclude, leave only *when* and *why*<br>「記録しない」印のコピーや除外したアプリでのコピーは中身を残さず「いつ・なぜ」だけを穴として表示
- **Secret hold** (opt-in) — re-paste a password for a few minutes, memory only<br>秘密のコピーの一時保持（任意）。数分だけメモリ上に保持
- **Encrypted at rest** — SQLCipher + OS keychain<br>履歴と画像は端末内でも暗号化（鍵は OS のキーチェーン）
- **E2E-encrypted sync** via Google Drive and/or your own relay; add a device by approving it on one that already syncs (or use a sync code / your own passphrase); images optional via Drive (experimental)<br>Google ドライブ / 自前リレーでエンドツーエンド暗号化の同期。新しい端末は同期中の端末で「許可」するだけで参加（同期コードや自分で決めた合言葉も可）。画像も Drive で同期可（実験的）
- **Restore clipboard** after paste (opt-in)<br>貼り付け後にクリップボードを元に戻す（任意）

## Install / インストール

Download from [Releases](https://github.com/tainakanchu/pastetense/releases/latest) (macOS Apple Silicon / Windows). Builds are unsigned:<br>
[Releases](https://github.com/tainakanchu/pastetense/releases/latest) からダウンロード。署名なしビルドのため初回だけ:

- **macOS**: System Settings → Privacy & Security → *Open Anyway*, then allow pasting (Accessibility, or *App Protection Override* on 27.3+).<br>「このまま開く」で起動し、貼り付けの権限を許可
- **Windows**: SmartScreen → *More info* → *Run anyway*.<br>SmartScreen で「詳細情報」→「実行」

Details / 詳細: [docs/setup.md](docs/setup.md)

## Keys / キー操作

| Key | Action / 動作 |
| --- | --- |
| `Enter` / `Shift+Enter` | Paste (with formatting) / Paste as plain text — 貼り付け（書式付き） / 書式なしで貼り付け |
| `⌘/Ctrl + C` | Copy only (no paste) — コピーのみ |
| `⌘/Ctrl + 1–9` | Paste Nth item — N 番目を貼り付け |
| `Space` / `⌘/Ctrl + ↓` | Expand row — その場で広げる |
| `⌘/Ctrl + P` | Pin — ピン留め |
| `⌘/Ctrl + Backspace` | Delete — 削除 |
| `⌘/Ctrl + O` | Open URL in browser — ブラウザで開く |
| Right-click / `Menu` key / `Shift+F10` | Item menu — 項目のメニュー |
| `⌘/Ctrl + ,` / `Esc` | Settings / Close — 設定 / 閉じる |

## Docs / ドキュメント

- [Usage / 使い方](docs/usage.md) — keys, formatting, holes, images
- [Data & privacy / データとプライバシー](docs/privacy.md) — encryption, secret hold, restore clipboard
- [Sync / 同期](docs/sync.md) — Google Drive setup, adding a device, sync code / passphrase, relay, E2E encryption
- [Setup & release / セットアップ・リリース](docs/setup.md) — permissions, signing, updater, release
- [Sync relay / 同期リレー](packages/sync-relay/README.md) — Cloudflare Workers deployment

## Development / 開発

Node.js 26+, pnpm 12+, Rust stable. Built with Tauri 2 + React.

```sh
pnpm i
pnpm tauri dev    # run the app / 開発起動
pnpm test         # vitest
cd apps/desktop/src-tauri && cargo test
```

## License

[MIT](LICENSE)
