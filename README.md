# Home3undESP

ステレオ音源を再生しながら、相関の低い成分を別のスピーカーへ配分する立体音響の研究実装です。入力は 48 kHz、演算は float32 です。生成する音場は音源とスピーカー配置から合成したものです。録音時の三次元位置を一意に推定する機能はありません。

## Windows 11 で試す

1. GitHub Actions の **Research builds** で対象コミットの成功した実行を開き、**Artifacts → home3und-windows-x64** をダウンロードして展開します。[ビルド一覧](https://github.com/disnana/Home3undESP/actions/workflows/research.yml)
2. 普段のプレーヤーを DENON DHT-S218 から再生し、Soundcore 3 を Bluetooth 接続します。GUI の「前方の再生音を取得」に DENON へつながる再生端点、「後方へ出力」に Soundcore のステレオ端点を選びます。
3. 「後方の遅延設定」で **Bluetooth 低遅延** を選び、後方音量を小さくして「開始」を押します。停止すれば「標準」と比較できます。「効果オフ」「Mid / Side」「適応型 2 バンド」は再生中に切り替えられます。
4. 出力先を変更したとき、デバイスが外れたとき、既定の再生端点が変わったときは停止します。「更新」で端点を確認して再開します。プリセット A～C に端点 ID と調整値を保存できます。

前方端点は WASAPI 共有モードのループバック専用です。アプリで音量を乗算する対象は後方の音声サンプルです。Windows の既定経路、システム音量、機器音量の変更 API は使いません。ミラー経路の確認、表示値の読み方、実機での比較手順をまとめました。[Windows 実験手順](docs/windows.md)

Bluetooth 用プロファイルは後方端点の対応周期を照会し、ホストが先送りする音声量を制御します。配布 ZIP の `BT-delay-probe.wav` と `bt_probe.py` で、手元の録音から実際の前後到達差も測れます。[Bluetooth の実装・測定条件](docs/bluetooth.md)

## Linux・VM で実行

Rust stable と Python 3 を使用します。WAV と UDP の実験はサウンドカードなしで実行できます。

```sh
cargo test --workspace --locked
cargo build --workspace --release --locked
target/release/h3-lab demo rear.wav adaptive
target/release/h3-lab render stereo-48k.wav rear-ms.wav ms
python3 scripts/udp_smoke.py target/release/h3-lab
target/release/h3-lab bench results.json 10000
python3 scripts/check_report.py results.json
```

`demo` は仮想ステレオ入力の処理結果、`render` は指定したステレオ WAV の後方成分を PCM16 WAV に書きます。入力は 48 kHz の整数 PCM または float32 です。ネットワーク試験は別プロセスを二度接続して、認証、再参加、受信ファイルの長さと音量を検査します。[UDP 手順と仕様](docs/network.md)

## 構成

| 場所 | 役割 |
|---|---|
| `crates/audio` | `no_std` の抽出、DBAP 配分、距離補正、遅延、フェード、リミッター、クロック補正 |
| `crates/link` | `no_std` のセッション認証、PCM の直列化、リプレイ窓、ジッターバッファ、共通再生時刻の推定 |
| `crates/metrics` | Windows / Linux のプロセス CPU 時間と常駐メモリ |
| `apps/windows` | Win32 ネイティブ GUI、WASAPI ループバックと後方出力 |
| `apps/lab` | 仮想入出力、UDP Master / Output、音質分析、性能測定 |
| `firmware` | ESP-IDF アダプターと共通 Rust コアをリンクする ESP32-S3 ファームウェア。役割・接続先・鍵は端末の NVS に保存 |
| `.github/workflows` | Linux / Windows のビルド、テスト、Clippy、書式、実験結果と EXE の配布、Xtensa クロスビルド、QEMU 起動 |

Windows 実証版の物理出力は選択した後方ステレオ端点一つです。共通コアは実行時のスピーカー配列を受け取り、前方の直接音と空間成分を独立に配分できます。ESP 版は 1 Master ＋最大 2 Output を想定しています。[DSP の研究判断](docs/audio.md) · [ESP32-S3 のビルドと構成](docs/esp32s3.md)

## 検証範囲

合成信号と実 UDP、Windows ネイティブ CI、Wine 上の仮想端点間の録音、ESP32-S3 QEMU を検証経路として用意しました。Bluetooth の発音時刻、部屋での聴感、ESP 実機の Wi-Fi・DMA・変換器性能には実機測定が必要です。[測定結果と再現条件](docs/measurements.md)
