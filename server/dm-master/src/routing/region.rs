use std::net::Ipv4Addr;

// ip2region IPv4 XDB v3, 4-byte little-endian pointers. The header indexes a
// sorted, contiguous array of (first IP, last IP, length, data offset) records.
const XDB: &[u8] = include_bytes!("../../ip2region_v4.xdb");
const RECORD: usize = 14;

fn word(at: usize) -> usize {
    u32::from_le_bytes(XDB[at..at + 4].try_into().unwrap()) as usize
}

pub(super) struct Region {
    pub province: &'static str,
    pub carrier: &'static str,
    pub outside: bool,
}

impl Region {
    pub fn lookup(ip: Ipv4Addr) -> Option<Self> {
        if ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified() {
            return None;
        }
        let ip = u32::from(ip) as usize;
        let mut low = word(8);
        let mut high = word(12) + RECORD;
        while low < high {
            let at = low + ((high - low) / RECORD / 2) * RECORD;
            if ip < word(at) {
                high = at;
            } else if ip > word(at + 4) {
                low = at + RECORD;
            } else {
                let len = u16::from_le_bytes([XDB[at + 8], XDB[at + 9]]) as usize;
                let start = word(at + 10);
                return Self::parse(std::str::from_utf8(XDB.get(start..start + len)?).ok()?);
            }
        }
        None
    }

    fn parse(row: &'static str) -> Option<Self> {
        let mut parts = row.split('|').map(|s| if s == "0" { "" } else { s.trim() });
        let country = parts.next()?;
        let province = parts.next()?;
        let _city = parts.next()?;
        let carrier = parts.next()?.trim_start_matches("中国");
        let code = parts.next()?;
        if country == "Reserved" || code.is_empty() {
            return None;
        }
        Some(Self {
            province,
            carrier: if carrier.is_empty() {
                "未知"
            } else {
                carrier
            },
            outside: code != "CN" || matches!(province, "香港" | "澳门" | "台湾"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_ipv4_index() {
        assert_eq!(&XDB[..2], &[3, 0]);
        assert_eq!(&XDB[16..20], &[4, 0, 4, 0]);
        assert_eq!(word(12) + RECORD, XDB.len());
        assert_eq!((word(12) - word(8)) % RECORD, 0);
        let gd = Region::lookup(Ipv4Addr::new(202, 96, 128, 86)).unwrap();
        assert_eq!((gd.province, gd.carrier), ("广东省", "电信"));
        assert!(!gd.outside);
        assert!(Region::lookup(Ipv4Addr::new(8, 8, 8, 8)).unwrap().outside);
        assert!(Region::lookup(Ipv4Addr::LOCALHOST).is_none());
        assert!(Region::parse("中国|香港|0|0|CN").unwrap().outside);
        assert_eq!(
            Region::parse("中国|广西|0|中国联通|CN").unwrap().carrier,
            "联通"
        );
    }
}
