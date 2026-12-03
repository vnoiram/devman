# devman

Android Studio を必要としない、軽量なスタンドアロンの Android デバイスマネージャ（Rust / Slint）。
Android SDK の CLI ツール（`emulator` / `adb` / `avdmanager` / `sdkmanager`）をラップします。

> Android Studio の非公式ツールです。Google / Android Studio とは無関係です。

## 機能
- SDK / AVD ホームの自動検出と診断表示
- 仮想デバイス一覧、起動（通常 / Cold boot / Wipe data / スナップショット指定）、停止
- デバイス種別の分類（Phone / Tablet / Wear OS / Desktop / TV / Automotive / XR）
- 物理デバイス一覧（`adb devices -l`）
- AVD 作成・削除・複製・config.ini 編集（RAM / ストレージ / GPU）
- システムイメージ一覧とインストール（進捗表示）
- スナップショット一覧・削除、エミュレータのログ表示
- Wi-Fi ペアリング（`adb pair` / `adb connect`）

## セットアップ（SDK / JDK / Visual C++ ランタイム）
不足しているコンポーネントは、アプリ内からライセンスを表示し、コンポーネントごとに個別に同意したうえでダウンロード・導入できます。
インストール先はユーザーデータフォルダ（Windows: `%LOCALAPPDATA%\devman`、Linux: `~/.local/share/devman`）で、管理者権限は不要です（Visual C++ ランタイムを除く）。

ダウンロードの検証:

| コンポーネント | 取得元 | 検証 |
|---|---|---|
| Command-line Tools | `dl.google.com` | Google のリポジトリマニフェスト（同じホスト、HTTPS）の SHA-1。Google はこれ以外に機械可読なハッシュを公開していません |
| JDK（Eclipse Temurin） | `github.com/adoptium` | `api.adoptium.net` が示す SHA-256 |
| Visual C++ ランタイム（Windows） | `download.visualstudio.microsoft.com` | Microsoft の winget マニフェスト（`github.com/microsoft/winget-pkgs`）の SHA-256 と Microsoft の署名。検証から管理者権限での実行が終わるまで、ファイルを書き換え不可のまま保持します |

通信は HTTPS のみで、各ダウンロードは公表サイズを上限とします。アーカイブは展開前に全エントリ（パス・リンク先）を検証し、展開後にもリンクが展開先の外を指していないか確認します。

## 設定
画面右上の「設定…」から変更でき、ユーザーデータフォルダの `settings.json` に保存されます。
- **動作ログ**（既定: OFF）: 実行した SDK ツールとその出力を `devman.log` に記録します。`adb pair` のペアリングコードは伏せ字にします。環境変数 `DEVMAN_LOG_DIR` を指定した場合は常に記録します。
- **SDK と AVD の合計容量の上限**（既定: 60 GB、0 で無制限）: 次の操作で上限を確認します。
  - システムイメージ等のダウンロード: 開始前、および sdkmanager の進捗から超過が分かった時点で中止（アーカイブは展開後に消えるため、アーカイブと展開後の大きい方で判定）。AVD 作成時のダウンロードでは、その AVD の分も含めて判定
  - AVD の作成・複製: 作成時に書き込まれる分（SD カードのイメージと設定）、複製は元の AVD の現在のサイズで判定
  - 起動: すでに上限を超えていれば起動しない

  データ領域やスナップショットは実行中のエミュレータが増やすため止められません。余裕を持った値にしてください。メッセージと設定画面には、フォルダごとの使用量も表示します。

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
GUI に [Slint](https://slint.dev/) を使用しています（GPL-3.0-only / Royalty-free / 商用のいずれかのライセンスを選択）。
Royalty-free License 2.0 では、デスクトップアプリは商用を含め無償で利用できます。条件は Slint の使用を表示すること（本アプリは設定画面に `AboutSlint` を表示）で、組み込み機器は対象外です。
