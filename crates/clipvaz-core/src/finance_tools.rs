//! Pure-Rust Finance & Accounting engine (zero external crates, zero network I/O):
//! - Universal Regional Finance Presets (`ID` PPN 11%, `MY` SST 8%, `SG` GST 9%, `US` 0%, `EU` VAT 20%)
//! - Natural Search Bar syntax (`1500000 +ppn`, `1665000 split ppn`, `1000 +sst`, `100 usd to idr`)
//! - Terbilang Rupiah (`4500000` -> `"empat juta lima ratus ribu rupiah"`) & English words
//! - Swap US ↔ ID number separators (`1,250.50` ↔ `1.250,50`) & Raw Number for Excel
//! - Quick Sum from dirty multi-line price text (`Kopi Rp 25.000\nOngkir 12.000` -> `Rp 37.000`)
//! - Smart Anti-Spam FX Cache (`FxRatesCache`): 12h TTL + exponential backoff + pure Frankfurter JSON parser

use crate::mini_tools::{CommandAction, SearchCommandResult};

/// 12-hour TTL between successful ECB/Frankfurter FX syncs (ECB updates once per business day).
pub const FX_CACHE_TTL_SECS: u64 = 12 * 3_600;
/// Supported currency codes for live FX conversion (subset of Frankfurter / ECB currencies).
pub const SUPPORTED_FX_CODES: &[&str] = &[
    "USD", "IDR", "MYR", "SGD", "EUR", "GBP", "JPY", "AUD", "CNY", "THB", "PHP", "KRW", "INR",
    "CHF", "CAD", "HKD", "NZD",
];

/// Regional Finance Preset controlling default tax name/rate, number format, and words language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FinanceRegion {
    #[default]
    Id,
    My,
    Sg,
    Us,
    Eu,
}

impl FinanceRegion {
    pub const ALL: &'static [Self] = &[Self::Id, Self::My, Self::Sg, Self::Us, Self::Eu];

    pub const fn code(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::My => "my",
            Self::Sg => "sg",
            Self::Us => "us",
            Self::Eu => "eu",
        }
    }

    pub fn from_code(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "my" => Self::My,
            "sg" => Self::Sg,
            "us" => Self::Us,
            "eu" => Self::Eu,
            _ => Self::Id,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Id => "Indonesia (PPN 11%)",
            Self::My => "Malaysia (SST 8%)",
            Self::Sg => "Singapore (GST 9%)",
            Self::Us => "US / Global (Tax 0%)",
            Self::Eu => "Europe (VAT 20%)",
        }
    }

    pub const fn tax_name(self) -> &'static str {
        match self {
            Self::Id => "PPN",
            Self::My => "SST",
            Self::Sg => "GST",
            Self::Us => "Tax",
            Self::Eu => "VAT",
        }
    }

    pub const fn tax_rate_pct(self) -> f64 {
        match self {
            Self::Id => 11.0,
            Self::My => 8.0,
            Self::Sg => 9.0,
            Self::Us => 0.0,
            Self::Eu => 20.0,
        }
    }

    pub const fn currency_symbol(self) -> &'static str {
        match self {
            Self::Id => "Rp ",
            Self::My => "RM ",
            Self::Sg => "S$",
            Self::Us => "$",
            Self::Eu => "€",
        }
    }

    pub const fn uses_dot_thousands(self) -> bool {
        matches!(self, Self::Id | Self::Eu)
    }

    pub fn format_money(self, value: f64) -> String {
        format!(
            "{}{}",
            self.currency_symbol(),
            format_grouped_number(value, self.uses_dot_thousands())
        )
    }
}

/// Formats a finite number with thousand separators (`1.250.000` or `1,250,000.50`).
pub fn format_grouped_number(value: f64, dot_thousands: bool) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let neg = value < 0.0;
    let abs = value.abs();
    // Avoid `u64` saturation when `abs * 100.0` exceeds `u64::MAX` (~1.84e19).
    if abs >= 9e15 {
        return format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned();
    }
    let rounded_cents = (abs * 100.0).round() as u64;
    let whole = rounded_cents / 100;
    let cents = rounded_cents % 100;
    let th_sep = if dot_thousands { '.' } else { ',' };
    let dec_sep = if dot_thousands { ',' } else { '.' };

    let s = whole.to_string();
    let mut grouped = String::with_capacity(s.len() + s.len() / 3 + 4);
    if neg && rounded_cents > 0 {
        grouped.push('-');
    }
    for (i, ch) in s.chars().enumerate() {
        let rem = s.len() - i;
        if i > 0 && rem.is_multiple_of(3) {
            grouped.push(th_sep);
        }
        grouped.push(ch);
    }
    if cents > 0 {
        grouped.push(dec_sep);
        grouped.push_str(&format!("{cents:02}"));
    }
    grouped
}

/// Parses a single financial or plain numeric string (`Rp 1.450.000`, `$1,250.50`, `4500000`).
pub fn parse_single_money_or_number(raw: &str) -> Option<f64> {
    let mut t = raw.trim();
    if t.is_empty() || t.len() > 32 || t.contains('\n') {
        return None;
    }
    for prefix in [
        "Rp.", "Rp", "IDR", "RM", "MYR", "S$", "SGD", "USD", "EUR", "$", "€", "£",
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            t = rest.trim();
            break;
        }
    }
    if t.is_empty() || t.len() > 24 {
        return None;
    }
    // Reject phone numbers (`0812...`) or dates (`2026-12-27`)
    if t.starts_with('0') && t.len() >= 8 && !t.starts_with("0.") && !t.starts_with("0,") {
        return None;
    }
    if t.bytes().filter(|&b| b == b'-').count() >= 2 {
        return None;
    }
    if t.bytes()
        .any(|b| !matches!(b, b'0'..=b'9' | b'.' | b',' | b'-'))
    {
        return None;
    }
    normalize_decimal_str(t)?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn normalize_decimal_str(t: &str) -> Option<String> {
    let dots = t.matches('.').count();
    let commas = t.matches(',').count();
    let out = if dots >= 1 && commas == 0 {
        let after = t.rsplit('.').next().unwrap_or("");
        if (dots > 1 || after.len() == 3) && t.len() >= 5 {
            t.replace('.', "")
        } else {
            t.to_owned()
        }
    } else if commas >= 1 && dots == 0 {
        let after = t.rsplit(',').next().unwrap_or("");
        if (commas > 1 || after.len() == 3) && t.len() >= 5 {
            t.replace(',', "")
        } else {
            t.replace(',', ".")
        }
    } else if dots >= 1 && commas >= 1 {
        let last_dot = t.rfind('.').unwrap_or(0);
        let last_comma = t.rfind(',').unwrap_or(0);
        if last_comma > last_dot {
            t.replace('.', "").replace(',', ".")
        } else {
            t.replace(',', "")
        }
    } else {
        t.to_owned()
    };
    Some(out)
}

/// Returns `true` if `raw` is a clean single financial/numeric amount suitable for `Finance ▸`.
pub fn is_financial_number(raw: &str) -> bool {
    let Some(v) = parse_single_money_or_number(raw) else {
        return false;
    };
    let s = raw.trim();
    let has_currency = s.starts_with("Rp")
        || s.starts_with("RM")
        || s.starts_with('$')
        || s.starts_with("S$")
        || s.starts_with('€')
        || s.starts_with("IDR")
        || s.starts_with("USD");
    has_currency || v.abs() >= 100.0
}

/// Extracts raw Excel-ready numeric string (`Rp 1.450.000,50` -> `1450000.5`).
pub fn extract_raw_number(raw: &str) -> Result<String, &'static str> {
    let v = parse_single_money_or_number(raw).ok_or("Not a valid financial number")?;
    if (v - v.round()).abs() < 1e-9 {
        Ok(format!("{}", v.round() as i64))
    } else {
        let s = format!("{v:.2}");
        Ok(s.trim_end_matches('0').trim_end_matches('.').to_owned())
    }
}

/// Swaps US (`1,250.50`) and Indonesian/European (`1.250,50`) number formatting cleanly.
pub fn swap_us_id_number(raw: &str) -> Result<String, &'static str> {
    let s = raw.trim();
    let v = parse_single_money_or_number(s).ok_or("Not a valid formatted number")?;
    // Detect current separator style: if comma is decimal OR dot is thousands -> convert to US, else ID.
    let dots = s.matches('.').count();
    let commas = s.matches(',').count();
    let is_id_style = if dots >= 1 && commas >= 1 {
        s.rfind(',').unwrap_or(0) > s.rfind('.').unwrap_or(0)
    } else if dots >= 1 {
        let after = s.rsplit('.').next().unwrap_or("");
        dots > 1 || after.len() == 3
    } else if commas == 1 {
        let after = s.rsplit(',').next().unwrap_or("");
        after.len() != 3
    } else {
        false
    };
    Ok(format_grouped_number(v, !is_id_style))
}

/// Adds regional tax (`base * (1 + rate/100)`) and returns `(tax_amount, total)`.
pub fn add_tax(base: f64, rate_pct: f64) -> (f64, f64) {
    let tax = base * (rate_pct / 100.0);
    (tax, base + tax)
}

/// Splits gross tax-inclusive amount (`gross / (1 + rate/100)`) into `(dpp_base, tax_amount)`.
pub fn split_tax(gross: f64, rate_pct: f64) -> (f64, f64) {
    let divisor = 1.0 + (rate_pct / 100.0);
    let dpp = gross / divisor;
    let tax = gross - dpp;
    (dpp, tax)
}

/// Formats `Add Tax` result string for a clip using `region`.
pub fn apply_add_regional_tax(raw: &str, region: FinanceRegion) -> Result<String, &'static str> {
    let base = parse_single_money_or_number(raw).ok_or("Not a valid amount")?;
    let rate = region.effective_tax_rate_pct();
    let (_, total) = add_tax(base, rate);
    Ok(region.format_money(total))
}

/// Formats `Split DPP & Tax` result string for a clip using `region`.
pub fn apply_split_regional_tax(raw: &str, region: FinanceRegion) -> Result<String, &'static str> {
    let gross = parse_single_money_or_number(raw).ok_or("Not a valid amount")?;
    let rate = region.effective_tax_rate_pct();
    let (dpp, tax) = split_tax(gross, rate);
    let tax_lbl = region.tax_name();
    Ok(format!(
        "DPP: {} | {tax_lbl} ({rate:.0}%): {}",
        region.format_money(dpp),
        region.format_money(tax)
    ))
}

impl FinanceRegion {
    /// Non-zero effective rate used by 1-click `+Tax` / `Split Tax` actions (`10%` fallback for US 0%).
    pub const fn effective_tax_rate_pct(self) -> f64 {
        let r = self.tax_rate_pct();
        if r > 0.0 { r } else { 10.0 }
    }
}

/// Formats the auto-summed total of a dirty multi-line price list for 1-click Copy/Paste.
pub fn format_dirty_sum_total(raw: &str, region: FinanceRegion) -> Result<String, &'static str> {
    let ds = quick_sum_dirty_text(raw).ok_or("No price list detected")?;
    if ds.has_rp {
        Ok(format!("Rp {}", format_grouped_number(ds.total, true)))
    } else {
        Ok(region.format_money(ds.total))
    }
}

// ── Terbilang Rupiah (Indonesia) & Amount in Words (English) ─────────────────

/// Converts a non-negative integer amount into Indonesian Terbilang Rupiah
/// (e.g. `4500000` -> `"empat juta lima ratus ribu rupiah"`).
pub fn terbilang_idr(n: u64) -> String {
    if n == 0 {
        return "nol rupiah".to_owned();
    }
    if n >= 1_000_000_000_000_000 {
        return format!("{n} rupiah");
    }
    format!("{} rupiah", terbilang_core(n).trim())
}

fn terbilang_core(n: u64) -> String {
    const SATUAN: [&str; 12] = [
        "", "satu", "dua", "tiga", "empat", "lima", "enam", "tujuh", "delapan", "sembilan",
        "sepuluh", "sebelas",
    ];
    match n {
        0 => String::new(),
        1..=11 => SATUAN[n as usize].to_owned(),
        12..=19 => format!("{} belas", SATUAN[(n - 10) as usize]),
        20..=99 => join_non_empty(&[
            format!("{} puluh", SATUAN[(n / 10) as usize]),
            terbilang_core(n % 10),
        ]),
        100..=199 => join_non_empty(&["seratus".to_owned(), terbilang_core(n - 100)]),
        200..=999 => join_non_empty(&[
            format!("{} ratus", SATUAN[(n / 100) as usize]),
            terbilang_core(n % 100),
        ]),
        1_000..=1_999 => join_non_empty(&["seribu".to_owned(), terbilang_core(n - 1_000)]),
        2_000..=999_999 => join_non_empty(&[
            format!("{} ribu", terbilang_core(n / 1_000)),
            terbilang_core(n % 1_000),
        ]),
        1_000_000..=999_999_999 => join_non_empty(&[
            format!("{} juta", terbilang_core(n / 1_000_000)),
            terbilang_core(n % 1_000_000),
        ]),
        1_000_000_000..=999_999_999_999 => join_non_empty(&[
            format!("{} miliar", terbilang_core(n / 1_000_000_000)),
            terbilang_core(n % 1_000_000_000),
        ]),
        _ => join_non_empty(&[
            format!("{} triliun", terbilang_core(n / 1_000_000_000_000)),
            terbilang_core(n % 1_000_000_000_000),
        ]),
    }
}

fn join_non_empty(parts: &[String]) -> String {
    parts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Converts a financial string into Terbilang Rupiah (`ID`) or English words (`MY`/`SG`/`US`/`EU`).
pub fn format_terbilang_for_region(
    raw: &str,
    region: FinanceRegion,
) -> Result<String, &'static str> {
    let v = parse_single_money_or_number(raw).ok_or("Not a valid amount")?;
    if v < 0.0 || v > 999_999_999_999_999.0 {
        return Err("Amount out of Terbilang range");
    }
    let whole = v.round() as u64;
    if region == FinanceRegion::Id || raw.trim().starts_with("Rp") || raw.trim().starts_with("IDR")
    {
        Ok(terbilang_idr(whole))
    } else {
        let unit = match region {
            FinanceRegion::My => "ringgit",
            FinanceRegion::Sg => "Singapore dollars",
            FinanceRegion::Eu => "euros",
            _ => "dollars",
        };
        Ok(format!("{} {unit}", number_to_words_en(whole)))
    }
}

fn number_to_words_en(n: u64) -> String {
    if n == 0 {
        return "zero".to_owned();
    }
    number_to_words_en_core(n)
}

fn number_to_words_en_core(n: u64) -> String {
    const ONES: [&str; 20] = [
        "",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    match n {
        0 => String::new(),
        1..=19 => ONES[n as usize].to_owned(),
        20..=99 => join_non_empty(&[
            TENS[(n / 10) as usize].to_owned(),
            number_to_words_en_core(n % 10),
        ]),
        100..=999 => join_non_empty(&[
            format!("{} hundred", ONES[(n / 100) as usize]),
            number_to_words_en_core(n % 100),
        ]),
        1_000..=999_999 => join_non_empty(&[
            format!("{} thousand", number_to_words_en_core(n / 1_000)),
            number_to_words_en_core(n % 1_000),
        ]),
        1_000_000..=999_999_999 => join_non_empty(&[
            format!("{} million", number_to_words_en_core(n / 1_000_000)),
            number_to_words_en_core(n % 1_000_000),
        ]),
        1_000_000_000..=999_999_999_999 => join_non_empty(&[
            format!("{} billion", number_to_words_en_core(n / 1_000_000_000)),
            number_to_words_en_core(n % 1_000_000_000),
        ]),
        _ => join_non_empty(&[
            format!(
                "{} trillion",
                number_to_words_en_core(n / 1_000_000_000_000)
            ),
            number_to_words_en_core(n % 1_000_000_000_000),
        ]),
    }
}

// ── Quick Sum from Dirty Multi-Line Price Text ───────────────────────────────

/// Result of auto-summing prices from dirty multi-line text (`Kopi Rp 25.000\nOngkir 12.000`).
#[derive(Debug, Clone, PartialEq)]
pub struct DirtyPriceSum {
    pub count: usize,
    pub total: f64,
    pub has_rp: bool,
}

/// Extracts and sums prices from dirty multi-line text (e.g. `"Kopi Rp 25.000\nOngkir 12.000"`).
/// Requires `>= 2` lines with price-like numbers while rejecting dates, phones, times, and IDs.
pub fn quick_sum_dirty_text(raw: &str) -> Option<DirtyPriceSum> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16_384 || !trimmed.contains('\n') {
        return None;
    }
    let mut sum = 0.0f64;
    let mut count = 0usize;
    let mut has_rp = false;
    let mut has_label_text = false;

    for line in trimmed.lines().take(200) {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.chars().any(|c| c.is_alphabetic()) {
            has_label_text = true;
        }
        if l.contains("Rp") || l.contains("IDR") {
            has_rp = true;
        }
        if let Some(val) = extract_line_price(l) {
            sum += val;
            count += 1;
        }
    }
    if count >= 2 && has_label_text && sum.is_finite() && sum > 0.0 {
        Some(DirtyPriceSum {
            count,
            total: sum,
            has_rp,
        })
    } else {
        None
    }
}

fn extract_line_price(line: &str) -> Option<f64> {
    // Prefer rightmost price-like token on the line (typical `Item Name Rp 25.000` layout).
    let tokens: Vec<&str> = line.split_whitespace().collect();
    for &tok in tokens.iter().rev() {
        let clean = tok.trim_matches(|c: char| matches!(c, '(' | ')' | ':' | ';' | ','));
        if clean.is_empty()
            || clean.starts_with('#')
            || clean.contains(':')
            || clean.contains('/')
            || clean.matches('-').count() >= 2
        {
            continue;
        }
        let has_cur = clean.starts_with("Rp")
            || clean.starts_with("RM")
            || clean.starts_with('$')
            || clean.starts_with('€');
        if let Some(v) = parse_single_money_or_number(clean) {
            // For bare numbers without currency prefix on dirty prose lines, require >= 100
            // (so quantities like `2x` or list indices `1.` aren't mistaken for prices).
            if has_cur || v >= 100.0 {
                return Some(v);
            }
        }
    }
    None
}

// ── Smart Anti-Spam FX Rates Cache (Frankfurter / ECB) ───────────────────────

/// Local cached FX rates relative to `USD = 1.0`, with 12h TTL & exponential failure backoff.
#[derive(Debug, Clone)]
pub struct FxRatesCache {
    pub fetched_at_secs: u64,
    pub ecb_date: String,
    pub last_attempt_secs: u64,
    pub consecutive_failures: u32,
    pub rates_from_usd: Vec<(String, f64)>,
}

impl Default for FxRatesCache {
    fn default() -> Self {
        Self::offline_seed()
    }
}

impl FxRatesCache {
    /// Approximate offline seed rates (clearly marked `"Est. offline"` until synced once from ECB).
    pub fn offline_seed() -> Self {
        Self {
            fetched_at_secs: 0,
            ecb_date: String::new(),
            last_attempt_secs: 0,
            consecutive_failures: 0,
            rates_from_usd: vec![
                ("USD".to_owned(), 1.0),
                ("IDR".to_owned(), 16_200.0),
                ("MYR".to_owned(), 4.45),
                ("SGD".to_owned(), 1.34),
                ("EUR".to_owned(), 0.92),
                ("GBP".to_owned(), 0.79),
                ("JPY".to_owned(), 154.0),
                ("AUD".to_owned(), 1.54),
                ("CNY".to_owned(), 7.25),
                ("THB".to_owned(), 34.5),
                ("PHP".to_owned(), 58.0),
                ("KRW".to_owned(), 1_390.0),
                ("INR".to_owned(), 84.5),
                ("CHF".to_owned(), 0.88),
                ("CAD".to_owned(), 1.40),
                ("HKD".to_owned(), 7.78),
                ("NZD".to_owned(), 1.68),
            ],
        }
    }

    /// Anti-spam gate: returns `true` ONLY when cache is older than 12h AND failure backoff elapsed.
    pub fn should_fetch(&self, now_secs: u64) -> bool {
        if self.fetched_at_secs > 0
            && now_secs.saturating_sub(self.fetched_at_secs) < FX_CACHE_TTL_SECS
        {
            return false;
        }
        if self.last_attempt_secs > 0 {
            let backoff: u64 = match self.consecutive_failures {
                0 => 60,
                1 => 60,
                2 => 300,
                3 => 1_800,
                _ => 7_200,
            };
            if now_secs.saturating_sub(self.last_attempt_secs) < backoff {
                return false;
            }
        }
        true
    }

    pub fn record_failure(&mut self, now_secs: u64) {
        self.last_attempt_secs = now_secs;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
    }

    pub fn apply_synced(&mut self, ecb_date: String, rates: Vec<(String, f64)>, now_secs: u64) {
        self.fetched_at_secs = now_secs;
        self.last_attempt_secs = now_secs;
        self.consecutive_failures = 0;
        self.ecb_date = ecb_date;
        self.rates_from_usd = rates;
        if !self.rates_from_usd.iter().any(|(k, _)| k == "USD") {
            self.rates_from_usd.push(("USD".to_owned(), 1.0));
        }
    }

    pub fn convert(&self, amount: f64, from: &str, to: &str) -> Option<f64> {
        if !amount.is_finite() {
            return None;
        }
        let f = from.to_ascii_uppercase();
        let t = to.to_ascii_uppercase();
        let r_from = self.rates_from_usd.iter().find(|(k, _)| k == &f)?.1;
        let r_to = self.rates_from_usd.iter().find(|(k, _)| k == &t)?.1;
        if !r_from.is_finite() || !r_to.is_finite() || r_from <= 0.0 || r_to <= 0.0 {
            return None;
        }
        let res = (amount / r_from) * r_to;
        res.is_finite().then_some(res)
    }

    pub fn source_badge(&self) -> String {
        if self.ecb_date.is_empty() {
            "Est. offline (syncing ECB...)".to_owned()
        } else {
            format!("ECB {}", self.ecb_date)
        }
    }

    pub fn serialize_tsv(&self) -> String {
        let mut out = format!(
            "META\t{}\t{}\t{}\t{}\n",
            self.fetched_at_secs, self.ecb_date, self.last_attempt_secs, self.consecutive_failures
        );
        for (code, rate) in &self.rates_from_usd {
            out.push_str(&format!("RATE\t{code}\t{rate}\n"));
        }
        out
    }

    pub fn parse_tsv(raw: &str) -> Self {
        let mut cache = Self::offline_seed();
        let mut parsed_rates = Vec::new();
        for line in raw.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.first() == Some(&"META") && cols.len() >= 5 {
                cache.fetched_at_secs = cols[1].parse().unwrap_or(0);
                cache.ecb_date = cols[2].to_owned();
                cache.last_attempt_secs = cols[3].parse().unwrap_or(0);
                cache.consecutive_failures = cols[4].parse().unwrap_or(0);
            } else if cols.first() == Some(&"RATE")
                && cols.len() >= 3
                && let Ok(r) = cols[2].parse::<f64>()
                && r > 0.0
                && r.is_finite()
            {
                parsed_rates.push((cols[1].to_owned(), r));
            }
        }
        if !parsed_rates.is_empty() {
            cache.rates_from_usd = parsed_rates;
        }
        cache
    }
}

/// Parses Frankfurter API JSON (`{"amount":1.0,"base":"USD","date":"2026-12-26","rates":{"IDR":16210,...}}`)
/// with zero external JSON crates.
pub fn parse_frankfurter_json(json: &str) -> Option<(String, Vec<(String, f64)>)> {
    let date_key = "\"date\"";
    let dpos = json.find(date_key)?;
    let drest = json[dpos + date_key.len()..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let dquote = drest.strip_prefix('"')?;
    let dend = dquote.find('"')?;
    let ecb_date = dquote[..dend].to_owned();

    let rates_key = "\"rates\"";
    let rpos = json.find(rates_key)?;
    let rrest = json[rpos + rates_key.len()..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let rbody = rrest.strip_prefix('{')?;
    let rend = rbody.find('}')?;
    let inner = &rbody[..rend];

    let mut rates = vec![("USD".to_owned(), 1.0)];
    for entry in inner.split(',') {
        let Some((k_raw, v_raw)) = entry.split_once(':') else {
            continue;
        };
        let code = k_raw.trim().trim_matches('"').to_ascii_uppercase();
        if code.len() == 3
            && code.bytes().all(|b| b.is_ascii_uppercase())
            && let Ok(val) = v_raw.trim().parse::<f64>()
            && val > 0.0
            && val.is_finite()
        {
            if let Some(slot) = rates.iter_mut().find(|(k, _)| k == &code) {
                slot.1 = val;
            } else {
                rates.push((code, val));
            }
        }
    }
    if rates.len() < 3 {
        return None;
    }
    Some((ecb_date, rates))
}

// ── Search Bar Finance Natural Syntax (`+ppn`, `+sst`, `split ppn`, `100 usd to idr`) ─

/// Outcome of evaluating a finance search bar query.
pub struct FinanceSearchOutcome {
    pub command: SearchCommandResult,
    /// `true` when the query used FX rates (caller may trigger a lazy anti-spam background sync).
    pub used_fx: bool,
}

/// Evaluates natural Finance queries in the search bar without requiring `=`:
/// - `1500000 +ppn`, `1500000 +sst`, `1500000 +gst`, `1500000 +vat`, `1500000 +tax 12%`
/// - `1665000 split ppn`, `1665000 -ppn`, `1665000 -sst`, `1665000 -gst`
/// - `100 usd to idr`, `500 myr to idr`, `250 sgd in idr`
pub fn eval_finance_search(
    query: &str,
    region: FinanceRegion,
    fx: &FxRatesCache,
) -> Option<FinanceSearchOutcome> {
    let trimmed = query
        .trim()
        .strip_prefix('=')
        .unwrap_or(query.trim())
        .trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return None;
    }

    // 1. Live FX currency conversion: `<amount> <CUR1> to|in <CUR2>`
    if let Some(fx_res) = eval_fx_query(trimmed, fx) {
        return Some(FinanceSearchOutcome {
            command: fx_res,
            used_fx: true,
        });
    }

    // 2. Natural tax expressions: `<amount> +ppn|+sst|+gst|+vat|+tax [rate%]` or `split ppn|-ppn`
    if let Some(tax_res) = eval_tax_query(trimmed, region) {
        return Some(FinanceSearchOutcome {
            command: tax_res,
            used_fx: false,
        });
    }

    None
}

fn eval_fx_query(s: &str, fx: &FxRatesCache) -> Option<SearchCommandResult> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    // Support:
    // - 4 tokens: `100 usd to idr` / `500 myr in idr` / `Rp 1000000 to usd`
    // - 3 tokens: `100usd to idr`, `$100 to idr`, `€50 to idr`, `RM500 to idr`
    let (amt_str, from, sep, to) = if parts.len() == 4 {
        let p0_up = parts[0].to_ascii_uppercase();
        if matches!(p0_up.as_str(), "RP" | "RP." | "RM" | "S$" | "$" | "€") {
            let cur = symbol_to_currency(&p0_up)?;
            (parts[1], cur.to_owned(), parts[2], parts[3])
        } else {
            (parts[0], parts[1].to_ascii_uppercase(), parts[2], parts[3])
        }
    } else if parts.len() == 3 {
        let (a, c) = split_attached_amount_currency(parts[0])?;
        (a, c, parts[1], parts[2])
    } else {
        return None;
    };
    let sep_low = sep.to_ascii_lowercase();
    if sep_low != "to" && sep_low != "in" && sep_low != "->" {
        return None;
    }
    let to_up = to.to_ascii_uppercase();
    if !SUPPORTED_FX_CODES.contains(&from.as_str()) || !SUPPORTED_FX_CODES.contains(&to_up.as_str())
    {
        return None;
    }
    let amount = parse_single_money_or_number(amt_str)?;
    if amount <= 0.0 {
        return None;
    }
    let converted = fx.convert(amount, &from, &to_up)?;
    if !converted.is_finite() || converted.abs() >= 9e15 {
        return None;
    }
    let dot_th = to_up == "IDR" || to_up == "EUR";
    let formatted = format_grouped_number(converted, dot_th);
    let raw_out =
        if (converted - converted.round()).abs() < 1e-6 || to_up == "IDR" || to_up == "JPY" {
            format!("{:.0}", converted.round())
        } else {
            format!("{converted:.2}")
        };
    Some(SearchCommandResult {
        title: format!("= {formatted} {to_up}"),
        subtitle: format!(
            "{amt_str} {from} → {to_up} · {} · Enter to paste",
            fx.source_badge()
        ),
        output: raw_out,
        is_sensitive: false,
        action: CommandAction::PasteText,
    })
}

fn symbol_to_currency(sym: &str) -> Option<&'static str> {
    match sym {
        "RP" | "RP." => Some("IDR"),
        "RM" => Some("MYR"),
        "S$" => Some("SGD"),
        "$" => Some("USD"),
        "€" => Some("EUR"),
        _ => None,
    }
}

fn split_attached_amount_currency(tok: &str) -> Option<(&str, String)> {
    // Prefix symbol: `$100`, `€50`, `S$100`, `RM500`, `Rp50000`
    for (pref, cur) in [
        ("S$", "SGD"),
        ("s$", "SGD"),
        ("RM", "MYR"),
        ("rm", "MYR"),
        ("Rp", "IDR"),
        ("rp", "IDR"),
        ("RP", "IDR"),
        ("$", "USD"),
        ("€", "EUR"),
    ] {
        if let Some(rest) = tok.strip_prefix(pref)
            && !rest.is_empty()
            && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
        {
            return Some((rest, cur.to_owned()));
        }
    }
    // Suffix currency: `100usd`, `500myr`
    if tok.len() >= 4 {
        let split_at = tok.len() - 3;
        if tok.is_char_boundary(split_at) {
            let (num, cur) = tok.split_at(split_at);
            if cur.bytes().all(|b| b.is_ascii_alphabetic())
                && num.bytes().any(|b| b.is_ascii_digit())
            {
                return Some((num, cur.to_ascii_uppercase()));
            }
        }
    }
    None
}

fn eval_tax_query(s: &str, region: FinanceRegion) -> Option<SearchCommandResult> {
    // Normalize `1500000+ppn` -> `1500000 +ppn` and `1500000 + ppn` -> `1500000 +ppn`.
    let mut norm = s.to_ascii_lowercase();
    for kw in ["ppn", "sst", "gst", "vat", "tax"] {
        norm = norm
            .replace(&format!("+ {kw}"), &format!(" +{kw}"))
            .replace(&format!("- {kw}"), &format!(" -{kw}"))
            .replace(&format!("+{kw}"), &format!(" +{kw}"))
            .replace(&format!("-{kw}"), &format!(" -{kw}"));
    }
    let parts: Vec<&str> = norm.split_whitespace().collect();
    if parts.len() < 2 || parts.len() > 4 {
        return None;
    }
    let amount = parse_single_money_or_number(parts[0])?;
    if amount <= 0.0 {
        return None;
    }

    // Determine mode (`add` vs `split`) and tax keyword (`ppn`, `sst`, `gst`, `vat`, `tax`)
    let (is_split, kw, rate_token) = if parts[1] == "split" && parts.len() >= 3 {
        (true, parts[2], parts.get(3).copied())
    } else if let Some(k) = parts[1].strip_prefix('+') {
        (false, k, parts.get(2).copied())
    } else {
        let k = parts[1].strip_prefix('-')?;
        (true, k, parts.get(2).copied())
    };

    let (tax_label, default_rate, display_region) = match kw {
        "ppn" => ("PPN", 11.0, FinanceRegion::Id),
        "sst" => ("SST", 8.0, FinanceRegion::My),
        "gst" => ("GST", 9.0, FinanceRegion::Sg),
        "vat" => ("VAT", 20.0, FinanceRegion::Eu),
        "tax" => (
            region.tax_name(),
            if region.tax_rate_pct() > 0.0 {
                region.tax_rate_pct()
            } else {
                11.0
            },
            region,
        ),
        _ => return None,
    };

    let rate = rate_token
        .and_then(|rt| rt.trim_end_matches('%').parse::<f64>().ok())
        .filter(|&r| r > 0.0 && r <= 100.0)
        .unwrap_or(default_rate);

    if is_split {
        let (dpp, tax) = split_tax(amount, rate);
        if !dpp.is_finite() || !tax.is_finite() || dpp.abs() >= 9e15 {
            return None;
        }
        let dpp_s = display_region.format_money(dpp);
        let tax_s = display_region.format_money(tax);
        Some(SearchCommandResult {
            title: format!("DPP {dpp_s} | {tax_label} {tax_s}"),
            subtitle: format!(
                "Split {tax_label} {rate:.0}% from {} · Enter to paste",
                display_region.format_money(amount)
            ),
            output: format!("DPP: {dpp_s} | {tax_label} ({rate:.0}%): {tax_s}"),
            is_sensitive: false,
            action: CommandAction::PasteText,
        })
    } else {
        let (tax, total) = add_tax(amount, rate);
        if !total.is_finite() || !tax.is_finite() || total.abs() >= 9e15 {
            return None;
        }
        let total_s = display_region.format_money(total);
        let tax_s = display_region.format_money(tax);
        Some(SearchCommandResult {
            title: format!("= {total_s}"),
            subtitle: format!(
                "Base {} + {tax_label} {rate:.0}% ({tax_s}) · Enter to paste",
                display_region.format_money(amount)
            ),
            output: total_s,
            is_sensitive: false,
            action: CommandAction::PasteText,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terbilang_and_us_id_swap_and_raw_number_work() {
        assert_eq!(
            terbilang_idr(4_500_000),
            "empat juta lima ratus ribu rupiah"
        );
        assert_eq!(terbilang_idr(1_111), "seribu seratus sebelas rupiah");
        assert_eq!(terbilang_idr(0), "nol rupiah");

        assert_eq!(swap_us_id_number("1,250.50").unwrap(), "1.250,50");
        assert_eq!(swap_us_id_number("1.250,50").unwrap(), "1,250.50");
        assert_eq!(extract_raw_number("Rp 1.450.000,50").unwrap(), "1450000.5");
    }

    #[test]
    fn natural_tax_search_handles_ppn_sst_gst_and_split() {
        let fx = FxRatesCache::offline_seed();
        let add = eval_finance_search("1500000 +ppn", FinanceRegion::Id, &fx).unwrap();
        assert!(!add.used_fx);
        assert_eq!(add.command.title, "= Rp 1.665.000");
        // Natural spacing variants (`+ ppn` and `1500000+ppn`) must also work.
        assert_eq!(
            eval_finance_search("1500000 + ppn", FinanceRegion::Id, &fx)
                .unwrap()
                .command
                .title,
            "= Rp 1.665.000"
        );
        assert_eq!(
            eval_finance_search("1500000+ppn", FinanceRegion::Id, &fx)
                .unwrap()
                .command
                .title,
            "= Rp 1.665.000"
        );
        // Compact FX syntax (`$100 to idr` and `100usd to idr`).
        assert!(
            eval_finance_search("$100 to idr", FinanceRegion::Id, &fx)
                .unwrap()
                .used_fx
        );
        assert!(
            eval_finance_search("100usd to idr", FinanceRegion::Id, &fx)
                .unwrap()
                .used_fx
        );

        let sst = eval_finance_search("1000 +sst", FinanceRegion::My, &fx).unwrap();
        assert_eq!(sst.command.title, "= RM 1,080");

        let split = eval_finance_search("1665000 split ppn", FinanceRegion::Id, &fx).unwrap();
        assert!(split.command.title.contains("DPP Rp 1.500.000"));
        assert!(split.command.title.contains("PPN Rp 165.000"));
    }

    #[test]
    fn dirty_text_quick_sum_sums_prices_and_ignores_dates_and_phones() {
        let receipt = "Kopi Susu Rp 25.000\nOngkir 12.000\nAdmin 2.500";
        let sum = quick_sum_dirty_text(receipt).expect("dirty price sum");
        assert_eq!(sum.count, 3);
        assert!((sum.total - 39_500.0).abs() < 1e-6);
        assert!(sum.has_rp);

        // Plain prose with dates/phones must NOT trigger dirty sum.
        assert!(quick_sum_dirty_text("Meeting 2026-12-27\nCall 081234567890").is_none());
    }

    #[test]
    fn fx_cache_enforces_12h_ttl_backoff_and_parses_frankfurter_json() {
        let json = r#"{"amount":1.0,"base":"USD","date":"2026-12-26","rates":{"EUR":0.91,"IDR":16150.5,"MYR":4.42,"SGD":1.33}}"#;
        let (date, rates) = parse_frankfurter_json(json).expect("valid frankfurter json");
        assert_eq!(date, "2026-12-26");

        let mut cache = FxRatesCache::offline_seed();
        let t0 = 1_700_000_000;
        assert!(cache.should_fetch(t0));
        cache.apply_synced(date, rates, t0);
        // Anti-spam: strictly blocked for 12 hours after sync.
        assert!(!cache.should_fetch(t0 + 60));
        assert!(!cache.should_fetch(t0 + FX_CACHE_TTL_SECS - 1));
        assert!(cache.should_fetch(t0 + FX_CACHE_TTL_SECS));

        // Exponential backoff on failures (60s -> 300s -> 1800s -> 7200s).
        let mut failing = FxRatesCache::offline_seed();
        failing.record_failure(t0);
        assert!(!failing.should_fetch(t0 + 30));
        assert!(failing.should_fetch(t0 + 60));
        failing.record_failure(t0 + 60);
        assert!(!failing.should_fetch(t0 + 180));
        assert!(failing.should_fetch(t0 + 360));

        // Conversion uses synced ECB rates cleanly.
        let out = eval_finance_search("100 usd to idr", FinanceRegion::Id, &cache).unwrap();
        assert!(out.used_fx);
        assert!(out.command.title.contains("1.615.050 IDR"));
        assert!(out.command.subtitle.contains("ECB 2026-12-26"));
    }

    #[test]
    fn guards_non_finite_and_overflow_fx_and_trillion_words() {
        let fx = FxRatesCache::offline_seed();
        assert!(fx.convert(f64::NAN, "USD", "IDR").is_none());
        assert!(fx.convert(f64::INFINITY, "USD", "IDR").is_none());
        assert!(fx.convert(1e308, "USD", "IDR").is_none());
        assert_eq!(format_grouped_number(f64::NAN, true), "0");
        assert_eq!(format_grouped_number(f64::INFINITY, false), "0");
        // Huge amounts must return None cleanly instead of saturating to i64::MAX / u64::MAX.
        assert!(
            eval_finance_search("1000000000000000 usd to idr", FinanceRegion::Id, &fx).is_none()
        );
        assert!(eval_finance_search("999999999999999999 +ppn", FinanceRegion::Id, &fx).is_none());
        // English words must handle round numbers (no trailing "zero") and trillions cleanly.
        assert_eq!(
            format_terbilang_for_region("0", FinanceRegion::Us).unwrap(),
            "zero dollars"
        );
        assert_eq!(
            format_terbilang_for_region("20", FinanceRegion::Us).unwrap(),
            "twenty dollars"
        );
        assert_eq!(
            format_terbilang_for_region("100", FinanceRegion::Us).unwrap(),
            "one hundred dollars"
        );
        assert_eq!(
            format_terbilang_for_region("2000000000000", FinanceRegion::Us).unwrap(),
            "two trillion dollars"
        );
    }
}
