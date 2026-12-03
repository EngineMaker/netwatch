# netwatch

家やシェアハウスのネットワークの不調を、**機器の設定を一切変えずに**記録して、グラフで見るための道具です。
Linux の PC を 1 台つないでおくと、1 分ごとに測って記録し、ブラウザで見られるグラフのページを出します。

「夜になると遅い」「ときどき切れる」といった訴えを、思い込みではなく時刻つきの記録で確かめるために作りました。

## 何を測るか

| 間隔 | 測るもの |
|---|---|
| 毎分 | ゲートウェイ（ルーター）と外部（既定は 1.1.1.1・8.8.8.8）への ping（1 秒おきに約 55 回。数秒の断も拾う） |
| 毎分 | DNS の応答時間（ルーター経由と、公開 DNS 直接） |
| 毎分 | 自分のリンク速度。Wi-Fi なら SSID・帯域・電波の強さ（dBm）・リンク速度（`iw` を使う） |
| 5 分おき | DHCP の DISCOVER を 1 回送り、答えたサーバーをすべて記録（REQUEST は送らないのでアドレスは受け取らない）。ほかの端末向けに流れてくる DHCP の返事も記録するので、野良 DHCP に気づける |
| 30 分おき | Cloudflare から 25MB をダウンロードした速さ |
| 3 時間おき（任意） | Speedtest（Ookla 公式 CLI）の下り・上り・遅延 |

記録は `記録フォルダ/YYYY-MM-DD.jsonl`（1 行 1 件の JSON）です。

## グラフのページ

`netwatch serve` が、記録からその場でグラフを作るページを出します。1 分ごとに読み直すので、開いておけば最新になります。

- 時系列と時間帯別（何日分かを時刻ごとに重ねる）を切り替えられる
- 期間（全期間・過去 24 時間・今日・昨日・日付指定）を選べる
- 記録の場所を 2 つ以上渡すと、ページ上で切り替えられる（例: 1 階の有線と 3 階の Wi-Fi）
- 「この時刻に設定を変えた」などの出来事を、グラフに縦の点線で書き込める
- d3 はバイナリに埋め込んでいるので、外のネットが落ちていても LAN 内で見られる

URL に `?site=ID`、`?mode=hour`、`?date=today`（`yesterday`・`24h`・`2026-11-30` も可）を付けると、その表示で開きます。

## 必要なもの

- Linux（`ping`・`ip`・`iw` を使う。Ubuntu 24.04 で動かしています）
- Rust（ビルド用）
- Speedtest を使うなら [Ookla の Speedtest CLI](https://www.speedtest.net/apps/cli)。利用規約への同意は、使う人が自分で `speedtest` を一度実行して行ってください

## 使い方

```sh
cargo test
cargo build --release

# DHCP の 68 番ポートを使うため。ビルドし直すと消えるので、そのたびに必要
sudo setcap cap_net_bind_service,cap_net_raw+ep target/release/netwatch

./target/release/netwatch run                  # 記録する（Ctrl+C で止める）
./target/release/netwatch serve                # http://127.0.0.1:8088/ でグラフを見る
./target/release/netwatch report               # 端末に集計を出す
./target/release/netwatch export               # グラフ用の CSV を書き出す
./target/release/netwatch speedtest            # Speedtest を 1 回測って記録に足す
```

setcap が無くても動きますが、DHCP の記録だけが取れません。

## 設定（環境変数）

すべて省略できます。同じ意味の引数（`--out` など）を付けたときは引数が優先です。一覧と説明は [`.env.example`](.env.example) にあります。

| 変数 | 既定 | 意味 |
|---|---|---|
| `NETWATCH_OUT` | `data/netwatch` | 記録を書くフォルダ |
| `NETWATCH_IFACE` | 既定経路のもの | 測るインターフェース |
| `NETWATCH_GATEWAY` | 既定経路のもの | ゲートウェイの IP |
| `NETWATCH_EXTERNAL` | `1.1.1.1,8.8.8.8` | 外部への ping 先 |
| `NETWATCH_PUBLIC_DNS` | `8.8.8.8` | ルーター経由と比べる公開 DNS |
| `NETWATCH_DNS_NAME` | `www.google.com` | DNS で引く名前 |
| `NETWATCH_DOWNLOAD_URL` | Cloudflare の 25MB | ダウンロード測定の URL |
| `NETWATCH_NO_DOWNLOAD` | — | `1` でダウンロード測定をしない |
| `NETWATCH_SPEEDTEST_BIN` | `~/.local/bin/speedtest` | Speedtest CLI の場所 |
| `NETWATCH_SPEEDTEST_SERVER` | 自動 | Speedtest のサーバー ID |
| `NETWATCH_LISTEN` | `127.0.0.1:8088` | ページの待ち受け。LAN に見せるなら `0.0.0.0:8088` |
| `NETWATCH_SITES` | `main=記録フォルダ` | 記録の場所。`ID=フォルダ` をカンマ区切り |
| `NETWATCH_WEB_CONFIG` | — | ページの設定ファイル（JSON） |

### ページの設定ファイル

題名、ルーターの機種名、場所ごとの名前と説明、注意書き、出来事の印を JSON で決めます。書き方は [`config.example.json`](config.example.json) を見てください。

出来事（`events`）の `t` は `YYYY-MM-DD HH:MM`、`label` はグラフに出す説明です。`status` を書くと、ページ上部に「○/○ ○:○ から（status）」と、今の状態として表示します。

## systemd で常に動かす

`deploy/` にユーザー用の unit の例があります。`~/.local/bin/netwatch`（記録用。setcap 付き）と `~/.local/bin/netwatch-web`（ページと Speedtest 用）の 2 つを置く前提です。別にしておくと、ページだけ直してビルドし直しても setcap をやり直さずに済みます。

```sh
install -D target/release/netwatch ~/.local/bin/netwatch
sudo setcap cap_net_bind_service,cap_net_raw+ep ~/.local/bin/netwatch
install -D target/release/netwatch ~/.local/bin/netwatch-web
mkdir -p ~/.local/share/netwatch ~/.config/netwatch
cp .env.example ~/.config/netwatch/env      # 必要なところを書き換える
cp deploy/*.service deploy/*.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now netwatch netwatch-web
systemctl --user enable --now netwatch-speedtest.timer   # Speedtest も測るなら
loginctl enable-linger "$USER"                           # ログアウトしても動かし続けるなら
```

別の PC（たとえば Wi-Fi の部屋に置いたノート PC）の記録を 1 つのページで見るには、その PC でも `netwatch run` を動かし、`deploy/netwatch-sync.*` で記録をコピーしてきて、`NETWATCH_SITES` に足します。

## 気をつけること

- 記録には、ゲートウェイの MAC アドレス、DHCP で答えたサーバーの IP、Wi-Fi の SSID などが入ります。記録フォルダを人に渡すときは中身を確認してください（`.gitignore` で `data/` は除外しています）。
- `0.0.0.0` で待ち受けると、同じ LAN の人は誰でもページを見られます。
- Speedtest は 1 回で数百 MB〜1GB ほど通信し、その間はほかの人の通信を少し押しのけます。共用の回線では回数を控えめにしてください。

## 同梱しているもの

- `web/d3.v7.min.js`: [D3](https://d3js.org/)（ISC License, Copyright 2010-2023 Mike Bostock）

## ライセンス

MIT（[LICENSE](LICENSE)）
