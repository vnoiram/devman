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

## 使い方
```
cargo run -p devman-gui --release -- [--sdk /path/to/Sdk]
```
SDK 解決順: `--sdk` → `ANDROID_HOME` → `ANDROID_SDK_ROOT` → OS 既定。
AVD ホーム: `ANDROID_AVD_HOME` → `ANDROID_USER_HOME/avd` → `~/.android/avd`。

## テスト
```
cargo test -p devman-core
```

## ライセンス
Apache-2.0
