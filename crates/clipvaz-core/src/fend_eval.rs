//! Bounded, offline, arbitrary-precision calculator & unit converter backed by `fend-core`.
//! Enforces strict input/output byte ceilings and a wall-clock `Interrupt` timeout so hostile
//! expressions (`9^9^9`, `1000000!`) abort cleanly without stalling the UI or daemon.
//! Supports offline compound FX via `FxRatesCache`, date arithmetic (`today + 14 days`),
//! and selected-clip numeric variable injection (`= clip * 1.11`).

use std::time::{Duration, Instant};

use crate::finance_tools::FxRatesCache;

/// Maximum input bytes accepted by the bounded `fend-core` evaluator.
pub const MAX_FEND_INPUT_BYTES: usize = 256;
/// Maximum output bytes accepted from `fend-core`.
pub const MAX_FEND_OUTPUT_BYTES: usize = 256;
/// Default wall-clock evaluation deadline in milliseconds.
pub const DEFAULT_FEND_TIMEOUT_MS: u64 = 15;

struct TimeoutInterrupt {
    deadline: Instant,
}

impl fend_core::Interrupt for TimeoutInterrupt {
    fn should_interrupt(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

/// Offline exchange-rate adapter bridging `FxRatesCache` (USD-based) into `fend-core` (EUR-based).
/// Never performs network I/O.
struct OfflineFxHandler {
    rates_from_usd: Vec<(String, f64)>,
}

impl fend_core::ExchangeRateFnV2 for OfflineFxHandler {
    fn relative_to_base_currency(
        &self,
        currency: &str,
        _options: &fend_core::ExchangeRateFnV2Options,
    ) -> Result<f64, Box<dyn std::error::Error + Send + Sync + 'static>> {
        let code = currency.trim().to_ascii_uppercase();
        let eur_per_usd = self
            .rates_from_usd
            .iter()
            .find(|(k, _)| k == "EUR")
            .map(|(_, v)| *v)
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("missing EUR base rate")?;
        let target_per_usd = self
            .rates_from_usd
            .iter()
            .find(|(k, _)| k == &code)
            .map(|(_, v)| *v)
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("unsupported currency")?;
        Ok(target_per_usd / eur_per_usd)
    }
}

/// Contextual options for bounded `fend-core` evaluation.
#[derive(Debug, Clone, Copy, Default)]
pub struct FendEvalOptions<'a> {
    pub timeout_ms: u64,
    pub epoch_ms: Option<u64>,
    pub tz_offset_secs: i64,
    pub fx_cache: Option<&'a FxRatesCache>,
    pub clip_value: Option<f64>,
}

/// Evaluates `expr` using `fend-core` offline with a strict wall-clock interrupt timeout.
/// Returns `None` on syntax/domain error, empty/trivial echo, timeout, or oversized output.
pub fn eval_fend_bounded(expr: &str, timeout_ms: u64) -> Option<String> {
    eval_fend_with_options(
        expr,
        FendEvalOptions {
            timeout_ms,
            ..Default::default()
        },
    )
}

/// Evaluates `expr` with optional offline FX cache, current timestamp/timezone for date math,
/// and selected-clip numeric variable (`clip`).
pub fn eval_fend_with_options(expr: &str, opts: FendEvalOptions<'_>) -> Option<String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_FEND_INPUT_BYTES {
        return None;
    }
    if !is_safe_date_offset(trimmed) {
        return None;
    }

    let timeout_ms = if opts.timeout_ms == 0 {
        DEFAULT_FEND_TIMEOUT_MS
    } else {
        opts.timeout_ms.clamp(1, 200)
    };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut ctx = fend_core::Context::new();
        if let Some(ms) = opts.epoch_ms {
            ctx.set_current_time_v1(ms, opts.tz_offset_secs);
        }
        if let Some(cache) = opts.fx_cache {
            ctx.set_exchange_rate_handler_v2(OfflineFxHandler {
                rates_from_usd: cache.rates_from_usd.clone(),
            });
        }

        let interrupt = TimeoutInterrupt {
            deadline: Instant::now() + Duration::from_millis(timeout_ms),
        };

        if let Some(ms) = opts.epoch_ms
            && trimmed.to_ascii_lowercase().contains("today")
        {
            let local_secs = (ms / 1_000) as i64 + opts.tz_offset_secs;
            let (y, m, d) = unix_secs_to_ymd(local_secs);
            let _ = fend_core::evaluate_with_interrupt(
                &format!("today = @{y:04}-{m:02}-{d:02}"),
                &mut ctx,
                &interrupt,
            );
        }

        if let Some(val) = opts.clip_value
            && val.is_finite()
            && trimmed.to_ascii_lowercase().contains("clip")
        {
            let _ =
                fend_core::evaluate_with_interrupt(&format!("clip = {val}"), &mut ctx, &interrupt);
        }

        let result = fend_core::evaluate_with_interrupt(trimmed, &mut ctx, &interrupt).ok()?;
        let main = result.get_main_result().trim();
        if main.is_empty() || main.len() > MAX_FEND_OUTPUT_BYTES || main.contains('\n') {
            return None;
        }
        // Reject echoing the exact same literal string (e.g., plain number `42` -> `42`).
        if main.eq_ignore_ascii_case(trimmed) {
            return None;
        }
        Some(main.to_owned())
    }));
    res.ok().flatten()
}

/// Rejects extreme date arithmetic offsets (`today + 99999999999999 days`) that can cause
/// `fend-core` to spin inside date loops without polling `TimeoutInterrupt`.
fn is_safe_date_offset(expr: &str) -> bool {
    let lower = expr.to_ascii_lowercase();
    let has_date_anchor = lower.contains("today") || lower.contains("now") || lower.contains('@');
    if !has_date_anchor || (!lower.contains('+') && !lower.contains('-')) {
        return true;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for pair in tokens.windows(2) {
        let Ok(n) = pair[0].parse::<u128>() else {
            continue;
        };
        let max_allowed: Option<u128> = match pair[1] {
            "day" | "days" | "d" => Some(365_000),
            "week" | "weeks" | "wk" => Some(52_000),
            "month" | "months" => Some(12_000),
            "year" | "years" | "yr" => Some(1_000),
            _ => None,
        };
        if let Some(limit) = max_allowed
            && n > limit
        {
            return false;
        }
    }
    true
}

/// Strips `approx. ` prefix for clean clipboard paste values while keeping exact numeric/unit text.
pub fn clean_fend_paste_output(result: &str) -> String {
    result
        .trim()
        .strip_prefix("approx. ")
        .unwrap_or(result.trim())
        .to_owned()
}

/// Converts Unix timestamp seconds to Gregorian `(year, month, day)` (Howard Hinnant's algorithm).
fn unix_secs_to_ymd(secs: i64) -> (i64, u32, u32) {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Formats a `fend-core` result for human-readable display (`= 160,950`) while preserving
/// exact arbitrary-precision decimals and leaving unit/base outputs untouched.
pub fn format_fend_display(result: &str) -> String {
    let s = result.trim();
    let (neg, unsigned) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (unsigned, None),
    };
    let is_plain_decimal = !int_part.is_empty()
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && frac_part.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()));
    if !is_plain_decimal || int_part.len() < 4 || (int_part.len() > 1 && int_part.starts_with('0'))
    {
        return s.to_owned();
    }
    // Avoid formatting binary-looking outputs (e.g. `11111111` from `0xff to binary`).
    if frac_part.is_none()
        && int_part.len() >= 8
        && int_part.bytes().all(|b| b == b'0' || b == b'1')
    {
        return s.to_owned();
    }

    let mut out = String::with_capacity(s.len() + int_part.len() / 3 + 1);
    if neg {
        out.push('-');
    }
    for (idx, ch) in int_part.chars().enumerate() {
        let rem = int_part.len() - idx;
        if idx > 0 && rem.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(f) = frac_part {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// Returns `true` when an unprefixed search-bar query is a safe, unambiguous `fend` conversion
/// or expression (e.g. `100 km to miles`, `0xff to binary`, `15% of 250000`, `sqrt(144)`,
/// `today + 14 days`, `(150 USD + 50 EUR) to IDR`).
/// Rejects normal clipboard searches, dates, phone numbers, and plain words.
pub fn is_safe_auto_fend_query(query: &str) -> bool {
    let s = query.trim();
    if s.len() < 4 || s.len() > 96 {
        return false;
    }
    if s.starts_with('@') || s.starts_with('#') || s.starts_with('~') || s.starts_with('/') {
        return false;
    }
    let lower = s.to_ascii_lowercase();

    // 1. Explicit conversion syntax: `<value/expr> to <unit>` or `<value/expr> in <unit>`
    let starts_numeric_or_group = s
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_digit() || *b == b'(');
    if starts_numeric_or_group && (lower.contains(" to ") || lower.contains(" in ")) {
        return true;
    }

    // 2. Explicit percentage-of syntax: `15% of 250000`
    if s.as_bytes().first().is_some_and(u8::is_ascii_digit) && lower.contains("% of ") {
        return true;
    }

    // 3. Explicit date arithmetic: `today + 14 days`, `today - 2 weeks`
    if (lower.starts_with("today + ") || lower.starts_with("today - "))
        && (lower.ends_with("day")
            || lower.ends_with("days")
            || lower.ends_with("week")
            || lower.ends_with("weeks")
            || lower.ends_with("month")
            || lower.ends_with("months")
            || lower.ends_with("year")
            || lower.ends_with("years"))
    {
        return true;
    }

    // 4. Explicit math function call: `sqrt(...)`, `sin(...)`, `cos(...)`, `tan(...)`, `log(...)`, `ln(...)`
    for func in ["sqrt(", "sin(", "cos(", "tan(", "log(", "ln(", "abs("] {
        if lower.starts_with(func) && s.ends_with(')') {
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_exact_rational_math_units_and_bases() {
        assert_eq!(
            eval_fend_bounded("0.1 + 0.2", DEFAULT_FEND_TIMEOUT_MS).as_deref(),
            Some("0.3")
        );
        assert_eq!(
            eval_fend_bounded("0xff to binary", DEFAULT_FEND_TIMEOUT_MS).as_deref(),
            Some("11111111")
        );
        assert_eq!(format_fend_display("160950"), "160,950");
        assert_eq!(format_fend_display("0.3"), "0.3");
        assert_eq!(format_fend_display("11111111"), "11111111");
        assert_eq!(
            eval_fend_bounded("15% of 250000", DEFAULT_FEND_TIMEOUT_MS).as_deref(),
            Some("37500")
        );
        let miles = eval_fend_bounded("100 km to miles", DEFAULT_FEND_TIMEOUT_MS).expect("miles");
        assert!(miles.contains("62.137"), "unexpected: {miles}");
    }

    #[test]
    fn evaluates_offline_compound_fx_date_math_and_clip_variable() {
        let fx = FxRatesCache::offline_seed();
        let opts = FendEvalOptions {
            timeout_ms: DEFAULT_FEND_TIMEOUT_MS,
            epoch_ms: Some(1_767_225_600_000), // 2026-01-01 00:00:00 UTC
            tz_offset_secs: 0,
            fx_cache: Some(&fx),
            clip_value: Some(1_000_000.0),
        };

        let fx_compound =
            eval_fend_with_options("(100 USD + 50 EUR) to IDR", opts).expect("offline compound fx");
        assert!(
            fx_compound.contains("IDR"),
            "expected IDR output, got: {fx_compound}"
        );

        let date_res = eval_fend_with_options("today + 14 days", opts).expect("date math");
        assert!(
            date_res.contains("2026") && date_res.contains("15"),
            "expected Jan 15 2026, got: {date_res}"
        );

        let clip_res = eval_fend_with_options("clip * 1.11", opts).expect("clip var");
        assert_eq!(clip_res, "1110000");
    }

    #[test]
    fn aborts_hostile_expression_within_timeout_without_panicking() {
        let start = Instant::now();
        let res = eval_fend_bounded("9^9^9", 10);
        let elapsed = start.elapsed();
        assert!(res.is_none());
        assert!(
            elapsed < Duration::from_millis(250),
            "interrupt took too long: {elapsed:?}"
        );
    }

    #[test]
    fn auto_fend_guard_rejects_prose_and_dates() {
        assert!(is_safe_auto_fend_query("100 km to miles"));
        assert!(is_safe_auto_fend_query("(150 USD + 50 EUR) to IDR"));
        assert!(is_safe_auto_fend_query("0xff to binary"));
        assert!(is_safe_auto_fend_query("15% of 250000"));
        assert!(is_safe_auto_fend_query("today + 14 days"));
        assert!(is_safe_auto_fend_query("sqrt(144)"));

        assert!(!is_safe_auto_fend_query("go to home"));
        assert!(!is_safe_auto_fend_query("sign in page"));
        assert!(!is_safe_auto_fend_query("2026-12-27"));
        assert!(!is_safe_auto_fend_query("@pin invoice"));
    }

    #[test]
    fn rejects_extreme_date_offsets_before_calling_fend() {
        let opts = FendEvalOptions {
            timeout_ms: DEFAULT_FEND_TIMEOUT_MS,
            epoch_ms: Some(1_767_225_600_000),
            tz_offset_secs: 0,
            fx_cache: None,
            clip_value: None,
        };
        assert!(eval_fend_with_options("today + 99999999999999 days", opts).is_none());
        assert!(eval_fend_with_options("today - 99999999999999 years", opts).is_none());
        assert!(eval_fend_with_options("today + 50000 months", opts).is_none());
        assert!(eval_fend_with_options("today + 14 days", opts).is_some());
    }
}
