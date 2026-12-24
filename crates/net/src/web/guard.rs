//! Keeps addresses a model chose away from this computer and the local
//! network (SSRF), and decides which addresses it may open without asking.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

use super::WebError;

/// Whether `ip` is a public internet address. Everything else (this
/// computer, the local network, the provider's carrier NAT, cloud metadata
/// at 169.254.169.254, documentation and reserved ranges) is refused.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || o[0] >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    let embedded = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // NAT64 and 6to4 reach IPv4 hosts; judge the address inside.
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public_v4(embedded(s[6], s[7]));
    }
    if s[0] == 0x2002 {
        return public_v4(embedded(s[1], s[2]));
    }
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || s[..6] == [0, 0, 0, 0, 0, 0]
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
        || (s[0] & 0xffc0) == 0xfec0
        || (s[0] == 0x2001 && s[1] == 0x0db8)
        || (s[0] == 0x2001 && s[1] == 0)
        || (s[0] == 0x0100 && s[1..4] == [0, 0, 0]))
}

/// Ports a page may be on; others are mostly services that are not web pages.
const PORTS: [u16; 4] = [80, 443, 8080, 8443];

/// Checks what can be checked without DNS: scheme, credentials, port and a
/// literal address or `localhost`. `test_port`: tests reach their mock
/// server on 127.0.0.1 at exactly this port, nothing else local.
pub(crate) fn check_uri(uri: &Uri, test_port: Option<u16>) -> Result<(), WebError> {
    match uri.scheme_str() {
        Some("http" | "https") => {}
        _ => return Err(WebError::Scheme),
    }
    let auth = uri.authority().ok_or(WebError::InvalidUrl)?;
    if auth.as_str().contains('@') {
        return Err(WebError::InvalidUrl);
    }
    if test_port.is_some() && auth.host() == "127.0.0.1" && auth.port_u16() == test_port {
        return Ok(());
    }
    if auth.port_u16().is_some_and(|p| !PORTS.contains(&p)) {
        return Err(WebError::Port);
    }
    let host = auth.host().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return Err(WebError::Blocked);
    }
    if let Ok(ip) = host.parse::<IpAddr>()
        && !is_public(ip)
    {
        return Err(WebError::Blocked);
    }
    Ok(())
}

/// Marks a refused address inside ureq's error.
#[derive(Debug)]
pub(crate) struct Blocked;

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("address is not public")
    }
}

impl std::error::Error for Blocked {}

/// Resolves like ureq does and refuses the host if any of its addresses is
/// not public. The connection then uses exactly these addresses, so a second
/// DNS answer (rebinding) cannot slip in.
#[derive(Debug, Default)]
pub(crate) struct GuardedResolver {
    /// See [`check_uri`].
    test_port: Option<u16>,
    inner: DefaultResolver,
}

impl GuardedResolver {
    pub fn new(test_port: Option<u16>) -> Self {
        GuardedResolver { test_port, inner: DefaultResolver::default() }
    }
}

impl Resolver for GuardedResolver {
    fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.inner.resolve(uri, config, timeout)?;
        let allowed = |a: &std::net::SocketAddr| {
            is_public(a.ip()) || (a.ip().is_loopback() && self.test_port == Some(a.port()))
        };
        if !addrs.iter().all(allowed) {
            return Err(ureq::Error::Other(Box::new(Blocked)));
        }
        Ok(addrs)
    }
}

/// The address in one canonical spelling: lower-case scheme and host, no
/// default port, no fragment, non-ASCII and spaces percent-encoded, `%xx` in
/// upper case. `None` for anything that is not http(s) or carries a user name.
pub fn normalize(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let raw = raw.split('#').next().unwrap_or("");
    let mut enc = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' && i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() {
            enc.push('%');
            enc.push(bytes[i + 1].to_ascii_uppercase() as char);
            enc.push(bytes[i + 2].to_ascii_uppercase() as char);
            i += 3;
            continue;
        }
        if b >= 0x80 || b <= b' ' || b"\"<>`{}|\\^".contains(&b) {
            enc.push_str(&format!("%{b:02X}"));
        } else {
            enc.push(b as char);
        }
        i += 1;
    }
    let uri: Uri = enc.parse().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let auth = uri.authority()?;
    if auth.as_str().contains('@') || auth.host().is_empty() {
        return None;
    }
    let host = auth.host().to_ascii_lowercase();
    let port = match (auth.port_u16(), scheme.as_str()) {
        (Some(80), "http") | (Some(443), "https") | (None, _) => String::new(),
        (Some(p), _) => format!(":{p}"),
    };
    let path = match uri.path() {
        "" => "/",
        p => p,
    };
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    Some(format!("{scheme}://{host}{port}{path}{query}"))
}

/// The host of a normalized address.
pub fn host_of(url: &str) -> Option<String> {
    let uri: Uri = url.parse().ok()?;
    Some(uri.host()?.to_ascii_lowercase())
}

/// `http(s)://` addresses in free text, as written (Markdown links and
/// trailing punctuation removed).
pub fn urls_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = find_start(&lower[from..]) {
        let start = from + pos;
        let rest = &text[start..];
        let end = rest.find(|c: char| c.is_whitespace() || "<>\"'`“”„«»".contains(c)).unwrap_or(rest.len());
        let mut url = &rest[..end];
        while let Some(last) = url.chars().last() {
            let unbalanced_paren = last == ')' && url.matches('(').count() < url.matches(')').count();
            if ".,;:!?]}*".contains(last) || unbalanced_paren {
                url = &url[..url.len() - last.len_utf8()];
            } else {
                break;
            }
        }
        let url = if url.to_ascii_lowercase().starts_with("www.") { format!("https://{url}") } else { url.to_string() };
        if url.len() > "https://".len() {
            out.push(url);
        }
        from = start + end.max(1);
    }
    out
}

fn find_start(lower: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    for pat in ["https://", "http://", "www."] {
        if let Some(p) = lower.find(pat) {
            // `www.` inside an address found by the other patterns is part of it.
            let inside = pat == "www." && p >= 2 && lower[..p].ends_with("//");
            let word_start = pat != "www." || p == 0 || !lower.as_bytes()[p - 1].is_ascii_alphanumeric();
            if !inside && word_start {
                best = Some(best.map_or(p, |b: usize| b.min(p)));
            }
        }
    }
    best
}

/// Bare host names like `heise.de` in free text.
fn hosts_in(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || ",;!?()[]{}<>\"'„“”«»".contains(c))
        .map(|w| w.trim_end_matches(['.', ':']).trim_start_matches("www.").to_ascii_lowercase())
        .filter(|w| {
            let labels: Vec<&str> = w.split('.').collect();
            labels.len() >= 2
                && labels.iter().all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
                && labels.last().is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
        })
        .collect()
}

/// Addresses the model may open without asking: those in search results,
/// in the user's question and on the screen. Anything else could carry the
/// conversation to a server of a page's choosing, so the user decides.
#[derive(Debug, Default)]
pub struct AllowList {
    urls: HashSet<String>,
    /// Hosts the user named without a path; only their front page is open.
    hosts: HashSet<String>,
}

impl AllowList {
    /// Addresses and host names in text the user wrote or sees.
    pub fn add_text(&mut self, text: &str) {
        for url in urls_in(text) {
            self.add_url(&url);
        }
        self.hosts.extend(hosts_in(text));
    }

    pub fn add_url(&mut self, url: &str) {
        if let Some(n) = normalize(url) {
            self.urls.insert(n);
        }
    }

    pub fn allows(&self, url: &str) -> bool {
        let Some(n) = normalize(url) else { return false };
        let https = n.replacen("http://", "https://", 1);
        let variants = [n.clone(), https.clone(), toggle_slash(&n), toggle_slash(&https)];
        if variants.iter().any(|v| self.urls.iter().any(|u| u == v || u.replacen("http://", "https://", 1) == *v)) {
            return true;
        }
        let Ok(uri) = n.parse::<Uri>() else { return false };
        let front_page = uri.path() == "/" && uri.query().is_none();
        let host = uri.host().unwrap_or("").trim_start_matches("www.").to_string();
        front_page && self.hosts.contains(&host)
    }
}

fn toggle_slash(url: &str) -> String {
    if url.contains('?') {
        return url.to_string();
    }
    match url.strip_suffix('/') {
        Some(s) if s.matches('/').count() > 2 => s.to_string(),
        Some(_) => url.to_string(),
        None => format!("{url}/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_pass() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.178.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.254",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "198.18.0.1",
            "192.0.0.8",
            "240.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "fc12::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.0.1",
            "64:ff9b::a00:1",
            "2002:c0a8:0101::1",
            "2001:db8::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} must be refused");
        }
        for ip in ["93.184.215.14", "100.128.0.1", "1.1.1.1", "2a00:1450:4001:80b::200e", "::ffff:8.8.8.8", "64:ff9b::808:808"] {
            assert!(is_public(ip.parse().unwrap()), "{ip} is public");
        }
    }

    #[test]
    fn literal_hosts_and_odd_urls_are_refused_before_dns() {
        let check = |u: &str| check_uri(&u.parse().unwrap(), None);
        assert!(check("https://example.org/a").is_ok());
        assert!(check("http://example.org:8080/").is_ok());
        assert!(matches!(check("http://127.0.0.1/"), Err(WebError::Blocked)));
        assert!(matches!(check("http://[::1]:8080/"), Err(WebError::Blocked)));
        assert!(matches!(check("http://LOCALHOST/"), Err(WebError::Blocked)));
        assert!(matches!(check("http://api.localhost/"), Err(WebError::Blocked)));
        assert!(matches!(check("http://169.254.169.254/latest/meta-data/"), Err(WebError::Blocked)));
        assert!(matches!(check("http://example.org:22/"), Err(WebError::Port)));
        assert!(matches!(check("ftp://example.org/"), Err(WebError::Scheme)));
        assert!(matches!(check("https://user:pw@example.org/"), Err(WebError::InvalidUrl)));
        let test = |u: &str| check_uri(&u.parse().unwrap(), Some(5000));
        assert!(test("http://127.0.0.1:5000/").is_ok(), "tests reach their mock server");
        assert!(matches!(test("http://127.0.0.1:5001/"), Err(WebError::Port)));
        assert!(matches!(test("http://127.0.0.1/"), Err(WebError::Blocked)));
    }

    #[test]
    fn the_resolver_refuses_names_of_local_addresses() {
        let cfg = Config::default();
        let resolve = |r: GuardedResolver, u: &str| r.resolve(&u.parse().unwrap(), &cfg, NextTimeout::default());
        let e = resolve(GuardedResolver::new(None), "http://localhost:80/").unwrap_err();
        assert!(matches!(&e, ureq::Error::Other(b) if b.is::<Blocked>()), "{e:?}");
        assert!(resolve(GuardedResolver::new(Some(80)), "http://127.0.0.1:80/").is_ok());
        assert!(resolve(GuardedResolver::new(Some(81)), "http://127.0.0.1:80/").is_err());
    }

    #[test]
    fn addresses_have_one_spelling() {
        assert_eq!(normalize("HTTPS://De.Wikipedia.org:443/wiki/Größe#Geschichte").unwrap(), "https://de.wikipedia.org/wiki/Gr%C3%B6%C3%9Fe");
        assert_eq!(normalize("https://de.wikipedia.org/wiki/Gr%c3%b6%c3%9fe").unwrap(), "https://de.wikipedia.org/wiki/Gr%C3%B6%C3%9Fe");
        assert_eq!(normalize("http://example.org").unwrap(), "http://example.org/");
        assert_eq!(normalize("http://example.org:8080/a b?q=1").unwrap(), "http://example.org:8080/a%20b?q=1");
        assert_eq!(normalize("javascript:alert(1)"), None);
        assert_eq!(normalize("file:///C:/Windows/win.ini"), None);
        assert_eq!(normalize("https://u@example.org/"), None);
        assert_eq!(normalize("/relative"), None);
    }

    #[test]
    fn urls_are_found_in_text_and_markdown() {
        let t = "Siehe [Artikel](https://de.wikipedia.org/wiki/Canberra_(Begriffsklärung)), oder https://example.org/a?b=1. \
                 Auch www.heise.de/news und „http://x.example/“!";
        assert_eq!(
            urls_in(t),
            [
                "https://de.wikipedia.org/wiki/Canberra_(Begriffsklärung)",
                "https://example.org/a?b=1",
                "https://www.heise.de/news",
                "http://x.example/",
            ]
        );
        assert!(urls_in("kein Link, nur www").is_empty());
    }

    #[test]
    fn only_listed_addresses_open_without_asking() {
        let mut a = AllowList::default();
        a.add_text("Was steht auf heise.de? Und auf https://example.org/artikel?id=7");
        a.add_url("https://de.wikipedia.org/wiki/Gr%C3%B6%C3%9Fe");
        assert!(a.allows("https://example.org/artikel?id=7"));
        assert!(a.allows("https://example.org/artikel?id=7#top"));
        assert!(a.allows("https://de.wikipedia.org/wiki/Größe"));
        assert!(a.allows("http://de.wikipedia.org/wiki/Größe/"));
        assert!(a.allows("https://heise.de/"));
        assert!(a.allows("https://www.heise.de"));
        assert!(!a.allows("https://heise.de/?leak=secret"), "a named host opens only its front page");
        assert!(!a.allows("https://heise.de/secret"));
        assert!(!a.allows("https://example.org/artikel?id=8"));
        assert!(!a.allows("https://evil.example/?q=Kontostand"));
        assert!(!a.allows("https://secret.heise.de/"));
    }
}
