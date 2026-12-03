pub mod docker;
pub mod egress_proxy;
pub mod git_handoff;

pub use docker::*;
pub use egress_proxy::*;
pub use git_handoff::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::net::IpAddr;

    #[test]
    fn inv_0020_egress_proxy_blocks_private_tailscale_and_mapped_ipv6() {
        let forbidden = [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.5",
            "192.168.1.10",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "fc00::1",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:100.64.1.2",
        ];
        for s in forbidden {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_forbidden_ip(ip), "expected {s} to be forbidden");
        }

        let allowed = ["1.1.1.1", "8.8.8.8", "104.18.0.1", "2606:4700::1111"];
        for s in allowed {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!is_forbidden_ip(ip), "expected {s} to be allowed");
        }
    }

    #[test]
    fn inv_0021_egress_proxy_rejects_non_connect_non_443_and_unlisted_hosts() {
        let mut allow = HashSet::new();
        allow.insert("api.anthropic.com".to_owned());

        assert!(validate_connect_request("CONNECT api.anthropic.com:443 HTTP/1.1", &allow).is_ok());
        assert_eq!(
            validate_connect_request("GET http://api.anthropic.com/ HTTP/1.1", &allow)
                .unwrap_err()
                .0,
            405
        );
        assert_eq!(
            validate_connect_request("CONNECT api.anthropic.com:80 HTTP/1.1", &allow)
                .unwrap_err()
                .0,
            403
        );
        assert_eq!(
            validate_connect_request("CONNECT evil.example.com:443 HTTP/1.1", &allow)
                .unwrap_err()
                .0,
            403
        );
        assert_eq!(
            validate_connect_request("CONNECT 1.1.1.1:443 HTTP/1.1", &allow)
                .unwrap_err()
                .0,
            403
        );
    }

    #[test]
    fn inv_0022_pre_bundle_script_contains_all_guards() {
        let script = pre_bundle_and_export_script("abc1234", &["CLAUDE.md", "AGENTS.md"]);
        assert!(script.contains("merge-base --is-ancestor"));
        assert!(script.contains("git status --porcelain"));
        assert!(script.contains("git bundle create /out/task.bundle"));
        assert!(script.contains("CLAUDE.md"));
    }
}
