# Muse

Rust 製のデスクトップ Matrix クライアント（Windows / macOS / Linux）。
UI は GPUI + gpui-component、プロトコルは matrix-rust-sdk、通話は MatrixRTC + LiveKit Rust SDK。

## ビルド

```
cargo build --release
```

必要なもの: Rust 1.100 以上（1.97 では gpui-macros がビルドできません）、C/C++ ツールチェーン（Windows は VS Build Tools の C++、macOS は Xcode CLT、Linux は clang）、CMake。
LiveKit (libwebrtc) のビルド済みバイナリはビルド時にダウンロードされます。

Linux では追加で:

- **clang 21 以上**（LiveKit の libwebrtc 同梱 libc++ の要件。Ubuntu 24.04 標準の clang 18 では不可）。`CC` / `CXX` で指定します。
  例: `CC=clang-21 CXX=clang++-21 cargo build --release`
- Ubuntu/Debian のパッケージ例:
  `build-essential cmake pkg-config libssl-dev libglib2.0-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libx11-dev libx11-xcb-dev libxcb1-dev libxtst-dev libdbus-1-dev libasound2-dev libpulse-dev libfontconfig1-dev libfreetype-dev libudev-dev libv4l-dev libgbm-dev libgtk-3-dev libxdo-dev`
- 実行時: Secret Service（GNOME Keyring / KWallet など）が動いていること。無い場合はログインを拒否します（平文保存はしません）。

## CI

`.github/workflows/build.yml` が Windows / Linux / macOS でテストとリリースビルドを行い、実行ファイルを Artifacts（`muse-Windows` など）としてアップロードします。

## 構成

| パス | 内容 |
| --- | --- |
| `src/matrix/` | ログイン・同期・部屋・タイムライン・E2EE・メディア・アカウント |
| `src/call/` | MatrixRTC シグナリング (`rtc.rs`)、LiveKit 接続とメディア鍵 (`mod.rs`)、カメラ/画面キャプチャ (`capture.rs`) |
| `src/ui/` | 画面（ログイン、メイン、タイムライン、通話、設定） |
| `src/secure_store.rs` | OS の資格情報ストア（Keychain / Credential Manager / Secret Service） |
| `src/hotkeys.rs` | グローバルキーバインド（OS ホットキー登録 API のみ） |
| `src/settings.rs` | 秘密情報を含まない設定（JSON） |

## セキュリティ設計

- アクセストークン・リフレッシュトークン・ローカル DB の暗号鍵は OS の資格情報ストアにのみ保存します。ストアが使えない環境ではエラーにし、平文保存へフォールバックしません。
- パスワードは保存しません（ログインとUIAA確認時に一度だけ使用し、`Zeroizing` で破棄）。
- ローカルストアは SQLite + パスフレーズ暗号化（matrix-sdk の暗号化ストア）。パスフレーズは CSPRNG の 32 バイト。
- 部屋鍵の共有は `IdentityBasedStrategy`（所有者が署名していないデバイスには共有しない）。
- クロス署名はサーバー上にアイデンティティが無いときだけ初期化します（既存アカウントは上書きしない）。
- リカバリーキーは入力時に使うだけで保存しません。新規発行時は一度だけ表示します。
- 通話のメディア鍵は Olm で暗号化された to-device のみ受け付け、平文で届いたものは拒否します。送信者デバイスと申告デバイスの不一致も拒否します。
- HTML メッセージは ammonia で許可リスト方式にサニタイズし、`<img>` を含む外部リソースは読み込みません。リンクは `https` / `http` / `mailto` / `matrix` のみ開きます。
- 自前のログにトークン・鍵・本文・通話鍵を出しません。依存クレートは既定で `warn` 以上のみ。
- クラッシュレポート・アナリティクスは送信しません。自動更新機能はありません（署名検証なしの更新は行わない）。

## グローバルキーバインド

OS のホットキー登録 API（Windows `RegisterHotKey` / macOS Carbon / X11 `XGrabKey`）だけを使います。
プッシュトゥトーク／プッシュトゥミュートは登録した 1 つのキーの押下・解放だけを見ます。キー入力の記録・保存・送信はしません。
設定 > キーボード で変更・競合検出・割り当て解除・既定に戻すができます。

## ライセンス

Apache-2.0
