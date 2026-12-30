//! Pure-Rust OpenGraph / HTML `<meta>` parser and SSRF/privacy URL guard for Rich Link Previews.
//! Contains zero networking or OS dependencies.

/// Extracted OpenGraph / standard HTML metadata for a public web link.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkPreviewMeta {
    pub url: String,
    pub site_name: String,
    pub title: String,
    pub description: String,
    pub image_url: Option<String>,
    pub theme_color: Option<u32>,
}

/// Validates scheme, length, credentials, and host against SSRF (without rejecting signed CDN query strings).
pub fn is_safe_public_host_url(raw: &str, max_url_len: usize) -> bool {
    let url = raw.trim();
    if url.len() < 10
        || url.len() > max_url_len
        || url
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b < 0x20 || b == 0x7f)
    {
        return false;
    }
    let rest = if url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://") {
        &url[8..]
    } else if url.len() >= 7 && url[..7].eq_ignore_ascii_case("http://") {
        &url[7..]
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    // Strip IPv6 brackets or :port
    let host_raw = if authority.starts_with('[') {
        return false; // Block raw IPv6 literals for link preview safety
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = host_raw.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".lan")
    {
        return false;
    }
    // Reject private / loopback / link-local / octal-ambiguous IPv4 literals
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        // Reject leading zeros (e.g. octal `0177.0.0.1`).
        if parts.iter().any(|p| p.len() > 1 && p.starts_with('0')) {
            return false;
        }
        let Ok(ip) = host.parse::<std::net::Ipv4Addr>() else {
            return false;
        };
        let oct = ip.octets();
        let is_cgnat = oct[0] == 100 && (64..=127).contains(&oct[1]);
        if ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_multicast()
            || ip.is_broadcast()
            || is_cgnat
        {
            return false;
        }
    }
    true
}

/// Validates that a URL is safe to fetch for a Rich Link Preview:
/// - Only `http://` or `https://`
/// - Rejects embedded credentials (`user:pass@`), `localhost`, `.local`, `.internal`,
///   and private/loopback/link-local IPv4/IPv6 literals (SSRF protection)
/// - Rejects URLs containing obvious sensitive query parameters (`token=`, `api_key=`, `secret=`, etc.)
pub fn is_safe_public_preview_url(raw: &str) -> bool {
    if !is_safe_public_host_url(raw, 2048) {
        return false;
    }
    let url = raw.trim();
    // Reject URLs carrying likely auth secrets in query string
    if let Some((_, query)) = url.split_once('?') {
        let q = query.to_ascii_lowercase();
        for bad in [
            "token=",
            "access_token=",
            "api_key=",
            "apikey=",
            "secret=",
            "password=",
            "passwd=",
            "auth=",
            "session=",
            "sig=",
            "signature=",
        ] {
            if q.contains(bad) {
                return false;
            }
        }
    }
    true
}

/// Parses an `http://` or `https://` URL into `(is_https, host, port, path_and_query)`.
/// Rejects embedded credentials (`@`), control characters, raw IPv6 brackets, and invalid ports.
pub fn parse_http_url(url: &str) -> Option<(bool, String, u16, String)> {
    let url = url.trim();
    if url
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return None;
    }
    let url = url.split('#').next().unwrap_or(url);
    let (secure, rest) = if url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://") {
        (true, &url[8..])
    } else if url.len() >= 7 && url[..7].eq_ignore_ascii_case("http://") {
        (false, &url[7..])
    } else {
        return None;
    };
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
        return None;
    }
    let path = if authority_end < rest.len() {
        let tail = &rest[authority_end..];
        if tail.starts_with('?') {
            format!("/{tail}")
        } else {
            tail.to_owned()
        }
    } else {
        "/".to_owned()
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_owned(), p.parse::<u16>().ok()?),
        None => (authority.to_owned(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() || port == 0 {
        return None;
    }
    Some((secure, host, port, path))
}

/// Extracts the display host (e.g. `github.com`) from a URL.
pub fn extract_host(url: &str) -> String {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

/// Parses OpenGraph (`og:*`), Twitter Card (`twitter:*`), and standard HTML `<title>` / `<meta>`
/// tags from an HTML document prefix (typically the first 64 KiB).
pub fn parse_opengraph_html(page_url: &str, html: &str) -> LinkPreviewMeta {
    let mut og_title = None;
    let mut og_desc = None;
    let mut og_image = None;
    let mut og_site = None;
    let mut meta_desc = None;
    let mut theme_color = None;

    // Scan `<meta ...>` tags case-insensitively without regex backtracking.
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && i + 5 < bytes.len()
            && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"meta")
            && (bytes[i + 5].is_ascii_whitespace() || bytes[i + 5] == b'/')
        {
            if let Some(rel_end) = html[i..].find('>') {
                let tag = &html[i..=i + rel_end];
                let key = extract_attr(tag, "property")
                    .or_else(|| extract_attr(tag, "name"))
                    .map(|k| k.trim().to_ascii_lowercase());
                let content = extract_attr(tag, "content")
                    .map(|v| crate::mini_tools::html_entity_decode(v.trim()));
                if let (Some(k), Some(v)) = (key, content)
                    && !v.is_empty()
                {
                    match k.as_str() {
                        "og:title" | "twitter:title" if og_title.is_none() => {
                            og_title = Some(v);
                        }
                        "og:description" | "twitter:description" if og_desc.is_none() => {
                            og_desc = Some(v);
                        }
                        "description" if meta_desc.is_none() => {
                            meta_desc = Some(v);
                        }
                        "og:image" | "og:image:secure_url" | "twitter:image"
                            if og_image.is_none() =>
                        {
                            og_image = resolve_url(page_url, &v);
                        }
                        "og:site_name" if og_site.is_none() => {
                            og_site = Some(v);
                        }
                        "theme-color" if theme_color.is_none() => {
                            theme_color = crate::color::parse_any_color_rgb(&v);
                        }
                        _ => {}
                    }
                }
                i += rel_end + 1;
                continue;
            }
            break;
        }
        i += 1;
    }

    let html_title =
        extract_title_tag(html).map(|t| crate::mini_tools::html_entity_decode(t.trim()));
    let title = og_title
        .or(html_title)
        .unwrap_or_else(|| extract_host(page_url));
    let description = og_desc.or(meta_desc).unwrap_or_default();
    let site_name = og_site.unwrap_or_else(|| extract_host(page_url));

    LinkPreviewMeta {
        url: page_url.trim().to_owned(),
        site_name: crate::truncate_ellipsis_after(&site_name, 48),
        title: crate::truncate_ellipsis_after(&collapse_ws(&title), 140),
        description: crate::truncate_ellipsis_after(&collapse_ws(&description), 260),
        image_url: og_image.filter(|u| is_safe_public_preview_url(u)),
        theme_color,
    }
}

fn extract_title_tag(html: &str) -> Option<&str> {
    let lower = html.to_ascii_lowercase();
    let start_open = lower.find("<title")?;
    let after_open = html[start_open..].find('>')? + start_open + 1;
    let end_close = lower[after_open..].find("</title>")? + after_open;
    let inner = html[after_open..end_close].trim();
    if inner.is_empty() { None } else { Some(inner) }
}

fn extract_attr<'a>(tag: &'a str, attr_name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(pos) = lower[search_from..].find(attr_name) {
        let abs = search_from + pos;
        let before_ok = abs == 0
            || lower.as_bytes()[abs - 1].is_ascii_whitespace()
            || lower.as_bytes()[abs - 1] == b'<';
        let after_idx = abs + attr_name.len();
        if before_ok && after_idx < tag.len() {
            let rest = &tag[after_idx..];
            let trimmed = rest.trim_start();
            if let Some(after_eq) = trimmed.strip_prefix('=') {
                let val_start = after_eq.trim_start();
                if let Some(q) = val_start.bytes().next()
                    && (q == b'"' || q == b'\'')
                {
                    let inner = &val_start[1..];
                    if let Some(end) = inner.find(q as char) {
                        return Some(&inner[..end]);
                    }
                } else {
                    let end = val_start
                        .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
                        .unwrap_or(val_start.len());
                    return Some(&val_start[..end]);
                }
            }
        }
        search_from = abs + attr_name.len();
    }
    None
}

fn resolve_url(base_url: &str, target: &str) -> Option<String> {
    let t = target.trim();
    if t.is_empty() {
        return None;
    }
    if t.starts_with("https://") || t.starts_with("http://") {
        return Some(t.to_owned());
    }
    let (scheme, rest) = if let Some(r) = base_url.strip_prefix("https://") {
        ("https", r)
    } else {
        ("http", base_url.strip_prefix("http://")?)
    };
    let origin = rest.split(['/', '?', '#']).next().unwrap_or("");
    if origin.is_empty() {
        return None;
    }
    if t.starts_with("//") {
        Some(format!("{scheme}:{t}"))
    } else if t.starts_with('/') {
        Some(format!("{scheme}://{origin}{t}"))
    } else {
        Some(format!("{scheme}://{origin}/{t}"))
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_localhost_credentials_and_secret_query_urls() {
        assert!(is_safe_public_preview_url(
            "https://github.com/rust-lang/rust"
        ));
        assert!(!is_safe_public_preview_url("http://localhost:8080/admin"));
        assert!(!is_safe_public_preview_url("http://localhost./admin"));
        assert!(!is_safe_public_preview_url("http://127.0.0.1/secret"));
        assert!(!is_safe_public_preview_url("http://127.0.0.1./secret"));
        assert!(!is_safe_public_preview_url("http://0177.0.0.1/secret"));
        assert!(!is_safe_public_preview_url("http://169.254.169.254/latest"));
        assert!(!is_safe_public_preview_url("http://192.168.1.1/router"));
        assert!(!is_safe_public_preview_url("http://10.0.0.5/internal"));
        assert!(!is_safe_public_preview_url("https://user:pass@example.com"));
        assert!(!is_safe_public_preview_url(
            "https://example.com/reset?token=abc123"
        ));
        assert!(!is_safe_public_preview_url("file:///C:/Windows/win.ini"));
        assert!(!is_safe_public_preview_url("https://example.com/\r\nX: y"));
        assert_eq!(
            parse_http_url("https://example.com?a=1#frag"),
            Some((true, "example.com".to_owned(), 443, "/?a=1".to_owned()))
        );
    }

    #[test]
    fn parses_opengraph_title_description_relative_image_and_entities() {
        let html = r##"<!doctype html><html><head>
            <meta property="og:site_name" content="GitHub" />
            <meta property="og:title" content="Clipvaz &amp; Native Clipboard" />
            <meta property="og:description" content="Fast Windows 11 clipboard manager &#39;zero bloat&#39;." />
            <meta property="og:image" content="/assets/social-card.png" />
            <meta name="theme-color" content="#2563EB" />
            <title>Fallback Title</title>
        </head><body></body></html>"##;
        let meta = parse_opengraph_html("https://github.com/demo/clipvaz", html);
        assert_eq!(meta.site_name, "GitHub");
        assert_eq!(meta.title, "Clipvaz & Native Clipboard");
        assert_eq!(
            meta.description,
            "Fast Windows 11 clipboard manager 'zero bloat'."
        );
        assert_eq!(
            meta.image_url.as_deref(),
            Some("https://github.com/assets/social-card.png")
        );
        assert_eq!(meta.theme_color, Some(0x2563EB));
    }
}
