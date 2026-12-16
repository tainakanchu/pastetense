# セットアップ・開発・リリース / Setup, development & release

[← README](../README.md)

## 初回起動（署名なしビルド）

- **macOS**: 初回は「開けません」と出るので **システム設定 > プライバシーとセキュリティ > 「このまま開く」**。またはターミナルで
  `xattr -dr com.apple.quarantine /Applications/pastetense.app`
- **Windows**: SmartScreen で **「詳細情報」→「実行」**。

配布物は macOS（Apple Silicon）と Windows です。

## macOS の権限

自動貼り付け（⌘V の送信）には **システム設定 > プライバシーとセキュリティ** で pastetense の許可が必要です。許可する項目は macOS のバージョンで異なります。

- **macOS 26**: **アクセシビリティ** で pastetense をオンにする。
- **macOS 27.3 以降**: **システムとアプリの保護の上書き**（英語表記: System & App Protection Override）で、すべてのアプリを許可する（完全な上書き）か、「Choose Apps」で pastetense を選び「At Any Time」を指定する。この版の「アクセシビリティ」は支援アプリ専用になったため、そちらには pastetense は出ません。
  - 日本語の項目名は未確認です（英語表記を正としてください）。

補足:

- 許可の確認（AXIsProcessTrusted）が通らなくても ⌘V の送信は試みます。項目は常にクリップボードに入るので、OS が送信を捨てた場合は「コピーのみ」と同じ結果になります。
- 未許可と判定されている間はパネル上部に案内が出ます（「設定を開く」でプライバシーとセキュリティを開く。× で閉じた案内は 設定 > 権限の案内を表示 で戻せます）。
- 許可すると、パネルを開き直さなくても数秒で案内が消えます。macOS 27.3 で「Choose Apps」による限定的な許可の場合、確認は通らないまま貼り付けだけは効くことがあります（その場合は案内を × で閉じてください）。

## 開発

必要: Node.js 26+、pnpm 12+、Rust (stable)。Linux は Tauri の依存（`libwebkit2gtk-4.1-dev` など）も必要。

```sh
pnpm i
pnpm tauri dev      # 開発起動
pnpm test           # vitest（アプリ + リレー）
pnpm relay:dev      # 同期リレーをローカル起動（wrangler dev）
pnpm typecheck
cd apps/desktop/src-tauri && cargo test
```

Linux は開発用にビルド・起動できるだけで、配布対象外です（貼り付け時のフォーカス復帰などは未実装）。Drive 同期を試すには Google の OAuth クライアント ID が必要です（[sync.md](sync.md#google-cloud-の準備ビルドする人が-1-回だけ)）。

## macOS の自己署名

### なぜ自己署名するのか

上記の権限（TCC）はアプリのコード署名の「designated requirement」に紐づきます。

- アドホック署名: 要件がバイナリのハッシュ（cdhash）になるため **ビルドごとに変わり、アップデートのたびに許可がリセット** される。
- 同じ自己署名証明書で毎回署名: 要件が証明書に紐づくため **アップデート後も許可が維持** される。

公証（notarization）はしないので Gatekeeper の警告は出ますが、初回のみ上記の手順で開けば以後は不要です。

### 証明書の作成（1 回だけ）

1. **キーチェーンアクセス** > メニュー **キーチェーンアクセス > 証明書アシスタント > 証明書を作成…**
2. 名前: `pastetense Self-Signed`（これが `APPLE_SIGNING_IDENTITY`）/ 固有名のタイプ: **自己署名ルート** / 証明書のタイプ: **コード署名**
   - 「デフォルトを無効にする」にチェックして有効期間を長め（例: 3650 日）にしておくと安心
3. 「ログイン」キーチェーンの **自分の証明書** で作成した証明書を右クリック > **書き出す…** > `.p12` 形式、パスワードを設定して保存

### GitHub Secrets の登録

```sh
gh secret set APPLE_CERTIFICATE < <(base64 -i pastetense.p12)
gh secret set APPLE_CERTIFICATE_PASSWORD          # p12 のパスワードを入力
gh secret set APPLE_SIGNING_IDENTITY --body "pastetense Self-Signed"
```

`.p12` はリポジトリに入れないでください（`.gitignore` 済み）。CI では一時キーチェーンに取り込んで署名します（[`.github/workflows/release.yml`](../.github/workflows/release.yml)）。

## アップデーター

1. 署名鍵を生成:

   ```sh
   pnpm tauri signer generate -w ~/.tauri/pastetense.key
   ```

2. `apps/desktop/src-tauri/tauri.conf.json` の `plugins.updater` を書き換え:
   - `pubkey`: `~/.tauri/pastetense.key.pub` の中身
   - `endpoints`: `https://github.com/tainakanchu/pastetense/releases/latest/download/latest.json`（フォークした場合は自分のリポジトリに）
3. 秘密鍵を Secrets に登録:

   ```sh
   gh secret set TAURI_SIGNING_PRIVATE_KEY < ~/.tauri/pastetense.key
   gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD   # 生成時のパスワード
   ```

秘密鍵を失うと既存ユーザーへ更新を配信できなくなるので保管に注意。更新確認は設定画面のボタンからのみ行います（自動通知なし）。

## リリース手順

1. `apps/desktop/package.json` と `apps/desktop/src-tauri/Cargo.toml` の `version` を上げてコミット。
2. GitHub の **Actions → Release → Run workflow**（ブランチ `main`）を実行。`v<version>` のタグとドラフトを Actions が作ります。
   - 手元でタグを push しても同じです: `git tag vX.Y.Z && git push origin vX.Y.Z`
   - 既に存在するバージョンや、タグとバージョンの不一致は事前チェックで止まります。

3. Actions（[`release.yml`](../.github/workflows/release.yml)）が macOS（Apple Silicon）/ Windows をビルドし、**ドラフト** の Release と `latest.json` を作成。
4. GitHub 上でドラフトを確認して **Publish**。公開して初めて `releases/latest/download/latest.json` が有効になり、アプリから更新できるようになります。
