//! Fetch operator-requested web pages as untrusted text.
//!
//! The URL policy rejects non-http(s) schemes, embedded credentials, and
//! private or loopback destinations. DNS answers are checked before each
//! connection and the resolved address is pinned so a second lookup cannot
//! smuggle in an internal address. Redirects are followed manually so every
//! hop passes the same checks and the chain stays within a small cap.
use crate::provider::visible;
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::{Client, Url, header};
use std::{
    env,
    future::Future,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::time::Instant;

pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 3;
pub const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TEXT: usize = 128 * 1024;
pub const SEARCH_ENV: &str = "TOTEM_SEARCH_URL";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub url: String,
    pub title: Option<String>,
    pub text: String,
}

fn host_of(url: &Url) -> Result<String> {
    let raw = url.host_str().context("URL needs a host")?;
    let host = raw
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    ensure!(!host.is_empty(), "URL needs a host");
    Ok(host)
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(o[0] == 0
        || o[0] == 10
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (o[1] & 0xf0) == 16)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 224)
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_v4(v4);
            }
            let s = v6.segments();
            let first = s[0];
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || (first & 0xffc0) == 0xfec0
                || (s[0] == 0x2001 && s[1] == 0x0db8))
        }
    }
}

fn loopback_host(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Policy for a page the user asked to fetch: http(s) only, no credentials,
/// and never a private or loopback destination.
pub fn validate(raw: &str) -> Result<Url> {
    let url = Url::parse(raw.trim()).context("Use a full http(s) URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "Only http and https URLs can be fetched."
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "URLs with embedded credentials are not supported."
    );
    let host = host_of(&url)?;
    match host.parse::<IpAddr>() {
        Ok(ip) => ensure!(
            public_ip(ip),
            "Refusing to fetch a private or loopback address ({host})."
        ),
        Err(_) => ensure!(
            !loopback_host(&host),
            "Refusing to fetch a local host ({host})."
        ),
    }
    Ok(url)
}

/// Decide the next URL for a redirect response. Rejects chains longer than
/// `MAX_REDIRECTS` and applies the same URL policy to every hop.
///
/// `followed` is the number of redirects already followed.
pub fn redirect(location: &str, current: &Url, followed: usize) -> Result<Url> {
    ensure!(
        followed < MAX_REDIRECTS,
        "Too many redirects (limit {MAX_REDIRECTS})."
    );
    let location = location.trim();
    ensure!(
        !location.is_empty(),
        "Redirect response has an empty Location."
    );
    let next = current
        .join(location)
        .with_context(|| format!("Invalid redirect URL: {location}"))?;
    validate(next.as_str())
}

/// Build the search URL from an operator-supplied template containing
/// `{query}`. The query is percent-encoded. The endpoint must be https unless
/// it is on this machine (taken as an explicit trust decision by the operator).
pub fn search_endpoint(template: &str, query: &str) -> Result<Url> {
    let query = query.trim();
    ensure!(!query.is_empty(), "Type what to search for.");
    ensure!(
        template.contains("{query}"),
        "{SEARCH_ENV} must contain a {{query}} placeholder, for example https://search.example/search?q={{query}}"
    );
    let filled = template.trim().replace("{query}", &quote(query));
    let url = Url::parse(&filled).with_context(|| format!("{SEARCH_ENV} is not a valid URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "{SEARCH_ENV} must be an http or https URL."
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "{SEARCH_ENV} must not embed credentials."
    );
    let host = host_of(&url)?;
    let local = loopback_host(&host);
    ensure!(
        url.scheme() == "https" || local,
        "{SEARCH_ENV} must use https unless it points to the local machine."
    );
    if let Ok(ip) = host.parse::<IpAddr>() {
        ensure!(
            public_ip(ip) || ip.is_loopback(),
            "{SEARCH_ENV} must not point to a private address ({host})."
        );
    }
    Ok(url)
}

pub fn search_config() -> Result<String> {
    env::var(SEARCH_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .with_context(|| {
            format!(
                "Web search is not configured. Set {SEARCH_ENV} to a search endpoint that contains {{query}}, for example https://search.example/search?q={{query}}"
            )
        })
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for &byte in text.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn before<F: Future>(deadline: Instant, future: F) -> Result<F::Output> {
    tokio::time::timeout_at(deadline, future)
        .await
        .map_err(|_| anyhow!("Web request timed out after {} seconds.", TIMEOUT.as_secs()))
}

async fn resolve(deadline: Instant, url: &Url, allow_loopback: bool) -> Result<Vec<SocketAddr>> {
    let host = host_of(url)?;
    let port = url.port_or_known_default().context("URL needs a port")?;
    let addrs: Vec<SocketAddr> = before(deadline, tokio::net::lookup_host((host.as_str(), port)))
        .await?
        .with_context(|| format!("Cannot resolve {host}"))?
        .collect();
    ensure!(!addrs.is_empty(), "Cannot resolve {host}");
    for addr in &addrs {
        let ip = addr.ip();
        ensure!(
            public_ip(ip) || (allow_loopback && ip.is_loopback()),
            "Refusing to connect to {host}: it resolves to a private or loopback address ({ip})."
        );
    }
    Ok(addrs)
}

fn client(host: &str, addrs: &[SocketAddr]) -> Result<Client> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("totemcli/", env!("CARGO_PKG_VERSION")))
        .timeout(TIMEOUT);
    if host.parse::<IpAddr>().is_err() {
        builder = builder.resolve_to_addrs(host, addrs);
    }
    builder.build().context("Cannot build an HTTP client")
}

fn readable_kind(kind: &str) -> bool {
    kind.is_empty()
        || kind.starts_with("text/")
        || matches!(
            kind,
            "application/json" | "application/xml" | "application/javascript"
        )
        || kind.ends_with("+json")
        || kind.ends_with("+xml")
}

fn looks_like_html(raw: &str) -> bool {
    let head: String = raw
        .chars()
        .take(1024)
        .collect::<String>()
        .to_ascii_lowercase();
    [
        "<!doctype html",
        "<html",
        "<body",
        "<div",
        "<p>",
        "<article",
        "<main",
    ]
    .iter()
    .any(|tag| head.contains(tag))
}

async fn get(start: Url, allow_loopback_host: Option<&str>) -> Result<Page> {
    let deadline = Instant::now() + TIMEOUT;
    let mut url = start;
    let mut followed = 0usize;
    loop {
        let host = host_of(&url)?;
        let allow_loopback = allow_loopback_host == Some(host.as_str());
        let addrs = resolve(deadline, &url, allow_loopback).await?;
        let http = client(&host, &addrs)?;
        let response = before(
            deadline,
            http.get(url.clone())
                .header(header::ACCEPT, "text/html, text/plain;q=0.9, */*;q=0.1")
                .send(),
        )
        .await?
        .with_context(|| format!("Cannot reach {host}"))?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .context("Redirect response is missing a Location header.")?;
            url = redirect(location, &url, followed)?;
            followed += 1;
            continue;
        }
        ensure!(
            response.status().is_success(),
            "Request failed with HTTP {}.",
            response.status().as_u16()
        );
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        ensure!(
            readable_kind(&kind),
            "Unsupported content type {kind}. /fetch reads HTML and text."
        );
        let mut response = response;
        let mut body = Vec::new();
        loop {
            let chunk = before(deadline, response.chunk()).await??;
            let Some(chunk) = chunk else { break };
            ensure!(
                body.len() + chunk.len() <= MAX_BYTES,
                "The page exceeds the 2 MB limit."
            );
            body.extend_from_slice(&chunk);
        }
        let raw: String = String::from_utf8_lossy(&body)
            .chars()
            .filter(|&c| visible(c))
            .collect();
        let is_html = kind.contains("html") || (kind.is_empty() && looks_like_html(&raw));
        let (title, mut text) = if is_html {
            (html_title(&raw), readable(&raw))
        } else {
            (None, tidy(&raw))
        };
        ensure!(!text.trim().is_empty(), "The page has no readable text.");
        if text.len() > MAX_TEXT {
            let mut cut = MAX_TEXT;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str("\n…(truncated)");
        }
        return Ok(Page {
            url: url.to_string(),
            title,
            text,
        });
    }
}

/// Fetch a public page and return its readable text.
pub async fn fetch(raw: &str) -> Result<Page> {
    let url = validate(raw)?;
    get(url, None).await
}

/// Search through the endpoint configured in `TOTEM_SEARCH_URL`.
pub async fn search(query: &str) -> Result<Page> {
    let template = search_config()?;
    let url = search_endpoint(&template, query)?;
    let host = host_of(&url)?;
    let allow = loopback_host(&host).then_some(host);
    get(url, allow.as_deref()).await
}

// --- HTML to readable text -------------------------------------------------

/// Convert HTML to readable plain text without a parser dependency: drop
/// scripts/styles, keep block boundaries as newlines, decode common entities
/// and collapse whitespace.
pub fn readable(html: &str) -> String {
    let mut cleaned = html.to_owned();
    for tag in ["script", "style", "noscript", "template", "svg", "title"] {
        cleaned = strip_element(&cleaned, tag);
    }
    let text = strip_tags(&cleaned);
    normalize(&decode(&text))
}

fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let gt = lower[start..].find('>')? + start;
    let end = lower[gt..].find("</title>")? + gt;
    let title = normalize(&decode(&html[gt + 1..end]));
    (!title.is_empty()).then_some(title)
}

fn strip_element(html: &str, tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while let Some(rel) = lower[i..].find(&open) {
        let start = i + rel;
        let after = lower
            .as_bytes()
            .get(start + open.len())
            .copied()
            .unwrap_or(b'>');
        let boundary = after == b'>' || after == b'/' || after.is_ascii_whitespace();
        if !boundary {
            let next = start + open.len();
            out.push_str(&html[i..next]);
            i = next;
            continue;
        }
        out.push_str(&html[i..start]);
        let Some(gt) = lower[start..].find('>') else {
            i = html.len();
            break;
        };
        let body = start + gt + 1;
        match lower[body..].find(&close) {
            Some(end) => {
                let end = body + end;
                i = lower[end..].find('>').map_or(html.len(), |gt| end + gt + 1);
            }
            None => i = html.len(),
        }
        out.push(' ');
    }
    out.push_str(&html[i.min(html.len())..]);
    out
}

const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "br",
    "li",
    "ul",
    "ol",
    "tr",
    "td",
    "th",
    "table",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "section",
    "article",
    "header",
    "footer",
    "main",
    "nav",
    "aside",
    "pre",
    "blockquote",
    "hr",
    "dt",
    "dd",
    "figcaption",
    "form",
];

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while i < html.len() {
        let ch = html[i..].chars().next().unwrap();
        if ch != '<' {
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if html[i..].starts_with("<!--") {
            i = match html[i + 4..].find("-->") {
                Some(end) => i + 4 + end + 3,
                None => html.len(),
            };
            continue;
        }
        match html[i..].find('>') {
            Some(rel) => {
                let tag = &html[i + 1..i + rel];
                let name: String = tag
                    .trim_start_matches('/')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if BLOCK_TAGS.contains(&name.as_str()) {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
                i += rel + 1;
            }
            None => {
                out.push('<');
                i += 1;
            }
        }
    }
    out
}

fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(rel) = text[i..].find('&') {
        let start = i + rel;
        out.push_str(&text[i..start]);
        let rest = &text[start..];
        let semi = rest[..rest.len().min(12)].find(';');
        let decoded = semi.and_then(|semi| {
            let entity = &rest[1..semi];
            let ch = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                "mdash" | "ndash" => Some('—'),
                "hellip" => Some('…'),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            }?;
            let ch = if ch.is_control() { ' ' } else { ch };
            Some((semi, ch))
        });
        match decoded {
            Some((semi, ch)) => {
                out.push(ch);
                i = start + semi + 1;
            }
            None => {
                out.push('&');
                i = start + 1;
            }
        }
    }
    out.push_str(&text[i..]);
    out
}

fn normalize(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            if lines.last().is_some_and(|line| !line.is_empty()) {
                lines.push(line);
            }
        } else {
            lines.push(line);
        }
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// Trim trailing whitespace and collapse long blank runs, keeping indentation.
fn tidy(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        let line = line.trim_end();
        if line.trim().is_empty() {
            if out.last().is_some_and(|prev| !prev.is_empty()) {
                out.push("");
            }
        } else {
            out.push(line);
        }
    }
    while out.last().is_some_and(|line| line.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_rejects_private_loopback_and_non_http_urls() {
        for url in [
            "http://127.0.0.1/",
            "http://127.0.0.1:8080/admin",
            "http://localhost/",
            "http://localhost:3000/",
            "http://api.localhost/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://0.0.0.0/",
            "http://10.0.0.5/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
            "file:///etc/passwd",
            "ftp://example.com/a",
            "data:text/html,hello",
            "javascript:alert(1)",
            "http://user:pass@example.com/",
            "not a url",
            "",
        ] {
            assert!(validate(url).is_err(), "{url:?} must be rejected");
        }
    }

    #[test]
    fn policy_accepts_public_http_urls() {
        for url in [
            "https://example.com/",
            "https://example.com/docs/page?q=1#frag",
            "http://example.com/page",
            "https://93.184.216.34/",
            "https://[2606:2800:220:1:248:1893:25c8:1946]/",
        ] {
            assert!(validate(url).is_ok(), "{url:?} must be accepted");
        }
    }

    #[test]
    fn redirect_chain_stops_after_the_cap() {
        let base = Url::parse("https://example.com/a/b").unwrap();
        assert_eq!(
            redirect("../c", &base, 0).unwrap().as_str(),
            "https://example.com/c"
        );
        for followed in 0..MAX_REDIRECTS {
            let next = redirect("/next", &base, followed).unwrap();
            assert_eq!(next.as_str(), "https://example.com/next");
        }
        let err = redirect("/next", &base, MAX_REDIRECTS).unwrap_err();
        assert!(
            err.to_string().contains("Too many redirects"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn redirect_targets_pass_the_url_policy() {
        let base = Url::parse("https://example.com/").unwrap();
        for location in [
            "http://127.0.0.1/secret",
            "file:///etc/passwd",
            "//localhost/admin",
            "http://10.1.2.3/",
        ] {
            assert!(
                redirect(location, &base, 0).is_err(),
                "{location:?} must be rejected"
            );
        }
        assert!(redirect("https://example.org/x", &base, 0).is_ok());
        assert!(redirect("/relative", &base, 0).is_ok());
    }

    #[test]
    fn search_endpoint_needs_placeholder_and_encodes_the_query() {
        assert!(search_endpoint("https://search.example/find", "rust").is_err());
        assert!(search_endpoint("https://search.example/?q={query}", "").is_err());
        let url = search_endpoint(
            "https://search.example/search?q={query}&n=5",
            "rust async web",
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            "https://search.example/search?q=rust%20async%20web&n=5"
        );
        assert!(search_endpoint("http://search.example/?q={query}", "x").is_err());
        let local = search_endpoint("http://127.0.0.1:8080/search?q={query}", "x");
        assert!(local.is_ok());
        assert!(search_endpoint("file:///tmp/x?q={query}", "x").is_err());
    }

    #[test]
    fn readable_text_strips_markup_scripts_and_entities() {
        let html = r#"<!doctype html><html><head><title>Fish &amp; Chips</title>
            <style>body { color: red }</style></head>
            <body><!-- hidden --><h1>Heading</h1>
            <script>if (a < b) { alert("x") }</script>
            <p>First <b>bold</b> &lt;line&gt;</p><p>Second&nbsp;line</p>
            </body></html>"#;
        assert_eq!(html_title(html).as_deref(), Some("Fish & Chips"));
        let text = readable(html);
        assert!(!text.contains("color: red"), "{text}");
        assert!(!text.contains("alert"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
        assert!(!text.contains("</"), "{text}");
        assert!(!text.contains("<p"), "{text}");
        assert!(text.contains("Heading"), "{text}");
        assert!(text.contains("First bold <line>"), "{text}");
        assert!(text.contains("Second line"), "{text}");
    }
}
