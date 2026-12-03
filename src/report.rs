//! 記録の集計。時間帯ごとの応答・落ちた率、DHCP で答えたサーバー一覧など。

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub fn percentile(v: &mut [f64], p: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let idx = ((v.len() - 1) as f64 * p).round() as usize;
    Some(v[idx])
}

#[derive(Default)]
struct Hour {
    gw_sent: u64,
    gw_recv: u64,
    gw_ms: Vec<f64>,
    ext_sent: u64,
    ext_recv: u64,
    ext_ms: Vec<f64>,
    dns_gw: Vec<f64>,
    dns_gw_fail: u64,
    dl: Vec<f64>,
    dl_fail: u64,
}

#[derive(Default)]
pub struct Summary {
    hours: BTreeMap<String, Hour>,
    /// (送り元, サーバーID, ルーター) → (種類 → 件数)
    dhcp: BTreeMap<(String, String, String), BTreeMap<String, u64>>,
    probes: u64,
    probes_answered: u64,
    gw_macs: BTreeMap<String, u64>,
    speeds: BTreeMap<String, u64>,
    first: Option<String>,
    last: Option<String>,
    lines: u64,
}

fn s(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(x) => x.clone(),
        other => other.to_string(),
    }
}

impl Summary {
    pub fn add(&mut self, v: &Value) {
        let Some(ts) = v["ts"].as_str() else { return };
        self.lines += 1;
        if self.first.is_none() {
            self.first = Some(ts.to_string());
        }
        self.last = Some(ts.to_string());
        let hour = ts.get(..13).unwrap_or(ts).replace('T', " ") + "時";
        let h = self.hours.entry(hour).or_default();
        match v["kind"].as_str().unwrap_or("") {
            "ping" => {
                let sent = v["sent"].as_u64().unwrap_or(0);
                let recv = v["received"].as_u64().unwrap_or(0);
                let ms = v["avg_ms"].as_f64();
                if v["label"] == "gateway" {
                    h.gw_sent += sent;
                    h.gw_recv += recv;
                    h.gw_ms.extend(ms);
                } else {
                    h.ext_sent += sent;
                    h.ext_recv += recv;
                    h.ext_ms.extend(ms);
                }
            }
            "dns" => {
                if !crate::export::dns_is_public(&v) {
                    match v["ms"].as_f64() {
                        Some(ms) => h.dns_gw.push(ms),
                        None => h.dns_gw_fail += 1,
                    }
                }
            }
            "download" => match v["mbps"].as_f64() {
                Some(m) => h.dl.push(m),
                None => h.dl_fail += 1,
            },
            "link" => {
                *self.gw_macs.entry(s(&v["gateway_mac"])).or_default() += 1;
                *self.speeds.entry(s(&v["speed_mbps"])).or_default() += 1;
            }
            "dhcp_probe" => self.probes += 1,
            "dhcp" => {
                let key = (s(&v["from"]), s(&v["server_id"]), s(&v["router"]));
                let kind = format!("{}/{}", s(&v["via"]), s(&v["msg_type"]));
                *self.dhcp.entry(key).or_default().entry(kind).or_default() += 1;
            }
            _ => {}
        }
    }

    pub fn finish_probe_count(&mut self, answered_xids: usize) {
        self.probes_answered = answered_xids as u64;
    }

    pub fn render(&self) -> String {
        let mut o = String::new();
        let pct = |sent: u64, recv: u64| {
            if sent == 0 { "-".to_string() } else { format!("{:.1}%", (sent - recv) as f64 * 100.0 / sent as f64) }
        };
        let f = |x: Option<f64>| x.map(|v| format!("{v:.1}")).unwrap_or("-".into());
        o += &format!(
            "期間: {} 〜 {}（{} 行）\n\n",
            self.first.as_deref().unwrap_or("-"),
            self.last.as_deref().unwrap_or("-"),
            self.lines
        );

        o += "## DHCP で答えたサーバー\n";
        o += &format!("問い合わせ {} 回、うち返事があった回 {} 回\n", self.probes, self.probes_answered);
        if self.dhcp.is_empty() {
            o += "（返事は記録されていない）\n";
        }
        let servers: std::collections::BTreeSet<&String> = self.dhcp.keys().map(|k| &k.1).collect();
        for ((from, sid, router), kinds) in &self.dhcp {
            let ks: Vec<String> = kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
            o += &format!("- 送り元 {from} / サーバーID {sid} / ルーター {router}: {}\n", ks.join(", "));
        }
        if servers.len() > 1 {
            o += "⚠ 複数の DHCP サーバーが答えている（野良 DHCP の疑い）\n";
        }

        o += "\n## このマシンのリンク速度とゲートウェイの MAC\n";
        for (k, n) in &self.speeds {
            o += &format!("- リンク {k} Mbps: {n} 回\n");
        }
        for (k, n) in &self.gw_macs {
            o += &format!("- ゲートウェイ MAC {k}: {n} 回\n");
        }
        if self.gw_macs.len() > 1 {
            o += "⚠ ゲートウェイの MAC が途中で変わっている\n";
        }

        o += "\n## 時間帯ごと（ms は ping の平均の中央値／95%点）\n";
        o += "| 時間 | GW 落ち | GW ms 中央/95% | 外部 落ち | 外部 ms 中央/95% | DNS(GW) ms 中央 / 失敗 | DL Mbps 中央 / 失敗 |\n|---|---|---|---|---|---|---|\n";
        for (hour, h) in &self.hours {
            let (mut g, mut e, mut d, mut dl) = (h.gw_ms.clone(), h.ext_ms.clone(), h.dns_gw.clone(), h.dl.clone());
            o += &format!(
                "| {hour} | {} | {}/{} | {} | {}/{} | {} / {} | {} / {} |\n",
                pct(h.gw_sent, h.gw_recv),
                f(percentile(&mut g, 0.5)),
                f(percentile(&mut g, 0.95)),
                pct(h.ext_sent, h.ext_recv),
                f(percentile(&mut e, 0.5)),
                f(percentile(&mut e, 0.95)),
                f(percentile(&mut d, 0.5)),
                h.dns_gw_fail,
                f(percentile(&mut dl, 0.5)),
                h.dl_fail,
            );
        }
        o
    }
}

pub fn summarize(lines: impl Iterator<Item = String>) -> Summary {
    let mut sm = Summary::default();
    let mut answered = std::collections::HashSet::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v["kind"] == "dhcp" && v["via"] == "probe" {
            answered.insert(v["xid"].as_u64().unwrap_or(0));
        }
        sm.add(&v);
    }
    sm.finish_probe_count(answered.len());
    sm
}

pub fn print(dir: &Path) {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect())
        .unwrap_or_default();
    files.sort();
    let lines = files
        .into_iter()
        .flat_map(|p| std::fs::read_to_string(p).unwrap_or_default().lines().map(String::from).collect::<Vec<_>>());
    print!("{}", summarize(lines).render());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_basic() {
        let mut v = vec![5.0, 1.0, 3.0, 2.0, 4.0];
        assert_eq!(percentile(&mut v, 0.5), Some(3.0));
        assert_eq!(percentile(&mut v, 0.95), Some(5.0));
        assert_eq!(percentile(&mut [], 0.5), None);
    }

    #[test]
    fn summary_flags_rogue_dhcp_and_loss() {
        let lines = [
            r#"{"ts":"2026-11-30T20:00:00.000+09:00","kind":"ping","label":"gateway","sent":10,"received":9,"avg_ms":0.5}"#,
            r#"{"ts":"2026-11-30T20:00:00.000+09:00","kind":"dhcp_probe","xid":1}"#,
            r#"{"ts":"2026-11-30T20:00:01.000+09:00","kind":"dhcp","via":"probe","xid":1,"msg_type":"OFFER","from":"192.168.1.1","server_id":"192.168.1.1","router":"192.168.1.1"}"#,
            r#"{"ts":"2026-11-30T20:00:01.000+09:00","kind":"dhcp","via":"probe","xid":1,"msg_type":"OFFER","from":"192.168.0.1","server_id":"192.168.0.1","router":"192.168.0.1"}"#,
            r#"{"ts":"2026-11-30T21:00:00.000+09:00","kind":"download","mbps":null,"error":"timeout"}"#,
        ];
        let out = summarize(lines.iter().map(|s| s.to_string())).render();
        assert!(out.contains("問い合わせ 1 回、うち返事があった回 1 回"));
        assert!(out.contains("野良 DHCP の疑い"));
        assert!(out.contains("| 2026-11-30 20時 | 10.0% |"));
        assert!(out.contains("| 2026-11-30 21時 |"));
    }
}
