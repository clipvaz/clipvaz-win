//! Unified pure-Rust query evaluation seam orchestrating finance/FX/tax,
//! standalone unit conversions, `fend-core` math/base/date expressions, and slash mini-tools.

use crate::finance_tools::{FinanceRegion, FxRatesCache, eval_finance_search};
use crate::mini_tools::{SearchCommandResult, eval_search_bar_command_with_context};

/// Inputs required to evaluate a search-bar query as a command, conversion, or formula.
pub struct QueryEvalContext<'a> {
    pub region: FinanceRegion,
    pub fx_cache: &'a FxRatesCache,
    pub random_bytes: &'a [u8; 32],
    pub epoch_ms: u64,
    pub tz_offset_secs: i64,
    pub selected_clip_value: Option<f64>,
}

/// Result of evaluating a non-empty search-bar query through the unified precedence stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryEvalOutcome {
    pub command: SearchCommandResult,
    /// `true` when the result depended on FX rates and the caller may trigger a background sync.
    pub needs_fx_sync: bool,
}

/// Evaluates `query` with canonical precedence:
/// 1. Finance/FX/tax/regional expressions (`finance_tools`)
/// 2. Explicit `=` calculator, slash mini-tools, unit conversions (`unit_engine`), and safe auto `fend-core` (`mini_tools`)
pub fn eval_query(query: &str, ctx: &QueryEvalContext<'_>) -> Option<QueryEvalOutcome> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(fin) = eval_finance_search(trimmed, ctx.region, ctx.fx_cache) {
        return Some(QueryEvalOutcome {
            command: fin.command,
            needs_fx_sync: fin.used_fx,
        });
    }
    eval_search_bar_command_with_context(
        trimmed,
        ctx.random_bytes,
        ctx.epoch_ms,
        ctx.tz_offset_secs,
        Some(ctx.fx_cache),
        ctx.selected_clip_value,
    )
    .map(|command| QueryEvalOutcome {
        command,
        needs_fx_sync: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(fx: &'a FxRatesCache, seed: &'a [u8; 32]) -> QueryEvalContext<'a> {
        QueryEvalContext {
            region: FinanceRegion::Id,
            fx_cache: fx,
            random_bytes: seed,
            epoch_ms: 1_700_000_000_000,
            tz_offset_secs: 0,
            selected_clip_value: None,
        }
    }

    #[test]
    fn empty_query_returns_none() {
        let fx = FxRatesCache::default();
        let seed = [1u8; 32];
        assert!(eval_query("   ", &ctx(&fx, &seed)).is_none());
    }

    #[test]
    fn evaluates_math_and_units_through_single_seam() {
        let fx = FxRatesCache::default();
        let seed = [7u8; 32];
        let math = eval_query("= 20 * 5", &ctx(&fx, &seed)).expect("math result");
        assert_eq!(math.command.output, "100");
        assert!(!math.needs_fx_sync);

        let unit = eval_query("10 km to m", &ctx(&fx, &seed)).expect("unit result");
        assert!(unit.command.title.contains("10"));
    }

    #[test]
    fn finance_fx_sets_needs_fx_sync_flag() {
        let fx = FxRatesCache::default();
        let seed = [3u8; 32];
        if let Some(res) = eval_query("100 usd to idr", &ctx(&fx, &seed)) {
            assert!(res.needs_fx_sync);
        }
    }

    #[test]
    fn stress_all_conversion_queries_never_panic() {
        let fx = FxRatesCache::default();
        let seed = [9u8; 32];
        let c = ctx(&fx, &seed);
        let queries = [
            // Currency progressive prefixes & variants
            "1",
            "10",
            "100",
            "100 ",
            "100 u",
            "100 us",
            "100 usd",
            "100 usd ",
            "100 usd t",
            "100 usd to",
            "100 usd to ",
            "100 usd to i",
            "100 usd to id",
            "100 usd to idr",
            "100 USD to IDR",
            "100 usd in idr",
            "100 usd -> idr",
            "100usd to idr",
            "$100 to idr",
            "€50 to idr",
            "RM500 to idr",
            "S$100 to idr",
            "Rp 1000000 to usd",
            "Rp. 1.000.000 to usd",
            "Rp1000000 to usd",
            "USD 100 to IDR",
            "= 100 usd to idr",
            "=100 usd to eur",
            "(100 usd + 50 eur) to idr",
            "(100 USD + 50 EUR) in JPY",
            "100 eur to",
            "100 gbp to xxx",
            "0 usd to idr",
            "-100 usd to idr",
            "1000000000000000000000 usd to idr",
            "999999999999999999999999 usd to idr",
            "1,234.56 usd to idr",
            "1.234,56 eur to idr",
            "100 usd to idr ",
            "100\u{00A0}usd to idr",
            "Rp\u{00A0}100.000 to usd",
            "Rp\u{00A0}100",
            "$100\u{00A0}#im",
            "100 usd to idr + 50000",
            // Tax variants
            "1500000 +ppn",
            "1500000 + ppn",
            "1500000+ppn",
            "1665000 split ppn",
            "1665000 -ppn",
            "1000 +sst",
            "1000 +gst",
            "1000 +vat",
            "1000 +tax 12%",
            "1000 +tax 0%",
            "1000 +tax -5%",
            "1000 +tax 999%",
            "1000 +tax abc",
            // Units & ranges & compounds & math
            "75 kg to lb",
            "75 kg to",
            "75 kg to zzz",
            "2.5 gib to mb",
            "24 px to rem",
            "36.5c",
            "30 celcius",
            "20-25c",
            "-10--5c",
            "5' 11\"",
            "5 ft 11 in",
            "5ft11in",
            "2h 30m",
            "1 kg 500 g",
            "1 1/2 cup",
            "210x297mm",
            "40x30x20cm",
            "1920x1080px",
            "0x",
            "0b",
            "0o",
            "0xff to binary",
            "0xff to decimal",
            "1/0",
            "0/0",
            "9^9^9",
            "1000000!",
            "sqrt(-1)",
            "sqrt(144)",
            "sqrt(",
            "15% of 250000",
            "today + 14 days",
            "today + 99999999999999 days",
            "today - 99999999999999 years",
            "clip * 1.11",
            "= 1/0",
            "= 9^9^9",
            "= 10^1000000",
            "= 1e308 * 10",
            "= sqrt(-1)",
            "= ((((((((",
            "= Rp 1.000.000",
            "= 100 usd to",
            "= 100 usd to rupiah",
            "2^300",
            "2^9999",
            "999999999999999999999999^99999",
            "100°C to F",
            "100°F to °C",
            "100℃ to ℉",
            "1\u{00A0}kg to lb",
            "100\u{2003}km to miles",
            "-6.2088, 106.8456",
            "999, 999",
            "/",
            "=",
            "?",
            "/uuid",
            "/pass 999999",
            "/lorem 9999p",
            "=",
        ];
        for q in queries {
            let _ = eval_query(q, &c);
            let _ = crate::unit_engine::resolve_standalone_conversion(
                q,
                crate::unit_engine::UnitContext::default(),
            );
            let _ = crate::unit_engine::extract_unit_spans(
                q,
                crate::unit_engine::UnitContext::default(),
                false,
            );
            let _ = crate::unit_engine::batch_convert_units_in_text(
                q,
                crate::unit_engine::UnitContext::default(),
                false,
            );
            let _ = crate::search_guide::resolve_autocomplete(
                &crate::search_guide::AutocompleteContext {
                    query: q,
                    dynamic_apps: &[],
                    last_used: &[],
                    active_tab_images: false,
                },
            );
        }
    }
}
