//! STUN server parsing and a small UDP reachability probe.
//!
//! The settings UI lets an administrator keep an ordered list of STUN
//! servers. Runtime selection probes them from top to bottom and uses the
//! first one that answers, so an unreachable IPv6-only server cannot delay
//! ICE gathering on an IPv4-only host.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rand_core::{OsRng, RngCore};
use tokio::net::UdpSocket;

const MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;
const MAPPED_ADDRESS: u16 = 0x0001;
/// Total probe budget for the ordered STUN server list.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const SELECTED_TTL: Duration = Duration::from_secs(300);
const FAILED_TTL: Duration = Duration::from_secs(30);

/// Parse `stun:host:port`, `stun:host`, or `stun:[v6]:port`.
pub fn parse_url(raw: &str) -> Result<(String, u16), String> {
    let value = raw.trim();
    let rest = value
        .strip_prefix("stun:")
        .ok_or_else(|| "must start with stun:".to_owned())?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    if rest.is_empty() {
        return Err("missing host".to_owned());
    }

    let (host, port) = if let Some(after_bracket) = rest.strip_prefix('[') {
        let (host, tail) = after_bracket
            .split_once(']')
            .ok_or_else(|| "unclosed IPv6 bracket".to_owned())?;
        let port = match tail {
            "" => 3478,
            tail => tail
                .strip_prefix(':')
                .ok_or_else(|| "invalid IPv6 port".to_owned())?
                .parse::<u16>()
                .map_err(|_| "invalid port".to_owned())?,
        };
        (host.to_owned(), port)
    } else if let Some((host, raw_port)) = rest.rsplit_once(':') {
        if raw_port.is_empty() || !raw_port.chars().all(|character| character.is_ascii_digit()) {
            return Err("invalid port".to_owned());
        }
        let port = raw_port
            .parse::<u16>()
            .map_err(|_| "invalid port".to_owned())?;
        (host.to_owned(), port)
    } else {
        (rest.to_owned(), 3478)
    };

    if host.is_empty() {
        return Err("missing host".to_owned());
    }
    if port == 0 {
        return Err("invalid port".to_owned());
    }
    Ok((host, port))
}

fn binding_request(transaction: &[u8; 12]) -> [u8; 20] {
    let mut packet = [0_u8; 20];
    packet[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    packet[2..4].copy_from_slice(&0_u16.to_be_bytes());
    packet[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    packet[8..20].copy_from_slice(transaction);
    packet
}

fn is_binding_success(packet: &[u8], transaction: &[u8; 12]) -> bool {
    if packet.len() < 20
        || u16::from_be_bytes([packet[0], packet[1]]) != BINDING_SUCCESS
        || packet[8..20] != *transaction
    {
        return false;
    }
    let length = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    let end = (20 + length).min(packet.len());
    let mut offset = 20;
    while offset + 4 <= end {
        let kind = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let size = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
        if kind == XOR_MAPPED_ADDRESS || kind == MAPPED_ADDRESS {
            return true;
        }
        offset += 4 + size.div_ceil(4) * 4;
    }
    false
}

async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let mut addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| format!("dns: {error}"))?
        .collect::<Vec<_>>();
    // Prefer IPv4. An IPv6-only server on an IPv4-only host should not add a
    // timeout to every gathering attempt.
    addresses.sort_by_key(|address| address.is_ipv6());
    if addresses.is_empty() {
        return Err("dns: no addresses".to_owned());
    }
    Ok(addresses)
}

/// Send one STUN binding request and return the round-trip time. `timeout` is
/// a single deadline covering DNS resolution and every candidate address.
pub async fn check(server: &str, timeout: Duration) -> Result<Duration, String> {
    let deadline = Instant::now() + timeout;
    let (host, port) = parse_url(server)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("timeout".to_owned());
    }
    let addresses = match tokio::time::timeout(remaining, resolve(&host, port)).await {
        Ok(result) => result?,
        Err(_) => return Err("timeout".to_owned()),
    };
    let mut last_error = "unreachable".to_owned();

    for address in addresses {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            last_error = "timeout".to_owned();
            break;
        }
        let bind = if address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let socket = match tokio::time::timeout(remaining, UdpSocket::bind(bind)).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(error)) => {
                last_error = format!("bind: {error}");
                continue;
            }
            Err(_) => {
                last_error = "timeout".to_owned();
                break;
            }
        };
        if let Err(error) = socket.connect(address).await {
            last_error = format!("connect: {error}");
            continue;
        }

        let mut transaction = [0_u8; 12];
        OsRng.fill_bytes(&mut transaction);
        let request = binding_request(&transaction);
        let started = Instant::now();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            last_error = "timeout".to_owned();
            break;
        }
        let sent = tokio::time::timeout(remaining, socket.send(&request)).await;
        match sent {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                last_error = format!("send: {error}");
                continue;
            }
            Err(_) => {
                last_error = "timeout".to_owned();
                break;
            }
        }

        let mut buffer = [0_u8; 1500];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                last_error = "timeout".to_owned();
                break;
            }
            match tokio::time::timeout(remaining, socket.recv(&mut buffer)).await {
                Ok(Ok(size)) => {
                    if is_binding_success(&buffer[..size], &transaction) {
                        return Ok(started.elapsed());
                    }
                }
                Ok(Err(error)) => {
                    last_error = format!("recv: {error}");
                    break;
                }
                Err(_) => {
                    last_error = "timeout".to_owned();
                    break;
                }
            }
        }
    }

    Err(last_error)
}

/// Return the first server in list order that answers a binding request. The
/// timeout is shared across the whole ordered list.
pub async fn first_working(servers: &[String], timeout: Duration) -> Option<(String, Duration)> {
    let deadline = Instant::now() + timeout;
    for server in servers {
        let server = server.trim();
        if server.is_empty() {
            continue;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match check(server, remaining).await {
            Ok(latency) => return Some((server.to_owned(), latency)),
            Err(error) => tracing::debug!(server, %error, "STUN probe failed"),
        }
    }
    None
}

struct CacheEntry {
    key: String,
    selected: Option<String>,
    checked_at: Instant,
}

static CACHE: Mutex<Option<CacheEntry>> = Mutex::new(None);

fn lock_cache() -> std::sync::MutexGuard<'static, Option<CacheEntry>> {
    match CACHE.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn cached_selection(key: &str) -> Option<Option<String>> {
    let cache = lock_cache();
    let entry = cache.as_ref()?;
    if entry.key != key {
        return None;
    }
    let ttl = if entry.selected.is_some() {
        SELECTED_TTL
    } else {
        FAILED_TTL
    };
    (entry.checked_at.elapsed() < ttl).then(|| entry.selected.clone())
}

fn inflight_locks() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn selection_lock(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = inflight_locks()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if locks.len() > 64 {
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    locks
        .entry(key.to_owned())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Cached runtime selection used by federation RTC setup. The key is the
/// ordered server list, so changing the setting invalidates the entry.
pub async fn select_first_cached(servers: &[String], timeout: Duration) -> Option<String> {
    let key = servers.join("\n");
    if let Some(selected) = cached_selection(&key) {
        return selected;
    }
    // Single-flight: concurrent ICE setups for the same server list share one
    // probe instead of each spending the full timeout.
    let lock = selection_lock(&key);
    let _guard = lock.lock().await;
    if let Some(selected) = cached_selection(&key) {
        return selected;
    }
    let selected = first_working(servers, timeout)
        .await
        .map(|(server, _)| server);
    let mut cache = lock_cache();
    *cache = Some(CacheEntry {
        key,
        selected: selected.clone(),
        checked_at: Instant::now(),
    });
    selected
}

#[cfg(test)]
mod tests {
    use super::parse_url;

    #[test]
    fn parses_stun_urls() {
        assert_eq!(
            parse_url("stun:stun.example.com:3478").unwrap(),
            ("stun.example.com".to_owned(), 3478)
        );
        assert_eq!(
            parse_url("stun://stun.example.com").unwrap(),
            ("stun.example.com".to_owned(), 3478)
        );
        assert_eq!(
            parse_url("stun:[2001:db8::1]:3479").unwrap(),
            ("2001:db8::1".to_owned(), 3479)
        );
        assert!(parse_url("turn:example.com:3478").is_err());
        assert!(parse_url("stun:").is_err());
        assert!(parse_url("stun:host:not-a-port").is_err());
    }
}
