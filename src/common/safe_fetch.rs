//! Fetching URLs taken from podcast feeds without reaching the home network (#33).
//!
//! Anyone who can sign in can add a feed, and the server then fetches the feed, its
//! episode files and its artwork. A feed could point those at loopback, private or
//! link-local addresses (the server's own services, the router). `client_builder` gives a
//! `reqwest::ClientBuilder` whose DNS resolver keeps only public addresses (so the
//! connection uses exactly the addresses that were checked: no DNS rebinding) and
//! whose redirect policy refuses a hop to a non-public IP literal. `SafeClient::get`
//! runs `check_url` on the first URL, since an IP literal skips DNS. Error text names
//! the host, never an address it resolved to.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use reqwest::Url;

use super::config::Config;

/// The refusal, naming the host only.
#[derive(Debug)]
pub struct BlockedAddress {
    pub host: String,
}

impl std::fmt::Display for BlockedAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.host, BLOCKED)
    }
}

impl std::error::Error for BlockedAddress {}

/// The refusal's wording, also used by the web reply.
pub const BLOCKED: &str = "points at a private or local network address";

/// Whether `ip` is a public internet address. IPv4: not unspecified, `0.0.0.0/8`,
/// loopback, private, carrier-grade NAT, link-local, benchmarking, `192.0.0.0/24`,
/// documentation, multicast or `240.0.0.0/4`. IPv6: global unicast (`2000::/3`) only,
/// minus Teredo and documentation; IPv4-mapped, IPv4-compatible, NAT64 and 6to4
/// addresses are judged by the IPv4 address inside.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            // An IPv4-mapped (::ffff:a.b.c.d) or IPv4-compatible (::a.b.c.d) address
            // reaches the IPv4 host, so it is judged as one.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            let seg = v6.segments();
            if seg[..6] == [0; 6] && !(v6.is_unspecified() || v6.is_loopback()) {
                return is_public_v4(Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                ));
            }
            is_public_v6(v6)
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    !(ip.is_unspecified()
        || a == 0 // 0.0.0.0/8
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || (a == 100 && (64..=127).contains(&b)) // carrier-grade NAT 100.64/10
        || (a == 198 && (18..=19).contains(&b)) // benchmarking 198.18/15
        || (a == 192 && b == 0 && ip.octets()[2] == 0) // IETF protocol 192.0.0.0/24
        || a >= 240 // reserved 240.0.0.0/4 and broadcast
        || ip.is_documentation()
        || ip.is_multicast()
        || ip.is_broadcast())
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    let v4 = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // NAT64 (64:ff9b::/96) and 6to4 (2002::/16) reach an embedded IPv4 host.
    if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6] == [0; 4] {
        return is_public_v4(v4(seg[6], seg[7]));
    }
    if seg[0] == 0x2002 {
        return is_public_v4(v4(seg[1], seg[2]));
    }
    // Only global unicast (2000::/3) is public; this also rules out ULA, link-local,
    // site-local, multicast, discard (100::/64) and the local-use NAT64 64:ff9b:1::/48.
    (seg[0] & 0xe000) == 0x2000
        && !(seg[0] == 0x2001 && seg[1] == 0) // Teredo 2001::/32
        && !(seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
        && (seg[0] & 0xfff0) != 0x3ff0 // documentation 3fff::/20
}

/// The literal IP of `url`'s host, if it is one.
fn literal_ip(url: &Url) -> Option<IpAddr> {
    match url.host()? {
        url::Host::Ipv4(v4) => Some(IpAddr::V4(v4)),
        url::Host::Ipv6(v6) => Some(IpAddr::V6(v6)),
        url::Host::Domain(_) => None,
    }
}

/// Refuses an IP-literal host that is not public; a named host passes here (the
/// resolver checks it).
pub fn check_url(url: &Url, allow_private: bool) -> Result<(), BlockedAddress> {
    if allow_private || hop_allowed(url) {
        return Ok(());
    }
    Err(BlockedAddress {
        host: url.host_str().unwrap_or_default().to_string(),
    })
}

/// The public addresses among `addrs`, in order.
fn filter_public(addrs: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    addrs.filter(|a| is_public(a.ip())).collect()
}

/// Whether a redirect hop to `url` may be followed.
fn hop_allowed(url: &Url) -> bool {
    literal_ip(url).is_none_or(is_public)
}

/// Whether `err`'s chain holds a `BlockedAddress` refusal (#33).
pub fn is_blocked(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|c| c.downcast_ref::<BlockedAddress>().is_some())
}

/// The redirect policy: refuse a hop whose host is a non-public IP literal; at most
/// 10 hops.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if !hop_allowed(attempt.url()) {
            let host = attempt.url().host_str().unwrap_or_default().to_string();
            attempt.error(BlockedAddress { host })
        } else {
            attempt.follow()
        }
    })
}

/// A DNS resolver that keeps only public addresses and refuses a name with none.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let public = filter_public(found);
            if public.is_empty() {
                return Err(
                    Box::new(BlockedAddress { host }) as Box<dyn std::error::Error + Send + Sync>
                );
            }
            Ok(Box::new(public.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// A `reqwest::ClientBuilder` for fetching feed-supplied URLs; callers add their own
/// timeout and user agent. With `config.allow_private_fetch` (tests only) it is a
/// plain builder. Private: fetch sites use `SafeClient`, whose `get` also checks the
/// first URL (#42).
fn client_builder(config: &Config) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    if config.allow_private_fetch {
        return builder;
    }
    // No proxy: through one, reqwest would resolve only the proxy's name and never
    // the target's, skipping the filter (security review).
    builder
        .no_proxy()
        .dns_resolver(Arc::new(PublicOnly))
        .redirect(redirect_policy())
}

/// The one way to fetch a URL taken from a feed (#42): a client from `client_builder`
/// whose `get` refuses a non-public IP-literal URL before any request is built, so
/// the check cannot be forgotten at a call site.
pub struct SafeClient {
    client: reqwest::Client,
    allow_private: bool,
}

impl SafeClient {
    /// `configure` adds the caller's own settings (timeout, user agent).
    pub fn new(
        config: &Config,
        configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> reqwest::Result<SafeClient> {
        Ok(SafeClient {
            client: configure(client_builder(config)).build()?,
            allow_private: config.allow_private_fetch,
        })
    }

    /// A GET for `url`, or the refusal. An unparsable URL is passed to reqwest,
    /// which then fails as it would have.
    pub fn get(&self, url: &str) -> Result<reqwest::RequestBuilder, BlockedAddress> {
        if let Ok(u) = Url::parse(url) {
            check_url(&u, self.allow_private)?;
        }
        Ok(self.client.get(url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn is_public_refuses_every_non_public_range() {
        for s in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fd00::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::127.0.0.1",
            // Security review: ranges that reach IPv4 or are reserved.
            "64:ff9b::7f00:1",
            "64:ff9b::a00:1",
            "64:ff9b:1::1",
            "2002:7f00:1::1",
            "2002:c0a8:101::1",
            "2001::1",
            "fec0::1",
            "100::1",
            "192.0.0.1",
            "240.0.0.1",
            "3fff::1",
        ] {
            assert!(!is_public(ip(s)), "{s} must not count as public");
        }
        for s in [
            "1.1.1.1",
            "8.8.8.8",
            "172.32.0.1",
            "2606:4700::1111",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
            "2002:101:101::1",
        ] {
            assert!(is_public(ip(s)), "{s} is public");
        }
    }

    #[test]
    fn filter_keeps_only_public_addresses() {
        let addrs: Vec<SocketAddr> = ["10.0.0.1:80", "1.1.1.1:80", "[::1]:80"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(
            filter_public(addrs.into_iter()),
            vec!["1.1.1.1:80".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn check_url_refuses_private_literals_only() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(check_url(&u("http://127.0.0.1:9/"), false).is_err());
        assert!(check_url(&u("http://[::1]/"), false).is_err());
        assert!(check_url(&u("http://example.com/"), false).is_ok());
        assert!(check_url(&u("http://1.1.1.1/"), false).is_ok());
        assert!(check_url(&u("http://127.0.0.1:9/"), true).is_ok());
        let err = check_url(&u("http://192.168.1.1/x"), false).unwrap_err();
        assert_eq!(
            err.to_string(),
            "192.168.1.1 points at a private or local network address"
        );
    }

    #[test]
    fn redirect_policy_passes_named_hosts() {
        assert!(hop_allowed(
            &Url::parse("https://cdn.example/x.mp3").unwrap()
        ));
        assert!(!hop_allowed(&Url::parse("http://192.168.1.1/").unwrap()));
        assert!(!hop_allowed(&Url::parse("http://[fe80::1]/").unwrap()));
    }

    fn private_off() -> Config {
        let mut c = crate::common::test_db::test_config(&std::env::temp_dir());
        c.allow_private_fetch = false;
        c
    }

    /// A name that resolves only to loopback is refused before any request is sent.
    #[tokio::test]
    async fn client_refuses_localhost_by_name() {
        use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let url = format!("http://localhost:{}/feed.xml", server.address().port());
        let client = client_builder(&private_off()).build().unwrap();
        let err = client.get(&url).send().await.unwrap_err();
        let err = anyhow::Error::new(err);
        assert!(
            is_blocked(&err),
            "the typed refusal is in the chain: {err:#}"
        );
        let text = format!("{err:#}");
        assert!(text.contains(BLOCKED), "{text}");
        assert!(!text.contains("127.0.0.1"), "no resolved address: {text}");
        server.verify().await;
    }

    /// #33: every module that fetches a URL taken from a feed builds its client here,
    /// never with a bare `reqwest::Client`.
    #[test]
    fn feed_fetch_sites_use_safe_fetch() {
        for (name, src) in [
            (
                "podcast_feed_cli.rs",
                include_str!("../podcast_feed_cli.rs"),
            ),
            (
                "podcast_worker_feed.rs",
                include_str!("../podcast_worker_feed.rs"),
            ),
            (
                "podcast_worker_download.rs",
                include_str!("../podcast_worker_download.rs"),
            ),
            (
                "podcast_worker_processing.rs",
                include_str!("../podcast_worker_processing.rs"),
            ),
        ] {
            let code = src.split("#[cfg(test)]").next().unwrap();
            assert!(!code.contains("reqwest::Client::"), "{name}");
            assert!(!code.contains("safe_fetch::client_builder"), "{name}");
            assert!(!code.contains("safe_fetch::check("), "{name}");
            assert!(code.contains("SafeClient::new"), "{name}");
        }
    }

    /// #42: `SafeClient::get` refuses before sending, so no fetch site can forget the
    /// check for an IP-literal first URL.
    #[test]
    fn safe_client_refuses_a_private_literal_before_sending() {
        let client = SafeClient::new(&private_off(), |b| b).unwrap();
        let err = client.get("http://127.0.0.1:9/").unwrap_err();
        assert_eq!(err.host, "127.0.0.1");
        assert!(client.get("http://example.com/").is_ok());
        assert!(client.get("http://1.1.1.1/").is_ok());
        let open = crate::common::test_db::test_config(&std::env::temp_dir());
        let tests_only = SafeClient::new(&open, |b| b).unwrap();
        assert!(tests_only.get("http://127.0.0.1:9/").is_ok());
    }

    /// Security review: a system proxy would resolve only the proxy's name, never the
    /// target's, skipping the filter; the safe client ignores proxy settings.
    #[test]
    fn the_safe_client_ignores_proxy_settings() {
        let src = include_str!("safe_fetch.rs");
        // The definition, not this test's own text (#42 review: the old `pub fn`
        // pattern matched only itself once the function went private).
        let defs: Vec<&str> = src.split("\nfn client_builder(config: &Config)").collect();
        assert_eq!(defs.len(), 2, "exactly one client_builder definition");
        let body = defs[1];
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(body.contains(".no_proxy()"), "{body}");
    }

    /// A redirect to a private IP literal is refused, and the target is never asked.
    #[tokio::test]
    async fn client_refuses_a_redirect_to_a_private_literal() {
        use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};
        let target = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&target)
            .await;
        let hop = format!("http://127.0.0.1:{}/x.mp3", target.address().port());
        // The real builder (#33 review): the start server is reached by the literal
        // 127.0.0.1, which reqwest connects to without the resolver, so only the
        // redirect policy can stop the hop.
        let client = client_builder(&private_off()).build().unwrap();
        let start = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(302).insert_header("location", hop.as_str()))
            .mount(&start)
            .await;
        let err = client.get(start.uri()).send().await.unwrap_err();
        assert!(err.is_redirect(), "{err:#}");
        assert!(is_blocked(&anyhow::Error::new(err)));
        target.verify().await;
    }
}
