use reqwest::Url;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use tracing::warn;

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || o[0] == 0 // 0.0.0.0/8 "this network"
                || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // 100.64.0.0/10 CGNAT
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF protocol assignments
                || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            let seg = v6.segments();
            if seg[..6] == [0, 0, 0, 0, 0, 0] {
                let compat = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    (seg[6] & 0xff) as u8,
                    (seg[7] >> 8) as u8,
                    (seg[7] & 0xff) as u8,
                );
                return is_disallowed_ip(IpAddr::V4(compat));
            }
            if seg[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] || seg[..3] == [0x0064, 0xff9b, 1] {
                return true; // 64:ff9b::/96 & 64:ff9b:1::/48 NAT64
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        }
    }
}

pub fn validate_callback_url(raw: &str, allow_private: bool) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|e| format!("invalid callback_url: {}", e))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("unsupported callback_url scheme '{}'", other)),
    }
    let host = url
        .host_str()
        .ok_or_else(|| "callback_url missing host".to_string())?;

    if !allow_private {
        let lower = host.to_ascii_lowercase();
        if lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".internal") {
            return Err("callback_url targets disallowed private/local host".to_string());
        }
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            if is_disallowed_ip(ip) {
                return Err(format!("callback_url targets disallowed IP '{}'", ip));
            }
        }
    }
    Ok(url)
}

async fn resolve_and_validate_addr(url: &Url, allow_private: bool) -> Result<SocketAddr, String> {
    let host = url
        .host_str()
        .ok_or_else(|| "callback_url missing host".to_string())?
        .trim_matches(['[', ']']);
    let port = url.port_or_known_default().unwrap_or(80);

    if let Ok(ip) = host.parse::<IpAddr>() {
        if !allow_private && is_disallowed_ip(ip) {
            return Err(format!("callback_url targets disallowed IP '{}'", ip));
        }
        return Ok(SocketAddr::new(ip, port));
    }

    let addrs: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| format!("callback DNS lookup timed out for '{}'", host))?
    .map_err(|e| format!("callback DNS lookup failed for '{}': {}", host, e))?
    .collect();
    if addrs.is_empty() {
        return Err(format!(
            "callback DNS lookup returned no addresses for '{}'",
            host
        ));
    }
    if !allow_private {
        for sa in &addrs {
            if is_disallowed_ip(sa.ip()) {
                return Err(format!(
                    "callback_url host '{}' resolved to disallowed IP '{}'",
                    host,
                    sa.ip()
                ));
            }
        }
    }
    Ok(addrs[0])
}

fn redact_url(url: &Url) -> String {
    let host = url.host_str().unwrap_or("<unknown>");
    match url.port() {
        Some(p) => format!("{}://{}:{}", url.scheme(), host, p),
        None => format!("{}://{}", url.scheme(), host),
    }
}

pub fn spawn_callback_delivery(
    _http: reqwest::Client,
    raw_url: String,
    payload: serde_json::Value,
    allow_private: bool,
) {
    tokio::spawn(async move {
        let Ok(url) = validate_callback_url(&raw_url, allow_private) else {
            return;
        };
        let host_clean = url
            .host_str()
            .unwrap_or_default()
            .trim_matches(['[', ']'])
            .to_string();

        for (attempt, backoff_ms) in [200u64, 600, 1500].iter().enumerate() {
            let redacted = redact_url(&url);
            let pinned = match resolve_and_validate_addr(&url, allow_private).await {
                Ok(sa) => sa,
                Err(reason) => {
                    warn!("blocked callback delivery to {}: {}", redacted, reason);
                    return;
                }
            };
            let client = match reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .resolve(&host_clean, pinned)
                .build()
            {
                Ok(c) => c,
                Err(e) => {
                    warn!("failed to build pinned callback client: {}", e);
                    return;
                }
            };

            match client.put(url.clone()).json(&payload).send().await {
                Ok(resp) if resp.status().is_success() => return,
                Ok(resp) if resp.status().is_client_error() || resp.status().is_redirection() => {
                    warn!("callback {} returned HTTP {}", redacted, resp.status());
                    return;
                }
                Ok(resp) => {
                    warn!(
                        "callback {} attempt {} failed with HTTP {}",
                        redacted,
                        attempt + 1,
                        resp.status()
                    );
                }
                Err(e) => {
                    let clean_err = e.without_url();
                    warn!(
                        "callback {} attempt {} error: {}",
                        redacted,
                        attempt + 1,
                        clean_err
                    );
                }
            }
            tokio::time::sleep(Duration::from_millis(*backoff_ms)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_ssrf_blocks_metadata_loopback_and_rfc1918() {
        assert!(validate_callback_url("http://169.254.169.254/latest/meta-data/", false).is_err());
        assert!(validate_callback_url("http://127.0.0.1:8080/hook", false).is_err());
        assert!(validate_callback_url("http://localhost:3000/hook", false).is_err());
        assert!(validate_callback_url("http://10.0.0.5/hook", false).is_err());
        assert!(validate_callback_url("http://192.168.1.10/hook", false).is_err());
        assert!(validate_callback_url("http://0.0.0.0:8080/hook", false).is_err());
        assert!(validate_callback_url("http://198.18.0.1/hook", false).is_err());
        assert!(validate_callback_url("http://192.0.0.1/hook", false).is_err());
        assert!(validate_callback_url("http://[::ffff:169.254.169.254]/latest", false).is_err());
        assert!(validate_callback_url("file:///etc/passwd", false).is_err());

        // Allowed when allow_private=true (local dev / CI loopback receiver)
        assert!(validate_callback_url("http://127.0.0.1:8080/hook", true).is_ok());
        // Public IP literal allowed
        assert!(validate_callback_url("https://93.184.216.34/callback", false).is_ok());
    }
}
