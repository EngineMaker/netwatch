//! DHCP の DISCOVER を組み立て、サーバーからの返事（OFFER/ACK/NAK）を読む。
//! リースは取らない（REQUEST は送らない）。

use std::net::Ipv4Addr;

const MAGIC: [u8; 4] = [99, 130, 83, 99];

pub fn build_discover(xid: u32, mac: [u8; 6]) -> Vec<u8> {
    let mut p = vec![0u8; 236];
    p[0] = 1; // BOOTREQUEST
    p[1] = 1; // Ethernet
    p[2] = 6; // MAC の長さ
    p[4..8].copy_from_slice(&xid.to_be_bytes());
    p[10] = 0x80; // ブロードキャストで返してもらう
    p[28..34].copy_from_slice(&mac);
    p.extend_from_slice(&MAGIC);
    p.extend_from_slice(&[53, 1, 1]); // DHCPDISCOVER
    p.extend_from_slice(&[55, 5, 1, 3, 6, 51, 54]); // 欲しい項目
    p.push(255);
    while p.len() < 300 {
        p.push(0);
    }
    p
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Reply {
    pub xid: u32,
    pub msg_type: String,
    pub yiaddr: Ipv4Addr,
    pub chaddr: String,
    pub server_id: Option<Ipv4Addr>,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub lease_secs: Option<u32>,
}

fn ip_at(b: &[u8]) -> Ipv4Addr {
    Ipv4Addr::new(b[0], b[1], b[2], b[3])
}

pub fn parse_reply(p: &[u8]) -> Option<Reply> {
    if p.len() < 240 || p[0] != 2 || p[236..240] != MAGIC {
        return None;
    }
    let xid = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
    let yiaddr = ip_at(&p[16..20]);
    let chaddr = p[28..34]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":");
    let mut r = Reply {
        xid,
        msg_type: String::new(),
        yiaddr,
        chaddr,
        server_id: None,
        router: None,
        dns: vec![],
        lease_secs: None,
    };
    let mut i = 240;
    while i < p.len() {
        let code = p[i];
        if code == 255 {
            break;
        }
        if code == 0 {
            i += 1;
            continue;
        }
        if i + 1 >= p.len() {
            break;
        }
        let len = p[i + 1] as usize;
        let start = i + 2;
        let end = start + len;
        if end > p.len() {
            break;
        }
        let v = &p[start..end];
        match code {
            53 if len == 1 => {
                r.msg_type = match v[0] {
                    2 => "OFFER",
                    5 => "ACK",
                    6 => "NAK",
                    _ => "OTHER",
                }
                .to_string()
            }
            54 if len == 4 => r.server_id = Some(ip_at(v)),
            3 if len >= 4 => r.router = Some(ip_at(v)),
            6 => r.dns = v.chunks_exact(4).map(ip_at).collect(),
            51 if len == 4 => r.lease_secs = Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]])),
            _ => {}
        }
        i = end;
    }
    if r.msg_type.is_empty() {
        return None;
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_has_magic_and_type() {
        let p = build_discover(0x12345678, [1, 2, 3, 4, 5, 6]);
        assert_eq!(p.len(), 300);
        assert_eq!(&p[236..240], &MAGIC);
        assert_eq!(&p[240..243], &[53, 1, 1]);
        assert_eq!(&p[4..8], &[0x12, 0x34, 0x56, 0x78]);
        assert_eq!(&p[28..34], &[1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn parse_offer() {
        let mut p = build_discover(7, [0xaa; 6]);
        p[0] = 2;
        p[16..20].copy_from_slice(&[192, 168, 1, 50]);
        p.truncate(240);
        p.extend_from_slice(&[53, 1, 2]);
        p.extend_from_slice(&[54, 4, 192, 168, 213, 1]);
        p.extend_from_slice(&[3, 4, 192, 168, 213, 1]);
        p.extend_from_slice(&[6, 8, 8, 8, 8, 8, 1, 1, 1, 1]);
        p.extend_from_slice(&[51, 4, 0, 0, 0x0e, 0x10]);
        p.push(255);
        let r = parse_reply(&p).unwrap();
        assert_eq!(r.xid, 7);
        assert_eq!(r.msg_type, "OFFER");
        assert_eq!(r.yiaddr, Ipv4Addr::new(192, 168, 1, 50));
        assert_eq!(r.server_id, Some(Ipv4Addr::new(192, 168, 213, 1)));
        assert_eq!(r.router, Some(Ipv4Addr::new(192, 168, 213, 1)));
        assert_eq!(r.dns.len(), 2);
        assert_eq!(r.lease_secs, Some(3600));
        assert_eq!(r.chaddr, "aa:aa:aa:aa:aa:aa");
    }

    #[test]
    fn ignores_requests_and_garbage() {
        let p = build_discover(1, [0; 6]);
        assert!(parse_reply(&p).is_none());
        assert!(parse_reply(&[2, 0, 0]).is_none());
    }
}
