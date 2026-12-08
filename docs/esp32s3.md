# ESP32-S3 実験機

XIAO ESP32-S3 の標準モデルはデュアルコア Xtensa LX7、最大 240 MHz、8 MB フラッシュ、8 MB PSRAM の構成です。SoC の内部 SRAM は 512 KB で、アプリが使える領域はコード・キャッシュ・IDF・Wi-Fi の予約で小さくなります。Sense 拡張基板や別 SKU のピン使用状況は個別に確認してください。[Seeed のボード仕様・ピン表](https://wiki.seeedstudio.com/xiao_esp32s3_getting_started/) · [ESP32-S3 データシート](https://www.espressif.com/sites/default/files/documentation/esp32-s3_datasheet_en.pdf)

## 役割と I/O

同じバイナリが NVS 名前空間 `h3` を読みます。Master は PCM1808 の入力を処理し、1～2 台に各 2 チャンネルを送信します。Output は自分のセッションだけを受け、PCM5122 へのサンプルを生成します。実装は IDF v5.4.3 の standard I2S、クロックマスター、48 kHz、Philips I2S、32 ビットステレオスロットを使用します。[Espressif I2S API](https://docs.espressif.com/projects/esp-idf/en/v5.4.3/esp32s3/api-reference/peripherals/i2s.html)

| 対象 | 起動前に実基板で確認する信号・設定 |
|---|---|
| PCM1808 | SCKI は 256/384/512 × fs のいずれか。現在の IDF 設定は 256 × fs を想定。BCK、LRCK、DOUT、チップ側の I2S 形式とスレーブ設定、アナログ 5 V・デジタル 3.3 V はモジュールの回路図で確認 |
| PCM5122 | BCK、LRCK、DIN、基板の XSMT、クロック・データ形式設定。BCK 参照 PLL による 3 線モードは基板のストラップ確認後に選択。外部 MCLK が必要なモジュールは明示的に設定 |
| XIAO | 標準端子表は D0=GPIO1、D1=2、D2=3、D3=4、D4=5、D5=6、D6=43、D7=44、D8=7、D9=8、D10=9。実装はストラップと UART を避け、GPIO 1、2、4～9 の範囲から重複のない信号を要求 |

GPIO 番号に既定配線はありません。必須信号が未設定または矛盾していれば I2S と Wi-Fi の開始前にミュート待機します。ADC・DAC のブレークアウトごとの電源、電圧レベル、発振器の有無、入出力方向は未確認です。[TI PCM1808](https://www.ti.com/lit/ds/symlink/pcm1808.pdf) · [TI PCM5122](https://www.ti.com/lit/ds/symlink/pcm5122.pdf)

## ビルドと QEMU

Linux x86-64、rustup、ESP-IDF v5.4.3 を用意します。以下の `IDF_PATH` は手元のチェックアウトを指します。`install-tools.sh` は CI と同じ Xtensa Rust・対応する Rust ソース・Espressif QEMU をチェックサム付きで導入します。既に利用中の rustup の `esp` ツールチェーンがある場合はそのバージョンを確認してください。

```sh
bash firmware/install-tools.sh "$PWD/.artifacts/xtensa"
"$IDF_PATH/install.sh" esp32s3
source "$IDF_PATH/export.sh"
export PATH="$PWD/.artifacts/xtensa/qemu/bin:$PATH"
bash firmware/build.sh
python firmware/qemu_test.py
```

ESP-IDF の `idf.py qemu` にターゲット固有の eFuse、ROM、フラッシュ配置、UART 引数を委ねます。無線を無効にしたエミュレータで Rust の演算、異常時のミュート、HMAC とリプレイ窓、仮想 PCM のジッター再生を通し、内部ヒープとスタック残量を出力します。空の NVS と不正な役割を持つ NVS の二つのフラッシュイメージを起動します。QEMU に出る CPU 周波数や経過時間から、実物の Wi-Fi、I2S、DMA、変換器のタイミングを推定することはできません。[Espressif QEMU ガイド](https://docs.espressif.com/projects/esp-idf/en/stable/esp32s3/api-guides/tools/qemu.html)

## 端末別の設定

`firmware/provision.py` はローカル JSON と鍵ファイルから 24 KiB の NVS イメージを生成します。パスフレーズは端末で対話入力または `H3_WIFI_PASSWORD` から読みます。鍵・パスフレーズを含む生成物は所有者のみ読み書きできる場所に保管してください。研究版の NVS は平文です。

| JSON フィールド | 値 |
|---|---|
| `role`、`ssid` | `master` または `output`、実験 LAN の SSID |
| `pins` | 確認済みのチップ GPIO を `bclk`、`ws`、`data`、`mclk` に整数で指定。data は Master で DIN、Output で DOUT。Output の 3 線 DAC モードのみ mclk 省略可 |
| `peers` | オブジェクトの配列。各項目に対向の `ip` と `key_file`。鍵は 32 バイトのバイナリで JSON ファイルからの相対パスにも対応。Master は 1～2 件、Output は Master のみ |
| `peers[].bus` | Master からその Output に送る `direct`（前方）または `ambient`（後方・既定）。ファームウェアの初期配置は各バスの左右対。任意配置 API は共通コアにある |
| `gain_percent`、`mode` | 0～100、初期値 12。Master の配分と Output の DAC ゲインは独立。`adaptive`（既定）または `ms` |

例えば、後方 1 台を送る Master の JSON は次の形です。`null` を測定・確認した GPIO に置き換えてから生成します。アドレスは文書用の例です。

```json
{
  "role": "master",
  "ssid": "YOUR_LAB_SSID",
  "pins": {"bclk": null, "ws": null, "data": null, "mclk": null},
  "peers": [{"ip": "192.0.2.12", "key_file": "rear.key", "bus": "ambient"}],
  "gain_percent": 12,
  "mode": "adaptive"
}
```

```sh
python firmware/provision.py ~/h3-private/master.json ~/h3-private/master.nvs
```

各ノードで異なる NVS を、生成したパーティションテーブルの `nvs` 領域に書く構成です。実機書き込みは今回の検証範囲外です。初期設定では 4 MB フラッシュ領域と 1 MiB factory パーティションを使用します。IDF のパーティションテーブルを変更した場合は NVS イメージサイズも合わせてください。

## タスク、メモリ、FFI

- CPU 1 の音声タスクは優先度 18、CPU 0 のネットワークタスクは 8 です。音声側の待ちは ADC / DAC のペースに限定します。I2S DMA は 120 フレーム × 4 ディスクリプタ、TX は自動クリアを有効にします。I2S 失敗でチャネルを無効化します。
- 固定長 4 件の FreeRTOS キューに、実際に使用する数のステレオブロックをコピーします。キュー満杯は無待機で欠落として扱います。ネットワークタスクは検証済み PCM と時刻を渡します。Wi-Fi 再接続は IDF のイベント側で行い、モデムスリープを無効にします。CPU、消費電力、欠落率の関係は実機で再測定します。
- 現設定では PSRAM を使いません。DMA 記述子・DMA バッファは IDF が内部の DMA 対応メモリから確保します。音声タスクのスタックは 24 KiB、通信は 12 KiB、起動試験は 32 KiB。ジッタースロットの PCM は 7,680 バイトです。Wi-Fi/lwIP 側の内部確保はコアの確保カウンターとは別です。
- Rust は `xtensa-esp32s3-none-elf` の `staticlib`、パニックは abort です。C 側が初期化を完了してから、寿命がタスク全体に及ぶ読み取り専用設定を渡します。`repr(C)` とサイズ・オフセットを両言語で照合します。I2S のポインターは 120 × 2 個の整列済み i32、UDP 受信は呼出側の容量以下で、その呼出中だけ有効です。キューは値コピーで、スタック上のポインターを保存しません。Rust の音声・認証ロジックは FFI を持たない共通クレートにあります。
