use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::hash::{hex_encode, md5_bytes};

/// Classification of a Jellyfin server URL for failover ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NetworkClass {
    Loopback,
    Lan,
    Wan,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverResolution<T> {
    pub server: Option<T>,
    pub active_url: Option<String>,
    pub candidate_urls: Vec<String>,
    pub is_offline_fallback: bool,
    pub offline_server_id: Option<String>,
}

/// Normalizes a Jellyfin server URL by trimming whitespace, lowercasing the
/// `http`/`https` scheme, and stripping trailing slashes.
pub fn normalize_server_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let without_trailing = trimmed.trim_end_matches('/');
    if let Some((scheme, rest)) = without_trailing.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if lower == "http" || lower == "https" {
            return format!("{lower}://{rest}");
        }
    }
    without_trailing.to_string()
}

/// Normalizes and deduplicates URLs while preserving first-seen order.
pub fn dedupe_server_urls<S: AsRef<str>>(urls: &[S]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(urls.len());
    for raw in urls {
        let normalized = normalize_server_url(raw.as_ref());
        if !normalized.is_empty() && seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    out
}

/// Produces an ordered, deduplicated list of candidate server URLs
/// (primary -> fallback -> extras).
pub fn select_server_failover_urls(
    primary_url: Option<&str>,
    fallback_url: Option<&str>,
    extra_urls: &[String],
) -> Vec<String> {
    let mut raw: Vec<&str> = Vec::with_capacity(2 + extra_urls.len());
    if let Some(p) = primary_url {
        raw.push(p);
    }
    if let Some(f) = fallback_url {
        raw.push(f);
    }
    for extra in extra_urls {
        raw.push(extra.as_str());
    }
    dedupe_server_urls(&raw)
}

fn extract_host(raw_url: &str) -> Option<String> {
    let normalized = normalize_server_url(raw_url);
    let (scheme, rest) = normalized.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }

    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }

    // Strip optional userinfo ("user:pass@host:port")
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hp)| hp);

    if let Some(stripped) = host_port.strip_prefix('[') {
        let (ipv6, _) = stripped.split_once(']')?;
        if ipv6.is_empty() {
            return None;
        }
        return Some(ipv6.to_ascii_lowercase());
    }

    let host = host_port.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

fn is_lan_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

fn is_lan_ipv6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    // Unique local address (fc00::/7) or link-local (fe80::/10)
    (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
}

/// Classifies a server URL as loopback, LAN/local, WAN, or unknown.
pub fn classify_server_url(raw_url: &str) -> NetworkClass {
    let Some(host) = extract_host(raw_url) else {
        return NetworkClass::Unknown;
    };

    if host == "localhost" || host.ends_with(".localhost") {
        return NetworkClass::Loopback;
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) if v4.is_loopback() => NetworkClass::Loopback,
            IpAddr::V6(v6) if v6.is_loopback() => NetworkClass::Loopback,
            IpAddr::V4(v4) if is_lan_ipv4(v4) => NetworkClass::Lan,
            IpAddr::V6(v6) if is_lan_ipv6(v6) => NetworkClass::Lan,
            _ => NetworkClass::Wan,
        };
    }

    if host.ends_with(".local")
        || host.ends_with(".lan")
        || host.ends_with(".home.arpa")
        || !host.contains('.')
    {
        return NetworkClass::Lan;
    }

    NetworkClass::Wan
}

/// Deduplicates, normalizes, and orders candidate server URLs stably by
/// network locality: `Loopback` -> `Lan` -> `Wan` -> `Unknown`.
pub fn order_failover_urls<S: AsRef<str>>(urls: &[S]) -> Vec<String> {
    let mut deduped = dedupe_server_urls(urls);
    deduped.sort_by_key(|url| classify_server_url(url));
    deduped
}

/// Generates a deterministic RFC 4122 UUIDv3 offline placeholder ID matching
/// `@jellyx/core`'s `createDeterministicOfflineServerId`.
pub fn create_deterministic_offline_server_id(primary_url: &str) -> String {
    let normalized = normalize_server_url(primary_url);
    let seed = format!("jellyx-seed:{normalized}");
    let mut digest = md5_bytes(seed.as_bytes());
    digest[6] = (digest[6] & 0x0f) | 0x30; // version 3
    digest[8] = (digest[8] & 0x3f) | 0x80; // RFC 4122 variant

    let hex = hex_encode(&digest);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Probes normalized failover candidate URLs in order, returning an offline
/// placeholder ID when every candidate fails.
pub fn resolve_failover_server<T, E, F>(
    raw_urls: &[String],
    mut probe: F,
) -> FailoverResolution<T>
where
    F: FnMut(&str) -> Result<T, E>,
{
    let candidate_urls = dedupe_server_urls(raw_urls);
    if candidate_urls.is_empty() {
        return FailoverResolution {
            server: None,
            active_url: None,
            candidate_urls,
            is_offline_fallback: false,
            offline_server_id: None,
        };
    }

    for url in &candidate_urls {
        if let Ok(server) = probe(url) {
            return FailoverResolution {
                server: Some(server),
                active_url: Some(url.clone()),
                candidate_urls,
                is_offline_fallback: false,
                offline_server_id: None,
            };
        }
    }

    let primary = candidate_urls[0].clone();
    let offline_id = create_deterministic_offline_server_id(&primary);
    FailoverResolution {
        server: None,
        active_url: Some(primary),
        candidate_urls,
        is_offline_fallback: true,
        offline_server_id: Some(offline_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_dedupes_urls() {
        assert_eq!(
            normalize_server_url("  HTTP://192.168.1.5:8096///  "),
            "http://192.168.1.5:8096"
        );
        assert_eq!(normalize_server_url("   "), "");

        let deduped = dedupe_server_urls(&[
            "HTTPS://media.example.com/",
            "https://media.example.com",
            "http://192.168.1.10:8096/",
            "",
        ]);
        assert_eq!(
            deduped,
            vec!["https://media.example.com", "http://192.168.1.10:8096"]
        );
    }

    #[test]
    fn classifies_loopback_lan_wan_and_unknown() {
        assert_eq!(
            classify_server_url("http://localhost:8096"),
            NetworkClass::Loopback
        );
        assert_eq!(
            classify_server_url("http://127.0.0.1:8096"),
            NetworkClass::Loopback
        );
        assert_eq!(
            classify_server_url("http://[::1]:8096"),
            NetworkClass::Loopback
        );
        assert_eq!(
            classify_server_url("http://192.168.1.50:8096"),
            NetworkClass::Lan
        );
        assert_eq!(
            classify_server_url("http://10.0.0.4:8096"),
            NetworkClass::Lan
        );
        assert_eq!(
            classify_server_url("http://172.16.5.2:8096"),
            NetworkClass::Lan
        );
        assert_eq!(
            classify_server_url("http://nas.local:8096"),
            NetworkClass::Lan
        );
        assert_eq!(classify_server_url("http://jellyfin:8096"), NetworkClass::Lan);
        assert_eq!(
            classify_server_url("http://[fe80::1]:8096"),
            NetworkClass::Lan
        );
        assert_eq!(
            classify_server_url("https://tv.jellyx.example"),
            NetworkClass::Wan
        );
        assert_eq!(
            classify_server_url("https://8.8.8.8:8920"),
            NetworkClass::Wan
        );
        assert_eq!(classify_server_url("ftp://example.com"), NetworkClass::Unknown);
        assert_eq!(classify_server_url(""), NetworkClass::Unknown);
    }

    #[test]
    fn orders_failover_urls_stably_by_locality() {
        let ordered = order_failover_urls(&[
            "https://tv.example.com/",
            "http://192.168.1.10:8096/",
            "http://localhost:8096",
            "http://10.0.0.2:8096",
            "https://tv.example.com",
        ]);
        assert_eq!(
            ordered,
            vec![
                "http://localhost:8096",
                "http://192.168.1.10:8096",
                "http://10.0.0.2:8096",
                "https://tv.example.com",
            ]
        );
    }

    #[test]
    fn offline_server_id_is_deterministic_uuid_v3() {
        let id1 = create_deterministic_offline_server_id("HTTP://192.168.1.10:8096/");
        let id2 = create_deterministic_offline_server_id("http://192.168.1.10:8096");
        assert_eq!(id1, id2);
        assert_eq!(id1.len(), 36);
        assert_eq!(&id1[14..15], "3");
    }

    #[test]
    fn resolve_failover_falls_back_to_second_or_offline() {
        let urls = select_server_failover_urls(
            Some("http://192.168.1.10:8096/"),
            Some("https://tv.example.com/"),
            &[],
        );

        let hit = resolve_failover_server(&urls, |u| {
            if u.starts_with("https://") {
                Ok("ok")
            } else {
                Err("timeout")
            }
        });
        assert_eq!(hit.server, Some("ok"));
        assert_eq!(hit.active_url.as_deref(), Some("https://tv.example.com"));
        assert!(!hit.is_offline_fallback);

        let miss: FailoverResolution<&str> = resolve_failover_server(&urls, |_| Err("down"));
        assert!(miss.server.is_none());
        assert!(miss.is_offline_fallback);
        assert_eq!(
            miss.offline_server_id.as_deref(),
            Some(create_deterministic_offline_server_id("http://192.168.1.10:8096").as_str())
        );
    }
}
