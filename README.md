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
- 実行方式の選択（Android Emulator / QEMU 直接 / コンテナ）と、一覧での方式バッジ・ARM アプリ対応バッジ・方式フィルター
- ARM（arm64）アプリ: x86_64 の Google APIs / Google Play イメージ（API 30 以上）の変換を使う「ARM アプリ対応」タブ。起動後に `ro.dalvik.vm.native.bridge` と変換ライブラリの実在を確認して「ARM64 ✓ 変換」と表示
- APK / APKS / XAPK / APKM のインストール（端末の ABI・API・画面密度・言語に合う分割 APK を選択。暗号化・OBB 付きは対象外）
- 機能パネル: 位置情報・画面の向き・SMS・Web カメラ・マイク・ファイル送信
- Bluetooth ブリッジ（実験的）: USB ドングルを [Bumble](https://github.com/google/bumble) 経由で AVD に接続

## ほかの実行方式（実験的）
- **QEMU 直接**: 自分で用意したゲスト（arm64 など）を QEMU で起動します。QEMU は利用者が導入し、設定でフォルダを指定します。制御は名前付きパイプ（Windows）/ Unix ソケットの QMP で、TCP は使いません。
- **コンテナ**: Redroid（Android 16）を WSL2 内の Docker Engine で動かします。前提（devman は自動では変更しません）:
  - binder を有効にした WSL2 カーネル（`.wslconfig` の `kernel=`）
  - 対象ディストリビューション内のローカル Docker Engine（リモート接続・リモートビルダーは不可）
  - adb（SDK）と、画面表示には [scrcpy](https://github.com/Genymobile/scrcpy)
  - ARM 変換を使う場合は、SDK に API 36 の x86_64 Google APIs / Google Play イメージ。変換ファイルを WSL 内で読み取り専用で取り出し、ダイジェスト固定のベースイメージに重ねてローカルでビルドします。**作ったイメージは push しないでください**（SDK の構成物を含みます。この使い方がライセンス上許されるかは利用者が判断してください）。

  コンテナとボリュームは `devman-` の名前と `devman.managed=1`・`devman.id` ラベルの両方があるものだけを操作します。adb のポートは 127.0.0.1 にだけ公開します。コンテナは `--privileged` で動きます。ARM 実行ファイルの binfmt_misc 登録（WSL2 の VM 全体に影響）は既定で無効です。

## Bluetooth ブリッジ（実験的）
専用の USB Bluetooth ドングルのドライバーを WinUSB に切り替え（Zadig、手動）、行のメニューの「Bluetooth…」から Bumble（ハッシュ固定の依存関係で venv に導入）を入れてドングルを割り当てます。エミュレーター 33.1.4.0 以上と Python 3.12 以上が必要です。ブリッジは AVD の起動時に開始し、終了時に止めます。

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
- **QEMU のフォルダ / scrcpy の実行ファイル / コンテナ用 WSL**: 空欄なら自動検索（既定のディストリビューション）。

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
cargo test
```
画面のスナップショット（目視確認用）: `SNAP_DIR=/path/to/dir cargo test -p devman-ui snapshot -- --ignored`

ARM 変換の取り出しスクリプト（合成イメージ: ext4 / スパース / erofs / GPT / super）: `sh tools/extract-test/run.sh [docker|podman]`（Debian コンテナ内で実行。SDK のファイルは使いません）

## ライセンス
Apache-2.0

## ライセンスに関する注意
GUI に [Slint](https://slint.dev/) を使用しています（GPL-3.0-only / Royalty-free / 商用のいずれかのライセンスを選択）。
Royalty-free License 2.0 では、デスクトップアプリは商用を含め無償で利用できます。条件は Slint の使用を表示すること（本アプリは設定画面に `AboutSlint` を表示）で、組み込み機器は対象外です。
