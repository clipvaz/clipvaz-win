//! Pure, zero-dependency Sensitive Data detector and masker (`P4-01`, `FR-23`, `AC-23.1`).
//! Strictly offline, bounded (`<= 16 KiB`), never logs secrets, and uses Luhn validation
//! to avoid false positives on ordinary numeric IDs.

/// Maximum UTF-8 bytes scanned for sensitive patterns.
pub const MAX_SENSITIVE_SCAN_BYTES: usize = 16_384;
/// RAM-only retention TTL for detected sensitive clips (60 seconds per `tasks/plan.md`).
pub const RAM_ONLY_TTL_MS: i64 = 60_000;
/// Maximum concurrent RAM-only sensitive clips held in daemon memory.
pub const MAX_RAM_SENSITIVE_ITEMS: usize = 16;

/// Classification of a detected sensitive clipboard item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensitiveKind {
    ApiKey,
    PrivateKey,
    JwtToken,
    ConnectionString,
    BearerToken,
    CreditCard,
    PasswordSecret,
    CustomKeyword,
}

/// Configurable per-category toggles, custom keywords, and RAM-only TTL (`P4-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitivePolicy {
    pub api_keys: bool,
    pub private_keys: bool,
    pub jwt_tokens: bool,
    pub connection_strings: bool,
    pub bearer_passwords: bool,
    pub payment_cards: bool,
    pub custom_keywords: Vec<String>,
    pub ttl_secs: u64,
}

impl Default for SensitivePolicy {
    fn default() -> Self {
        Self {
            api_keys: true,
            private_keys: true,
            jwt_tokens: true,
            connection_strings: true,
            bearer_passwords: true,
            payment_cards: true,
            custom_keywords: Vec::new(),
            ttl_secs: 60,
        }
    }
}

/// Detects high-confidence secrets, credentials, JWTs, DB URIs, private keys, or Luhn-valid payment cards.
pub fn detect_sensitive(raw: &str) -> Option<SensitiveKind> {
    detect_sensitive_with_policy(raw, &SensitivePolicy::default())
}

/// Detects sensitive content honoring per-category opt-in toggles and custom keywords.
pub fn detect_sensitive_with_policy(raw: &str, policy: &SensitivePolicy) -> Option<SensitiveKind> {
    if raw.is_empty() || raw.len() > MAX_SENSITIVE_SCAN_BYTES {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if policy.private_keys
        && trimmed.contains("-----BEGIN ")
        && trimmed.contains(" PRIVATE KEY-----")
    {
        return Some(SensitiveKind::PrivateKey);
    }

    if policy.api_keys && has_known_api_key_prefix(trimmed) {
        return Some(SensitiveKind::ApiKey);
    }

    if policy.jwt_tokens && has_jwt_token(trimmed) {
        return Some(SensitiveKind::JwtToken);
    }

    if policy.connection_strings && has_connection_string_with_creds(trimmed) {
        return Some(SensitiveKind::ConnectionString);
    }

    if policy.bearer_passwords && is_bearer_or_auth_header(trimmed) {
        return Some(SensitiveKind::BearerToken);
    }

    if policy.payment_cards && is_luhn_credit_card(trimmed) {
        return Some(SensitiveKind::CreditCard);
    }

    if policy.bearer_passwords && has_secret_assignment(trimmed) {
        return Some(SensitiveKind::PasswordSecret);
    }

    if !policy.custom_keywords.is_empty() {
        let lower = trimmed.to_ascii_lowercase();
        for kw in policy.custom_keywords.iter().take(32) {
            let k = kw.trim().to_ascii_lowercase();
            if k.len() >= 3 && lower.contains(&k) {
                return Some(SensitiveKind::CustomKeyword);
            }
        }
    }

    None
}

/// Produces a safe, redacted UI preview (`AC-23.1`, e.g. `sk-proj-••••9a3f`) that never
/// exposes the secret payload.
pub fn mask_sensitive_preview(raw: &str, kind: SensitiveKind) -> String {
    let trimmed = raw.trim();
    match kind {
        SensitiveKind::PrivateKey => "[Private Key ••••]".to_owned(),
        SensitiveKind::CreditCard => {
            let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
            let last4 = digits
                .get(digits.len().saturating_sub(4)..)
                .unwrap_or("••••");
            format!("Card •••• {last4}")
        }
        SensitiveKind::ApiKey => {
            let token = trimmed.split_whitespace().next().unwrap_or(trimmed);
            let chars: Vec<char> = token.chars().collect();
            if chars.len() >= 16 {
                let prefix: String = chars[..8].iter().collect();
                let suffix: String = chars[chars.len() - 4..].iter().collect();
                format!("{prefix}••••{suffix}")
            } else {
                "API Key ••••".to_owned()
            }
        }
        SensitiveKind::BearerToken => {
            let last_tok = trimmed.split_whitespace().last().unwrap_or("");
            let chars: Vec<char> = last_tok.chars().collect();
            if chars.len() >= 12 {
                let suffix: String = chars[chars.len() - 4..].iter().collect();
                format!("Bearer ••••{suffix}")
            } else {
                "Bearer ••••".to_owned()
            }
        }
        SensitiveKind::JwtToken => {
            let tok = trimmed.split_whitespace().next().unwrap_or(trimmed);
            let chars: Vec<char> = tok.chars().collect();
            if chars.len() >= 16 {
                let suffix: String = chars[chars.len() - 4..].iter().collect();
                format!("JWT eyJ••••{suffix}")
            } else {
                "JWT ••••".to_owned()
            }
        }
        SensitiveKind::ConnectionString => {
            let scheme = trimmed.split("://").next().unwrap_or("db");
            let host = trimmed
                .split('@')
                .nth(1)
                .and_then(|r| r.split(['/', '?']).next())
                .unwrap_or("host");
            format!("{scheme}://••••@{host}")
        }
        SensitiveKind::PasswordSecret => "Secret ••••".to_owned(),
        SensitiveKind::CustomKeyword => "[Sensitive ••••]".to_owned(),
    }
}

fn has_jwt_token(s: &str) -> bool {
    for tok in s.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';')) {
        if !tok.starts_with("eyJ") || tok.len() < 36 {
            continue;
        }
        let mut parts = tok.split('.');
        let (Some(h), Some(p), Some(sig), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let valid_b64url = |seg: &str| {
            seg.len() >= 8
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=')
        };
        if valid_b64url(h) && p.starts_with("eyJ") && valid_b64url(p) && valid_b64url(sig) {
            return true;
        }
    }
    false
}

fn has_connection_string_with_creds(s: &str) -> bool {
    const SCHEMES: &[&str] = &[
        "postgres://",
        "postgresql://",
        "mongodb://",
        "mongodb+srv://",
        "mysql://",
        "redis://",
        "rediss://",
        "amqp://",
        "amqps://",
    ];
    let lower = s.to_ascii_lowercase();
    for scheme in SCHEMES {
        if let Some(pos) = lower.find(scheme) {
            let rest = &lower[pos + scheme.len()..];
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
                .unwrap_or(rest.len());
            let uri_body = &rest[..end];
            if let Some((creds, host)) = uri_body.split_once('@')
                && creds.contains(':')
                && !host.is_empty()
            {
                return true;
            }
        }
    }
    false
}

fn has_known_api_key_prefix(s: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-proj-",
        "sk-ant-",
        "sk-live-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "AIza",
        "SG.",
        "npm_",
        "hf_",
    ];

    for token in s.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '=' | ',' | ';')) {
        if token.len() < 16 {
            continue;
        }
        if PREFIXES.iter().any(|p| token.starts_with(p))
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        {
            return true;
        }
        // AWS Access Key ID: `AKIA` + 16 uppercase alphanumeric chars.
        if token.len() == 20
            && token.starts_with("AKIA")
            && token[4..]
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return true;
        }
        // OpenAI legacy `sk-` followed by >= 20 alnum chars.
        if token.starts_with("sk-")
            && token.len() >= 23
            && token[3..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return true;
        }
    }
    false
}

fn is_bearer_or_auth_header(s: &str) -> bool {
    for line in s.lines().take(8) {
        let l = line.trim();
        let rest = l
            .strip_prefix("Authorization:")
            .or_else(|| l.strip_prefix("authorization:"))
            .map(str::trim)
            .unwrap_or(l);
        if let Some(tok) = rest
            .strip_prefix("Bearer ")
            .or_else(|| rest.strip_prefix("Basic "))
        {
            let val = tok.trim();
            if val.len() >= 20 && !val.contains(char::is_whitespace) && !is_placeholder_value(val) {
                return true;
            }
        }
    }
    false
}

fn is_luhn_credit_card(s: &str) -> bool {
    // Only consider compact card-like strings (digits, spaces, hyphens).
    if s.len() > 25
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b' ' || b == b'-')
    {
        return false;
    }
    let digits: Vec<u32> = s
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| u32::from(b - b'0'))
        .collect();
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    // Reject all-same digits (e.g. 0000000000000000).
    if digits.iter().all(|&d| d == digits[0]) {
        return false;
    }
    // Require standard card IIN leading digit (3=Amex, 4=Visa, 5=MC, 6=Discover).
    if !matches!(digits[0], 3..=6) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut v = d;
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn has_secret_assignment(s: &str) -> bool {
    const KEYS: &[&str] = &[
        "password",
        "passwd",
        "api_key",
        "apikey",
        "api_secret",
        "secret_key",
        "access_token",
        "private_key",
        "db_password",
        "database_url",
    ];
    for line in s.lines().take(16) {
        let trimmed = line.trim();
        let Some((lhs, rhs)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':')) else {
            continue;
        };
        let key = lhs
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        let val = rhs
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'));
        if val.len() >= 8
            && !is_placeholder_value(val)
            && KEYS.iter().any(|k| key == *k || key.ends_with(k))
        {
            return true;
        }
    }
    false
}

fn is_placeholder_value(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.starts_with('<')
        || lower.starts_with("${")
        || lower.starts_with("your_")
        || lower.contains("placeholder")
        || lower.contains("changeme")
        || lower.contains("example")
        || lower.bytes().all(|b| b == b'x' || b == b'*' || b == b'.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_api_keys_private_keys_bearer_cards_and_passwords() {
        let openai = "sk-proj-1234567890abcdef9a3f";
        assert_eq!(detect_sensitive(openai), Some(SensitiveKind::ApiKey));
        assert_eq!(
            mask_sensitive_preview(openai, SensitiveKind::ApiKey),
            "sk-proj-••••9a3f"
        );

        assert_eq!(
            detect_sensitive("ghp_1234567890abcdef1234567890"),
            Some(SensitiveKind::ApiKey)
        );
        assert_eq!(
            detect_sensitive("AKIAIOSFODNN7EXAMPLE"),
            Some(SensitiveKind::ApiKey)
        );
        assert_eq!(
            detect_sensitive("-----BEGIN RSA PRIVATE KEY-----\nMIIE..."),
            Some(SensitiveKind::PrivateKey)
        );
        assert_eq!(
            detect_sensitive("Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"),
            Some(SensitiveKind::BearerToken)
        );
        // Luhn-valid Visa test number (4111-1111-1111-1111)
        assert_eq!(
            detect_sensitive("4111 1111 1111 1111"),
            Some(SensitiveKind::CreditCard)
        );
        assert_eq!(
            mask_sensitive_preview("4111 1111 1111 1111", SensitiveKind::CreditCard),
            "Card •••• 1111"
        );
        assert_eq!(
            detect_sensitive("DB_PASSWORD=super_secret_pw_99"),
            Some(SensitiveKind::PasswordSecret)
        );
    }

    #[test]
    fn rejects_non_sensitive_text_placeholders_and_invalid_luhn() {
        assert_eq!(detect_sensitive("Hello world from Clipvaz"), None);
        assert_eq!(detect_sensitive("4111 1111 1111 1112"), None); // invalid Luhn
        assert_eq!(detect_sensitive("1234567890123456"), None); // invalid IIN + Luhn
        assert_eq!(detect_sensitive("API_KEY=your_api_key_here"), None);
        assert_eq!(detect_sensitive("password=<changeme>"), None);
        assert_eq!(detect_sensitive("https://clipvaz.dev/docs"), None);

        // JWT and DB connection strings detected & masked cleanly.
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert_eq!(detect_sensitive(jwt), Some(SensitiveKind::JwtToken));
        assert!(mask_sensitive_preview(jwt, SensitiveKind::JwtToken).starts_with("JWT eyJ••••"));

        let uri = "postgres://admin:s3cr3tPass@db.prod.internal:5432/app";
        assert_eq!(detect_sensitive(uri), Some(SensitiveKind::ConnectionString));
        assert_eq!(
            mask_sensitive_preview(uri, SensitiveKind::ConnectionString),
            "postgres://••••@db.prod.internal:5432"
        );

        // Per-category opt-in toggle & custom keywords work cleanly.
        let pol = SensitivePolicy {
            jwt_tokens: false,
            custom_keywords: vec!["RAHASIA_GUDANG".to_owned()],
            ..Default::default()
        };
        assert_eq!(detect_sensitive_with_policy(jwt, &pol), None);
        assert_eq!(
            detect_sensitive_with_policy("kode akses rahasia_gudang 99", &pol),
            Some(SensitiveKind::CustomKeyword)
        );
    }
}
