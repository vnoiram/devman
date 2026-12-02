# devman

Android Studio を必要としない、軽量なスタンドアロンの Android デバイスマネージャ（Rust / Slint）。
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

## セットアップ（SDK / JDK / Visual C++ ランタイム）
不足しているコンポーネントは、アプリ内からライセンスを表示し、コンポーネントごとに個別に同意したうえでダウンロード・導入できます（Visual C++ ランタイムは Windows のみ。署名を検証し、管理者権限の確認のもと `/quiet /norestart` で導入します）。
インストール先はユーザーデータフォルダ（Windows: `%LOCALAPPDATA%\devman`、Linux: `~/.local/share/devman`）で、管理者権限は不要です。

## インストーラー（Windows）
`installer/devman.iss`（Inno Setup）で、ユーザー単位（`%LOCALAPPDATA%\Programs\devman`）のインストーラーを作成できます。CI で成果物として生成されます。

## 使い方
```
cargo run -p devman-ui --release -- [--sdk /path/to/Sdk]
```
描画はソフトウェアレンダラーのため、GPU や OpenGL が無い環境（VM、Windows Sandbox）でも動作します。

SDK 解決順: `--sdk` → `ANDROID_HOME` → `ANDROID_SDK_ROOT` → OS 既定。
AVD ホーム: `ANDROID_AVD_HOME` → `ANDROID_USER_HOME/avd` → `~/.android/avd`。

## テスト
```
cargo test -p devman-core
```

## ライセンス
Apache-2.0

## ライセンスに関する注意
GUI に [Slint](https://slint.dev/) を使用しています（GPL-3.0-only / Royalty-Free / 商用のいずれかのライセンスを選択）。配布形態に応じて適切なライセンスを選んでください。
