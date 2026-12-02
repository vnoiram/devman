# devman

Android Studio を必要としない、軽量なスタンドアロンの Android デバイスマネージャ（Rust / egui）。
Android SDK の CLI ツール（`emulator` / `adb` / `avdmanager` / `sdkmanager`）をラップします。

> Android Studio の非公式ツールです。Google / Android Studio とは無関係です。

## 機能
- SDK / AVD ホームの自動検出と診断表示
- 仮想デバイス一覧、起動（通常 / Cold boot / Wipe data / スナップショット指定）、停止
- 物理デバイス一覧（`adb devices -l`）
- AVD 作成・削除・複製・config.ini 編集（RAM / ストレージ / GPU）
- システムイメージ一覧とインストール（進捗表示）
- スナップショット一覧・削除、エミュレータのログ表示
- Wi-Fi ペアリング（`adb pair` / `adb connect`）

## SDK / JDK のセットアップ
SDK や Java が見つからない場合、アプリ内からライセンスを表示・同意のうえダウンロードできます。
インストール先はユーザーデータフォルダ（Windows: `%LOCALAPPDATA%\devman`、Linux: `~/.local/share/devman`）で、管理者権限は不要です。

## インストーラー（Windows）
`installer/devman.iss`（Inno Setup）で、ユーザー単位（`%LOCALAPPDATA%\Programs\devman`）のインストーラーを作成できます。CI で成果物として生成されます。

## 使い方
```
cargo run -p devman-gui --release -- [--sdk /path/to/Sdk]
```
描画バックエンドは `--renderer auto|glow|wgpu`（環境変数 `DEVMAN_RENDERER` でも可）で切り替えられます。既定の `auto` は OpenGL を試し、起動に失敗したら wgpu（Windows では DirectX 12）で再起動します。

SDK 解決順: `--sdk` → `ANDROID_HOME` → `ANDROID_SDK_ROOT` → OS 既定。
AVD ホーム: `ANDROID_AVD_HOME` → `ANDROID_USER_HOME/avd` → `~/.android/avd`。

## テスト
```
cargo test -p devman-core
```

## ライセンス
Apache-2.0
