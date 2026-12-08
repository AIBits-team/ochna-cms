//! Checks for URLs that come from API clients and that this server will
//! call (a Mastodon instance, media to download), to limit server-side
//! request forgery.
//!
//! What is checked: scheme (`https`, or `http` when insecure URLs are
//! allowed), no credentials in the URL, and a host that is not a loopback,
//! private, link-local or unspecified address literal or `localhost`. What is
//! NOT checked: a host *name* that resolves to a private address (DNS
//! rebinding); deployments that need that guarantee must restrict egress at
//! the network level. See docs/omni.md.

use std::net::IpAddr;

use url::{Host, Url};

pub fn parse_public_url(raw: &str, allow_insecure: bool) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "is not a valid URL".to_string())?;
    match url.scheme() {
        "https" => {}
        "http" if allow_insecure => {}
        "http" => return Err("must use https".into()),
        _ => return Err("must be an http(s) URL".into()),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not contain credentials".into());
    }
    if !allow_insecure {
        let blocked = match url.host() {
            None => true,
            Some(Host::Domain(d)) => {
                let d = d.to_ascii_lowercase();
                d == "localhost"
                    || d.ends_with(".localhost")
                    || d.ends_with(".local")
                    || d.ends_with(".internal")
            }
            Some(Host::Ipv4(ip)) => is_private(IpAddr::V4(ip)),
            Some(Host::Ipv6(ip)) => is_private(IpAddr::V6(ip)),
        };
        if blocked {
            return Err("must not point at a local or private address".into());
        }
    }
    Ok(url)
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.octets()[0] == 0
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_private(IpAddr::V4(v4)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_rules() {
        assert!(parse_public_url("https://mastodon.social", false).is_ok());
        for bad in [
            "http://mastodon.social",
            "https://localhost",
            "https://127.0.0.1",
            "https://10.1.2.3",
            "https://192.168.0.1",
            "https://169.254.169.254",
            "https://[::1]",
            "https://[fd00::1]",
            "https://[::ffff:127.0.0.1]",
            "https://user:pw@mastodon.social",
            "ftp://x.example",
            "not a url",
            "https://printer.local",
        ] {
            assert!(parse_public_url(bad, false).is_err(), "{bad}");
        }
    }

    #[test]
    fn insecure_mode_allows_local_http() {
        assert!(parse_public_url("http://127.0.0.1:9000", true).is_ok());
        assert!(parse_public_url("http://u:p@127.0.0.1:9000", true).is_err());
        assert!(parse_public_url("file:///etc/passwd", true).is_err());
    }
}
