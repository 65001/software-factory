use anyhow::{Context, Result};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, info, warn};

#[derive(Debug, Clone)]
pub struct EgressProxyConfig {
    pub bind_addr: String,
    pub allow_hosts: HashSet<String>,
    pub idle_timeout: Duration,
    pub max_tunnel_lifetime: Duration,
}

impl EgressProxyConfig {
    pub fn new(bind_addr: impl Into<String>, allow_hosts: Vec<String>) -> Self {
        let normalized = allow_hosts
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        Self {
            bind_addr: bind_addr.into(),
            allow_hosts: normalized,
            idle_timeout: Duration::from_secs(300),
            max_tunnel_lifetime: Duration::from_secs(60 * 60),
        }
    }
}

/// Returns `true` if `ip` is forbidden as an egress destination:
/// loopback, RFC1918 private, link-local, CGNAT/Tailscale (`100.64.0.0/10`),
/// unspecified, broadcast, multicast, ULA IPv6, or IPv4-mapped IPv6 targeting any of those.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_forbidden_v4(mapped);
            }
            is_forbidden_v6(v6)
        }
    }
}

fn is_forbidden_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    let is_cgnat_tailscale = o[0] == 100 && (o[1] & 0b1100_0000) == 64; // 100.64.0.0/10
    let is_benchmark = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || o[0] == 0
        || is_cgnat_tailscale
        || is_benchmark
}

fn is_forbidden_v6(v6: Ipv6Addr) -> bool {
    let seg0 = v6.segments()[0];
    let is_ula = (seg0 & 0xfe00) == 0xfc00; // fc00::/7 (includes Tailscale fd7a::/16)
    let is_link_local = (seg0 & 0xffc0) == 0xfe80; // fe80::/10
    v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || is_ula || is_link_local
}

/// Parses a `CONNECT host:port HTTP/1.1` request line and validates method, port 443,
/// non-IP hostname, and exact allowlist membership.
pub fn validate_connect_request(
    request_line: &str,
    allow_hosts: &HashSet<String>,
) -> std::result::Result<(String, u16), (u16, &'static str)> {
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 3 {
        return Err((400, "Bad Request"));
    }
    if parts[0] != "CONNECT" {
        return Err((405, "Method Not Allowed: only CONNECT is permitted"));
    }
    let authority = parts[1];
    let Some((host_raw, port_raw)) = authority.rsplit_once(':') else {
        return Err((400, "Bad Request: missing port"));
    };
    let port: u16 = port_raw
        .parse()
        .map_err(|_| (400, "Bad Request: invalid port"))?;
    if port != 443 {
        return Err((403, "Forbidden: only port 443 is permitted"));
    }

    let host = host_raw
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err((400, "Bad Request: empty host"));
    }
    if host.parse::<IpAddr>().is_ok() {
        return Err((403, "Forbidden: IP literals are not allowed"));
    }
    if !allow_hosts.contains(&host) {
        return Err((403, "Forbidden: host not in egress allowlist"));
    }
    Ok((host, port))
}

/// Resolves `host:port` once and verifies EVERY returned address is public.
/// Connects directly to the validated `SocketAddr` so DNS rebinding cannot swap targets.
async fn resolve_and_connect(
    host: &str,
    port: u16,
) -> std::result::Result<TcpStream, (u16, String)> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| (502, format!("DNS resolution failed: {e}")))?
        .collect();

    if addrs.is_empty() {
        return Err((502, "DNS returned no addresses".into()));
    }

    for addr in &addrs {
        if is_forbidden_ip(addr.ip()) {
            return Err((
                403,
                format!(
                    "Forbidden: resolved address {} is in a blocked range",
                    addr.ip()
                ),
            ));
        }
    }

    let mut last_err = None;
    for addr in addrs {
        match tokio::time::timeout(Duration::from_secs(15), TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last_err = Some(e.to_string()),
            Err(_) => last_err = Some("upstream connect timeout".into()),
        }
    }

    Err((
        502,
        format!(
            "Failed to connect to validated upstream: {}",
            last_err.unwrap_or_else(|| "unknown error".into())
        ),
    ))
}

async fn write_http_error(stream: &mut TcpStream, code: u16, msg: &str) {
    let resp = format!("HTTP/1.1 {code} {msg}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn handle_client(stream: TcpStream, cfg: Arc<EgressProxyConfig>) {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    match tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut request_line)).await {
        Ok(Ok(0)) => return,
        Ok(Ok(_)) => {}
        _ => return,
    }

    // Drain request headers until blank line (bounded to prevent header flood).
    let mut header_count = 0usize;
    loop {
        let mut line = String::new();
        match tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await {
            Ok(Ok(0)) => return,
            Ok(Ok(_)) => {
                if line == "\r\n" || line == "\n" {
                    break;
                }
                header_count += 1;
                if header_count > 64 {
                    let mut s = reader.into_inner();
                    write_http_error(&mut s, 431, "Too Many Headers").await;
                    return;
                }
            }
            _ => return,
        }
    }

    let mut client = reader.into_inner();
    let (host, port) = match validate_connect_request(request_line.trim(), &cfg.allow_hosts) {
        Ok(hp) => hp,
        Err((code, msg)) => {
            warn!(request = %request_line.trim(), code, msg, "egress proxy blocked request");
            write_http_error(&mut client, code, msg).await;
            return;
        }
    };

    let mut upstream = match resolve_and_connect(&host, port).await {
        Ok(s) => s,
        Err((code, msg)) => {
            warn!(host = %host, code, msg = %msg, "egress proxy blocked upstream");
            write_http_error(&mut client, code, &msg).await;
            return;
        }
    };

    debug!(host = %host, port, "egress proxy tunnel established");
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }

    let _ = tokio::time::timeout(
        cfg.max_tunnel_lifetime,
        copy_with_idle_timeout(&mut client, &mut upstream, cfg.idle_timeout),
    )
    .await;
}

async fn copy_with_idle_timeout(
    a: &mut TcpStream,
    b: &mut TcpStream,
    idle: Duration,
) -> std::io::Result<()> {
    let (mut ar, mut aw) = a.split();
    let (mut br, mut bw) = b.split();

    let c2s = async {
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = tokio::time::timeout(idle, tokio::io::AsyncReadExt::read(&mut ar, &mut buf))
                .await
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "idle timeout"))??;
            if n == 0 {
                let _ = bw.shutdown().await;
                break;
            }
            bw.write_all(&buf[..n]).await?;
        }
        Ok::<(), std::io::Error>(())
    };

    let s2c = async {
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = tokio::time::timeout(idle, tokio::io::AsyncReadExt::read(&mut br, &mut buf))
                .await
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "idle timeout"))??;
            if n == 0 {
                let _ = aw.shutdown().await;
                break;
            }
            aw.write_all(&buf[..n]).await?;
        }
        Ok::<(), std::io::Error>(())
    };

    let _ = tokio::join!(c2s, s2c);
    Ok(())
}

/// Runs the allowlisting `CONNECT` egress proxy until cancelled.
pub async fn run_egress_proxy(cfg: EgressProxyConfig) -> Result<()> {
    let listener = TcpListener::bind(&cfg.bind_addr)
        .await
        .with_context(|| format!("failed to bind egress proxy on {}", cfg.bind_addr))?;
    info!(
        bind = %cfg.bind_addr,
        hosts = ?cfg.allow_hosts,
        "factory egress-proxy listening"
    );
    let cfg = Arc::new(cfg);
    loop {
        let (stream, _peer) = listener.accept().await?;
        let cfg_clone = Arc::clone(&cfg);
        tokio::spawn(async move {
            handle_client(stream, cfg_clone).await;
        });
    }
}
