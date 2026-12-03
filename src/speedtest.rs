//! Speedtest（Ookla 公式 CLI）で測って記録する。systemd のタイマーから数時間おきに呼ぶ。
//!
//!   netwatch speedtest [--out DIR] [--bin PATH] [--server ID]
//!
//! 結果のうち、速度・遅延・サーバー名だけを残す。IP・MAC・結果 URL は記録しない。
//! 利用規約への同意は、使う人が一度 `speedtest` を手で実行して済ませておく（ここでは同意しない）。

use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// CLI の JSON から記録する値だけを取り出す。
pub fn pick(v: &Value) -> Value {
    let mbps = |k: &str| v[k]["bandwidth"].as_f64().map(|b| (b * 8.0 / 1e6 * 100.0).round() / 100.0);
    let server = match (v["server"]["name"].as_str(), v["server"]["location"].as_str()) {
        (Some(n), Some(l)) => format!("{n}（{l}）"),
        (Some(n), None) => n.to_string(),
        _ => String::new(),
    };
    json!({
        "kind": "speedtest",
        "download_mbps": mbps("download"),
        "upload_mbps": mbps("upload"),
        "ping_ms": v["ping"]["latency"].as_f64(),
        "jitter_ms": v["ping"]["jitter"].as_f64(),
        "down_loaded_ms": v["download"]["latency"]["iqm"].as_f64(),
        "up_loaded_ms": v["upload"]["latency"]["iqm"].as_f64(),
        "packet_loss": v["packetLoss"].as_f64(),
        "server": server,
    })
}

pub fn measure(bin: &str, server: Option<&str>) -> Value {
    let mut cmd = Command::new(bin);
    cmd.args(["-f", "json", "-p", "no"]);
    if let Some(s) = server {
        cmd.args(["-s", s]);
    }
    let child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return json!({"kind": "speedtest", "error": format!("speedtest を起動できない: {e}")}),
    };
    // 3 分で打ち切る
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t0.elapsed() > Duration::from_secs(180) => {
                let _ = child.kill();
                let _ = child.wait();
                return json!({"kind": "speedtest", "error": "3 分たっても終わらない"});
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(500)),
            Err(e) => return json!({"kind": "speedtest", "error": e.to_string()}),
        }
    }
    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => return json!({"kind": "speedtest", "error": e.to_string()}),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    // 結果の行（type=result）を探す。ログの行が混ざることがある。
    for line in text.lines().rev() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if v["type"] == "result" {
                return pick(&v);
            }
        }
    }
    let err: String = String::from_utf8_lossy(&out.stderr).lines().chain(text.lines()).last().unwrap_or("結果が無い").chars().take(200).collect();
    // エラー文に IP などが混ざらないよう、数字とドットの並びは伏せる
    let err = err.split_whitespace().map(|w| if w.chars().filter(|c| *c == '.').count() >= 3 { "<伏せ字>" } else { w }).collect::<Vec<_>>().join(" ");
    json!({"kind": "speedtest", "error": err})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_fields() {
        let v: Value = serde_json::from_str(r#"{"type":"result","ping":{"jitter":0.5,"latency":4.2},"download":{"bandwidth":87500000,"latency":{"iqm":12.5}},"upload":{"bandwidth":12500000,"latency":{"iqm":30.1}},"packetLoss":0,"interface":{"externalIp":"203.0.113.9","macAddr":"AA:BB:CC:DD:EE:FF"},"server":{"name":"IPA CyberLab","location":"Tokyo","ip":"198.51.100.1"},"result":{"url":"https://example/x"}}"#).unwrap();
        let p = pick(&v);
        assert_eq!(p["download_mbps"], 700.0);
        assert_eq!(p["upload_mbps"], 100.0);
        assert_eq!(p["down_loaded_ms"], 12.5);
        assert_eq!(p["server"], "IPA CyberLab（Tokyo）");
        let s = p.to_string();
        assert!(!s.contains("203.0.113.9") && !s.contains("AA:BB") && !s.contains("198.51") && !s.contains("example"));
    }
}
