//! netwatch — シェアハウスのネットワークを「読むだけ」で記録する。
//!
//!   netwatch run    [--out DIR] [--iface IF] [--gateway IP] [--no-download]
//!   netwatch report [--out DIR]
//!   netwatch export [--out DIR] [--to DIR]   （グラフ用の CSV を書き出す）
//!   netwatch speedtest [--out DIR] [--bin PATH] [--server ID]   （Speedtest CLI で測って記録する）
//!   netwatch serve  [--out DIR] [--listen ADDR] [--site ID=DIR ...] [--config FILE]   （グラフの Web ページを出す）
//!
//! 機器の設定は一切変えない。DHCP は DISCOVER を送って返事を聞くだけ（リースは取らない）。
//!
//! 引数の代わりに環境変数でも指定できる（引数が優先）。一覧は README と `.env.example`。

mod dhcp;
mod export;
mod probes;
mod report;
mod speedtest;
mod web;

use chrono::Local;
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const DOWNLOAD_URL: &str = "https://speed.cloudflare.com/__down?bytes=25000000";
const EXTERNAL: &str = "1.1.1.1,8.8.8.8";
const PUBLIC_DNS: &str = "8.8.8.8";
const DNS_NAME: &str = "www.google.com";

struct Logger {
    dir: PathBuf,
    cur: Option<(String, File)>,
}

impl Logger {
    fn write(&mut self, mut v: Value) {
        let now = Local::now();
        let day = now.format("%Y-%m-%d").to_string();
        v["ts"] = json!(now.to_rfc3339_opts(chrono::SecondsFormat::Millis, false));
        if self.cur.as_ref().map(|(d, _)| d != &day).unwrap_or(true) {
            let path = self.dir.join(format!("{day}.jsonl"));
            match OpenOptions::new().create(true).append(true).open(&path) {
                Ok(f) => self.cur = Some((day, f)),
                Err(e) => {
                    eprintln!("記録ファイルを開けない {}: {e}", path.display());
                    return;
                }
            }
        }
        if let Some((_, f)) = self.cur.as_mut() {
            let _ = writeln!(f, "{v}");
        }
    }
}

type Log = Arc<Mutex<Logger>>;

fn log(l: &Log, v: Value) {
    l.lock().unwrap().write(v);
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// 空でない環境変数の値
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// 引数 → 環境変数 の順に探す
fn opt(args: &[String], name: &str, var: &str) -> Option<String> {
    arg(args, name).or_else(|| env(var))
}

/// "ID=DIR,ID=DIR" または引数の --site ID=DIR を並べたもの
fn parse_sites(args: &[String]) -> Vec<(String, PathBuf)> {
    let from_args: Vec<String> = args.windows(2).filter(|w| w[0] == "--site").map(|w| w[1].clone()).collect();
    let list = if from_args.is_empty() {
        env("NETWATCH_SITES").map(|v| v.split(',').map(|x| x.trim().to_string()).collect()).unwrap_or_default()
    } else {
        from_args
    };
    list.iter().filter_map(|x| x.split_once('=').map(|(id, d)| (id.trim().to_string(), PathBuf::from(d.trim())))).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = PathBuf::from(opt(&args, "--out", "NETWATCH_OUT").unwrap_or_else(|| "data/netwatch".into()));
    match args.get(1).map(String::as_str) {
        Some("run") => run(&args, out),
        Some("report") => report::print(&out),
        Some("serve") => {
            let mut sites: Vec<web::Site> = parse_sites(&args).into_iter().map(|(id, d)| web::Site::new(&id, d)).collect();
            if sites.is_empty() {
                sites.push(web::Site::new("main", out));
            }
            let config = web::Config::load(
                opt(&args, "--config", "NETWATCH_WEB_CONFIG").map(PathBuf::from),
                env("NETWATCH_EXTERNAL").unwrap_or_else(|| EXTERNAL.into()),
                env("NETWATCH_PUBLIC_DNS").unwrap_or_else(|| PUBLIC_DNS.into()),
            );
            web::serve(sites, config, &opt(&args, "--listen", "NETWATCH_LISTEN").unwrap_or_else(|| "127.0.0.1:8088".into()))
        }
        Some("speedtest") => {
            std::fs::create_dir_all(&out).expect("記録フォルダを作れない");
            let home = std::env::var("HOME").unwrap_or_default();
            let bin = opt(&args, "--bin", "NETWATCH_SPEEDTEST_BIN").unwrap_or_else(|| format!("{home}/.local/bin/speedtest"));
            let v = speedtest::measure(&bin, opt(&args, "--server", "NETWATCH_SPEEDTEST_SERVER").as_deref());
            eprintln!("{v}");
            Logger { dir: out, cur: None }.write(v);
        }
        Some("export") => export::write(&out, &PathBuf::from(opt(&args, "--to", "NETWATCH_EXPORT_DIR").unwrap_or_else(|| "data/export".into()))),
        _ => {
            eprintln!("使い方: netwatch run [--out DIR] [--iface IF] [--gateway IP] [--no-download]\n        netwatch report [--out DIR]\n        netwatch export [--out DIR] [--to DIR]\n        netwatch serve [--out DIR] [--listen ADDR] [--site ID=DIR ...] [--config FILE]\n        netwatch speedtest [--out DIR] [--bin PATH] [--server ID]");
            std::process::exit(2);
        }
    }
}

fn run(args: &[String], out: PathBuf) {
    std::fs::create_dir_all(&out).expect("記録フォルダを作れない");
    // 起動直後（無線の接続前）は既定経路がまだ無いので、最大 3 分待つ。
    let iface_opt = opt(args, "--iface", "NETWATCH_IFACE");
    let mut route = probes::default_route();
    for _ in 0..36 {
        if route.is_some() || iface_opt.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
        route = probes::default_route();
    }
    let (def_if, def_gw) = route.unwrap_or(("eth0".into(), Ipv4Addr::new(192, 168, 1, 1)));
    let iface = iface_opt.unwrap_or(def_if);
    let gw: Ipv4Addr = opt(args, "--gateway", "NETWATCH_GATEWAY").and_then(|s| s.parse().ok()).unwrap_or(def_gw);
    let download = !args.iter().any(|a| a == "--no-download") && !matches!(env("NETWATCH_NO_DOWNLOAD").as_deref(), Some("1" | "true" | "yes"));
    let download_url = env("NETWATCH_DOWNLOAD_URL").unwrap_or_else(|| DOWNLOAD_URL.into());
    let external: Vec<String> = env("NETWATCH_EXTERNAL").unwrap_or_else(|| EXTERNAL.into()).split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
    let public_dns: Ipv4Addr = env("NETWATCH_PUBLIC_DNS").and_then(|s| s.parse().ok()).unwrap_or_else(|| PUBLIC_DNS.parse().unwrap());
    let dns_name = env("NETWATCH_DNS_NAME").unwrap_or_else(|| DNS_NAME.into());
    let mac = probes::iface_mac(&iface).unwrap_or([0; 6]);
    let logger: Log = Arc::new(Mutex::new(Logger { dir: out.clone(), cur: None }));

    log(&logger, json!({"kind": "start", "iface": iface, "gateway": gw.to_string(), "download": download}));
    eprintln!("netwatch 開始: iface={iface} gateway={gw} 記録先={}", out.display());

    // DHCP: 68 番を開き、届く返事はすべて記録（自分の問い合わせ分も、他の端末向けも）
    let dhcp_sock = open_dhcp_socket(&iface);
    let probe_xids: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(vec![]));
    match &dhcp_sock {
        Ok(s) => {
            let s = s.try_clone().unwrap();
            let l = logger.clone();
            let xids = probe_xids.clone();
            thread::spawn(move || dhcp_listen(s, l, xids));
        }
        Err(e) => {
            eprintln!("DHCP の受信を始められない（{e}）。setcap が要る。DHCP 以外は記録を続ける");
            log(&logger, json!({"kind": "error", "what": "dhcp_socket", "error": e}));
        }
    }

    let mut minute: u64 = 0;
    loop {
        let tick = Instant::now();
        let mut hs = vec![];

        // 毎分: ping（ゲートウェイ・外部）、DNS、リンク速度、ゲートウェイの MAC
        for (label, target) in std::iter::once(("gateway", gw.to_string())).chain(external.iter().map(|t| ("external", t.clone()))) {
            let l = logger.clone();
            hs.push(thread::spawn(move || {
                // 1 秒おきに 55 回（約 55 秒）。数秒の断も拾えるように、1 分のほぼ全部を測る
                let r = probes::ping(&target, 55);
                log(&l, json!({"kind": "ping", "label": label, "target": target, "sent": r.sent, "received": r.received, "avg_ms": r.avg_ms, "max_ms": r.max_ms, "longest_loss": r.longest_loss}));
            }));
        }
        for (label, server) in [("gateway", gw), ("public", public_dns)] {
            let l = logger.clone();
            let name = dns_name.clone();
            hs.push(thread::spawn(move || {
                let ms = probes::dns_time(server, &name);
                log(&l, json!({"kind": "dns", "label": label, "server": server.to_string(), "ms": ms}));
            }));
        }
        log(&logger, json!({"kind": "link", "iface": iface, "speed_mbps": probes::link_speed(&iface), "gateway_mac": probes::arp_mac(gw), "wifi": probes::wifi_link(&iface)}));

        // 5 分おき: DHCP の問い合わせ
        if minute % 5 == 0 {
            if let Ok(s) = &dhcp_sock {
                let xid: u32 = (Local::now().timestamp_subsec_nanos() ^ 0x4e57_0000) | 1;
                probe_xids.lock().unwrap().push(xid);
                let pkt = dhcp::build_discover(xid, mac);
                let dst: SocketAddr = "255.255.255.255:67".parse().unwrap();
                let res = s.send_to(&pkt, dst);
                log(&logger, json!({"kind": "dhcp_probe", "xid": xid, "ok": res.is_ok(), "error": res.err().map(|e| e.to_string())}));
            }
        }

        // 30 分おき: ダウンロード速度
        if download && minute % 30 == 15 {
            let l = logger.clone();
            let url = download_url.clone();
            hs.push(thread::spawn(move || {
                let v = match probes::download_mbps(&url) {
                    Ok((mbps, bytes)) => json!({"kind": "download", "mbps": mbps, "bytes": bytes}),
                    Err(e) => json!({"kind": "download", "mbps": null, "error": e}),
                };
                log(&l, v);
            }));
        }

        for h in hs {
            let _ = h.join();
        }
        minute += 1;
        let spent = tick.elapsed();
        if spent < Duration::from_secs(60) {
            thread::sleep(Duration::from_secs(60) - spent);
        }
    }
}

fn open_dhcp_socket(iface: &str) -> Result<UdpSocket, String> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).map_err(|e| e.to_string())?;
    s.set_reuse_address(true).map_err(|e| e.to_string())?;
    s.set_broadcast(true).map_err(|e| e.to_string())?;
    // 出口を有線に固定（cap_net_raw が無ければ失敗するが、既定経路で出るので続行）
    let _ = s.bind_device(Some(iface.as_bytes()));
    let addr: SocketAddr = "0.0.0.0:68".parse().unwrap();
    s.bind(&addr.into()).map_err(|e| e.to_string())?;
    Ok(s.into())
}

fn dhcp_listen(sock: UdpSocket, l: Log, xids: Arc<Mutex<Vec<u32>>>) {
    let mut buf = [0u8; 1500];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        let Some(r) = dhcp::parse_reply(&buf[..n]) else { continue };
        let ours = xids.lock().unwrap().contains(&r.xid);
        let mut v = serde_json::to_value(&r).unwrap();
        v["kind"] = json!("dhcp");
        v["via"] = json!(if ours { "probe" } else { "passive" });
        v["from"] = json!(from.ip().to_string());
        log(&l, v);
    }
}
