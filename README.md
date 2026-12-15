<p align="center"><img src="docs/images/hamachi-icon.svg" width="128" alt="Hamachi icon"></p>

# Hamachi 🍣

Run Apple silicon macOS (`VirtualMac2,1`) as an app on ARM64 Android phones.

Hamachi (**H**ybrid **A**RM **m**acOS **A**rchitecture **C**ompatibility **H**ypervisor **I**nterface) is a Japanese developer's project named after *hamachi* (Japanese yellowtail sushi). Its development name was **Hayate**, which is still used in the source code, libraries, and Android package ID (`dev.hayate.android`).

The app UI is available in English, Japanese, Korean, and Simplified Chinese.

<!-- screenshots -->

## Status

Early public release. Expect bugs, rough edges, and missing features — bug reports and issues are welcome.

## Requirements

- **OS & Architecture:** Android 13 or later (`minSdk 33`), `arm64-v8a` only.
- **GPU:** Vulkan support required. Tested on Adreno; custom Turnip drivers can be loaded in the app.
- **Storage:** About 45 GB of free space for installation (the macOS restore image download is ~18–25 GB and can be deleted afterwards; the Mac's disk uses ~20 GB after install and grows as you use it).
- **Tested device:** Samsung Galaxy Z Fold7 (Snapdragon, Adreno GPU, 12 GB RAM).

## Install

1. Download the APK from [Releases](../../releases) and install it on your phone.
2. Open Hamachi and tap **New Mac**.
3. Choose a macOS version, a name, memory size (color-coded as safe, caution, or not recommended based on your phone's RAM), and disk size.
4. Start the installation. Restoring macOS takes about an hour — keep the app open and your phone plugged in while it finishes.

## Controls

- **Pointer modes:** Direct touch or trackpad mode.
- **Gestures:**
  - Tap: click
  - Long press: right click
  - Two-finger drag: scroll
  - Three-finger tap: show/hide the on-screen keyboard
- **Special-key bar:** `⌘`, `⌥`, `⌃`, `⇧`, `Esc`, `Tab`, arrow keys, and shortcuts.
- **External peripherals:** Hardware keyboards and mice are supported.
- **Menu:** Tap the `⋯` button in the bottom-right corner for session controls and settings. **Fit screen** there moves the Mac's screen above the on-screen keyboard (opening the keyboard alone does not resize anything).
- **Display:** 16:9 (1920 × 1080) on every phone by default; other sizes are in each Mac's settings.

## Supported macOS versions

The in-app installer lists every Apple silicon `VirtualMac2,1` restore image published by Apple (macOS 12 Monterey through macOS 27).

- **Tested:** macOS Tahoe 26.6.2 and macOS 27.2.
- **Graphics acceleration:** Built for macOS 26 and later. Older versions are offered in the installer but are untested.
- The version list ships with the app and is refreshed from the public [ipsw.me](https://ipsw.me) catalog of Apple's download links; the restore images themselves come straight from Apple.

## Known limitations

- **Cold-start slowness:** Opening something for the first time (such as a newly launched app or a web page you have not visited yet) is slow because guest code is translated on first run.
- **Post-setup slowdown:** The first several minutes after completing macOS setup are noticeably slow.
- **Apple Account:** Signing in to an Apple Account fails.
- **Single VM:** Only one Mac can run at a time.
- **Heat:** Phones slow down sharply when hot. Under this load, charging (above all fast charging) can cap the CPU to a fraction of its speed.
- **Memory:** Give macOS 26 or later at least 4 GB where your phone allows it; with 3 GB it compresses and swaps heavily after login.
- **Siri:** We recommend leaving Siri (and Apple Intelligence) off in macOS: turn it off during setup or in System Settings. When on, its background work (the "Siri AI" process) can take more than one CPU core and makes apps open noticeably slower.

## Building

Windows, PowerShell and Git Bash, no Gradle: see [docs/BUILDING.md](docs/BUILDING.md). The engine is built from [hamachi-engine](https://github.com/ushiushim0/hamachi-engine/tree/hamachi) (`hamachi` branch) and the GPU uses [metal2vulkan's `hamachi` branch](https://github.com/ushiushim0/metal2vulkan/tree/hamachi); both hold the changes Hamachi made to them.

## How it works

- **CPU:** A JIT translates and executes the guest's ARM64 code (hamachi-engine, Hamachi's C engine, forked from Henge).
- **GPU:** A paravirtual GPU (`hayate-pvg`) translates the guest's Metal command stream to Vulkan via `metal2vulkan`.
- **Devices:** Virtio devices provide virtual hardware to the guest.
- **In-app installer:** Restores macOS the same way Apple's Virtualization.framework does — booting the boot ROM in DFU mode, running `idevicerestore` over virtual USB, and personalizing the restore with Apple's signing server.

## License

Hamachi is licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`). See [LICENSE](LICENSE) for the full license text and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party component licenses and notices.

## Disclaimer

- This project is **not affiliated with, endorsed by, or sponsored by Apple Inc.**
- macOS and the boot ROM are proprietary software owned by Apple Inc. They are **not distributed** by this project; the app downloads them directly from Apple onto the user's device.
- Apple's macOS Software License Agreement permits virtualization of macOS only on Apple-branded hardware. Users are solely responsible for complying with Apple's license terms.
- This project is **not affiliated with LogMeIn Hamachi**, an unrelated VPN product.

## Credits

Hamachi builds on the work of several open-source projects (see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for details):

- [Henge](https://github.com/Leviidev/Henge) — ARM64 macOS virtualization/emulation engine for iOS and restore stack integration; hamachi-engine is a fork of it (Hamachi's changes: [ushiushim0/hamachi-engine `hamachi`](https://github.com/ushiushim0/hamachi-engine/tree/hamachi))
- [metal2vulkan](https://github.com/steelbrain/metal2vulkan) — Metal-to-Vulkan shader and command translation (Hamachi's changes: [ushiushim0/metal2vulkan `hamachi`](https://github.com/ushiushim0/metal2vulkan/tree/hamachi))
- `idevicerestore`, `libimobiledevice`, `libplist`, `libirecovery`, `usbmuxd`, `libzip`, `mbedtls` — macOS restore stack
- [libslirp](https://gitlab.freedesktop.org/slirp/libslirp) — user-mode networking
- [LZFSE](https://github.com/lzfse/lzfse) — compression library
- [libadrenotools](https://github.com/bylaws/libadrenotools) (`linkernsbypass`) by Billy Laws — custom Adreno/Turnip Vulkan driver loading

---

## 日本語

**Hamachi** は、ARM64 搭載の Android スマートフォン上で Apple シリコン版 macOS（`VirtualMac2,1`）をアプリとして動作させるプロジェクトです。開発名は **Hayate** で、ソースコードやパッケージ ID（`dev.hayate.android`）にはその名前が残っています。初期公開版のため不具合が残っている場合があります。

### 動作要件

- **OS・CPU:** Android 13 以降（`minSdk 33`）、`arm64-v8a` 専用
- **GPU:** Vulkan 対応が必要（Adreno で動作確認済み。カスタム Turnip ドライバの読み込みにも対応）
- **ストレージ:** インストール時に約 45 GB の空き容量が必要（ダウンロードする復元イメージは約 18〜25 GB で完了後に削除可能、インストール後の Mac ディスクは約 20 GB から使用量に応じて増加）
- **動作確認済み端末:** Galaxy Z Fold7（Snapdragon / Adreno GPU / RAM 12 GB）
- **画面:** 既定は機種を問わず 16:9（1920 × 1080）。Mac ごとの設定で変更できます。
- **対応 macOS:** インストーラーは macOS 12 Monterey〜macOS 27 を一覧表示します。動作確認済みは macOS Tahoe 26.6.2 および macOS 27.2 です（GPU アクセラレーションは macOS 26 以降向け）。

### インストール手順

1. [Releases](../../releases) から APK をダウンロードしてインストールします。
2. Hamachi を開き、**新しい Mac** をタップします。
3. macOS のバージョン、名前、メモリ容量（端末の RAM に応じて色分け表示されます）、ディスク容量を選んで作成します。
4. インストールには約 1 時間かかります。完了までアプリを開いたままにし、端末を充電しておいてください。

### 既知の制限

- **初回の遅さ:** 初めて開くもの（はじめて起動するアプリや、まだ開いたことのない Web ページなど）は、Mac のコードを初回に変換するため読み込みが遅くなります。
- **セットアップ直後の遅さ:** macOS のセットアップ完了後、しばらくの間（数分以上）は動作が重くなります。
- **Apple アカウント:** Apple アカウントへのサインインはできません。
- **同時に 1 台:** 同時に起動できる Mac は 1 台だけです。
- **発熱:** 端末が熱くなると大きく遅くなります。負荷が高い状態での充電（特に急速充電）中は、CPU の速度が大きく制限されることがあります。
- **メモリ:** macOS 26 以降には、端末が許す範囲で 4 GB 以上を割り当ててください。3 GB ではログイン後にメモリの圧縮とスワップが多発します。
- **Siri:** macOS の Siri（と Apple Intelligence）は使わないことをおすすめします。セットアップ中か「システム設定」でオフにしてください。オンのままだと、裏で動く処理（「Siri AI」プロセス）が CPU コア 1 個分以上を使い、アプリの起動が目に見えて遅くなります。

### ビルド

Windows の PowerShell と Git Bash で、Gradle なしでビルドします。手順は [docs/BUILDING.md](docs/BUILDING.md)（英語）を参照してください。エンジンは [hamachi-engine](https://github.com/ushiushim0/hamachi-engine/tree/hamachi)（`hamachi` ブランチ）、GPU は [metal2vulkan の `hamachi` ブランチ](https://github.com/ushiushim0/metal2vulkan/tree/hamachi) を使います。どちらにも Hamachi が加えた変更が入っています。

### ライセンス

Hamachi のライセンスは **GNU General Public License v3.0 以降**（`GPL-3.0-or-later`）です。全文は [LICENSE](LICENSE)、同梱しているサードパーティ部品のライセンスと表示は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) にあります。

### 免責事項

- 本プロジェクトは **Apple Inc. とは無関係** であり、Apple による承認・後援を受けたものではありません。
- macOS とブート ROM は Apple Inc. が権利を持つソフトウェアです。本プロジェクトはこれらを **配布していません**。アプリが Apple から利用者の端末へ直接ダウンロードします。
- Apple の macOS ソフトウェア使用許諾契約では、macOS の仮想化は Apple ブランドのハードウェア上でのみ認められています。使用許諾契約の遵守は利用者自身の責任です。
- 本プロジェクトは、無関係の VPN 製品である **LogMeIn Hamachi とは関係ありません**。

### クレジット

Hamachi は次のオープンソースプロジェクトの成果をもとにしています（詳細は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)）。

- [Henge](https://github.com/Leviidev/Henge) — iOS 向けの ARM64 macOS 仮想化・エミュレーションエンジンと復元処理の統合。hamachi-engine はこのフォークです（Hamachi の変更: [ushiushim0/hamachi-engine `hamachi`](https://github.com/ushiushim0/hamachi-engine/tree/hamachi)）
- [metal2vulkan](https://github.com/steelbrain/metal2vulkan) — Metal から Vulkan へのシェーダーとコマンドの変換（Hamachi の変更: [ushiushim0/metal2vulkan `hamachi`](https://github.com/ushiushim0/metal2vulkan/tree/hamachi)）
- `idevicerestore`、`libimobiledevice`、`libplist`、`libirecovery`、`usbmuxd`、`libzip`、`mbedtls` — macOS の復元処理
- [libslirp](https://gitlab.freedesktop.org/slirp/libslirp) — ユーザーモードのネットワーク
- [LZFSE](https://github.com/lzfse/lzfse) — 圧縮ライブラリ
- [libadrenotools](https://github.com/bylaws/libadrenotools)（`linkernsbypass`、Billy Laws 氏）— カスタム Adreno/Turnip Vulkan ドライバの読み込み
