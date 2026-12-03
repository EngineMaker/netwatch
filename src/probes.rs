//! 計測: ping、DNS、リンク速度、ゲートウェイの MAC、ダウンロード速度。

use std::io::Read;
use std::net::{Ipv4Addr, UdpSocket};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PingResult {
    pub sent: u32,
    pub received: u32,
    pub avg_ms: Option<f64>,
    pub max_ms: Option<f64>,
    /// 続けて返事が無かった最長の回数（1 秒おきなら、ほぼ秒数）
    #[serde(default)]
    pub longest_loss: u32,
}

/// システムの ping（cap_net_raw 付き）を使う。1 秒おきに count 回、最長 count+2 秒で打ち切る。
/// 1 分の中で数秒だけ切れるような短い断も取りこぼさないように、ほぼ 1 分間ずっと打つ。
pub fn ping(target: &str, count: u32) -> PingResult {
    let out = Command::new("ping")
        .args(["-n", "-c", &count.to_string(), "-i", "1", "-W", "1", "-w", &(count + 2).to_string(), target])
        .output();
    match out {
        Ok(o) => parse_ping(&String::from_utf8_lossy(&o.stdout), count),
        Err(_) => PingResult { sent: count, received: 0, avg_ms: None, max_ms: None, longest_loss: count },
    }
}

pub fn parse_ping(s: &str, count: u32) -> PingResult {
    let mut r = PingResult { sent: count, received: 0, avg_ms: None, max_ms: None, longest_loss: 0 };
    let mut got = std::collections::BTreeSet::new();
    for line in s.lines() {
        if let Some(seq) = line.split("icmp_seq=").nth(1).filter(|_| line.contains(" bytes from ")) {
            if let Ok(n) = seq.split_whitespace().next().unwrap_or("").parse::<u32>() {
                got.insert(n);
            }
        }
        if line.contains("packets transmitted") {
            let nums: Vec<u32> = line
                .split(',')
                .filter_map(|part| part.split_whitespace().next()?.parse().ok())
                .collect();
            if nums.len() >= 2 {
                r.sent = nums[0];
                r.received = nums[1];
            }
        }
        if let Some(rest) = line.split(" = ").nth(1).filter(|_| line.starts_with("rtt") || line.starts_with("round-trip")) {
            let vals: Vec<f64> = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .split('/')
                .filter_map(|v| v.parse().ok())
                .collect();
            if vals.len() >= 3 {
                r.avg_ms = Some(vals[1]);
                r.max_ms = Some(vals[2]);
            }
        }
    }
    // 返事の無かった連続回数の最長。1 行ずつの返事が出ていない（-q 等）ときは、総数から見積もれないので 0 か全部
    let (mut run, mut best) = (0u32, 0u32);
    for seq in 1..=r.sent {
        if got.contains(&seq) {
            run = 0;
        } else {
            run += 1;
            best = best.max(run);
        }
    }
    r.longest_loss = if got.is_empty() && r.received > 0 { 0 } else { best };
    r
}

fn dns_query(id: u16, name: &str) -> Vec<u8> {
    let mut q = Vec::new();
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}

/// A レコードを 1 回問い合わせ、返事までの時間（ミリ秒）。答えが無ければ None。
pub fn dns_time(server: Ipv4Addr, name: &str) -> Option<f64> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let id: u16 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u16)
        .unwrap_or(0x5a5a);
    let q = dns_query(id, name);
    let t = Instant::now();
    sock.send_to(&q, (server, 53)).ok()?;
    let mut buf = [0u8; 1500];
    loop {
        let (n, _) = sock.recv_from(&mut buf).ok()?;
        if n >= 2 && u16::from_be_bytes([buf[0], buf[1]]) == id {
            return Some(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

pub fn link_speed(iface: &str) -> Option<i64> {
    std::fs::read_to_string(format!("/sys/class/net/{iface}/speed"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// 無線の接続状態（`iw dev IF link` から）。BSSID（AP の MAC）は記録しない。
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct WifiLink {
    pub ssid: Option<String>,
    pub freq_mhz: Option<f64>,
    pub signal_dbm: Option<i64>,
    pub rx_mbps: Option<f64>,
    pub tx_mbps: Option<f64>,
}

pub fn wifi_link(iface: &str) -> Option<WifiLink> {
    if !std::path::Path::new(&format!("/sys/class/net/{iface}/wireless")).exists() {
        return None;
    }
    let out = Command::new("iw").args(["dev", iface, "link"]).output().ok()?;
    Some(parse_iw_link(&String::from_utf8_lossy(&out.stdout)))
}

pub fn parse_iw_link(s: &str) -> WifiLink {
    let mut w = WifiLink::default();
    let num = |v: &str| v.split_whitespace().next().and_then(|x| x.parse::<f64>().ok());
    for l in s.lines() {
        let l = l.trim();
        if let Some(v) = l.strip_prefix("SSID: ") {
            w.ssid = Some(v.to_string());
        } else if let Some(v) = l.strip_prefix("freq: ") {
            w.freq_mhz = num(v);
        } else if let Some(v) = l.strip_prefix("signal: ") {
            w.signal_dbm = num(v).map(|x| x as i64);
        } else if let Some(v) = l.strip_prefix("rx bitrate: ") {
            w.rx_mbps = num(v);
        } else if let Some(v) = l.strip_prefix("tx bitrate: ") {
            w.tx_mbps = num(v);
        }
    }
    w
}

pub fn arp_mac(ip: Ipv4Addr) -> Option<String> {
    let s = std::fs::read_to_string("/proc/net/arp").ok()?;
    parse_arp(&s, ip)
}

pub fn parse_arp(s: &str, ip: Ipv4Addr) -> Option<String> {
    let ip = ip.to_string();
    s.lines()
        .skip(1)
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .find(|f| f.len() >= 4 && f[0] == ip)
        .map(|f| f[3].to_string())
}

/// 既定のゲートウェイとインターフェース（/proc/net/route の最初の既定経路）。
pub fn default_route() -> Option<(String, Ipv4Addr)> {
    let s = std::fs::read_to_string("/proc/net/route").ok()?;
    parse_route(&s)
}

pub fn parse_route(s: &str) -> Option<(String, Ipv4Addr)> {
    for l in s.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() >= 3 && f[1] == "00000000" {
            let g = u32::from_str_radix(f[2], 16).ok()?;
            return Some((f[0].to_string(), Ipv4Addr::from(g.to_le_bytes())));
        }
    }
    None
}

pub fn iface_mac(iface: &str) -> Option<[u8; 6]> {
    let s = std::fs::read_to_string(format!("/sys/class/net/{iface}/address")).ok()?;
    let v: Vec<u8> = s.trim().split(':').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
    v.try_into().ok()
}

/// 外部からダウンロードして速度（Mbps）を測る。
pub fn download_mbps(url: &str) -> Result<(f64, u64), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(90)))
        .user_agent("netwatch/0.1")
        .build()
        .into();
    let t = Instant::now();
    let resp = agent.get(url).call().map_err(|e| e.to_string())?;
    let mut reader = resp.into_body().into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total += n as u64;
    }
    let secs = t.elapsed().as_secs_f64();
    Ok((total as f64 * 8.0 / secs / 1_000_000.0, total))
}

#[cfg(test)]
mod tests {
    #[test]
    fn iw_link_parse() {
        let s = "Connected to aa:bb:cc:dd:ee:ff (on wlp62s0)\n\tSSID: ExampleAP-5G\n\tfreq: 5180.0\n\tRX: 1 bytes\n\tsignal: -67 dBm\n\trx bitrate: 390.0 MBit/s VHT-MCS 8 80MHz\n\ttx bitrate: 866.7 MBit/s\n";
        let w = parse_iw_link(s);
        assert_eq!(w.ssid.as_deref(), Some("ExampleAP-5G"));
        assert_eq!(w.freq_mhz, Some(5180.0));
        assert_eq!(w.signal_dbm, Some(-67));
        assert_eq!(w.rx_mbps, Some(390.0));
        assert_eq!(w.tx_mbps, Some(866.7));
        assert_eq!(parse_iw_link("Not connected.\n"), WifiLink::default());
    }

    use super::*;

    #[test]
    fn parse_ping_ok() {
        let s = "--- 1.1.1.1 ping statistics ---\n5 packets transmitted, 4 received, 20% packet loss, time 805ms\nrtt min/avg/max/mdev = 3.1/4.25/9.9/1.2 ms\n";
        let r = parse_ping(s, 5);
        assert_eq!(r.sent, 5);
        assert_eq!(r.received, 4);
        assert_eq!(r.avg_ms, Some(4.25));
        assert_eq!(r.max_ms, Some(9.9));
    }

    #[test]
    fn parse_ping_longest_loss() {
        let s = "64 bytes from 192.168.1.1: icmp_seq=1 ttl=64 time=0.4 ms\n64 bytes from 192.168.1.1: icmp_seq=2 ttl=64 time=0.4 ms\n64 bytes from 192.168.1.1: icmp_seq=7 ttl=64 time=0.5 ms\n64 bytes from 192.168.1.1: icmp_seq=9 ttl=64 time=0.5 ms\n\n--- 192.168.1.1 ping statistics ---\n10 packets transmitted, 4 received, 60% packet loss, time 9010ms\nrtt min/avg/max/mdev = 0.4/0.45/0.5/0.05 ms\n";
        let r = parse_ping(s, 10);
        assert_eq!((r.sent, r.received), (10, 4));
        assert_eq!(r.longest_loss, 4); // 3〜6 が抜け
    }

    #[test]
    fn parse_ping_all_lost() {
        let s = "5 packets transmitted, 0 received, 100% packet loss, time 4000ms\n";
        let r = parse_ping(s, 5);
        assert_eq!(r.received, 0);
        assert_eq!(r.avg_ms, None);
    }

    #[test]
    fn parse_route_default() {
        let s = "Iface\tDestination\tGateway \tFlags\nenp3s0\t00000000\t0101A8C0\t0003\nenp3s0\t0001A8C0\t00000000\t0001\n";
        assert_eq!(parse_route(s), Some(("enp3s0".into(), Ipv4Addr::new(192, 168, 1, 1))));
    }

    #[test]
    fn parse_arp_line() {
        let s = "IP address       HW type     Flags       HW address            Mask     Device\n192.168.1.1      0x1         0x2         02:00:00:00:00:01     *        enp3s0\n";
        assert_eq!(parse_arp(s, Ipv4Addr::new(192, 168, 1, 1)), Some("02:00:00:00:00:01".into()));
        assert_eq!(parse_arp(s, Ipv4Addr::new(192, 168, 1, 2)), None);
    }

    #[test]
    fn dns_query_shape() {
        let q = dns_query(0x1234, "example.com");
        assert_eq!(&q[..2], &[0x12, 0x34]);
        assert_eq!(q.len(), 12 + 13 + 4);
    }
}
