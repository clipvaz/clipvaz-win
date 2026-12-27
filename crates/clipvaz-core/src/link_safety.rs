//! 2-Layer Privacy-First Link Threat Guard (`clipvaz-core`).
//! - Layer 1: Zero-network local heuristics (Punycode/IDN spoofing, brand-impersonation subdomains,
//!   direct executable downloads, embedded credentials, raw IP, unencrypted HTTP login, URL shorteners).
//! - Layer 2: Offline-cached public threat feeds (OpenPhish + URLhaus) matched 100% locally in RAM
//!   so user URLs are NEVER transmitted to any third-party scanning API.

use std::collections::HashSet;

const MAX_FEED_ENTRIES: usize = 25_000;
/// 12-hour TTL for offline threat feed cache.
pub const THREAT_FEED_TTL_SECS: u64 = 12 * 3600;

/// Risk classification for a clipboard URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinkRiskLevel {
    Safe,
    Caution,
    Danger,
}

/// Result of assessing a URL against local heuristics and the offline threat feed index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSafetyReport {
    pub level: LinkRiskLevel,
    pub primary_reason: Option<&'static str>,
    pub block_og_fetch: bool,
}

impl LinkSafetyReport {
    pub fn safe() -> Self {
        Self {
            level: LinkRiskLevel::Safe,
            primary_reason: None,
            block_og_fetch: false,
        }
    }
}

/// In-memory offline index built from OpenPhish & URLhaus plain-text feeds.
#[derive(Debug, Clone, Default)]
pub struct ThreatFeedIndex {
    urls: HashSet<String>,
    hosts: HashSet<String>,
    pub updated_epoch_secs: u64,
}

impl ThreatFeedIndex {
    /// Parses one or more newline-delimited threat feeds (`#` comments ignored, bounded to 25k entries).
    pub fn from_feed_text(raw: &str, updated_epoch_secs: u64) -> Self {
        let mut urls = HashSet::new();
        let mut hosts = HashSet::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
                continue;
            }
            let norm = trimmed.trim_end_matches('/').to_ascii_lowercase();
            if let Some(host) = extract_raw_host(&norm)
                && !is_major_shared_host(&host)
            {
                hosts.insert(host);
            }
            urls.insert(norm);
            if urls.len() >= MAX_FEED_ENTRIES {
                break;
            }
        }
        Self {
            urls,
            hosts,
            updated_epoch_secs,
        }
    }

    pub fn is_stale(&self, now_secs: u64) -> bool {
        self.updated_epoch_secs == 0
            || now_secs.saturating_sub(self.updated_epoch_secs) >= THREAT_FEED_TTL_SECS
    }

    pub fn len(&self) -> usize {
        self.urls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.urls.is_empty()
    }
}

/// Evaluates a URL using Layer 2 (offline threat feeds) and Layer 1 (zero-network heuristics).
pub fn assess_link_safety(raw_url: &str, feed: Option<&ThreatFeedIndex>) -> LinkSafetyReport {
    let url = raw_url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return LinkSafetyReport::safe();
    }
    let norm = url.trim_end_matches('/').to_ascii_lowercase();
    let is_http = norm.starts_with("http://");
    let rest = if is_http { &norm[7..] } else { &norm[8..] };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let path_and_query = &rest[authority.len()..];
    let path_only = path_and_query.split(['?', '#']).next().unwrap_or("");

    // Layer 2: Exact URL or host match in offline OpenPhish / URLhaus feed
    if let Some(idx) = feed {
        if idx.urls.contains(&norm) {
            return LinkSafetyReport {
                level: LinkRiskLevel::Danger,
                primary_reason: Some("Matched active phishing/malware feed (OpenPhish/URLhaus)"),
                block_og_fetch: true,
            };
        }
        if let Some(host) = extract_raw_host(&norm)
            && idx.hosts.contains(&host)
        {
            return LinkSafetyReport {
                level: LinkRiskLevel::Danger,
                primary_reason: Some("Domain flagged in active threat feed (OpenPhish/URLhaus)"),
                block_og_fetch: true,
            };
        }
    }

    // Layer 1a: Embedded credentials (`https://google.com@evil.com`)
    if authority.contains('@') {
        return LinkSafetyReport {
            level: LinkRiskLevel::Danger,
            primary_reason: Some("URL contains embedded credentials (@) — phishing risk"),
            block_og_fetch: true,
        };
    }

    let host = authority.split(':').next().unwrap_or("");

    // Layer 1b: Punycode / IDN homograph spoofing (`xn--...`)
    if host.split('.').any(|lbl| lbl.starts_with("xn--")) {
        return LinkSafetyReport {
            level: LinkRiskLevel::Danger,
            primary_reason: Some("Punycode / lookalike domain (IDN spoofing risk)"),
            block_og_fetch: true,
        };
    }

    // Layer 1c: Brand-impersonation subdomain (e.g. `paypal.com.evil.xyz`, `bca.co.id.verify.top`)
    if has_brand_impersonation_subdomain(host) {
        return LinkSafetyReport {
            level: LinkRiskLevel::Danger,
            primary_reason: Some("Suspicious brand-impersonation subdomain"),
            block_og_fetch: true,
        };
    }

    // Layer 1d: Direct executable / dangerous script download
    if has_dangerous_download_ext(path_only) {
        return LinkSafetyReport {
            level: LinkRiskLevel::Danger,
            primary_reason: Some("Direct executable or script download link"),
            block_og_fetch: true,
        };
    }

    // Layer 1e: Unencrypted HTTP on login/auth/banking path
    if is_http && has_sensitive_auth_path(path_only) {
        return LinkSafetyReport {
            level: LinkRiskLevel::Danger,
            primary_reason: Some("Unencrypted HTTP link on login/verification path"),
            block_og_fetch: true,
        };
    }

    // Layer 1f: Raw IPv4 literal URL
    if crate::type_registry::is_valid_ipv4(host) {
        return LinkSafetyReport {
            level: LinkRiskLevel::Caution,
            primary_reason: Some("Direct IP address URL (no verified domain)"),
            block_og_fetch: true,
        };
    }

    // Layer 1g: URL Shortener (hidden final destination)
    if is_url_shortener(host) {
        return LinkSafetyReport {
            level: LinkRiskLevel::Caution,
            primary_reason: Some("Shortened URL — destination hidden"),
            block_og_fetch: false,
        };
    }

    // Layer 1h: Plain HTTP (non-HTTPS)
    if is_http {
        return LinkSafetyReport {
            level: LinkRiskLevel::Caution,
            primary_reason: Some("Unencrypted HTTP connection (not HTTPS)"),
            block_og_fetch: false,
        };
    }

    LinkSafetyReport::safe()
}

fn extract_raw_host(norm_url: &str) -> Option<String> {
    let rest = norm_url
        .strip_prefix("https://")
        .or_else(|| norm_url.strip_prefix("http://"))?;
    let auth = rest.split(['/', '?', '#']).next()?;
    let host_part = auth.rsplit('@').next()?.split(':').next()?;
    let h = host_part.strip_prefix("www.").unwrap_or(host_part);
    if h.is_empty() {
        None
    } else {
        Some(h.to_owned())
    }
}

/// Avoids false-positive host-level blocks on huge multi-tenant hosting domains
/// (exact URL match still blocks malicious paths on them!).
fn is_major_shared_host(host: &str) -> bool {
    matches!(
        host,
        "github.com"
            | "raw.githubusercontent.com"
            | "gist.github.com"
            | "drive.google.com"
            | "docs.google.com"
            | "sites.google.com"
            | "storage.googleapis.com"
            | "firebasestorage.googleapis.com"
            | "dropbox.com"
            | "onedrive.live.com"
            | "discord.com"
            | "cdn.discordapp.com"
            | "vercel.app"
            | "netlify.app"
            | "pages.dev"
            | "workers.dev"
            | "blogspot.com"
            | "wordpress.com"
            | "notion.site"
    )
}

fn has_brand_impersonation_subdomain(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 3 {
        return false;
    }
    let reg_domain = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    let sub_prefix = labels[..labels.len() - 2].join(".");
    const IMPERSONATED: &[(&str, &str)] = &[
        ("paypal.com", "paypal.com"),
        ("google.com", "google.com"),
        ("apple.com", "apple.com"),
        ("microsoft.com", "microsoft.com"),
        ("github.com", "github.com"),
        ("bca.co.id", "bca.co.id"),
        ("bri.co.id", "bri.co.id"),
        ("bankmandiri.co.id", "bankmandiri.co.id"),
        ("tokopedia.com", "tokopedia.com"),
        ("shopee.co.id", "shopee.co.id"),
        ("whatsapp.com", "whatsapp.com"),
    ];
    for &(needle, official) in IMPERSONATED {
        if sub_prefix.contains(needle) && !host.ends_with(official) && reg_domain != official {
            return true;
        }
    }
    false
}

fn has_dangerous_download_ext(path: &str) -> bool {
    const BAD_EXTS: &[&str] = &[
        ".exe", ".msi", ".scr", ".bat", ".cmd", ".ps1", ".vbs", ".vbe", ".js", ".jse", ".hta",
        ".lnk", ".iso", ".img", ".apk", ".jar", ".dll", ".pif", ".com",
    ];
    let lower = path.to_ascii_lowercase();
    // Avoid false positives on GitHub/GitLab code blob URLs ending in `.js`
    if lower.ends_with(".js") && (lower.contains("/blob/") || lower.contains("/src/")) {
        return false;
    }
    BAD_EXTS.iter().any(|ext| lower.ends_with(ext))
}

fn has_sensitive_auth_path(path: &str) -> bool {
    const AUTH_SEGMENTS: &[&str] = &[
        "/login",
        "/signin",
        "/sign-in",
        "/verify",
        "/account",
        "/password",
        "/banking",
        "/wallet",
        "/oauth",
    ];
    AUTH_SEGMENTS.iter().any(|seg| path.contains(seg))
}

fn is_url_shortener(host: &str) -> bool {
    let h = host.strip_prefix("www.").unwrap_or(host);
    matches!(
        h,
        "bit.ly"
            | "tinyurl.com"
            | "t.co"
            | "s.id"
            | "cutt.ly"
            | "rb.gy"
            | "is.gd"
            | "v.gd"
            | "goo.gl"
            | "ow.ly"
            | "shorturl.at"
            | "rebrand.ly"
            | "tiny.cc"
            | "bl.ink"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_local_heuristics_danger_caution_and_safe() {
        assert_eq!(
            assess_link_safety("https://github.com/rust-lang/rust", None).level,
            LinkRiskLevel::Safe
        );
        // Punycode spoofing -> Danger + blocks OG fetch
        let puny = assess_link_safety("https://xn--pple-43d.com/login", None);
        assert_eq!(puny.level, LinkRiskLevel::Danger);
        assert!(puny.block_og_fetch);

        // Brand impersonation subdomain -> Danger
        let imp = assess_link_safety("https://paypal.com.verify-account.xyz/secure", None);
        assert_eq!(imp.level, LinkRiskLevel::Danger);
        assert!(imp.block_og_fetch);

        // Direct executable download -> Danger
        let exe = assess_link_safety("https://cdn.example.com/files/invoice_2026.exe", None);
        assert_eq!(exe.level, LinkRiskLevel::Danger);
        assert!(exe.block_og_fetch);

        // Shortener -> Caution (does not block OG)
        let short = assess_link_safety("https://bit.ly/3xAbCd", None);
        assert_eq!(short.level, LinkRiskLevel::Caution);
        assert!(!short.block_og_fetch);

        // Plain HTTP -> Caution; HTTP on /login -> Danger
        assert_eq!(
            assess_link_safety("http://example.com/news", None).level,
            LinkRiskLevel::Caution
        );
        assert_eq!(
            assess_link_safety("http://example.com/login", None).level,
            LinkRiskLevel::Danger
        );
    }

    #[test]
    fn matches_offline_openphish_and_urlhaus_feeds_without_false_positive_on_shared_hosts() {
        let raw_feed =
            "# URLhaus comment\nhttps://evil-phish.top/login\nhttps://github.com/bad/payload\n";
        let idx = ThreatFeedIndex::from_feed_text(raw_feed, 1_000);
        assert_eq!(idx.len(), 2);
        assert!(!idx.is_stale(1_000 + 3600));
        assert!(idx.is_stale(1_000 + THREAT_FEED_TTL_SECS));

        // Exact URL match on shared host -> Danger
        let hit_exact = assess_link_safety("https://github.com/bad/payload", Some(&idx));
        assert_eq!(hit_exact.level, LinkRiskLevel::Danger);
        assert!(hit_exact.block_og_fetch);

        // Clean repo on github.com -> Safe (shared host not blanket-blocked!)
        let clean_gh = assess_link_safety("https://github.com/rust-lang/rust", Some(&idx));
        assert_eq!(clean_gh.level, LinkRiskLevel::Safe);

        // Another path on dedicated phishing host -> Danger
        let hit_host = assess_link_safety("https://evil-phish.top/other", Some(&idx));
        assert_eq!(hit_host.level, LinkRiskLevel::Danger);
    }
}
