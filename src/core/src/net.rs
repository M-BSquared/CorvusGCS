//! Outgoing HTTP agent configuration shared across core callers.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) struct AgentOptions {
    pub timeout: Duration,
    pub http_status_as_error: bool,
    pub follow_redirects: bool,
}

/// True when `url` targets this computer (`localhost`, `127.0.0.0/8`, `::1`, or
/// an IPv4-mapped loopback). Those requests never go through a system proxy.
pub(crate) fn is_loopback_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(inner) = hostport.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        hostport.rsplit_once(':').map_or(hostport, |(h, _)| h)
    };
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<Ipv4Addr>().is_ok_and(|a| a.is_loopback())
        || host
            .parse::<Ipv6Addr>()
            .is_ok_and(|a| a.is_loopback() || a.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()))
}

/// Builds a `ureq::Agent` that honours environment proxies for remote hosts
/// and bypasses them for loopback addresses.
pub(crate) fn agent_for(url: &str, opts: AgentOptions) -> ureq::Agent {
    let builder = ureq::Agent::config_builder()
        .http_status_as_error(opts.http_status_as_error)
        .timeout_global(Some(opts.timeout));
    let builder = if opts.follow_redirects {
        builder
    } else {
        builder.max_redirects(0).max_redirects_will_error(false)
    };
    let builder = if is_loopback_url(url) {
        builder.proxy(None)
    } else {
        builder
    };
    builder.build().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_loopback_urls() {
        for url in [
            "http://127.0.0.1:8080/whep",
            "https://127.0.0.42/test",
            "http://localhost:14550/",
            "HTTP://LOCALHOST/path",
            "http://[::1]:8889/cam/whep",
            "http://[::ffff:127.0.0.1]:9000/api",
        ] {
            assert!(is_loopback_url(url), "{url}");
        }
        for url in [
            "https://api.github.com/repos/PX4/PX4-Autopilot/releases",
            "http://192.168.1.50:8889/cam/whep",
            "https://localhost.example.com/",
            "ftp://127.0.0.1/file",
            "not-a-url",
        ] {
            assert!(!is_loopback_url(url), "{url}");
        }
    }
}
