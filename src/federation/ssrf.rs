use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde::Serialize;

const MAX_URL_LEN: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressClass {
    Public,
    Private,
    Loopback,
}

#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub ip: IpAddr,
    pub class: AddressClass,
    pub plaintext: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsrfError {
    Invalid,
    Blocked,
    TlsRequired,
    ResolveFailed,
}

impl SsrfError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Invalid => "ADDRESS_INVALID",
            Self::Blocked => "ADDRESS_BLOCKED",
            Self::TlsRequired => "TLS_REQUIRED",
            Self::ResolveFailed => "RESOLVE_FAILED",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Invalid => "invalid address",
            Self::Blocked => "address is not allowed",
            Self::TlsRequired => "public targets must use https",
            Self::ResolveFailed => "could not resolve host",
        }
    }
}

pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let candidate = if trimmed.is_empty() || trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let Ok(mut parsed) = reqwest::Url::parse(&candidate) else {
        return candidate;
    };
    if let Some(host) = parsed.host_str().map(str::to_owned) {
        let clean = host.trim_end_matches('.').to_ascii_lowercase();
        if clean != host {
            let _ = parsed.set_host(Some(&clean));
        }
    }
    let mut normalized = parsed.to_string();
    // Url::to_string always adds "/" for an authority-only URL. Keep the
    // stored endpoint form matching callers' input when no path was given.
    if !trimmed.ends_with('/')
        && parsed.path() == "/"
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && normalized.ends_with('/')
    {
        normalized.pop();
    }
    normalized
}

pub async fn resolve(
    raw: &str,
    allow_loopback: bool,
    allow_plaintext_lan: bool,
) -> Result<ResolvedTarget, SsrfError> {
    if raw.len() > MAX_URL_LEN {
        return Err(SsrfError::Invalid);
    }
    let raw = normalize_url(raw);
    let url = reqwest::Url::parse(&raw).map_err(|_| SsrfError::Invalid)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(SsrfError::Invalid);
    }
    let scheme = url.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(SsrfError::Invalid);
    }
    let host = url
        .host_str()
        .ok_or(SsrfError::Invalid)?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() || host.contains('%') {
        return Err(SsrfError::Invalid);
    }
    let port = url.port_or_known_default().ok_or(SsrfError::Invalid)?;

    let ips = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![ip]
    } else {
        let lookup = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        .map_err(|_| SsrfError::ResolveFailed)?
        .map_err(|_| SsrfError::ResolveFailed)?;
        let mut ips = Vec::new();
        for address in lookup {
            if !ips.contains(&address.ip()) {
                ips.push(address.ip());
            }
        }
        if ips.is_empty() {
            return Err(SsrfError::ResolveFailed);
        }
        ips
    };

    let mut class = None;
    for ip in &ips {
        let current = classify(*ip, allow_loopback)?;
        match class {
            None => class = Some(current),
            Some(previous) if previous == current => {}
            Some(_) => return Err(SsrfError::Blocked),
        }
    }
    let class = class.ok_or(SsrfError::ResolveFailed)?;
    if class == AddressClass::Public && scheme != "https" {
        return Err(SsrfError::TlsRequired);
    }
    if class != AddressClass::Public && scheme == "http" && !allow_plaintext_lan {
        return Err(SsrfError::Blocked);
    }
    let ip = ips[0];
    let plaintext = scheme == "http";
    Ok(ResolvedTarget {
        scheme,
        host,
        port,
        ip,
        class,
        plaintext,
    })
}

fn classify(ip: IpAddr, allow_loopback: bool) -> Result<AddressClass, SsrfError> {
    match ip {
        IpAddr::V4(ip) => classify_v4(ip, allow_loopback),
        IpAddr::V6(ip) => classify_v6(ip, allow_loopback),
    }
}

fn classify_v4(ip: Ipv4Addr, allow_loopback: bool) -> Result<AddressClass, SsrfError> {
    let octets = ip.octets();
    if ip == Ipv4Addr::new(169, 254, 169, 254) || ip == Ipv4Addr::new(100, 100, 100, 200) {
        return Err(SsrfError::Blocked);
    }
    if ip.is_loopback() {
        return if allow_loopback {
            Ok(AddressClass::Loopback)
        } else {
            Err(SsrfError::Blocked)
        };
    }
    if ip.is_unspecified() || ip.is_multicast() || octets[0] >= 240 {
        return Err(SsrfError::Blocked);
    }
    if ip.is_link_local() {
        return Err(SsrfError::Blocked);
    }
    if ip.is_private() {
        return Ok(AddressClass::Private);
    }
    if octets[0] == 100 && (64..128).contains(&octets[1]) {
        return Ok(AddressClass::Private);
    }
    Ok(AddressClass::Public)
}

fn embedded_v4(high: u16, low: u16) -> Ipv4Addr {
    Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)
}

fn classify_v6(ip: Ipv6Addr, allow_loopback: bool) -> Result<AddressClass, SsrfError> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_v4(v4, allow_loopback);
    }
    let segments = ip.segments();
    if ip.is_loopback() {
        return if allow_loopback {
            Ok(AddressClass::Loopback)
        } else {
            Err(SsrfError::Blocked)
        };
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return Err(SsrfError::Blocked);
    }
    // IPv4-compatible ::/96 (excluding :: and ::1 handled above).
    if segments[0..6].iter().all(|segment| *segment == 0) {
        return classify_v4(embedded_v4(segments[6], segments[7]), allow_loopback);
    }
    // NAT64 64:ff9b::/96 embeds an IPv4 address; classify it as that address.
    if segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2..6].iter().all(|segment| *segment == 0)
    {
        return classify_v4(embedded_v4(segments[6], segments[7]), allow_loopback);
    }
    // 6to4 2002::/16 embeds IPv4 in segments 1..3.
    if segments[0] == 0x2002 {
        let class = classify_v4(embedded_v4(segments[1], segments[2]), allow_loopback)?;
        return if class == AddressClass::Public {
            Ok(AddressClass::Public)
        } else {
            Ok(class)
        };
    }
    // Teredo 2001:0000::/32 embeds the client IPv4 (obfuscated) in the last
    // 32 bits; classify both the embedded client and server addresses.
    if segments[0] == 0x2001 && segments[1] == 0x0000 {
        let client = embedded_v4(!segments[6], !segments[7]);
        let server = embedded_v4(segments[2], segments[3]);
        let client_class = classify_v4(client, allow_loopback)?;
        let server_class = classify_v4(server, allow_loopback)?;
        if client_class != AddressClass::Public || server_class != AddressClass::Public {
            return Ok(
                if client_class == AddressClass::Loopback || server_class == AddressClass::Loopback
                {
                    AddressClass::Loopback
                } else {
                    AddressClass::Private
                },
            );
        }
        return Ok(AddressClass::Public);
    }
    // fd00:ec2::254 is the AWS IPv6 metadata endpoint.
    if segments[0] == 0xfd00
        && segments[1] == 0x0ec2
        && segments[2..6].iter().all(|s| *s == 0)
        && segments[6] == 0
        && segments[7] == 0x0254
    {
        return Err(SsrfError::Blocked);
    }
    // Discard-only 100::/64 and documentation 2001:db8::/32.
    if segments[0] == 0x0100 && segments[1..4].iter().all(|segment| *segment == 0) {
        return Err(SsrfError::Blocked);
    }
    if segments[0] == 0x2001 && segments[1] == 0x0db8 {
        return Err(SsrfError::Blocked);
    }
    if (segments[0] & 0xfe00) == 0xfc00 {
        return Ok(AddressClass::Private);
    }
    if (segments[0] & 0xffc0) == 0xfec0 {
        return Ok(AddressClass::Private);
    }
    if (segments[0] & 0xffc0) == 0xfe80 {
        return Err(SsrfError::Blocked);
    }
    Ok(AddressClass::Public)
}

pub fn pin_for(host: &str, port: u16, ip: IpAddr) -> (String, SocketAddr) {
    (host.to_owned(), SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(value: &str) -> Ipv4Addr {
        value.parse().unwrap()
    }

    #[test]
    fn classifies_ipv4() {
        assert_eq!(
            classify_v4(v4("192.168.1.5"), false).unwrap(),
            AddressClass::Private
        );
        assert_eq!(
            classify_v4(v4("10.0.0.1"), false).unwrap(),
            AddressClass::Private
        );
        assert_eq!(
            classify_v4(v4("100.64.0.1"), false).unwrap(),
            AddressClass::Private
        );
        assert_eq!(
            classify_v4(v4("8.8.8.8"), false).unwrap(),
            AddressClass::Public
        );
        assert!(classify_v4(v4("127.0.0.1"), false).is_err());
        assert!(classify_v4(v4("127.0.0.1"), true).is_ok());
        assert!(classify_v4(v4("169.254.1.1"), false).is_err());
        assert!(classify_v4(v4("169.254.169.254"), false).is_err());
        assert!(classify_v4(v4("100.100.100.200"), false).is_err());
        assert!(classify_v4(v4("224.0.0.1"), false).is_err());
    }

    #[test]
    fn classifies_ipv6() {
        let private: Ipv6Addr = "fd00::1".parse().unwrap();
        assert_eq!(classify_v6(private, false).unwrap(), AddressClass::Private);
        let public: Ipv6Addr = "2001:4860:4860::8888".parse().unwrap();
        assert_eq!(classify_v6(public, false).unwrap(), AddressClass::Public);
        let mapped: Ipv6Addr = "::ffff:8.8.8.8".parse().unwrap();
        assert_eq!(classify_v6(mapped, false).unwrap(), AddressClass::Public);
        let metadata: Ipv6Addr = "fd00:ec2::254".parse().unwrap();
        assert!(classify_v6(metadata, false).is_err());
        let nat64: Ipv6Addr = "64:ff9b::7f00:1".parse().unwrap();
        assert!(classify_v6(nat64, false).is_err());
        let six_to_four: Ipv6Addr = "2002:0a00:0001::1".parse().unwrap();
        assert_eq!(
            classify_v6(six_to_four, false).unwrap(),
            AddressClass::Private
        );
        let site_local: Ipv6Addr = "fec0::1".parse().unwrap();
        assert_eq!(
            classify_v6(site_local, false).unwrap(),
            AddressClass::Private
        );
    }

    #[tokio::test]
    async fn rejects_bad_urls() {
        assert_eq!(
            resolve("file:///etc/passwd", false, true)
                .await
                .unwrap_err(),
            SsrfError::Invalid
        );
        assert_eq!(
            resolve("http://8.8.8.8/x", false, true).await.unwrap_err(),
            SsrfError::TlsRequired
        );
        assert_eq!(
            resolve("http://127.0.0.1/", false, true).await.unwrap_err(),
            SsrfError::Blocked
        );
        assert_eq!(
            resolve("http://192.168.1.1/", false, false)
                .await
                .unwrap_err(),
            SsrfError::Blocked
        );
    }
}
