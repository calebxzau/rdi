mod region;

use anyhow::{Context, Result, ensure};
use axum::http::{Uri, uri::Authority};
use dm_config::{Acceleration, GatewayNode};
use region::Region;
use serde::Serialize;
use std::net::Ipv4Addr;

#[derive(Default)]
pub struct Routing {
    direct: Option<Uri>,
    acceleration: Option<Acceleration>,
    peak_hours: Vec<u8>,
    nodes: Vec<GatewayNode>,
}

#[derive(Serialize)]
pub(crate) struct Entry<'a> {
    master: Master,
    gateway: Gateway<'a>,
}

#[derive(Serialize)]
struct Master {
    url: Option<String>,
    accelerated: bool,
}

#[derive(Serialize)]
struct Gateway<'a> {
    id: u32,
    name: &'a str,
    addr: String,
}

fn origin(value: &str) -> Result<Uri> {
    let uri: Uri = value.parse().context("invalid public DM URL")?;
    ensure!(
        uri.scheme_str() == Some("https")
            && uri.host().is_some()
            && !value.contains('@')
            && uri.path() == "/"
            && uri.query().is_none()
            && !value.contains('#'),
        "expected a public HTTPS origin"
    );
    Ok(uri)
}

fn matches(node: &GatewayNode, region: &Region, peak: bool) -> bool {
    if !node.enabled || node.peak_hour_only && !peak {
        return false;
    }
    if node.match_outside_china && region.outside {
        return true;
    }
    (!node.carriers.is_empty() || !node.provinces.is_empty())
        && (node.carriers.is_empty()
            || node
                .carriers
                .iter()
                .any(|c| c.trim().trim_start_matches("中国") == region.carrier))
        && (node.provinces.is_empty()
            || node
                .provinces
                .iter()
                .any(|p| region.province.contains(p.trim())))
}

impl Routing {
    pub fn new(
        public: Option<String>,
        acceleration: Option<Acceleration>,
        peak_hours: Vec<u8>,
        nodes: Vec<GatewayNode>,
    ) -> Result<Self> {
        let direct = public.as_deref().map(origin).transpose()?;
        if let Some(acc) = &acceleration {
            origin(&acc.url)?;
            ensure!(
                acc.excluded_carriers.iter().all(|c| !c.trim().is_empty()),
                "empty excluded carrier"
            );
        }
        ensure!(
            direct.is_some() || acceleration.is_none() && nodes.is_empty(),
            "master.public_url required for routing"
        );
        for node in &nodes {
            let addr: Authority = node.addr.parse().context("invalid gateway address")?;
            ensure!(
                !addr.host().is_empty()
                    && !node.addr.contains('@')
                    && addr.port_u16().is_some_and(|p| p > 0),
                "gateway node {} needs host:port",
                node.id
            );
        }
        Ok(Self {
            direct,
            acceleration,
            peak_hours,
            nodes,
        })
    }

    pub(crate) fn select(
        &self,
        ip: Option<Ipv4Addr>,
        host: Option<&Authority>,
        now: i64,
        public_host: Option<&str>,
        port: u16,
    ) -> Entry<'_> {
        // Only classify direct traffic. FRP peers and client-supplied forwarding headers
        // are not reliable sources of the player's address.
        let direct = self.direct.as_ref().and_then(Uri::authority);
        let region = ip
            .filter(|_| direct.is_some() && direct == host)
            .and_then(Region::lookup);
        let hour = (now.div_euclid(3600) + 8).rem_euclid(24) as u8;
        let peak = self.peak_hours.contains(&hour);
        let selected = self.acceleration.as_ref().filter(|acc| {
            acc.enabled
                && (!acc.peak_hour_only || peak)
                && region.as_ref().is_some_and(|r| {
                    r.carrier != "未知"
                        && !acc
                            .excluded_carriers
                            .iter()
                            .any(|c| c.trim().trim_start_matches("中国") == r.carrier)
                })
        });
        let node = region
            .as_ref()
            .and_then(|r| self.nodes.iter().find(|node| matches(node, r, peak)));
        let gateway = match node {
            Some(n) => Gateway {
                id: n.id,
                name: &n.name,
                addr: n.addr.clone(),
            },
            None => {
                let name = public_host.unwrap_or("localhost");
                let addr = if name.contains(':') && !name.starts_with('[') {
                    format!("[{name}]:{port}")
                } else {
                    format!("{name}:{port}")
                };
                Gateway {
                    id: 0,
                    name: "直连",
                    addr,
                }
            }
        };
        Entry {
            master: Master {
                url: selected.map(|a| a.url.clone()).or_else(|| {
                    self.direct
                        .as_ref()
                        .map(|u| u.to_string().trim_end_matches('/').to_owned())
                }),
                accelerated: selected.is_some(),
            },
            gateway,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn routing() -> Routing {
        Routing::new(
            Some("https://rdi.calebxzhou.cn:15566".into()),
            Some(Acceleration {
                url: "https://rdidmbk.calebxzhou.cn".into(),
                enabled: true,
                peak_hour_only: true,
                excluded_carriers: vec!["电信".into()],
            }),
            (18..24).collect(),
            vec![GatewayNode {
                id: 1,
                name: "联通移动加速".into(),
                addr: "frp-leg.com:32847".into(),
                enabled: true,
                carriers: vec!["联通".into(), "移动".into()],
                provinces: vec![],
                peak_hour_only: true,
                match_outside_china: false,
            }],
        )
        .unwrap()
    }
    fn choose(r: &Routing, ip: &str, hour: i64) -> (bool, u32) {
        let e = r.select(
            Some(ip.parse().unwrap()),
            r.direct.as_ref().unwrap().authority(),
            (hour - 8) * 3600,
            Some("direct"),
            15567,
        );
        (e.master.accelerated, e.gateway.id)
    }
    #[test]
    fn beijing_peak_and_independent_routes() {
        let mut r = routing();
        for hour in [0, 17, 18, 23] {
            let peak = hour >= 18;
            for ip in ["202.96.0.1", "221.179.38.7"] {
                assert_eq!(choose(&r, ip, hour), (peak, peak as u32));
            }
            assert_eq!(choose(&r, "202.96.128.86", hour), (false, 0));
            assert_eq!(choose(&r, "223.5.5.5", hour), (peak, 0));
            assert_eq!(choose(&r, "127.0.0.1", hour), (false, 0));
        }
        r.nodes[0].peak_hour_only = false;
        assert_eq!(choose(&r, "221.179.38.7", 12), (false, 1));
        r.nodes[0].provinces.push("北京".into());
        assert_eq!(choose(&r, "221.179.38.7", 19), (true, 0));
        assert_eq!(choose(&r, "202.96.0.1", 19), (true, 1));
        let frp = r.select(
            Some("202.96.0.1".parse().unwrap()),
            Some(&"rdidmbk.calebxzhou.cn".parse().unwrap()),
            12 * 3600,
            None,
            1,
        );
        assert!(!frp.master.accelerated);
        assert_eq!(frp.gateway.id, 0);
    }
    #[test]
    fn ordered_rules_and_international_fallback() {
        let mut r = routing();
        r.nodes.insert(
            0,
            GatewayNode {
                id: 2,
                name: "广东".into(),
                addr: "test:123".into(),
                enabled: true,
                carriers: vec![],
                provinces: vec!["广东".into()],
                peak_hour_only: false,
                match_outside_china: true,
            },
        );
        assert_eq!(choose(&r, "221.179.38.7", 20), (true, 2));
        assert_eq!(choose(&r, "8.8.8.8", 12), (false, 2));
        r.nodes[0].enabled = false;
        assert_eq!(choose(&r, "221.179.38.7", 20), (true, 1));
    }
}
