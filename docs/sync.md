# 端末間同期（実験的） / Sync (experimental)

[← README](../README.md)

設定画面の「端末間同期」で方式とパスフレーズを設定します。全端末で同じパスフレーズを入れ、表示される「グループ」コードが一致すれば同じグループです。

| 方式 | 内容 |
| --- | --- |
| **Drive（標準）** | 「Google でログイン」でブラウザが開きます。許可するのは `drive.appdata`（アプリ専用の隠しフォルダ）だけで、ドライブの他のファイルは見えません。反映まで数秒〜十数秒（8 秒ごとに変更を確認、しばらく変化がなければ 60 秒ごと。自分の変更は約 1 秒後に送信）。 |
| **リレー（任意・即時）** | 自分の Cloudflare アカウントにデプロイした中継サーバー経由で即時に反映。手順は [packages/sync-relay/README.md](../packages/sync-relay/README.md)。 |
| **Drive+リレー** | 併用（重複は自動で除去）。リレーは即時性、Drive は保管と後から参加する端末のため。 |

## 同期されるもの

- 「追加・再利用（貼り付け）」「ピン留め」「削除 / 消去」。同じテキストは全端末で 1 項目として扱います。
- 競合は項目ごと・属性ごとに「新しい方が勝つ」（ハイブリッド論理時計）。削除後に新しくコピーされたものは復活します。
- 同期しないもの: 画像、128 KiB を超えるテキスト、秘密のコピーの一時保持。件数上限による自動削除は各端末ローカルのみ（他端末から消えません）。

## 暗号化

- パスフレーズから Argon2id で鍵を導出し、各操作を XChaCha20-Poly1305 で暗号化してから送ります。**Google やリレーにあるのは暗号文だけ**です。
- 導出した鍵と Google の更新トークンは macOS ではキーチェーン、Windows では資格情報マネージャーに保存（アクセストークンはメモリのみ）。
- 「ログアウト」で端末上のトークンを削除し、Google 側でも取り消します。

## Drive 上のファイル

- 送信 1 回ごとに 1 ファイル（`v1.<group_id>.<端末ID>.<開始seq>-<終了seq>.bin`）。各端末は自分のファイルだけを書きます。
- 50 個を超えると現在の状態をまとめた 1 ファイルに置き換えて古いものを消します（コンパクション）。
- パスフレーズを変えると、その端末の旧グループのファイルは削除されます。

## 既知の制限

- 同期オフ中に削除した項目は他端末に伝わりません。
- 共有フォルダ方式は廃止しました（以前「フォルダ」を選んでいた場合は同期オフに、「両方」は Drive+リレーになります。Drive にログインしてください）。
- リレーの保存期間・サイズ制限・認証の制約は [packages/sync-relay/README.md](../packages/sync-relay/README.md#制限仕様) を参照。

## Google Cloud の準備（ビルドする人が 1 回だけ）

Drive 同期には Google の OAuth クライアント ID が必要です。リポジトリには含めず、ビルド時に環境変数から埋め込みます（未設定でもビルドはでき、その場合 Drive は選べません）。

1. [Google Cloud Console](https://console.cloud.google.com/) でプロジェクトを作成。
2. 「API とサービス」>「ライブラリ」で **Google Drive API** を有効化。
3. 「Google Auth Platform」（旧「OAuth 同意画面」）を設定:
   - ユーザーの種類: **外部**。アプリ名・サポートメールなどを入力。
   - 「データアクセス」でスコープ `https://www.googleapis.com/auth/drive.appdata` **だけ**を追加。
   - 「対象」で公開ステータスを **本番環境（In production）** にする。「テスト」のままだと更新トークンが **7 日で失効** し、毎週ログインし直しになります。
   - `drive.appdata` は Google のドキュメント上「非機密（Non-sensitive）・推奨」スコープで、必要なのは基本的なアプリ確認だけです（機密 / 制限付きスコープの審査は不要）。個人利用で本番公開したときの確認画面や警告の出方は、実際のコンソールで確認してください（未確認）。
4. 「クライアント」>「クライアントを作成」で種類 **デスクトップ アプリ** を選び、クライアント ID とシークレットを控える（デスクトップ用のシークレットは秘密扱いではありませんが、リポジトリには入れません）。リダイレクト URI の登録は不要です（`http://127.0.0.1:<ランダムなポート>/` に戻り、PKCE と state で検証）。
5. ローカルでビルド・起動するとき:

   ```sh
   export PASTETENSE_GOOGLE_CLIENT_ID=xxxxxxxx.apps.googleusercontent.com
   export PASTETENSE_GOOGLE_CLIENT_SECRET=GOCSPX-xxxxxxxx
   pnpm tauri dev      # または pnpm tauri build
   ```

6. GitHub Actions（リリース / CI）用にシークレットを登録:

   ```sh
   gh secret set PASTETENSE_GOOGLE_CLIENT_ID
   gh secret set PASTETENSE_GOOGLE_CLIENT_SECRET
   ```
