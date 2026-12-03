//! 記録をグラフで見る Web ページを出す（読むだけ）。
//!
//!   netwatch serve [--out DIR] [--listen ADDR] [--site ID=DIR ...] [--config FILE]
//!
//! --site を並べると、ページ上で記録の場所（例: 1 階の有線と 3 階の無線）を切り替えられる。
//! --config（NETWATCH_WEB_CONFIG）の JSON で、ページの題名・場所の名前と説明・出来事の印などを決める
//! （書き方は config.example.json）。
//! CSV は `?site=ID` で選ぶ（無ければ最初の場所）。
//! ページ（web/index.html）と d3 はバイナリに埋め込み、CSV は記録から毎回作る
//! （記録が増えていなければ前に作ったものを使う）。ネットが落ちていても LAN 内で見られる。

use crate::export;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

const INDEX: &str = include_str!("../web/index.html");
const D3: &str = include_str!("../web/d3.v7.min.js");

/// 記録ファイルの (名前, 大きさ, 更新時刻) の一覧。変わっていなければ CSV を作り直さない。
type Stamp = Vec<(PathBuf, u64, Option<SystemTime>)>;

struct Cache {
    stamp: Stamp,
    csvs: Option<Arc<export::Csvs>>,
}

fn stamp(dir: &Path) -> Stamp {
    let mut v: Stamp = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
                .map(|e| {
                    let m = e.metadata().ok();
                    (e.path(), m.as_ref().map(|m| m.len()).unwrap_or(0), m.and_then(|m| m.modified().ok()))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn csvs(dir: &Path, cache: &Mutex<Cache>) -> Arc<export::Csvs> {
    let st = stamp(dir);
    let mut c = cache.lock().unwrap();
    if c.stamp != st || c.csvs.is_none() {
        let lines = st
            .iter()
            .flat_map(|(p, _, _)| std::fs::read_to_string(p).unwrap_or_default().lines().map(String::from).collect::<Vec<_>>());
        c.csvs = Some(Arc::new(export::build(lines)));
        c.stamp = st;
    }
    c.csvs.clone().unwrap()
}

/// ページに渡す設定（/config.json）。ファイルの中身に、測った先の情報を足したもの。
pub struct Config(String);

impl Config {
    pub fn load(path: Option<PathBuf>, external: String, public_dns: String) -> Config {
        let mut v: serde_json::Value = match &path {
            Some(p) => {
                let t = std::fs::read_to_string(p).unwrap_or_else(|e| panic!("設定 {} を読めない: {e}", p.display()));
                serde_json::from_str(&t).unwrap_or_else(|e| panic!("設定 {} が JSON として読めない: {e}", p.display()))
            }
            None => serde_json::json!({}),
        };
        if !v.is_object() {
            panic!("設定は JSON のオブジェクト（{{ ... }}）にする");
        }
        let ext: Vec<&str> = external.split(',').map(str::trim).filter(|x| !x.is_empty()).collect();
        v["probe"] = serde_json::json!({"external": ext, "public_dns": public_dns});
        Config(v.to_string())
    }
}

pub struct Site {
    pub id: String,
    pub dir: PathBuf,
    cache: Mutex<Cache>,
}

impl Site {
    pub fn new(id: &str, dir: PathBuf) -> Site {
        Site { id: id.to_string(), dir, cache: Mutex::new(Cache { stamp: vec![], csvs: None }) }
    }
}

fn query_site<'a>(path: &str, sites: &'a [Site]) -> &'a Site {
    let q = path.split_once('?').map(|x| x.1).unwrap_or("");
    let want = q.split('&').find_map(|kv| kv.strip_prefix("site="));
    want.and_then(|w| sites.iter().find(|s| s.id == w)).unwrap_or(&sites[0])
}

/// パスから (Content-Type, 中身) を決める。知らないパスは None。
fn route(full: &str, sites: &[Site], config: &Config) -> Option<(&'static str, String)> {
    let path = full.split('?').next().unwrap_or("");
    let site = || query_site(full, sites);
    let c = || csvs(&site().dir, &site().cache);
    Some(match path {
        "/" | "/index.html" => ("text/html; charset=utf-8", INDEX.to_string()),
        "/d3.v7.min.js" => ("text/javascript; charset=utf-8", D3.to_string()),
        "/config.json" => ("application/json; charset=utf-8", config.0.clone()),
        "/sites.json" => ("application/json; charset=utf-8", serde_json::to_string(&sites.iter().map(|s| &s.id).collect::<Vec<_>>()).unwrap()),
        "/minutes.csv" => ("text/csv; charset=utf-8", c().minutes.clone()),
        "/downloads.csv" => ("text/csv; charset=utf-8", c().downloads.clone()),
        "/dhcp.csv" => ("text/csv; charset=utf-8", c().dhcp.clone()),
        "/speedtests.csv" => ("text/csv; charset=utf-8", c().speedtests.clone()),
        _ => return None,
    })
}

fn handle(mut s: TcpStream, sites: &[Site], config: &Config) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let mut r = BufReader::new(match s.try_clone() {
        Ok(x) => x,
        Err(_) => return,
    });
    let mut first = String::new();
    if r.read_line(&mut first).is_err() {
        return;
    }
    // ヘッダーは読み捨てる
    loop {
        let mut l = String::new();
        match r.read_line(&mut l) {
            Ok(0) | Err(_) => break,
            Ok(_) if l == "\r\n" || l == "\n" => break,
            _ => {}
        }
    }
    let mut it = first.split_whitespace();
    let (method, path) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    let (status, ctype, body) = if method != "GET" && method != "HEAD" {
        ("405 Method Not Allowed", "text/plain; charset=utf-8", "GET だけ受け付けます\n".to_string())
    } else {
        match route(path, sites, config) {
            Some((t, b)) => ("200 OK", t, b),
            None => ("404 Not Found", "text/plain; charset=utf-8", "見つかりません\n".to_string()),
        }
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    if method != "HEAD" {
        let _ = s.write_all(body.as_bytes());
    }
}

pub fn serve(sites: Vec<Site>, config: Config, listen: &str) {
    let l = TcpListener::bind(listen).unwrap_or_else(|e| panic!("{listen} で待ち受けられない: {e}"));
    for s in &sites {
        eprintln!("netwatch serve: http://{listen}/?site={} （記録 {}）", s.id, s.dir.display());
    }
    let sites = Arc::new(sites);
    let config = Arc::new(config);
    for s in l.incoming().flatten() {
        let (sites, config) = (sites.clone(), config.clone());
        thread::spawn(move || handle(s, &sites, &config));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        let dir = std::env::temp_dir().join(format!("netwatch-web-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("2026-12-01.jsonl"),
            r#"{"ts":"2026-12-01T20:00:01.000+09:00","kind":"ping","label":"gateway","sent":10,"received":10,"avg_ms":0.5}
"#,
        )
        .unwrap();
        let cfg = Config::load(None, "1.1.1.1, 8.8.8.8".into(), "8.8.8.8".into());
        let sites = vec![Site::new("wired", dir.clone()), Site::new("wifi", dir.join("none"))];
        assert!(route("/", &sites, &cfg).unwrap().1.contains("<html"));
        assert!(route("/minutes.csv?t=1", &sites, &cfg).unwrap().1.contains("2026-12-01 20:00,0.50,0.0"));
        assert!(route("/minutes.csv?t=1&site=wired", &sites, &cfg).unwrap().1.contains("2026-12-01 20:00,0.50,0.0"));
        assert!(!route("/minutes.csv?site=wifi&t=1", &sites, &cfg).unwrap().1.contains("2026-12-01"));
        assert_eq!(route("/sites.json", &sites, &cfg).unwrap().1, r#"["wired","wifi"]"#);
        assert_eq!(route("/config.json", &sites, &cfg).unwrap().1, r#"{"probe":{"external":["1.1.1.1","8.8.8.8"],"public_dns":"8.8.8.8"}}"#);
        assert!(route("/../etc/passwd", &sites, &cfg).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
