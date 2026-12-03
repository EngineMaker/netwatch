//! 記録を CSV に書き出す（グラフ用）。
//!
//!   minutes.csv   … 1 分ごと: ゲートウェイ／外部の ping、DNS の応答時間、無線の電波（無線のときだけ）
//!   downloads.csv … ダウンロード速度
//!   dhcp.csv      … DHCP の返事（どのサーバーが答えたか）
//!   speedtests.csv … Speedtest（Ookla）の結果

use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

#[derive(Default)]
struct Minute {
    gw_sent: u64,
    gw_recv: u64,
    gw_ms: Option<f64>,
    ext_sent: u64,
    ext_recv: u64,
    ext_ms: Vec<f64>,
    dns_gw: Option<Option<f64>>,
    dns_pub: Option<Option<f64>>,
    wifi_dbm: Option<f64>,
    wifi_ssid: String,
    wifi_mhz: Option<f64>,
    wifi_rx: Option<f64>,
}

fn opt(x: Option<f64>) -> String {
    x.map(|v| format!("{v:.2}")).unwrap_or_default()
}

fn loss(sent: u64, recv: u64) -> String {
    if sent == 0 { String::new() } else { format!("{:.1}", (sent - recv) as f64 * 100.0 / sent as f64) }
}

/// 時刻 "2026-11-30T14:05:12.345+09:00" → "2026-11-30 14:05"
/// DNS の記録が「公開 DNS 直接」の分か。label が無い古い記録は 8.8.8.8 かどうかで見分ける。
pub fn dns_is_public(v: &Value) -> bool {
    match v["label"].as_str() {
        Some(l) => l == "public",
        None => v["server"] == "8.8.8.8",
    }
}

fn minute_key(ts: &str) -> String {
    ts.get(..16).unwrap_or(ts).replace('T', " ")
}

fn s(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub struct Csvs {
    pub minutes: String,
    pub downloads: String,
    pub dhcp: String,
    pub speedtests: String,
}

pub fn build(lines: impl Iterator<Item = String>) -> Csvs {
    let mut mins: BTreeMap<String, Minute> = BTreeMap::new();
    let mut downloads = String::from("time,mbps,error\n");
    let mut dhcp = String::from("time,via,msg_type,server_id\n");
    let mut speedtests = String::from("time,down_mbps,up_mbps,ping_ms,jitter_ms,down_loaded_ms,up_loaded_ms,loss_pct,server,error\n");
    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(ts) = v["ts"].as_str() else { continue };
        let key = minute_key(ts);
        match v["kind"].as_str().unwrap_or("") {
            "ping" => {
                let m = mins.entry(key).or_default();
                let sent = v["sent"].as_u64().unwrap_or(0);
                let recv = v["received"].as_u64().unwrap_or(0);
                if v["label"] == "gateway" {
                    m.gw_sent += sent;
                    m.gw_recv += recv;
                    m.gw_ms = v["avg_ms"].as_f64();
                } else {
                    m.ext_sent += sent;
                    m.ext_recv += recv;
                    m.ext_ms.extend(v["avg_ms"].as_f64());
                }
            }
            "dns" => {
                let m = mins.entry(key).or_default();
                let ms = v["ms"].as_f64();
                if dns_is_public(&v) { m.dns_pub = Some(ms) } else { m.dns_gw = Some(ms) }
            }
            "link" => {
                let w = &v["wifi"];
                if w.is_object() {
                    let m = mins.entry(key).or_default();
                    // 切れかけのとき iw が 0 dBm を返すことがあるので捨てる
                    m.wifi_dbm = w["signal_dbm"].as_f64().filter(|&d| d < 0.0);
                    m.wifi_ssid = w["ssid"].as_str().unwrap_or("").replace(',', " ");
                    m.wifi_mhz = w["freq_mhz"].as_f64();
                    m.wifi_rx = w["rx_mbps"].as_f64();
                }
            }
            "download" => {
                let _ = writeln!(downloads, "{key},{},{}", opt(v["mbps"].as_f64()), s(&v["error"]).replace(',', " "));
            }
            "speedtest" => {
                let _ = writeln!(
                    speedtests,
                    "{key},{},{},{},{},{},{},{},{},{}",
                    opt(v["download_mbps"].as_f64()),
                    opt(v["upload_mbps"].as_f64()),
                    opt(v["ping_ms"].as_f64()),
                    opt(v["jitter_ms"].as_f64()),
                    opt(v["down_loaded_ms"].as_f64()),
                    opt(v["up_loaded_ms"].as_f64()),
                    opt(v["packet_loss"].as_f64()),
                    s(&v["server"]).replace(',', " "),
                    s(&v["error"]).replace(',', " "),
                );
            }
            "dhcp" => {
                let _ = writeln!(dhcp, "{key},{},{},{}", s(&v["via"]), s(&v["msg_type"]), s(&v["server_id"]));
            }
            _ => {}
        }
    }
    let mut minutes = String::from("time,gw_ms,gw_loss_pct,ext_ms,ext_loss_pct,dns_gw_ms,dns_gw_fail,dns_pub_ms,dns_pub_fail,wifi_dbm,wifi_ssid,wifi_band,wifi_rx_mbps\n");
    for (k, m) in &mins {
        if m.gw_sent == 0 && m.ext_sent == 0 {
            continue;
        }
        let ext = if m.ext_ms.is_empty() { None } else { Some(m.ext_ms.iter().sum::<f64>() / m.ext_ms.len() as f64) };
        let fail = |d: &Option<Option<f64>>| match d {
            Some(None) => "1",
            Some(Some(_)) => "0",
            None => "",
        };
        let _ = writeln!(
            minutes,
            "{k},{},{},{},{},{},{},{},{},{},{},{},{}",
            opt(m.gw_ms),
            loss(m.gw_sent, m.gw_recv),
            opt(ext),
            loss(m.ext_sent, m.ext_recv),
            opt(m.dns_gw.flatten()),
            fail(&m.dns_gw),
            opt(m.dns_pub.flatten()),
            fail(&m.dns_pub),
            m.wifi_dbm.map(|x| format!("{x:.0}")).unwrap_or_default(),
            m.wifi_ssid,
            m.wifi_mhz.map(|f| if f >= 5900.0 { "6" } else if f >= 4900.0 { "5" } else { "2.4" }).unwrap_or(""),
            opt(m.wifi_rx),
        );
    }
    Csvs { minutes, downloads, dhcp, speedtests }
}

pub fn write(dir: &Path, to: &Path) {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect())
        .unwrap_or_default();
    files.sort();
    let lines = files
        .into_iter()
        .flat_map(|p| std::fs::read_to_string(p).unwrap_or_default().lines().map(String::from).collect::<Vec<_>>());
    let c = build(lines);
    std::fs::create_dir_all(to).expect("書き出し先を作れない");
    for (name, body) in [("minutes.csv", &c.minutes), ("downloads.csv", &c.downloads), ("dhcp.csv", &c.dhcp), ("speedtests.csv", &c.speedtests)] {
        std::fs::write(to.join(name), body).expect("CSV を書けない");
        eprintln!("{} ({} 行)", to.join(name).display(), body.lines().count() - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_rows() {
        let lines = [
            r#"{"ts":"2026-11-30T20:00:01.000+09:00","kind":"ping","label":"gateway","sent":10,"received":9,"avg_ms":0.5}"#,
            r#"{"ts":"2026-11-30T20:00:02.000+09:00","kind":"ping","label":"external","sent":10,"received":10,"avg_ms":4.0}"#,
            r#"{"ts":"2026-11-30T20:00:02.000+09:00","kind":"ping","label":"external","sent":10,"received":10,"avg_ms":6.0}"#,
            r#"{"ts":"2026-11-30T20:00:00.000+09:00","kind":"dns","server":"192.168.1.1","ms":null}"#,
            r#"{"ts":"2026-11-30T20:00:00.000+09:00","kind":"dns","server":"8.8.8.8","ms":5.0}"#,
            r#"{"ts":"2026-11-30T20:15:30.000+09:00","kind":"download","mbps":700.123,"bytes":1}"#,
        ];
        let c = build(lines.iter().map(|s| s.to_string()));
        assert!(c.minutes.contains("2026-11-30 20:00,0.50,10.0,5.00,0.0,,1,5.00,0,,,,\n"), "{}", c.minutes);
        let w = build(
            [
                r#"{"ts":"2026-12-02T17:33:26.000+09:00","kind":"ping","label":"gateway","sent":10,"received":10,"avg_ms":1.0}"#,
                r#"{"ts":"2026-12-02T17:33:32.000+09:00","kind":"link","wifi":{"ssid":"ExampleAP-5G","freq_mhz":2457.0,"signal_dbm":-59,"rx_mbps":86.0,"tx_mbps":73.1}}"#,
            ]
            .iter()
            .map(|s| s.to_string()),
        );
        assert!(w.minutes.contains(",-59,ExampleAP-5G,2.4,86.00\n"), "{}", w.minutes);
        assert!(c.downloads.contains("2026-11-30 20:15,700.12,"));
        let t = build(
            [r#"{"ts":"2026-12-03T03:10:20.000+09:00","kind":"speedtest","download_mbps":650.5,"upload_mbps":420.25,"ping_ms":4.1,"jitter_ms":0.3,"down_loaded_ms":12.0,"up_loaded_ms":30.0,"packet_loss":0.0,"server":"A, B"}"#]
                .iter()
                .map(|s| s.to_string()),
        );
        assert!(t.speedtests.contains("2026-12-03 03:10,650.50,420.25,4.10,0.30,12.00,30.00,0.00,A  B,\n"), "{}", t.speedtests);
    }
}
