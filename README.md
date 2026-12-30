<p align="center"><img src="docs/images/hiramasa-icon.svg" width="128" alt="Hiramasa icon"></p>

# Hiramasa 🍣

Hiramasa runs real Apple silicon macOS on an Android phone or tablet. You install it from inside the app, straight from Apple's servers, and it runs with GPU acceleration: Safari, YouTube, Maps and the rest of the built-in apps work on the phone in your hand.

<a id="video"></a>

https://github.com/user-attachments/assets/684f8c22-06dd-4b64-a617-2c1bba292e21

macOS 27 on a Galaxy Z Fold7, and the same work in 0.2.0 and 0.3.0 side by side. The first part of the app comparison is shown at double speed, and suspending is shortened.

It isn't limited to the newest flagships. Any Android 13 device with an ARMv8.2 CPU and a Vulkan 1.2 GPU is a target, which covers most phones and tablets from 2018 on (see [Which devices](#which-devices)).

The app is in English, Japanese, Korean and Simplified Chinese.

> If something breaks, please [open an issue](../../issues) and attach the install log (the app has a button for it).

## What runs

The guest is an ordinary `VirtualMac2,1`, the same virtual Mac that Apple's own Virtualization framework creates, so macOS runs unmodified.

- **Safari and the web.** Browsing works, and YouTube plays 60 fps videos at 57–59 fps on the Galaxy Z Fold7 once the page has finished loading. The phone's own video decoder does the work (H.264, HEVC, VP9 and AV1, as far as the phone has them).
- **Built-in apps.** Finder, Maps, Notes, Preview, Terminal, TextEdit and the other apps that come with macOS.
- **macOS 26 and 27, Liquid Glass included.** The Mac's Metal drawing is translated to Vulkan and runs on the phone's GPU.

One gap: you can't sign in to an Apple Account yet, so apps from the App Store can't be installed.

macOS versions: the installer offers every Apple silicon restore image Apple has published, from macOS 12 Monterey to macOS 27. Ventura 13.0.1, Tahoe 26.6.2, 27.2 and 27.3.1 are the tested ones. GPU acceleration is built for macOS 26 and later, and also works on macOS 13 (experimental). macOS 12, 14 and 15 have not been tried.

## Which devices

| | Needed |
|---|---|
| Android | 13 or later, 64-bit (`arm64-v8a`) |
| CPU | ARMv8.2 or later with FP16 and dot product. In practice that's Snapdragon 845 (2018) and newer, and other chips of the same generation. |
| GPU | Vulkan 1.2. Adreno is the tested one; on Adreno you can also load a custom Turnip driver from the app. |
| RAM | 8 GB or more is best. macOS 26 wants 4 GB of its own. |
| Storage | About 57 GB free while installing macOS 27 (47 GB for macOS 26, 34 GB for macOS 13). Afterwards the Mac takes about 28 GB (23 GB, 19 GB). |

The GPU driver matters as much as the GPU. Some phones ship a driver that only offers Vulkan 1.1 (the Xiaomi Pad 6's Adreno 650 is one). On those, macOS installs and runs, but the screen stays black. On Adreno, you can download Turnip from **Vulkan driver** in the Mac's settings. Look for **Active** next to the driver. Tap **Use** only if you want to switch to a different installed driver. Hiramasa warns you when your phone's own driver is too old, both before you install and in the Mac's settings.

Already have a compatible Turnip zip from a source you trust? On the **GPU Drivers** screen, tap **Import .zip / .so** and select the zip as it is. If you saved it with [Driver Driver](https://github.com/chosen-man/driver-driver/blob/main/docs/start/en.md), look in the creator's folder. The selection takes effect the next time you start this Mac.

Newer ARM CPUs have some instructions that older ones lack (SHA-512, SHA-3, complex-number math and a few others). macOS uses them because every Apple chip has them. When your CPU is missing one, Hiramasa runs it in software, so these phones still work, a little slower.

### Phones and tablets tried so far

| Device | Chip and GPU | RAM | Hiramasa | Result |
|---|---|---|---|---|
| Samsung Galaxy Z Fold7 | Snapdragon 8 Elite, Adreno 830 | 12 GB | 0.3.0 | **Comfortable to use** |
| Xiaomi Pad 6 | Snapdragon 870, Adreno 650 | 8 GB | 0.1.5.3 beta | **Very slow.** It installs and starts with a Turnip driver (see the note on drivers above), but it isn't fast enough for everyday use. |
| A phone with Unisoc UMS9360 | Unisoc UMS9360 | 6 GB | 0.1.5.3 beta | **The install stopped.** 0.2.0 has a fix for this, not yet confirmed on this phone. |

For now Hiramasa is comfortable only on high-end phones; making it lighter is ongoing work. No phone with a Mali, Xclipse or PowerVR GPU (Dimensity, Exynos and Tensor chips, for example) has shown the desktop yet, as far as we know.

**Is your phone missing? [Send a device report](../../issues/new?template=device-report.yml).** It takes a few minutes, and "it didn't work" helps as much as "it works".

If you're not sure about your phone, **About Hiramasa > Check this phone** in the app tests the CPU, memory and storage the way Hiramasa uses them, and you can share the result with us.

## Getting started

1. Download the APK from [Releases](../../releases) and install it.
2. Open Hiramasa and tap **New Mac**.
3. Pick a macOS version, a name, how much memory to give it and the disk size. The memory choices are colored by what your phone can spare.
4. Start the install. It takes about an hour. Keep the app open and the phone plugged in.

Once the Mac is installed, the restore image (12–27 GB) is deleted unless you chose to keep it. You can delete a kept one, or an unfinished download, under **Saved restore images** in the Mac's settings or in About Hiramasa.

## Using the Mac

- Touch works two ways: tap where you point, or use the screen as a trackpad.
- Tap to click, long-press to right-click, drag with two fingers to scroll, and tap with three fingers to show or hide the keyboard.
- A key bar gives you `⌘` `⌥` `⌃` `⇧`, `Esc`, `Tab`, the arrow keys and common shortcuts.
- Bluetooth or USB keyboards and mice work too.
- The `⋯` button at the bottom right holds the session controls and settings. **Fit screen** there moves the Mac above the on-screen keyboard.
- **Suspend**, in the same menu, saves the running Mac and closes it. Next time it goes on where you left off, open apps included, in a few seconds.
- The screen is 1920 × 1080 (16:9) on every device by default. You can change it in each Mac's settings.
- **Settings** on the home screen has a performance overlay: frame rate, CPU, memory, GPU and temperature over the Mac's screen, in the corner and with the opacity you choose.

## Good to know

- **Suspend instead of shutting down.** After every start macOS works through its background jobs; on the Galaxy Z Fold7 that keeps the Mac's cores busy for about four minutes. A suspended Mac skips this. It needs about 5 GB of free storage for a Mac with 4 GB of memory.
- **Shut the Mac down before you update Hiramasa.** A suspended Mac can only go on in the version that suspended it. After an update it starts normally, and unsaved work is lost.
- **Restart macOS once after setting it up** (Apple menu > Restart). Until then, programs left over from Setup Assistant keep one to two CPU cores busy, and everything feels slow.
- **First runs are slow.** Hiramasa translates the Mac's code the first time it runs, so a new app or a page you haven't opened before takes a while. It gets faster after that. The first few minutes after macOS setup are slow for the same reason.
- **Turn off Siri.** Siri and Apple Intelligence keep a CPU core or more busy in the background. Switch them off during setup or later in System Settings.
- **Lighter settings for slower phones.** macOS has two that can help. **Reduce transparency** (System Settings > Accessibility > Display) leaves out the blur behind menus, the Dock and sidebars. `sudo mdutil -a -i off` in Terminal stops Spotlight from indexing your files; Spotlight then no longer finds them. `on` instead of `off` brings it back.
- **Heat.** Phones slow down a lot when they get hot, and charging under this load (fast charging above all) can cut the CPU speed sharply.
- **Memory.** With 3 GB, macOS 26 and later compress memory and swap heavily after login. Give them 4 GB if your phone allows it.
- **One Mac at a time.** You can keep several Macs, but only one can run at a time.

## How it works

- **CPU:** a JIT translates the Mac's ARM64 code and runs it. On newer CPUs, most macOS programs run on the phone's CPU as they are, without translation; macOS's kernel is always translated. This is hamachi-engine, a fork of [Henge](https://github.com/Leviidev/Henge).
- **GPU:** a paravirtual GPU takes the Mac's Metal commands and draws them with Vulkan through `metal2vulkan`.
- **Devices:** disks, network, input and sound are virtio devices.
- **Installer:** it restores macOS the way Apple's Virtualization framework does. It starts the boot ROM in DFU mode, runs `idevicerestore` over a virtual USB port, and has the restore signed by Apple's server.

The package ID, `dev.hayate.android`, comes from an earlier name of the project.

## Building

The build runs on Windows with PowerShell and Git Bash, no Gradle. See [docs/BUILDING.md](docs/BUILDING.md). The engine comes from the `hamachi` branch of [hamachi-engine](https://github.com/ushiushim0/hamachi-engine/tree/hamachi), and the GPU translation from the `hamachi` branch of [metal2vulkan](https://github.com/ushiushim0/metal2vulkan/tree/hamachi). Both branches hold Hiramasa's changes.

## License

GNU General Public License v3.0 or later (`GPL-3.0-or-later`). The full text is in [LICENSE](LICENSE). Licenses and notices for the third-party parts are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## Disclaimer

- Hiramasa is **not affiliated with, endorsed by or sponsored by Apple Inc.**
- macOS and the boot ROM are Apple's proprietary software. This project does **not distribute** them; the app downloads them from Apple directly to your device.
- Apple's macOS license allows macOS to be virtualized only on Apple-branded hardware. Following Apple's license terms is your responsibility.
- Hiramasa was called **Hamachi** (Hamachi-emu) up to version 0.2.0. It has nothing to do with LogMeIn Hamachi, the VPN.

## Credits

Hiramasa is built on these open-source projects (details in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)):

- [Henge](https://github.com/Leviidev/Henge): the ARM64 macOS virtualization engine for iOS and its restore integration. hamachi-engine is a fork of it ([Hiramasa's changes](https://github.com/ushiushim0/hamachi-engine/tree/hamachi)).
- [metal2vulkan](https://github.com/steelbrain/metal2vulkan): Metal to Vulkan shader and command translation ([Hiramasa's changes](https://github.com/ushiushim0/metal2vulkan/tree/hamachi)).
- `idevicerestore`, `libimobiledevice`, `libplist`, `libirecovery`, `usbmuxd`, `libzip`, `mbedtls`: the macOS restore.
- [libslirp](https://gitlab.freedesktop.org/slirp/libslirp): user-mode networking.
- [LZFSE](https://github.com/lzfse/lzfse): compression.
- [libadrenotools](https://github.com/bylaws/libadrenotools) (`linkernsbypass`) by Billy Laws: loading custom Adreno/Turnip Vulkan drivers.

---

## 日本語

**Hiramasa** は、Android のスマホやタブレットで本物の Apple シリコン版 macOS を動かすアプリです。macOS はアプリ内から Apple のサーバー経由で直接インストールでき、GPU アクセラレーションも効きます。Safari で Web を見たり、YouTube やマップを開いたりといったことが手元のスマホでできます。

動いている様子は[上の動画](#video)で見られます（Galaxy Z Fold7 で動く macOS 27。0.2.0 と 0.3.0 の速さの比較もあります。アプリの比較の前半は 2 倍速で、中断の待ち時間は短くしてあります）。

最新のハイエンド機だけが対象ではありません。ARMv8.2 以降の CPU と Vulkan 1.2 対応の GPU を積んだ Android 13 以降の端末なら対象になります。2018 年ごろ以降のスマホやタブレットの多くがこれに当てはまります（[対応端末](#対応端末)）。

アプリは日本語・英語・韓国語・簡体字中国語に対応しています。

> うまくいかないときは [Issue](../../issues) を立てて、インストールログを添えてください（アプリに共有ボタンがあります）。

### 動くもの

中で動くのは、Apple 純正の仮想化機能が作るものと同じ仮想 Mac（`VirtualMac2,1`）です。macOS には手を加えていません。

- **Safari と Web**: ふつうに閲覧でき、YouTube の 60 fps の動画は、Galaxy Z Fold7 ではページの読み込みが落ち着けば 57〜59 fps で再生できます。再生には端末の動画デコーダーを使います（H.264、HEVC、VP9、AV1 のうち、端末が対応しているもの）。
- **標準アプリ**: Finder、マップ、メモ、プレビュー、ターミナル、テキストエディットなど、macOS に最初から入っているアプリが使えます。
- **macOS 26・27 と Liquid Glass**: Mac の Metal の描画を Vulkan に変換し、スマホの GPU で描きます。

ただし、Apple アカウントにはまだサインインできないため、App Store のアプリは入れられません。

macOS のバージョンは、Apple が公開している Apple シリコン用の復元イメージ（macOS 12 Monterey〜macOS 27）をすべて選べます。動作を確認したのは Ventura 13.0.1、Tahoe 26.6.2、27.2、27.3.1 です。GPU アクセラレーションは macOS 26 以降向けで、macOS 13 でも実験的に使えます。macOS 12・14・15 は試していません。

### 対応端末

| | 必要なもの |
|---|---|
| Android | 13 以降、64 ビット（`arm64-v8a`） |
| CPU | FP16 とドット積命令を備えた ARMv8.2 以降。目安は Snapdragon 845（2018 年）以降と、同世代のほかのチップ |
| GPU | Vulkan 1.2 対応。確認済みは Adreno で、Adreno ではカスタムの Turnip ドライバも読み込めます |
| メモリ | 8 GB 以上がおすすめです。macOS 26 だけで 4 GB 使います |
| ストレージ | macOS 27 のインストール中は約 57 GB（macOS 26 は約 47 GB、macOS 13 は約 34 GB）。インストール後の Mac は約 28 GB（同じ順に約 23 GB、約 19 GB） |

GPU は、ドライバも大事です。端末によっては、標準のドライバが Vulkan 1.1 までしか対応していません（Xiaomi Pad 6 の Adreno 650 など）。その場合、macOS のインストールや起動はできても、画面は黒いままです。Adreno なら、オープンソースの Turnip ドライバで表示できます。Mac の設定で **Vulkan ドライバ** を開き、Turnip をダウンロードします。ドライバの横に **使用中** と表示されたら選択済みです。インストール済みの別のドライバに切り替えるときは **使用** をタップします。端末の標準ドライバが古いときは、インストールの前と Mac の設定で Hiramasa が警告します。

信頼できる配布元から端末に合う Turnip の ZIP を入手済みなら、**GPU ドライバ** 画面の **.zip / .so をインポート** をタップし、解凍せずに選びます。[Driver Driver](https://github.com/chosen-man/driver-driver/blob/main/docs/start/ja.md) で保存した場合は、開発者別のフォルダーにあります。選んだドライバは次にこの Mac を起動したときに反映されます。

新しい ARM CPU には、古い CPU にない命令（SHA-512、SHA-3、複素数演算など）があります。Apple のチップにはどれもあるので、macOS はこれらを使います。端末の CPU にない命令は Hiramasa がソフトウェアで代わりに実行するので、こうした端末でも、少し遅くはなりますが動きます。

#### これまでに試した端末

| 端末 | チップと GPU | メモリ | Hiramasa | 結果 |
|---|---|---|---|---|
| Samsung Galaxy Z Fold7 | Snapdragon 8 Elite、Adreno 830 | 12 GB | 0.3.0 | **快適に使える** |
| Xiaomi Pad 6 | Snapdragon 870、Adreno 650 | 8 GB | 0.1.5.3 beta | **とても遅い。** Turnip ドライバ（表の上の説明を参照）を使えばインストールも起動もできますが、普段使いできる速さではありません。 |
| Unisoc UMS9360 搭載のスマホ | Unisoc UMS9360 | 6 GB | 0.1.5.3 beta | **インストールが途中で止まった。** 0.2.0 で対策しましたが、この端末ではまだ確認できていません。 |

今のところ快適に使えるのはハイエンド端末だけで、動作を軽くする作業を続けています。Mali、Xclipse、PowerVR の GPU を積んだ端末（Dimensity、Exynos、Tensor など）でデスクトップまで動いたという報告は、まだ届いていません。

**お使いの端末が表にないときは、[動作報告](../../issues/new?template=device-report.yml)をお願いします。** 数分で終わります。「動かなかった」という報告も、同じくらい助かります。

自分の端末で動くかわからないときは、アプリの **Hiramasa について > この端末を診断** で、CPU・メモリ・ストレージを Hiramasa と同じ使い方で調べられます。結果はそのまま共有できます。

### はじめかた

1. [Releases](../../releases) から APK をダウンロードしてインストールします。
2. Hiramasa を開いて **新しい Mac** をタップします。
3. macOS のバージョン、名前、割り当てるメモリ、ディスクの大きさを選びます。メモリの選択肢は、端末の余裕に合わせて色分けされています。
4. インストールを始めます。1 時間ほどかかるので、アプリを開いたまま充電しておいてください。

復元イメージ（12〜27 GB）は、「残す」を選んでいなければ、インストールが終わると自動で削除されます。残したイメージや途中までのダウンロードは、Mac の設定か「Hiramasa について」の **保存されている復元イメージ** から削除できます。

### Mac の操作

- タッチは、触れた場所を直接指す方法と、画面をトラックパッドとして使う方法を選べます。
- タップでクリック、長押しで右クリック、2 本指のドラッグでスクロール、3 本指のタップでキーボードの表示・非表示です。
- キーバーには `⌘` `⌥` `⌃` `⇧`、`Esc`、`Tab`、矢印キー、よく使うショートカットがあります。
- Bluetooth や USB のキーボード・マウスも使えます。
- 右下の `⋯` ボタンから、セッションの操作と設定を開けます。そこの **画面を合わせる** で、Mac の画面を画面キーボードの上に収められます。
- 同じメニューの **中断** を選ぶと、動いている Mac の状態を保存して終了します。次に開くと、アプリを開いたままの状態から数秒で再開します。
- 画面は、どの端末でも既定で 1920 × 1080（16:9）です。Mac ごとの設定で変えられます。
- ホーム画面の **設定** で、フレームレート、CPU、メモリ、GPU、温度を Mac の画面に重ねて表示できます。表示する隅と背景の不透明度も選べます。

### 知っておくとよいこと

- **システム終了より中断がおすすめ**: macOS は起動するたびに裏でたまった処理を片づけます。Galaxy Z Fold7 では、CPU の高い負荷が約 4 分続きます。中断した Mac を再開すれば、この待ち時間がありません。メモリ 4 GB の Mac で約 5 GB の空き容量が必要です。
- **Hiramasa を更新する前にシステム終了を**: 中断した Mac を再開できるのは、中断したときと同じバージョンの Hiramasa だけです。更新後は通常の起動になり、保存していない作業は失われます。
- **初期設定のあとに一度再起動**: macOS の初期設定が終わったら、一度再起動してください（Apple メニュー >「再起動」）。それまでは、設定アシスタントのプログラムが残って CPU を 1〜2 コア分使い続けるため、全体が遅くなります。
- **初回は遅い**: Mac のコードは初めて動くときに変換するので、初めて開くアプリやページは時間がかかります。2 回目からは速くなります。macOS のセットアップ直後の数分が重いのも同じ理由です。
- **Siri はオフに**: Siri と Apple Intelligence は裏で CPU コア 1 個分以上を使います。セットアップ中か、あとから「システム設定」でオフにしてください。
- **動作が重いときの設定**: macOS の設定を 2 つ変えると、軽くなることがあります。「システム設定 > アクセシビリティ > ディスプレイ」の **透明度を下げる** をオンにすると、メニューや Dock、サイドバーの背景をぼかす処理がなくなります。ターミナルで `sudo mdutil -a -i off` を実行すると、Spotlight がファイルの索引を作らなくなります（Spotlight でファイルを探せなくなります）。`off` を `on` にすれば元に戻ります。
- **発熱**: 端末は熱くなると大きく遅くなります。この負荷で充電すると（特に急速充電）、CPU の速度が大きく下がることがあります。
- **メモリ**: 3 GB だと、macOS 26 以降はログイン後にメモリの圧縮とスワップが多くなります。端末に余裕があれば 4 GB を割り当ててください。
- **同時に動かせるのは 1 台**: Mac は何台でも作れますが、同時に起動できるのは 1 台だけです。

### しくみ

- **CPU**: Mac の ARM64 コードを JIT で変換して実行します。新しい CPU では、macOS のプログラムの大半を変換せずにそのまま CPU で実行します（macOS のカーネルは常に変換します）。[Henge](https://github.com/Leviidev/Henge) をフォークした hamachi-engine です。
- **GPU**: 準仮想化 GPU が Mac の Metal のコマンドを受け取り、`metal2vulkan` を通して Vulkan で描きます。
- **デバイス**: ディスク、ネットワーク、入力、音声は virtio デバイスです。
- **インストーラー**: Apple の仮想化機能と同じ手順で復元します。ブート ROM を DFU モードで起動し、仮想 USB 越しに `idevicerestore` を動かして、Apple のサーバーで復元の署名を受けます。

パッケージ ID の `dev.hayate.android` は、以前の名前の名残です。

### ビルド

Windows の PowerShell と Git Bash でビルドします（Gradle は使いません）。手順は [docs/BUILDING.md](docs/BUILDING.md)（英語）にあります。エンジンは [hamachi-engine](https://github.com/ushiushim0/hamachi-engine/tree/hamachi)、GPU の変換は [metal2vulkan](https://github.com/ushiushim0/metal2vulkan/tree/hamachi) の、どちらも `hamachi` ブランチを使います。Hiramasa で加えた変更はこれらのブランチにあります。

### ライセンス

GNU General Public License v3.0 以降（`GPL-3.0-or-later`）です。全文は [LICENSE](LICENSE)、同梱しているサードパーティ部品のライセンスと表示は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) にあります。

### 免責事項

- Hiramasa は **Apple Inc. とは関係がなく**、Apple の承認や後援も受けていません。
- macOS とブート ROM は Apple のソフトウェアです。このプロジェクトはこれらを **配布していません**。アプリが Apple から利用者の端末へ直接ダウンロードします。
- Apple の macOS 使用許諾契約では、macOS の仮想化は Apple ブランドのハードウェア上でのみ認められています。使用許諾契約を守るのは利用者自身の責任です。
- バージョン 0.2.0 までの名前は **Hamachi**（Hamachi-emu）でした。VPN 製品の LogMeIn Hamachi とは関係ありません。

### クレジット

Hiramasa は次のオープンソースプロジェクトをもとにしています（詳しくは [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)）。

- [Henge](https://github.com/Leviidev/Henge): iOS 向けの ARM64 macOS 仮想化エンジンと、その復元処理。hamachi-engine はこのフォークです（[Hiramasa の変更](https://github.com/ushiushim0/hamachi-engine/tree/hamachi)）。
- [metal2vulkan](https://github.com/steelbrain/metal2vulkan): Metal から Vulkan へのシェーダーとコマンドの変換（[Hiramasa の変更](https://github.com/ushiushim0/metal2vulkan/tree/hamachi)）。
- `idevicerestore`、`libimobiledevice`、`libplist`、`libirecovery`、`usbmuxd`、`libzip`、`mbedtls`: macOS の復元処理。
- [libslirp](https://gitlab.freedesktop.org/slirp/libslirp): ユーザーモードのネットワーク。
- [LZFSE](https://github.com/lzfse/lzfse): 圧縮。
- [libadrenotools](https://github.com/bylaws/libadrenotools)（`linkernsbypass`、Billy Laws 氏）: カスタムの Adreno/Turnip Vulkan ドライバの読み込み。
