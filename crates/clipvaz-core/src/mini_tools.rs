//! Wave A Clipboard-First Mini-Tools (pure Rust, zero external crates, zero network):
//! - Live Search-Bar Calculator & Unit Converter (`= 145000 * 1.11`, `= 75 kg to lb`, `= 2.5 gib to mb`)
//! - Instant Generators (`>uuid`, `>uuid7`, `>ulid`, `>nanoid`, `>pass`, `>lorem`, `>dummy`)
//! - HTML Entity Encode/Decode, Smart Slugify & Safe Windows Filename
//! - Config Converter (`JSON <-> YAML <-> TOML`) & `.env` Sanitizer (`Strip .env Values`)
//! - Timezone Auto-Converter (`14:00 UTC` / `9:30 AM PST` -> local time)

use crate::dev_tools::{format_uuid_v4, json_string_escape, json_string_unescape};
use crate::fend_eval::{
    DEFAULT_FEND_TIMEOUT_MS, FendEvalOptions, clean_fend_paste_output, eval_fend_with_options,
    format_fend_display, is_safe_auto_fend_query,
};
use crate::finance_tools::FxRatesCache;
use crate::rich_preview::evaluate_math_preview;

/// Action executed when pressing Enter on an active search-bar command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAction {
    PasteText,
    OpenScratchpad,
    PickColor,
    SnipOcr,
    SnipImage,
    LivePin,
    LanReceiveQr,
}

/// Result of evaluating a live `=` or `>` command in the search bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchCommandResult {
    pub title: String,
    pub subtitle: String,
    pub output: String,
    pub is_sensitive: bool,
    pub action: CommandAction,
}

/// Evaluates `= <expr>`, auto-smart math/unit expressions (`145000 * 1.11`, `75 kg to lb`),
/// or `/<command>` (with `>` legacy alias) in the search bar.
/// Returns `None` if the query is a normal clipboard search.
pub fn eval_search_bar_command(
    query: &str,
    random_bytes: &[u8; 32],
    epoch_ms: u64,
) -> Option<SearchCommandResult> {
    eval_search_bar_command_with_context(query, random_bytes, epoch_ms, 0, None, None)
}

/// Context-aware variant supporting offline `FxRatesCache` compound FX, local timezone date math,
/// and selected-clip numeric variable (`clip`) in `fend-core`.
pub fn eval_search_bar_command_with_context(
    query: &str,
    random_bytes: &[u8; 32],
    epoch_ms: u64,
    tz_offset_secs: i64,
    fx_cache: Option<&FxRatesCache>,
    selected_clip_value: Option<f64>,
) -> Option<SearchCommandResult> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let fend_opts = FendEvalOptions {
        timeout_ms: DEFAULT_FEND_TIMEOUT_MS,
        epoch_ms: (epoch_ms > 0).then_some(epoch_ms),
        tz_offset_secs,
        fx_cache,
        clip_value: selected_clip_value,
    };
    if let Some(expr) = trimmed.strip_prefix('=') {
        let expr = expr.trim();
        if expr.is_empty() {
            return Some(SearchCommandResult {
                title: "Calculator & Unit Converter".to_owned(),
                subtitle: "Try: 145000 * 1.11  ·  today + 14 days  ·  clip * 1.11".to_owned(),
                output: String::new(),
                is_sensitive: false,
                action: CommandAction::PasteText,
            });
        }
        if let Some((formatted, raw_val, desc)) = eval_unit_conversion(expr) {
            return Some(SearchCommandResult {
                title: format!("= {formatted}"),
                subtitle: format!("{desc} · Press Enter to copy & paste"),
                output: raw_val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            });
        }
        if let Some(fend_ans) = eval_fend_with_options(expr, fend_opts) {
            let clean_val = clean_fend_paste_output(&fend_ans);
            let display = format_fend_display(&fend_ans);
            return Some(SearchCommandResult {
                title: format!("= {display}"),
                subtitle: "Calculator & Unit Engine · Press Enter to copy & paste".to_owned(),
                output: clean_val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            });
        }
        if let Some(ans) = evaluate_math_preview(expr) {
            let clean_val = ans.trim_start_matches("= ").replace(',', "");
            return Some(SearchCommandResult {
                title: ans,
                subtitle: "Calculator · Press Enter to copy & paste".to_owned(),
                output: clean_val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            });
        }
        return Some(SearchCommandResult {
            title: "Type a math or unit expression...".to_owned(),
            subtitle: "Examples: 120 * 1.11  ·  100 km to miles  ·  0xff to binary".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        });
    }

    // Slash commands (`/pick`, `/uuid`, `/pass 20`, ...) — skip closed `/regex/` patterns.
    let is_closed_regex = trimmed.len() >= 3
        && trimmed.starts_with('/')
        && trimmed.ends_with('/')
        && !trimmed.contains(char::is_whitespace);
    if !is_closed_regex
        && let Some(cmd_raw) = trimmed
            .strip_prefix('/')
            .or_else(|| trimmed.strip_prefix('>'))
    {
        return Some(eval_gt_command(cmd_raw.trim(), random_bytes, epoch_ms));
    }

    // Auto-Smart Unit Converter (no `=` required, e.g. `75 kg to lb`, `2.5 gib to mb`, `24 px to rem`).
    if let Some((formatted, raw_val, desc)) = eval_unit_conversion(trimmed) {
        return Some(SearchCommandResult {
            title: format!("= {formatted}"),
            subtitle: format!("{desc} · Press Enter to copy & paste"),
            output: raw_val,
            is_sensitive: false,
            action: CommandAction::PasteText,
        });
    }

    // Auto-Smart `fend-core` Unit / Base / Percentage / Date / Function Evaluator (strictly guarded).
    if is_safe_auto_fend_query(trimmed)
        && let Some(fend_ans) = eval_fend_with_options(trimmed, fend_opts)
    {
        let clean_val = clean_fend_paste_output(&fend_ans);
        let display = format_fend_display(&fend_ans);
        return Some(SearchCommandResult {
            title: format!("= {display}"),
            subtitle: "Auto Calculator · Press Enter to copy & paste".to_owned(),
            output: clean_val,
            is_sensitive: false,
            action: CommandAction::PasteText,
        });
    }

    // Auto-Smart Calculator (no `=` required, e.g. `145000 * 1.11`, `(120 + 30) / 5`).
    // Rejects plain numbers, dates (`2026-12-27`), and phone numbers (`0812-3456-7890`).
    if is_auto_smart_math_candidate(trimmed) {
        if let Some(fend_ans) = eval_fend_with_options(trimmed, fend_opts) {
            let clean_val = clean_fend_paste_output(&fend_ans);
            let display = format_fend_display(&fend_ans);
            return Some(SearchCommandResult {
                title: format!("= {display}"),
                subtitle: "Auto Calculator · Press Enter to copy & paste".to_owned(),
                output: clean_val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            });
        }
        if let Some(ans) = evaluate_math_preview(trimmed) {
            let clean_val = ans.trim_start_matches("= ").replace(',', "");
            return Some(SearchCommandResult {
                title: ans,
                subtitle: "Auto Calculator · Press Enter to copy & paste".to_owned(),
                output: clean_val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            });
        }
    }

    None
}

/// Returns `true` only when `s` is a safe auto-smart arithmetic expression (not a date, phone,
/// IP, or standalone number) so typing normal queries never hijacks clipboard search.
fn is_auto_smart_math_candidate(s: &str) -> bool {
    if s.len() < 3 || s.len() > 128 {
        return false;
    }
    if s.starts_with('@')
        || s.starts_with('#')
        || s.starts_with('~')
        || crate::rich_preview::looks_like_phone_or_date_code(s)
    {
        return false;
    }
    let has_op = s
        .chars()
        .any(|c| matches!(c, '+' | '-' | '*' | '/' | '^' | '%' | '×' | '÷'));
    if !has_op {
        return false;
    }
    if !s.contains(' ') {
        let dash_count = s.chars().filter(|&c| c == '-').count();
        let slash_count = s.chars().filter(|&c| c == '/').count();
        if dash_count >= 2 || slash_count >= 2 {
            return false;
        }
    }
    s.chars().all(|c| {
        c.is_ascii_digit()
            || matches!(
                c,
                '+' | '-' | '*' | '/' | '^' | '%' | '×' | '÷' | '(' | ')' | '.' | ',' | ' '
            )
    })
}

fn eval_gt_command(cmd_raw: &str, rand: &[u8; 32], epoch_ms: u64) -> SearchCommandResult {
    let mut parts = cmd_raw.split_whitespace();
    let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
    let arg1 = parts.next();
    let arg2 = parts.next();

    match cmd.as_str() {
        "" => SearchCommandResult {
            title: "Quick Actions & Generators".to_owned(),
            subtitle:
                "/pick  /ocr  /note  /uuid  /uuid7  /ulid  /nanoid  /pass 20  /lorem 3p  /dummy"
                    .to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        },
        "pick" | "eyedropper" | "color" => SearchCommandResult {
            title: "Global Screen Eyedropper".to_owned(),
            subtitle: "Enter to pick any pixel with zoom loupe → #HEX + oklch + Tailwind"
                .to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PickColor,
        },
        "ocr" => SearchCommandResult {
            title: "Direct Snip-to-Text (OCR)".to_owned(),
            subtitle: "Enter to drag any screen area → extract text directly to clipboard"
                .to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::SnipOcr,
        },
        "snip" | "screenshot" | "shot" => SearchCommandResult {
            title: "Screenshot In-Screen (Region → Clipboard)".to_owned(),
            subtitle: "Enter to drag any screen area → copy image directly to clipboard".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::SnipImage,
        },
        "pin" | "livepin" => SearchCommandResult {
            title: "Pin Live Screen Region (Floating Window)".to_owned(),
            subtitle: "Enter to drag a region of any window → live DWM floating sticker".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::LivePin,
        },
        "receive" | "lan" => SearchCommandResult {
            title: "Receive from Phone".to_owned(),
            subtitle: "Enter to open in-window QR code for local Wi-Fi transfer".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::LanReceiveQr,
        },
        "note" | "scratchpad" | "pad" => {
            let seed_text = cmd_raw
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .unwrap_or_default();
            SearchCommandResult {
                title: "Quick Scratchpad".to_owned(),
                subtitle: "Enter to open plain-text Scratchpad in preview panel · Assemble & Paste"
                    .to_owned(),
                output: seed_text,
                is_sensitive: false,
                action: CommandAction::OpenScratchpad,
            }
        }
        "uuid" | "uuid4" => {
            let mut b = [0u8; 16];
            b.copy_from_slice(&rand[..16]);
            let val = format_uuid_v4(b);
            SearchCommandResult {
                title: val.clone(),
                subtitle: "Random unique ID · Enter to paste".to_owned(),
                output: val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            }
        }
        "uuid7" => {
            let mut b = [0u8; 10];
            b.copy_from_slice(&rand[..10]);
            let val = format_uuid_v7(epoch_ms, b);
            SearchCommandResult {
                title: val.clone(),
                subtitle: "UUID v7 (Time-Ordered) · Enter to paste".to_owned(),
                output: val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            }
        }
        "ulid" => {
            let mut b = [0u8; 10];
            b.copy_from_slice(&rand[..10]);
            let val = format_ulid(epoch_ms, b);
            SearchCommandResult {
                title: val.clone(),
                subtitle: "Short sorted ID (26 chars) · Enter to paste".to_owned(),
                output: val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            }
        }
        "nanoid" => {
            let len = arg1
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(21)
                .clamp(4, 64);
            let val = generate_nanoid(len, rand, epoch_ms);
            SearchCommandResult {
                title: val.clone(),
                subtitle: format!("NanoID ({len} chars) · Enter to paste"),
                output: val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            }
        }
        "pass" | "password" | "secret" => {
            let mut len = 20usize;
            let mut allow_sym = true;
            for a in [arg1, arg2].into_iter().flatten() {
                if a.eq_ignore_ascii_case("nosym") || a.eq_ignore_ascii_case("alnum") {
                    allow_sym = false;
                } else if let Ok(n) = a.parse::<usize>() {
                    len = n.clamp(8, 128);
                }
            }
            let val = generate_strong_password(len, allow_sym, rand, epoch_ms);
            SearchCommandResult {
                title: format!("{} ({len} chars · RAM-only)", "•".repeat(len.min(16))),
                subtitle: "Strong Secret (never saved to disk) · Enter to paste".to_owned(),
                output: val,
                is_sensitive: true,
                action: CommandAction::PasteText,
            }
        }
        "lorem" => {
            let spec = arg1.unwrap_or("1p");
            let val = generate_lorem(spec);
            let preview: String = val.chars().take(54).collect();
            SearchCommandResult {
                title: format!("{preview}…"),
                subtitle: format!("Lorem Ipsum ({spec}, {} chars) · Enter to paste", val.len()),
                output: val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            }
        }
        "dummy" => {
            let kind = arg1.unwrap_or("json");
            let val = generate_dummy_data(kind, rand[0]);
            let first = val.lines().next().unwrap_or(&val).to_owned();
            SearchCommandResult {
                title: first,
                subtitle: format!("Dummy {kind} (offline) · Enter to paste"),
                output: val,
                is_sensitive: false,
                action: CommandAction::PasteText,
            }
        }
        "chmod" => eval_chmod_command(cmd_raw),
        "ip" | "cidr" | "subnet" => eval_cidr_command(cmd_raw),
        "http" | "status" => eval_http_status_command(cmd_raw),
        "epoch" | "ts" => eval_epoch_command(cmd_raw, epoch_ms),
        "slug" | "slugify" => {
            let rest = cmd_rest(cmd_raw);
            if rest.is_empty() {
                SearchCommandResult {
                    title: "Slugify & Safe Filename".to_owned(),
                    subtitle: "Example: /slug Laporan Q4 / Final! → laporan-q4-final".to_owned(),
                    output: String::new(),
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            } else {
                let slug = slugify_safe_filename(rest);
                SearchCommandResult {
                    title: slug.clone(),
                    subtitle: "Safe URL & Windows filename · Enter to paste".to_owned(),
                    output: slug,
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            }
        }
        "sym" | "symbol" | "symbols" | "currency" => {
            const SYMBOLS: &[(&str, &str, &str)] = &[
                ("€", "euro eur currency", "Currency"),
                ("£", "pound gbp sterling currency", "Currency"),
                ("¥", "yen yuan jpy cny currency", "Currency"),
                ("₩", "won krw currency", "Currency"),
                ("₹", "rupee inr currency", "Currency"),
                ("Rp", "rupiah idr currency", "Currency"),
                ("°", "degree temp angle celsius", "Math"),
                ("±", "plus minus pm math", "Math"),
                ("×", "multiply times cross math", "Math"),
                ("÷", "divide division math", "Math"),
                ("≠", "not equal neq math", "Math"),
                ("≤", "less equal lte math", "Math"),
                ("≥", "greater equal gte math", "Math"),
                ("—", "em dash typography", "Typography"),
                ("–", "en dash typography", "Typography"),
                ("…", "ellipsis dots typography", "Typography"),
                ("“", "left quote open typography", "Typography"),
                ("”", "right quote close typography", "Typography"),
                ("→", "right arrow next", "Arrows"),
                ("←", "left arrow prev back", "Arrows"),
                ("↑", "up arrow", "Arrows"),
                ("↓", "down arrow", "Arrows"),
                ("✓", "check tick ok done", "Status"),
                ("✗", "cross fail x error", "Status"),
                ("⌘", "cmd command mac key", "Keys"),
                ("⌥", "opt option alt key", "Keys"),
            ];
            let q = cmd_rest(cmd_raw).trim().to_ascii_lowercase();
            if q.is_empty() {
                SearchCommandResult {
                    title: "€ £ ¥ ₩ ₹  ·  ° ± × ÷  ·  — … → ← ✓ ✗".to_owned(),
                    subtitle: "Filter: /sym euro · arrow · math · check · dash".to_owned(),
                    output: String::new(),
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            } else {
                let hits: Vec<&(&str, &str, &str)> = SYMBOLS
                    .iter()
                    .filter(|(g, kw, cat)| {
                        g.to_ascii_lowercase() == q
                            || kw.contains(q.as_str())
                            || cat.to_ascii_lowercase().contains(q.as_str())
                    })
                    .collect();
                if let Some((glyph, _, cat)) = hits.first().copied() {
                    let alt: Vec<&str> = hits.iter().skip(1).take(6).map(|(g, _, _)| *g).collect();
                    let subtitle = if alt.is_empty() {
                        format!("{cat} · Enter to paste {glyph}")
                    } else {
                        format!("{cat} · Also: {} · Enter to paste", alt.join(" "))
                    };
                    SearchCommandResult {
                        title: format!("{glyph}   {cat}"),
                        subtitle,
                        output: (*glyph).to_owned(),
                        is_sensitive: false,
                        action: CommandAction::PasteText,
                    }
                } else {
                    SearchCommandResult {
                        title: format!("No symbol matching '{q}'"),
                        subtitle: "Try: /sym euro, /sym arrow, /sym pm, /sym check".to_owned(),
                        output: String::new(),
                        is_sensitive: false,
                        action: CommandAction::PasteText,
                    }
                }
            }
        }
        "unicode" | "uni" | "char" => {
            let rest = cmd_rest(cmd_raw);
            if let Some(info) = crate::type_registry::inspect_unicode_glyph(rest) {
                let out = format!(
                    "{} · UTF-8: {} · {} · {}",
                    info.codepoint, info.utf8_hex, info.html_entity, info.css_escape
                );
                SearchCommandResult {
                    title: format!("{}  {}", info.ch, info.codepoint),
                    subtitle: format!(
                        "UTF-8 {} · HTML {} · CSS {}",
                        info.utf8_hex, info.html_entity, info.css_escape
                    ),
                    output: out,
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            } else {
                SearchCommandResult {
                    title: "Unicode & Emoji Inspector".to_owned(),
                    subtitle: "Example: /unicode 🚀 → U+1F680 · UTF-8 · HTML · CSS".to_owned(),
                    output: String::new(),
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            }
        }
        "b64" | "base64" => {
            let rest = cmd_rest(cmd_raw);
            if let Some(dec_in) = rest.strip_prefix("-d ").map(str::trim) {
                match decode_base64_explicit(dec_in) {
                    Ok(val) => SearchCommandResult {
                        title: val.clone(),
                        subtitle: "Base64 Decoded · Enter to paste".to_owned(),
                        output: val,
                        is_sensitive: false,
                        action: CommandAction::PasteText,
                    },
                    Err(e) => SearchCommandResult {
                        title: format!("Base64 Decode Error: {e}"),
                        subtitle: "Example: /b64 -d aGVsbG8=".to_owned(),
                        output: String::new(),
                        is_sensitive: false,
                        action: CommandAction::PasteText,
                    },
                }
            } else if !rest.is_empty() {
                let val = crate::smart_content::apply_transform(
                    rest,
                    crate::smart_content::TransformOp::EncodeBase64,
                )
                .unwrap_or_default();
                SearchCommandResult {
                    title: val.clone(),
                    subtitle: "Base64 Encoded (use `/b64 -d` to decode) · Enter to paste"
                        .to_owned(),
                    output: val,
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            } else {
                SearchCommandResult {
                    title: "Base64 Encode / Decode".to_owned(),
                    subtitle: "Example: /b64 hello  ·  /b64 -d aGVsbG8=".to_owned(),
                    output: String::new(),
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            }
        }
        "url" => {
            let rest = cmd_rest(cmd_raw);
            if let Some(dec_in) = rest.strip_prefix("-d ").map(str::trim) {
                match crate::dev_tools::url_decode_any(dec_in) {
                    Ok(val) => SearchCommandResult {
                        title: val.clone(),
                        subtitle: "URL Decoded · Enter to paste".to_owned(),
                        output: val,
                        is_sensitive: false,
                        action: CommandAction::PasteText,
                    },
                    Err(e) => SearchCommandResult {
                        title: format!("URL Decode Error: {e}"),
                        subtitle: "Example: /url -d hello%20world".to_owned(),
                        output: String::new(),
                        is_sensitive: false,
                        action: CommandAction::PasteText,
                    },
                }
            } else if !rest.is_empty() {
                let val = crate::dev_tools::url_encode_any(rest);
                SearchCommandResult {
                    title: val.clone(),
                    subtitle: "URL Encoded (use `/url -d` to decode) · Enter to paste".to_owned(),
                    output: val,
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            } else {
                SearchCommandResult {
                    title: "URL Encode / Decode".to_owned(),
                    subtitle: "Example: /url hello world  ·  /url -d hello%20world".to_owned(),
                    output: String::new(),
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            }
        }
        "srt" | "vtt" => {
            let rest = cmd_rest(cmd_raw);
            if let Some((cues, clean)) = crate::type_registry::strip_subtitle_timestamps(rest) {
                let preview: String = clean.chars().take(54).collect();
                SearchCommandResult {
                    title: format!("{preview}…"),
                    subtitle: format!("Subtitle Cleaned ({cues} cues) · Enter to paste"),
                    output: clean,
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            } else {
                SearchCommandResult {
                    title: "Strip Subtitle Timestamps (.srt / .vtt)".to_owned(),
                    subtitle: "Paste .srt/.vtt text after `/srt ` or preview any subtitle clip"
                        .to_owned(),
                    output: String::new(),
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                }
            }
        }
        "doy" => eval_doy_command(cmd_raw, epoch_ms),
        "date" => eval_date_calc_command(cmd_raw, epoch_ms),
        "datediff" => eval_date_diff_command(cmd_raw),
        "?" | "help" => SearchCommandResult {
            title: "Keyboard Shortcuts & Guide".to_owned(),
            subtitle: "Clear / and type ? · Space preview · Tab switch tabs · Esc back".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        },
        _ => SearchCommandResult {
            title: format!("Unknown command: /{cmd}"),
            subtitle: "Try: /uuid  /pass 20  /note  /date  /ip  /epoch".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        },
    }
}

fn today_ymd_from_epoch_ms(epoch_ms: u64) -> (i32, u32, u32) {
    let days = (epoch_ms / 86_400_000) as i64;
    let (y, m, d) = crate::context_tools::civil_from_days(days);
    (y as i32, m, d)
}

fn eval_doy_command(cmd_raw: &str, epoch_ms: u64) -> SearchCommandResult {
    let rest = cmd_rest(cmd_raw);
    let ymd = if rest.is_empty() {
        Some(today_ymd_from_epoch_ms(epoch_ms))
    } else {
        crate::daily_tools::parse_strict_iso_ymd(rest)
    };
    let Some((y, m, d)) = ymd else {
        return SearchCommandResult {
            title: "Day of Year".to_owned(),
            subtitle: "Example: /doy  or  /doy 2026-12-28".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    };
    let Some(meta) = crate::daily_tools::date_meta(y, m, d) else {
        return SearchCommandResult {
            title: "Invalid date".to_owned(),
            subtitle: "Use YYYY-MM-DD".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    };
    let total_year_days = if meta.is_leap_year { 366 } else { 365 };
    let leap = if meta.is_leap_year { "Leap" } else { "Common" };
    let out = format!(
        "Day {}/{total_year_days} · {}-W{:02} · Q{}",
        meta.day_of_year, meta.iso_week_year, meta.iso_week, meta.quarter
    );
    SearchCommandResult {
        title: format!("{y:04}-{m:02}-{d:02} → {out}"),
        subtitle: format!(
            "{leap} year · {} days in month · Enter to paste",
            meta.days_in_month
        ),
        output: out,
        is_sensitive: false,
        action: CommandAction::PasteText,
    }
}

fn eval_date_calc_command(cmd_raw: &str, epoch_ms: u64) -> SearchCommandResult {
    let rest = cmd_rest(cmd_raw);
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() {
        return SearchCommandResult {
            title: "Date Calculator".to_owned(),
            subtitle: "Example: /date 2025-01-31 +1m 2d  or  /date -2w 3d".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    }
    let (start, unit_tokens) =
        if let Some(parsed) = crate::daily_tools::parse_strict_iso_ymd(tokens[0]) {
            (parsed, &tokens[1..])
        } else {
            (today_ymd_from_epoch_ms(epoch_ms), &tokens[..])
        };
    let mut years = 0i32;
    let mut months = 0i32;
    let mut weeks = 0i32;
    let mut days = 0i32;
    let mut parsed_any = false;
    for tok in unit_tokens {
        let mut s = tok.to_ascii_lowercase();
        let mut sign = 1i32;
        if let Some(stripped) = s.strip_prefix('-') {
            sign = -1;
            s = stripped.to_owned();
        } else if let Some(stripped) = s.strip_prefix('+') {
            s = stripped.to_owned();
        }
        if s.len() < 2 {
            return SearchCommandResult {
                title: format!("Invalid offset token: {tok}"),
                subtitle: "Example: /date 2025-01-31 +1m -2d  (units: y m w d)".to_owned(),
                output: String::new(),
                is_sensitive: false,
                action: CommandAction::PasteText,
            };
        }
        let (num_str, unit) = s.split_at(s.len() - 1);
        let Ok(n) = num_str.parse::<i32>() else {
            return SearchCommandResult {
                title: format!("Invalid offset token: {tok}"),
                subtitle: "Example: /date 2025-01-31 +1m -2d  (units: y m w d)".to_owned(),
                output: String::new(),
                is_sensitive: false,
                action: CommandAction::PasteText,
            };
        };
        let delta = n.clamp(0, 10_000) * sign;
        match unit {
            "y" => years = years.saturating_add(delta),
            "m" => months = months.saturating_add(delta),
            "w" => weeks = weeks.saturating_add(delta),
            "d" => days = days.saturating_add(delta),
            _ => {
                return SearchCommandResult {
                    title: format!("Unknown unit in: {tok}"),
                    subtitle: "Use y, m, w, or d · Example: /date 2025-01-31 +1m -2d".to_owned(),
                    output: String::new(),
                    is_sensitive: false,
                    action: CommandAction::PasteText,
                };
            }
        }
        parsed_any = true;
    }
    if !parsed_any {
        return SearchCommandResult {
            title: "Date Calculator".to_owned(),
            subtitle: "Example: /date 2025-01-31 +1m -2d  or  /date -2w 3d".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    }
    let Some(res) = crate::daily_tools::add_date_deltas(start, years, months, weeks, days) else {
        return SearchCommandResult {
            title: "Date out of range".to_owned(),
            subtitle: "Example: /date 2025-01-31 +1m 2d".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    };
    let trace = res
        .steps
        .iter()
        .map(|s| format!("{}={}", s.label, s.resulting_date))
        .collect::<Vec<_>>()
        .join(" → ");
    SearchCommandResult {
        title: format!(
            "{} ({}) · DOY {} · {}-W{:02}",
            res.result_date,
            res.weekday,
            res.meta.day_of_year,
            res.meta.iso_week_year,
            res.meta.iso_week
        ),
        subtitle: format!(
            "{} workdays · {} weekend · {trace}",
            res.business_days, res.weekend_days
        ),
        output: res.result_date,
        is_sensitive: false,
        action: CommandAction::PasteText,
    }
}

fn eval_date_diff_command(cmd_raw: &str) -> SearchCommandResult {
    let mut parts = cmd_rest(cmd_raw).split_whitespace();
    let (Some(a_str), Some(b_str)) = (parts.next(), parts.next()) else {
        return SearchCommandResult {
            title: "Date Difference Calculator".to_owned(),
            subtitle: "Example: /datediff 2024-01-01 2026-05-10".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    };
    let (Some(a), Some(b)) = (
        crate::daily_tools::parse_strict_iso_ymd(a_str),
        crate::daily_tools::parse_strict_iso_ymd(b_str),
    ) else {
        return SearchCommandResult {
            title: "Invalid date format".to_owned(),
            subtitle: "Use YYYY-MM-DD YYYY-MM-DD".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    };
    let Some(res) = crate::daily_tools::diff_dates(a, b) else {
        return SearchCommandResult {
            title: "Could not compute difference".to_owned(),
            subtitle: "Check both dates are valid Gregorian dates".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    };
    let out = format!(
        "{}y {}m {}d ({} days, {}w {}d, {}h, {}m, {} workdays, {} weekend)",
        res.years,
        res.months,
        res.days,
        res.total_days,
        res.total_weeks,
        res.rem_days,
        res.total_hours,
        res.total_minutes,
        res.business_days,
        res.weekend_days
    );
    let ms_summary = res.milestones.join(" · ");
    let wd_summary = format!(
        "M{} Tu{} W{} Th{} F{} Sa{} Su{}",
        res.weekday_counts[0],
        res.weekday_counts[1],
        res.weekday_counts[2],
        res.weekday_counts[3],
        res.weekday_counts[4],
        res.weekday_counts[5],
        res.weekday_counts[6]
    );
    SearchCommandResult {
        title: format!(
            "{}y {}m {}d ({} days · {}h)",
            res.years, res.months, res.days, res.total_days, res.total_hours
        ),
        subtitle: format!(
            "{}w {}d · {} workdays · {} leap yrs · {wd_summary} · {ms_summary}",
            res.total_weeks, res.rem_days, res.business_days, res.leap_years_in_range
        ),
        output: out,
        is_sensitive: false,
        action: CommandAction::PasteText,
    }
}

fn decode_base64_explicit(input: &str) -> Result<String, &'static str> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return Err("Empty input");
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &b in &clean {
        if b == b'=' {
            break;
        }
        let v = val(b).ok_or("Invalid Base64 character")?;
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8(out).map_err(|_| "Decoded bytes are not valid UTF-8")
}

fn cmd_rest(cmd_raw: &str) -> &str {
    cmd_raw
        .split_once(char::is_whitespace)
        .map(|(_, rest)| rest.trim())
        .unwrap_or("")
}

/// Converts Unix permissions bidirectionally (`755` ↔ `rwxr-xr-x`).
pub fn convert_chmod_notation(input: &str) -> Option<(String, String)> {
    let s = input.trim().trim_start_matches('0');
    if (1..=3).contains(&s.len()) && s.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        let padded = format!("{s:0>3}");
        let mut sym = String::with_capacity(9);
        for b in padded.bytes() {
            let d = b - b'0';
            sym.push(if d & 4 != 0 { 'r' } else { '-' });
            sym.push(if d & 2 != 0 { 'w' } else { '-' });
            sym.push(if d & 1 != 0 { 'x' } else { '-' });
        }
        return Some((sym.clone(), format!("chmod {padded} ({sym})")));
    }
    let clean = input.trim();
    if clean.len() == 9 {
        let bytes = clean.as_bytes();
        let mut oct = String::with_capacity(3);
        for chunk in bytes.as_chunks::<3>().0 {
            let mut val = 0u8;
            match chunk[0] {
                b'r' => val += 4,
                b'-' => {}
                _ => return None,
            }
            match chunk[1] {
                b'w' => val += 2,
                b'-' => {}
                _ => return None,
            }
            match chunk[2] {
                b'x' => val += 1,
                b'-' => {}
                _ => return None,
            }
            oct.push((b'0' + val) as char);
        }
        return Some((oct.clone(), format!("chmod {oct} ({clean})")));
    }
    None
}

fn eval_chmod_command(cmd_raw: &str) -> SearchCommandResult {
    let rest = cmd_rest(cmd_raw);
    if let Some((out, desc)) = convert_chmod_notation(rest) {
        SearchCommandResult {
            title: out.clone(),
            subtitle: format!("{desc} · Enter to paste"),
            output: out,
            is_sensitive: false,
            action: CommandAction::PasteText,
        }
    } else {
        SearchCommandResult {
            title: "Unix Permission Converter (chmod)".to_owned(),
            subtitle: "Example: /chmod 755  ·  /chmod rw-r--r--".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        }
    }
}

fn eval_cidr_command(cmd_raw: &str) -> SearchCommandResult {
    let rest = cmd_rest(cmd_raw);
    if let Some(cidr) = crate::type_registry::parse_ipv4_cidr(rest) {
        let out = format!("{} - {}", cidr.first_host, cidr.last_host);
        return SearchCommandResult {
            title: format!("{} ({} hosts)", cidr.network, cidr.usable_hosts),
            subtitle: format!("Range: {out} · Mask: {} · Enter to paste", cidr.netmask),
            output: out,
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    }
    SearchCommandResult {
        title: "IPv4 Subnet Calculator".to_owned(),
        subtitle: "Example: /ip 192.168.1.0/24 → range, mask & hosts".to_owned(),
        output: String::new(),
        is_sensitive: false,
        action: CommandAction::PasteText,
    }
}

fn eval_http_status_command(cmd_raw: &str) -> SearchCommandResult {
    let rest = cmd_rest(cmd_raw);
    if let Some(info) = crate::type_registry::lookup_http_status(rest) {
        let title = format!("{} {}", info.code, info.name);
        SearchCommandResult {
            title: title.clone(),
            subtitle: format!("{} · Enter to paste", info.hint),
            output: title,
            is_sensitive: false,
            action: CommandAction::PasteText,
        }
    } else {
        SearchCommandResult {
            title: "HTTP Status Lookup".to_owned(),
            subtitle: "Example: /http 429  ·  /http 502  ·  /http 422".to_owned(),
            output: String::new(),
            is_sensitive: false,
            action: CommandAction::PasteText,
        }
    }
}

fn eval_epoch_command(cmd_raw: &str, epoch_ms: u64) -> SearchCommandResult {
    let rest = cmd_rest(cmd_raw);
    if rest.is_empty() || rest.eq_ignore_ascii_case("now") {
        let secs = (epoch_ms / 1000).to_string();
        return SearchCommandResult {
            title: secs.clone(),
            subtitle: "Current Unix Timestamp (sec) · Enter to paste".to_owned(),
            output: secs,
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    }
    if let Some(secs) = crate::context_tools::iso_to_unix_secs(rest) {
        let out = secs.to_string();
        return SearchCommandResult {
            title: out.clone(),
            subtitle: format!("ISO → Unix ({rest}) · Enter to paste"),
            output: out,
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    }
    if let Ok(raw_n) = rest.parse::<i64>() {
        let secs = if raw_n.abs() >= 100_000_000_000 {
            raw_n / 1000
        } else {
            raw_n
        };
        let iso = format_unix_secs_utc(secs);
        return SearchCommandResult {
            title: iso.clone(),
            subtitle: format!("Unix {secs} → ISO UTC · Enter to paste"),
            output: iso,
            is_sensitive: false,
            action: CommandAction::PasteText,
        };
    }
    SearchCommandResult {
        title: "Epoch / ISO Timestamp Converter".to_owned(),
        subtitle: "Example: /epoch now  ·  /epoch 1735280000  ·  /epoch 2026-12-27T06:00:00Z"
            .to_owned(),
        output: String::new(),
        is_sensitive: false,
        action: CommandAction::PasteText,
    }
}

fn format_unix_secs_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + i64::from(m <= 2);
    format!("{yr:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// Generates an RFC 9562 time-ordered UUID v7 string from `epoch_ms` and 10 random bytes.
pub fn format_uuid_v7(epoch_ms: u64, rand: [u8; 10]) -> String {
    let mut b = [0u8; 16];
    let ts = epoch_ms.to_be_bytes();
    b[0..6].copy_from_slice(&ts[2..8]);
    b[6] = 0x70 | (rand[0] & 0x0f);
    b[7] = rand[1];
    b[8] = 0x80 | (rand[2] & 0x3f);
    b[9..16].copy_from_slice(&rand[3..10]);
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// Generates a 26-character Crockford Base32 ULID from `epoch_ms` and 10 random bytes.
pub fn format_ulid(epoch_ms: u64, rand: [u8; 10]) -> String {
    const ENC: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut out = [b'0'; 26];
    let mut t = epoch_ms;
    for i in (0..10).rev() {
        out[i] = ENC[(t & 31) as usize];
        t >>= 5;
    }
    let mut val: u128 = 0;
    for &byte in &rand {
        val = (val << 8) | (byte as u128);
    }
    for i in (10..26).rev() {
        out[i] = ENC[(val & 31) as usize];
        val >>= 5;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Generates a URL-safe NanoID using deterministic expansion over CSPRNG seed bytes.
pub fn generate_nanoid(len: usize, rand: &[u8; 32], salt: u64) -> String {
    const ALPHA: &[u8; 64] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghijklmnopqrstuvwxyz-";
    let mut out = String::with_capacity(len);
    let mut state = u64::from_le_bytes([
        rand[0], rand[1], rand[2], rand[3], rand[4], rand[5], rand[6], rand[7],
    ]) ^ salt;
    for i in 0..len {
        let b = rand[i % 32] ^ ((state >> ((i % 7) * 8)) as u8);
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.push(ALPHA[(b & 63) as usize] as char);
    }
    out
}

/// Generates a high-entropy password guaranteed to contain upper, lower, digit, and optional symbol.
pub fn generate_strong_password(len: usize, symbols: bool, rand: &[u8; 32], salt: u64) -> String {
    const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
    const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
    const DIGIT: &[u8] = b"23456789";
    const SYM: &[u8] = b"!@#$%^&*-_=+?";
    let mut pool = Vec::from(UPPER);
    pool.extend_from_slice(LOWER);
    pool.extend_from_slice(DIGIT);
    if symbols {
        pool.extend_from_slice(SYM);
    }
    let mut chars = Vec::with_capacity(len);
    let mut state = u64::from_le_bytes([
        rand[0], rand[1], rand[2], rand[3], rand[4], rand[5], rand[6], rand[7],
    ]) ^ salt
        ^ 0x9e37_79b9_7f4a_7c15;
    let mut next_u8 = |idx: usize| -> u8 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        rand[idx % 32] ^ ((state >> 32) as u8)
    };
    chars.push(UPPER[next_u8(0) as usize % UPPER.len()] as char);
    chars.push(LOWER[next_u8(1) as usize % LOWER.len()] as char);
    chars.push(DIGIT[next_u8(2) as usize % DIGIT.len()] as char);
    if symbols {
        chars.push(SYM[next_u8(3) as usize % SYM.len()] as char);
    }
    while chars.len() < len {
        let r = next_u8(chars.len() + 7) as usize;
        chars.push(pool[r % pool.len()] as char);
    }
    // Fisher-Yates shuffle
    for i in (1..chars.len()).rev() {
        let j = next_u8(i + 19) as usize % (i + 1);
        chars.swap(i, j);
    }
    chars.into_iter().collect()
}

/// Generates offline Lorem Ipsum (`3p` paragraphs, `4s` sentences, or `20w` words).
pub fn generate_lorem(spec: &str) -> String {
    const PARAS: [&str; 4] = [
        "Lorem ipsum dolor sit amet, consectetur adipiscing elit. Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.",
        "Duis aute irure dolor in reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla pariatur. Excepteur sint occaecat cupidatat non proident, sunt in culpa qui officia deserunt mollit anim id est laborum.",
        "Curabitur pretium tincidunt lacus. Nulla gravida orci a odio. Nullam varius, turpis et commodo pharetra, est eros bibendum elit, nec luctus magna felis sollicitudin mauris.",
        "Integer in mauris eu nibh euismod gravida. Duis ac tellus et risus vulputate vehicula. Donec lobortis risus a elit. Etiam tempor ultrices ante.",
    ];
    let lower = spec.trim().to_ascii_lowercase();
    let (count_str, unit) = if let Some(n) = lower.strip_suffix('p') {
        (n, 'p')
    } else if let Some(n) = lower.strip_suffix('s') {
        (n, 's')
    } else if let Some(n) = lower.strip_suffix('w') {
        (n, 'w')
    } else {
        (lower.as_str(), 'p')
    };
    let count = count_str.parse::<usize>().unwrap_or(1).clamp(1, 50);
    match unit {
        'w' => PARAS
            .iter()
            .cycle()
            .flat_map(|p| p.split_whitespace())
            .take(count)
            .collect::<Vec<_>>()
            .join(" "),
        's' => PARAS
            .iter()
            .cycle()
            .flat_map(|p| p.split(". "))
            .map(|s| {
                let t = s.trim().trim_end_matches('.');
                format!("{t}.")
            })
            .take(count)
            .collect::<Vec<_>>()
            .join(" "),
        _ => PARAS
            .iter()
            .cycle()
            .take(count.min(8))
            .copied()
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

/// Generates offline dummy data (`json`, `csv`, `user`, `email`).
pub fn generate_dummy_data(kind: &str, seed: u8) -> String {
    const NAMES: [(&str, &str, &str); 4] = [
        ("Alya Pratama", "alya.pratama@example.com", "+6281234560101"),
        ("Bima Saputra", "bima.saputra@example.com", "+6281234560202"),
        ("Citra Wijaya", "citra.wijaya@example.com", "+6281234560303"),
        (
            "Dimas Nugroho",
            "dimas.nugroho@example.com",
            "+6281234560404",
        ),
    ];
    let (name, email, phone) = NAMES[(seed as usize) % NAMES.len()];
    match kind.to_ascii_lowercase().as_str() {
        "email" => email.to_owned(),
        "user" => format!("{name} <{email}> ({phone})"),
        "csv" => format!(
            "name,email,phone,role\n{name},{email},{phone},Admin\n{}, {}, {}, Editor",
            NAMES[((seed as usize) + 1) % 4].0,
            NAMES[((seed as usize) + 1) % 4].1,
            NAMES[((seed as usize) + 1) % 4].2,
        ),
        _ => format!(
            "{{\n  \"name\": \"{name}\",\n  \"email\": \"{email}\",\n  \"phone\": \"{phone}\",\n  \"active\": true\n}}"
        ),
    }
}

/// Evaluates unit & number conversions like `75 kg to lb`, `36.5 c`, `175 cm`, `24px`, `2^10`.
/// Delegates to the canonical base-unit engine (`unit_engine`).
pub fn eval_unit_conversion(expr: &str) -> Option<(String, String, String)> {
    let trimmed = expr.trim();
    if let Some(bundle) = crate::unit_engine::resolve_standalone_conversion(
        trimmed,
        crate::unit_engine::UnitContext::default(),
    ) && let Some(first) = bundle.targets.first()
    {
        // Avoid hijacking plain integers (`42`) in auto-smart search without `=`.
        if bundle.dimension == crate::unit_engine::UnitDimension::Number
            && trimmed.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let nice_display = if let Ok(v) = first.raw_number.parse::<f64>() {
            let formatted_num = crate::role_tools::format_stat_number(v);
            first.display.replacen(&first.raw_number, &formatted_num, 1)
        } else {
            first.display.clone()
        };
        let desc = format!("{} · {}", bundle.badge, bundle.inline_subtext);
        return Some((nice_display, first.raw_number.clone(), desc));
    }
    None
}

/// Encodes HTML special characters (`&`, `<`, `>`, `"`, `'`) into HTML entities.
pub fn html_entity_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Decodes common named and numeric HTML entities (`&amp;`, `&lt;`, `&#39;`, `&#x2F;`, `&nbsp;`).
pub fn html_entity_decode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';')
            && semi <= 11
        {
            let entity = &after[1..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" | "#x27" | "#X27" => Some('\''),
                "nbsp" => Some(' '),
                s if s.starts_with("#x") || s.starts_with("#X") => u32::from_str_radix(&s[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                s if s.starts_with('#') => s[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[amp + 1..];
    }
    out.push_str(rest);
    out
}

/// Converts any title/document name into a URL- & Windows-safe lowercase slug (`laporan-q4-revisi-final`).
pub fn slugify_safe_filename(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = true;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash
            && (ch.is_whitespace() || matches!(ch, '-' | '_' | '/' | '\\' | '.' | ':' | '&'))
        {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        return "untitled".to_owned();
    }
    // Guard Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`).
    let upper = out.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        out.push_str("-file");
    }
    out
}

/// Detects whether text looks like a `.env` file (`>= 2` uppercase `KEY=VALUE` lines).
pub fn looks_like_env_file(raw: &str) -> bool {
    let mut env_lines = 0usize;
    for line in raw.lines().take(40) {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let body = t.strip_prefix("export ").map(str::trim_start).unwrap_or(t);
        if let Some((k, _)) = body.split_once('=') {
            let k = k.trim();
            if !k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && k.bytes().any(|b| b.is_ascii_uppercase())
            {
                env_lines += 1;
            }
        }
    }
    env_lines >= 2
}

/// Strips secret values from a `.env` snippet to produce a safe `.env.example` (preserves keys & comments).
pub fn strip_env_values(raw: &str) -> Result<String, &'static str> {
    let mut out = Vec::new();
    let mut stripped = 0usize;
    for line in raw.replace("\r\n", "\n").lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out.push(line.to_owned());
            continue;
        }
        let (prefix, body) = if let Some(rest) = trimmed.strip_prefix("export ") {
            ("export ", rest.trim_start())
        } else {
            ("", trimmed)
        };
        if let Some((k, _)) = body.split_once('=') {
            let key = k.trim();
            if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                out.push(format!("{prefix}{key}="));
                stripped += 1;
                continue;
            }
        }
        out.push(line.to_owned());
    }
    if stripped == 0 {
        return Err("No KEY=VALUE entries found to sanitize");
    }
    Ok(out.join("\n"))
}

/// Target config format for `JSON <-> YAML <-> TOML` conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFormat {
    Json,
    Yaml,
    Toml,
}

/// Lightweight config AST for flat & 1-level-nested config files (`JSON <-> YAML <-> TOML`).
#[derive(Debug, Clone, PartialEq)]
enum CfgVal {
    Str(String),
    Bool(bool),
    Num(String),
    Null,
    Table(Vec<(String, CfgVal)>),
}

/// Converts a config snippet (auto-detected JSON, YAML, or TOML) into `target` format.
pub fn convert_config_format(raw: &str, target: ConfigFormat) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty config input");
    }
    let root = if trimmed.starts_with('{') && trimmed.ends_with('}') {
        parse_flat_json_table(trimmed)?
    } else if trimmed.lines().any(|l| {
        let t = l.trim();
        t.starts_with('[') && t.ends_with(']') && !t.contains(':')
    }) || trimmed.lines().any(|l| {
        let t = l.trim();
        !t.starts_with('#') && t.contains(" = ") && !t.contains(": ")
    }) {
        parse_toml_table(trimmed)?
    } else {
        parse_yaml_table(trimmed)?
    };
    if root.is_empty() {
        return Err("No config keys detected");
    }
    Ok(match target {
        ConfigFormat::Json => emit_json_table(&root, 0),
        ConfigFormat::Yaml => emit_yaml_table(&root, 0),
        ConfigFormat::Toml => emit_toml_table(&root),
    })
}

fn parse_scalar(raw: &str) -> CfgVal {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("null") || t == "~" {
        return CfgVal::Null;
    }
    if t.eq_ignore_ascii_case("true") {
        return CfgVal::Bool(true);
    }
    if t.eq_ignore_ascii_case("false") {
        return CfgVal::Bool(false);
    }
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        if t.starts_with('"')
            && let Ok(u) = json_string_unescape(t)
        {
            return CfgVal::Str(u);
        }
        return CfgVal::Str(t[1..t.len() - 1].to_owned());
    }
    if t.parse::<f64>().is_ok() {
        return CfgVal::Num(t.to_owned());
    }
    CfgVal::Str(t.to_owned())
}

fn parse_flat_json_table(src: &str) -> Result<Vec<(String, CfgVal)>, &'static str> {
    let inner = src
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or("Invalid JSON object")?;
    let mut pairs = Vec::new();
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'"' {
            return Err("Invalid JSON key");
        }
        let ks = i;
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                i += 1;
                break;
            }
            i += 1;
        }
        let key = json_string_unescape(&inner[ks..i])?;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            return Err("Expected ':' in JSON");
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return Err("Missing JSON value");
        }
        let val = if bytes[i] == b'{' {
            let start = i;
            let mut depth = 0usize;
            let mut in_str = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' && in_str && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    in_str = !in_str;
                } else if !in_str {
                    if bytes[i] == b'{' {
                        depth += 1;
                    } else if bytes[i] == b'}' {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                }
                i += 1;
            }
            CfgVal::Table(parse_flat_json_table(&inner[start..i])?)
        } else if bytes[i] == b'"' {
            let vs = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            CfgVal::Str(json_string_unescape(&inner[vs..i])?)
        } else {
            let vs = i;
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            parse_scalar(&inner[vs..i])
        };
        pairs.push((key, val));
    }
    Ok(pairs)
}

fn parse_yaml_table(src: &str) -> Result<Vec<(String, CfgVal)>, &'static str> {
    let mut root: Vec<(String, CfgVal)> = Vec::new();
    let mut cur_section: Option<String> = None;
    for raw_line in src.lines() {
        let indent = raw_line.bytes().take_while(|&b| b == b' ').count();
        let t = raw_line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some((k, v)) = t.split_once(':') else {
            continue;
        };
        let key = k.trim().trim_matches('"').trim_matches('\'').to_owned();
        let val_str = v.trim();
        if indent == 0 && val_str.is_empty() {
            root.push((key.clone(), CfgVal::Table(Vec::new())));
            cur_section = Some(key);
        } else if indent > 0
            && let Some(ref sec) = cur_section
            && let Some((_, CfgVal::Table(sub))) = root.iter_mut().rev().find(|(n, _)| n == sec)
        {
            sub.push((key, parse_scalar(val_str)));
        } else {
            cur_section = None;
            root.push((key, parse_scalar(val_str)));
        }
    }
    if root.is_empty() {
        return Err("Not a recognized YAML/TOML/JSON config");
    }
    Ok(root)
}

fn parse_toml_table(src: &str) -> Result<Vec<(String, CfgVal)>, &'static str> {
    let mut root: Vec<(String, CfgVal)> = Vec::new();
    let mut cur_section: Option<String> = None;
    for raw_line in src.lines() {
        let t = raw_line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            let sec = t[1..t.len() - 1].trim().to_owned();
            root.push((sec.clone(), CfgVal::Table(Vec::new())));
            cur_section = Some(sec);
            continue;
        }
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        let key = k.trim().trim_matches('"').to_owned();
        let val = parse_scalar(v.trim());
        if let Some(ref sec) = cur_section
            && let Some((_, CfgVal::Table(sub))) = root.iter_mut().rev().find(|(n, _)| n == sec)
        {
            sub.push((key, val));
        } else {
            root.push((key, val));
        }
    }
    if root.is_empty() {
        return Err("No TOML entries found");
    }
    Ok(root)
}

fn emit_json_table(pairs: &[(String, CfgVal)], indent: usize) -> String {
    let pad = "  ".repeat(indent);
    let inner = "  ".repeat(indent + 1);
    let mut out = String::from("{\n");
    for (idx, (k, v)) in pairs.iter().enumerate() {
        let ek = json_string_escape(k);
        let ev = match v {
            CfgVal::Str(s) => json_string_escape(s),
            CfgVal::Bool(b) => b.to_string(),
            CfgVal::Num(n) => n.clone(),
            CfgVal::Null => "null".to_owned(),
            CfgVal::Table(sub) => emit_json_table(sub, indent + 1),
        };
        out.push_str(&format!("{inner}{ek}: {ev}"));
        if idx + 1 < pairs.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str(&format!("{pad}}}"));
    out
}

fn emit_yaml_table(pairs: &[(String, CfgVal)], indent: usize) -> String {
    let pad = "  ".repeat(indent);
    let mut lines = Vec::new();
    for (k, v) in pairs {
        match v {
            CfgVal::Table(sub) => {
                lines.push(format!("{pad}{k}:"));
                lines.push(emit_yaml_table(sub, indent + 1));
            }
            CfgVal::Str(s) => {
                let needs_quote = s.is_empty()
                    || s.contains(':')
                    || s.contains('#')
                    || s.eq_ignore_ascii_case("true")
                    || s.eq_ignore_ascii_case("false");
                if needs_quote {
                    lines.push(format!("{pad}{k}: {}", json_string_escape(s)));
                } else {
                    lines.push(format!("{pad}{k}: {s}"));
                }
            }
            CfgVal::Bool(b) => lines.push(format!("{pad}{k}: {b}")),
            CfgVal::Num(n) => lines.push(format!("{pad}{k}: {n}")),
            CfgVal::Null => lines.push(format!("{pad}{k}: null")),
        }
    }
    lines.join("\n")
}

fn emit_toml_table(pairs: &[(String, CfgVal)]) -> String {
    let mut top = Vec::new();
    let mut sections = Vec::new();
    for (k, v) in pairs {
        match v {
            CfgVal::Table(sub) => {
                let mut sec = vec![format!("[{k}]")];
                for (sk, sv) in sub {
                    sec.push(format!("{sk} = {}", emit_toml_scalar(sv)));
                }
                sections.push(sec.join("\n"));
            }
            other => top.push(format!("{k} = {}", emit_toml_scalar(other))),
        }
    }
    let mut all = Vec::new();
    if !top.is_empty() {
        all.push(top.join("\n"));
    }
    all.extend(sections);
    all.join("\n\n")
}

fn emit_toml_scalar(v: &CfgVal) -> String {
    match v {
        CfgVal::Str(s) => json_string_escape(s),
        CfgVal::Bool(b) => b.to_string(),
        CfgVal::Num(n) => n.clone(),
        CfgVal::Null => "\"\"".to_owned(),
        CfgVal::Table(_) => "{}".to_owned(),
    }
}

/// Detects a global time string (`14:00 UTC`, `9:30 AM PST`, `18:00 JST`) and converts it to
/// local timezone (`local_offset_mins`, e.g. `+420` for WIB / UTC+7).
pub fn detect_timezone_conversion(
    raw: &str,
    local_offset_mins: i32,
    local_tz_label: &str,
) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || trimmed.contains('\n') {
        return None;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if !(2..=3).contains(&tokens.len()) {
        return None;
    }
    let tz_str = tokens.last()?.to_ascii_uppercase();
    let src_offset_mins = tz_abbrev_offset_mins(&tz_str)?;

    let (mut hour, min) = parse_hh_mm(tokens[0])?;
    if tokens.len() == 3 {
        let ampm = tokens[1].to_ascii_uppercase();
        if ampm == "PM" && hour < 12 {
            hour += 12;
        } else if ampm == "AM" && hour == 12 {
            hour = 0;
        } else if ampm != "AM" && ampm != "PM" {
            return None;
        }
    }
    if hour > 23 || min > 59 {
        return None;
    }

    let total_src = hour as i32 * 60 + min as i32;
    let total_local = total_src - src_offset_mins + local_offset_mins;
    let day_shift = total_local.div_euclid(1440);
    let local_mod = total_local.rem_euclid(1440);
    let lh = local_mod / 60;
    let lm = local_mod % 60;
    let day_tag = match day_shift {
        1 => " (+1d)",
        -1 => " (-1d)",
        _ => "",
    };
    Some(format!("→ {lh:02}:{lm:02} {local_tz_label}{day_tag}"))
}

fn parse_hh_mm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.split_once(':')?;
    let hour = h.parse::<u32>().ok()?;
    let min = m.parse::<u32>().ok()?;
    Some((hour, min))
}

fn tz_abbrev_offset_mins(tz: &str) -> Option<i32> {
    match tz {
        "UTC" | "GMT" | "Z" => Some(0),
        "WIB" | "ICT" => Some(7 * 60),
        "WITA" | "SGT" | "CST" | "HKT" | "PHT" => Some(8 * 60),
        "WIT" | "JST" | "KST" => Some(9 * 60),
        "IST" => Some(5 * 60 + 30),
        "CET" => Some(60),
        "CEST" | "EET" => Some(2 * 60),
        "BST" => Some(60),
        "EST" => Some(-5 * 60),
        "EDT" => Some(-4 * 60),
        "CDT" => Some(-5 * 60),
        "MST" => Some(-7 * 60),
        "MDT" => Some(-6 * 60),
        "PST" => Some(-8 * 60),
        "PDT" => Some(-7 * 60),
        "AEST" => Some(10 * 60),
        _ => None,
    }
}

/// Options for bounded inline Find & Replace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub use_regex: bool,
}

/// Matched range in both UTF-8 bytes and UTF-16 code units (for Win32 `RICHEDIT50W` `EM_EXSETSEL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    pub utf16_start: usize,
    pub utf16_end: usize,
}

const MAX_FIND_TEXT_BYTES: usize = 256 * 1024;
const MAX_FIND_MATCHES: usize = 10_000;

/// Finds all non-overlapping matches for `pattern` inside `text` (bounded against ReDoS and huge inputs).
/// Returns an empty `Vec` if `pattern` is empty.
pub fn find_matches(
    text: &str,
    pattern: &str,
    opts: FindOptions,
) -> Result<Vec<MatchSpan>, &'static str> {
    if pattern.is_empty() {
        return Ok(Vec::new());
    }
    if text.len() > MAX_FIND_TEXT_BYTES {
        return Err("Text exceeds 256 KiB search limit");
    }

    let chars: Vec<char> = text.chars().collect();
    let mut byte_offs = Vec::with_capacity(chars.len() + 1);
    let mut u16_offs = Vec::with_capacity(chars.len() + 1);
    let mut b = 0usize;
    let mut u = 0usize;
    for &c in &chars {
        byte_offs.push(b);
        u16_offs.push(u);
        b += c.len_utf8();
        u += c.len_utf16();
    }
    byte_offs.push(b);
    u16_offs.push(u);

    let mut spans = Vec::new();
    if !opts.use_regex {
        let pat_chars: Vec<char> = pattern.chars().collect();
        if pat_chars.is_empty() {
            return Ok(spans);
        }
        let pat_lower: Vec<char> = if opts.case_sensitive {
            Vec::new()
        } else {
            pat_chars.iter().flat_map(|c| c.to_lowercase()).collect()
        };
        let mut i = 0usize;
        while i + pat_chars.len() <= chars.len() {
            let matched = if opts.case_sensitive {
                chars[i..i + pat_chars.len()] == pat_chars[..]
            } else {
                let mut end = i;
                let mut p_idx = 0usize;
                while end < chars.len() && p_idx < pat_lower.len() {
                    let mut ok = true;
                    for lc in chars[end].to_lowercase() {
                        if pat_lower.get(p_idx) != Some(&lc) {
                            ok = false;
                            break;
                        }
                        p_idx += 1;
                    }
                    if !ok {
                        break;
                    }
                    end += 1;
                }
                p_idx == pat_lower.len() && end > i
            };
            if matched {
                let end = if opts.case_sensitive {
                    i + pat_chars.len()
                } else {
                    let mut e = i;
                    let mut p_idx = 0usize;
                    while e < chars.len() && p_idx < pat_lower.len() {
                        p_idx += chars[e].to_lowercase().count();
                        e += 1;
                    }
                    e
                };
                spans.push(MatchSpan {
                    byte_start: byte_offs[i],
                    byte_end: byte_offs[end],
                    utf16_start: u16_offs[i],
                    utf16_end: u16_offs[end],
                });
                if spans.len() >= MAX_FIND_MATCHES {
                    break;
                }
                i = end;
                continue;
            }
            i += 1;
        }
        return Ok(spans);
    }

    let atoms = parse_simple_regex(pattern)?;
    let mut i = 0usize;
    let mut budget = 100_000usize;
    while i < chars.len() {
        if let Some(end) = match_atoms_at(&atoms, &chars, i, opts.case_sensitive, &mut budget)
            && end > i
        {
            spans.push(MatchSpan {
                byte_start: byte_offs[i],
                byte_end: byte_offs[end],
                utf16_start: u16_offs[i],
                utf16_end: u16_offs[end],
            });
            if spans.len() >= MAX_FIND_MATCHES {
                break;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    Ok(spans)
}

/// Replaces a single matched span inside `text`.
pub fn replace_single(text: &str, span: MatchSpan, replacement: &str) -> String {
    if span.byte_start > span.byte_end
        || span.byte_end > text.len()
        || !text.is_char_boundary(span.byte_start)
        || !text.is_char_boundary(span.byte_end)
    {
        return text.to_owned();
    }
    let mut out =
        String::with_capacity(text.len() - (span.byte_end - span.byte_start) + replacement.len());
    out.push_str(&text[..span.byte_start]);
    out.push_str(replacement);
    out.push_str(&text[span.byte_end..]);
    out
}

/// Performs bounded Find & Replace using `opts`. Returns `(new_text, replacement_count)`.
pub fn find_and_replace_opts(
    text: &str,
    pattern: &str,
    replacement: &str,
    opts: FindOptions,
) -> Result<(String, usize), &'static str> {
    if pattern.is_empty() {
        return Err("Find pattern cannot be empty");
    }
    let spans = find_matches(text, pattern, opts)?;
    if spans.is_empty() {
        return Ok((text.to_owned(), 0));
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for sp in &spans {
        out.push_str(&text[last..sp.byte_start]);
        out.push_str(replacement);
        last = sp.byte_end;
    }
    out.push_str(&text[last..]);
    Ok((out, spans.len()))
}

/// Performs bounded Find & Replace (Plain or lightweight Regex: `.`, `\d`, `\w`, `\s`, `*`, `+`, `?`, `[a-z]`).
/// Returns `(new_text, replacement_count)`. Strictly bounded to prevent ReDoS.
pub fn find_and_replace(
    text: &str,
    pattern: &str,
    replacement: &str,
    use_regex: bool,
) -> Result<(String, usize), &'static str> {
    find_and_replace_opts(
        text,
        pattern,
        replacement,
        FindOptions {
            case_sensitive: true,
            use_regex,
        },
    )
}

#[derive(Clone)]
enum RxClass {
    Any,
    Lit(char),
    Digit,
    Word,
    Space,
    Set { negated: bool, chars: Vec<char> },
}

#[derive(Clone, Copy)]
enum RxQuant {
    One,
    ZeroOrMore,
    OneOrMore,
    ZeroOrOne,
}

#[derive(Clone)]
struct RxAtom {
    class: RxClass,
    quant: RxQuant,
}

fn parse_simple_regex(pat: &str) -> Result<Vec<RxAtom>, &'static str> {
    let cs: Vec<char> = pat.chars().collect();
    if cs.len() > 128 {
        return Err("Regex pattern exceeds 128 chars");
    }
    let mut atoms = Vec::new();
    let mut i = 0usize;
    while i < cs.len() {
        let class = match cs[i] {
            '\\' => {
                i += 1;
                let esc = *cs.get(i).ok_or("Trailing backslash in regex")?;
                match esc {
                    'd' => RxClass::Digit,
                    'w' => RxClass::Word,
                    's' => RxClass::Space,
                    c => RxClass::Lit(c),
                }
            }
            '.' => RxClass::Any,
            '[' => {
                i += 1;
                let negated = cs.get(i) == Some(&'^');
                if negated {
                    i += 1;
                }
                const MAX_CLASS_CHARS: usize = 256;
                let mut set = Vec::new();
                while i < cs.len() && cs[i] != ']' {
                    if i + 2 < cs.len() && cs[i + 1] == '-' && cs[i + 2] != ']' {
                        let start = cs[i];
                        let end = cs[i + 2];
                        if start > end {
                            return Err("Inverted range in regex character class");
                        }
                        for c in start..=end {
                            if set.len() >= MAX_CLASS_CHARS {
                                return Err("Character class exceeds 256 chars");
                            }
                            set.push(c);
                        }
                        i += 3;
                    } else {
                        if set.len() >= MAX_CLASS_CHARS {
                            return Err("Character class exceeds 256 chars");
                        }
                        set.push(cs[i]);
                        i += 1;
                    }
                }
                if i >= cs.len() {
                    return Err("Unclosed [...] character class in regex");
                }
                RxClass::Set {
                    negated,
                    chars: set,
                }
            }
            c => RxClass::Lit(c),
        };
        i += 1;
        let quant = match cs.get(i) {
            Some('*') => {
                i += 1;
                RxQuant::ZeroOrMore
            }
            Some('+') => {
                i += 1;
                RxQuant::OneOrMore
            }
            Some('?') => {
                i += 1;
                RxQuant::ZeroOrOne
            }
            _ => RxQuant::One,
        };
        atoms.push(RxAtom { class, quant });
    }
    Ok(atoms)
}

fn char_eq(a: char, b: char, case_sensitive: bool) -> bool {
    if case_sensitive {
        a == b
    } else {
        a == b || a.to_lowercase().eq(b.to_lowercase())
    }
}

fn class_matches(class: &RxClass, ch: char, case_sensitive: bool) -> bool {
    match class {
        RxClass::Any => ch != '\n',
        RxClass::Lit(c) => char_eq(*c, ch, case_sensitive),
        RxClass::Digit => ch.is_ascii_digit(),
        RxClass::Word => ch.is_ascii_alphanumeric() || ch == '_',
        RxClass::Space => ch.is_whitespace(),
        RxClass::Set { negated, chars } => {
            let found = chars.iter().any(|&c| char_eq(c, ch, case_sensitive));
            if *negated { !found } else { found }
        }
    }
}

fn match_atoms_at(
    atoms: &[RxAtom],
    chars: &[char],
    pos: usize,
    case_sensitive: bool,
    budget: &mut usize,
) -> Option<usize> {
    if *budget == 0 {
        return None;
    }
    *budget -= 1;
    let Some((first, rest)) = atoms.split_first() else {
        return Some(pos);
    };
    match first.quant {
        RxQuant::One => {
            let ch = *chars.get(pos)?;
            if class_matches(&first.class, ch, case_sensitive) {
                match_atoms_at(rest, chars, pos + 1, case_sensitive, budget)
            } else {
                None
            }
        }
        RxQuant::ZeroOrOne => {
            if let Some(&ch) = chars.get(pos)
                && class_matches(&first.class, ch, case_sensitive)
                && let Some(end) = match_atoms_at(rest, chars, pos + 1, case_sensitive, budget)
            {
                return Some(end);
            }
            match_atoms_at(rest, chars, pos, case_sensitive, budget)
        }
        RxQuant::ZeroOrMore | RxQuant::OneOrMore => {
            let min = if matches!(first.quant, RxQuant::OneOrMore) {
                1
            } else {
                0
            };
            let mut max_end = pos;
            while max_end < chars.len()
                && class_matches(&first.class, chars[max_end], case_sensitive)
            {
                max_end += 1;
            }
            if max_end - pos < min {
                return None;
            }
            for try_end in (pos + min..=max_end).rev() {
                if let Some(end) = match_atoms_at(rest, chars, try_end, case_sensitive, budget) {
                    return Some(end);
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_bar_calculator_units_and_generators_work() {
        let seed = [0x42u8; 32];
        let calc = eval_search_bar_command("= 145000 * 1.11", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(calc.title, "= 160,950");
        assert_eq!(calc.output, "160950");
        // Auto-smart calculator & unit converter work WITHOUT `=` prefix.
        let smart_calc =
            eval_search_bar_command("145000 * 1.11", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(smart_calc.output, "160950");
        let smart_unit = eval_search_bar_command("75 kg to lb", &seed, 1_700_000_000_000).unwrap();
        assert!(smart_unit.title.contains("lb"));
        // Negative false-positive guards: dates, phones, plain numbers, and `/regex/` must NOT trigger.
        assert!(eval_search_bar_command("2026-12-27", &seed, 1_700_000_000_000).is_none());
        assert!(eval_search_bar_command("0812-3456-7890", &seed, 1_700_000_000_000).is_none());
        assert!(eval_search_bar_command("145000", &seed, 1_700_000_000_000).is_none());
        assert!(eval_search_bar_command("/^INV-[0-9]+/", &seed, 1_700_000_000_000).is_none());
        // Slash commands (`/uuid7`, `/pick`) work alongside legacy `>` alias.
        let slash_u7 = eval_search_bar_command("/uuid7", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(slash_u7.output.len(), 36);
        let slash_pick = eval_search_bar_command("/pick", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(slash_pick.action, CommandAction::PickColor);

        let unit = eval_search_bar_command("= 2.5 gib to mb", &seed, 1_700_000_000_000).unwrap();
        assert!(unit.title.contains("2,684.35"));
        let px = eval_search_bar_command("= 24 px to rem", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(px.output, "1.5");

        let u7 = eval_search_bar_command(">uuid7", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(u7.output.len(), 36);
        assert_eq!(&u7.output[14..15], "7");

        let ulid = eval_search_bar_command(">ulid", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(ulid.output.len(), 26);

        let nano = eval_search_bar_command(">nanoid 12", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(nano.output.len(), 12);

        let pass = eval_search_bar_command(">pass 24", &seed, 1_700_000_000_000).unwrap();
        assert_eq!(pass.output.len(), 24);
        assert!(pass.is_sensitive);

        let lorem = eval_search_bar_command(">lorem 2p", &seed, 1_700_000_000_000).unwrap();
        assert!(lorem.output.contains("\n\n"));
    }

    #[test]
    fn html_entities_slugify_env_config_and_timezone_work() {
        let enc = html_entity_encode("<a href=\"x\">A & 'B'</a>");
        assert_eq!(
            enc,
            "&lt;a href=&quot;x&quot;&gt;A &amp; &#39;B&#39;&lt;/a&gt;"
        );
        assert_eq!(html_entity_decode(&enc), "<a href=\"x\">A & 'B'</a>");

        assert_eq!(
            slugify_safe_filename("Laporan Q4 / Revisi Final!"),
            "laporan-q4-revisi-final"
        );
        assert_eq!(slugify_safe_filename("CON"), "con-file");

        let env_in = "# DB\nDB_HOST=localhost\nexport DB_PASS=supersecret\n";
        assert!(looks_like_env_file(env_in));
        let env_out = strip_env_values(env_in).unwrap();
        assert_eq!(env_out, "# DB\nDB_HOST=\nexport DB_PASS=");

        let json_in = r#"{"app": "clipvaz", "port": 8080, "db": {"wal": true}}"#;
        let yaml = convert_config_format(json_in, ConfigFormat::Yaml).unwrap();
        assert!(yaml.contains("app: clipvaz"));
        assert!(yaml.contains("  wal: true"));
        let toml = convert_config_format(&yaml, ConfigFormat::Toml).unwrap();
        assert!(toml.contains("app = \"clipvaz\""));
        assert!(toml.contains("[db]\nwal = true"));
        let back_json = convert_config_format(&toml, ConfigFormat::Json).unwrap();
        assert!(back_json.contains("\"wal\": true"));

        // 14:00 UTC -> 21:00 WIB (UTC+7 = 420 mins)
        assert_eq!(
            detect_timezone_conversion("14:00 UTC", 420, "WIB").as_deref(),
            Some("→ 21:00 WIB")
        );
        // 9:30 AM PST (UTC-8) -> 00:30 WIB (+1d)
        assert_eq!(
            detect_timezone_conversion("9:30 AM PST", 420, "WIB").as_deref(),
            Some("→ 00:30 WIB (+1d)")
        );

        // Quick Scratchpad >note, >pick, >ocr commands + bounded Find & Replace
        let note = eval_search_bar_command(">note draft", &[0u8; 32], 0).unwrap();
        assert_eq!(note.action, CommandAction::OpenScratchpad);
        assert_eq!(note.output, "draft");
        assert_eq!(
            eval_search_bar_command(">pick", &[0u8; 32], 0)
                .unwrap()
                .action,
            CommandAction::PickColor
        );
        assert_eq!(
            eval_search_bar_command(">ocr", &[0u8; 32], 0)
                .unwrap()
                .action,
            CommandAction::SnipOcr
        );

        let (plain, n1) = find_and_replace("foo bar foo", "foo", "baz", false).unwrap();
        assert_eq!((plain.as_str(), n1), ("baz bar baz", 2));
        let (rx, n2) = find_and_replace("id=123, id=456", r"\d+", "XXX", true).unwrap();
        assert_eq!((rx.as_str(), n2), ("id=XXX, id=XXX", 2));
    }

    #[test]
    fn find_matches_supports_case_options_utf16_emoji_and_single_replace() {
        let txt = "Hi 👋 hi HI";
        let ci = find_matches(
            txt,
            "hi",
            FindOptions {
                case_sensitive: false,
                use_regex: false,
            },
        )
        .unwrap();
        assert_eq!(ci.len(), 3);
        assert_eq!((ci[0].utf16_start, ci[0].utf16_end), (0, 2));
        // 👋 is 2 UTF-16 code units, so the second "hi" starts at UTF-16 index 6.
        assert_eq!((ci[1].utf16_start, ci[1].utf16_end), (6, 8));
        assert_eq!(replace_single(txt, ci[1], "HEY"), "Hi 👋 HEY HI");

        let cs = find_matches(
            txt,
            "hi",
            FindOptions {
                case_sensitive: true,
                use_regex: false,
            },
        )
        .unwrap();
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].utf16_start, 6);

        let rx_ci = find_matches(
            "Foo bar FOO",
            "foo",
            FindOptions {
                case_sensitive: false,
                use_regex: true,
            },
        )
        .unwrap();
        assert_eq!(rx_ci.len(), 2);

        assert!(
            find_matches(
                "abc",
                "[z-a]",
                FindOptions {
                    case_sensitive: false,
                    use_regex: true,
                },
            )
            .is_err()
        );
    }

    #[test]
    fn fend_core_integration_handles_rational_units_bases_and_timeout() {
        let seed = [0u8; 32];
        let exact = eval_search_bar_command("= 0.1 + 0.2", &seed, 0).expect("rational");
        assert_eq!(exact.output, "0.3");

        let bin = eval_search_bar_command("0xff to binary", &seed, 0).expect("auto base");
        assert_eq!(bin.output, "11111111");

        let pct = eval_search_bar_command("15% of 250000", &seed, 0).expect("auto pct");
        assert_eq!(pct.output, "37500");

        let miles = eval_search_bar_command("100 km to miles", &seed, 0).expect("auto miles");
        assert!(miles.output.contains("62.137"), "got {}", miles.output);

        // CSS unit priority preserved over fend-core.
        let css = eval_search_bar_command("24 px to rem", &seed, 0).expect("css");
        assert_eq!(css.output, "1.5");

        // Normal prose, dates & phone numbers never hijacked as math.
        assert!(eval_search_bar_command("go to home", &seed, 0).is_none());
        assert!(eval_search_bar_command("2026-12-27", &seed, 0).is_none());
        for phone in [
            "+62 896-5505-7778",
            "+62-812-3456-7890",
            "0896-5505-7778",
            "0812 3456 7890",
            "+1 415-555-0199",
            "(021) 555-1234",
            "2026-12-27",
            "27/12/2026",
        ] {
            assert!(
                crate::rich_preview::evaluate_math_preview(phone).is_none(),
                "phone/date must not evaluate as math: {phone}"
            );
            assert!(
                eval_search_bar_command(phone, &seed, 0).is_none(),
                "phone/date must not trigger search calculator: {phone}"
            );
        }
        // Legitimate spaced subtraction still evaluates cleanly.
        assert_eq!(
            crate::rich_preview::evaluate_math_preview("100 - 25 - 10").as_deref(),
            Some("= 65")
        );
    }

    #[test]
    fn wave_b_nine_slash_mini_tools_work_and_handle_invalid_inputs() {
        let seed = [7u8; 32];
        let now_ms = 1_735_280_000_000u64;

        // 1. /chmod bidirectional + invalid
        assert_eq!(
            eval_search_bar_command("/chmod 755", &seed, now_ms)
                .unwrap()
                .output,
            "rwxr-xr-x"
        );
        assert_eq!(
            eval_search_bar_command("/chmod rw-r--r--", &seed, now_ms)
                .unwrap()
                .output,
            "644"
        );
        assert!(
            eval_search_bar_command("/chmod 999", &seed, now_ms)
                .unwrap()
                .output
                .is_empty()
        );

        // 2. /ip CIDR + invalid
        let ip = eval_search_bar_command("/ip 192.168.1.0/24", &seed, now_ms).unwrap();
        assert_eq!(ip.output, "192.168.1.1 - 192.168.1.254");
        assert!(
            eval_search_bar_command("/ip invalid", &seed, now_ms)
                .unwrap()
                .output
                .is_empty()
        );

        // 3. /http status + unknown
        assert_eq!(
            eval_search_bar_command("/http 429", &seed, now_ms)
                .unwrap()
                .output,
            "429 Too Many Requests"
        );
        assert!(
            eval_search_bar_command("/http 999", &seed, now_ms)
                .unwrap()
                .output
                .is_empty()
        );

        // 4. /epoch now, unix -> ISO, ISO -> unix
        assert_eq!(
            eval_search_bar_command("/epoch now", &seed, now_ms)
                .unwrap()
                .output,
            "1735280000"
        );
        assert_eq!(
            eval_search_bar_command("/epoch 1735280000", &seed, now_ms)
                .unwrap()
                .output,
            "2024-12-27T06:13:20Z"
        );
        assert_eq!(
            eval_search_bar_command("/epoch 2024-12-27T06:13:20Z", &seed, now_ms)
                .unwrap()
                .output,
            "1735280000"
        );

        // 5. /slug
        assert_eq!(
            eval_search_bar_command("/slug Laporan Q4 / Final!", &seed, now_ms)
                .unwrap()
                .output,
            "laporan-q4-final"
        );

        // 6. /unicode
        let uni = eval_search_bar_command("/unicode 🚀", &seed, now_ms).unwrap();
        assert!(uni.output.contains("U+1F680"));

        // 7. /b64 encode & decode
        let enc = eval_search_bar_command("/b64 hello", &seed, now_ms).unwrap();
        assert_eq!(enc.output, "aGVsbG8=");
        let dec = eval_search_bar_command("/b64 -d aGVsbG8=", &seed, now_ms).unwrap();
        assert_eq!(dec.output, "hello");

        // 8. /url encode & decode
        let uenc = eval_search_bar_command("/url hello world", &seed, now_ms).unwrap();
        assert_eq!(uenc.output, "hello%20world");
        let udec = eval_search_bar_command("/url -d hello%20world", &seed, now_ms).unwrap();
        assert_eq!(udec.output, "hello world");

        // 9. /srt strip timestamps
        let srt = eval_search_bar_command(
            "/srt 1\n00:00:01,000 --> 00:00:03,000\nHello subtitle",
            &seed,
            now_ms,
        )
        .unwrap();
        assert_eq!(srt.output, "Hello subtitle");
    }

    #[test]
    fn html_entity_decode_handles_multibyte_near_boundary() {
        let s = "&1234567890é; &1234567890🚀; &amp;ok";
        assert_eq!(html_entity_decode(s), "&1234567890é; &1234567890🚀; &ok");
    }

    #[test]
    fn regex_parser_rejects_inverted_and_oversized_char_classes() {
        assert!(parse_simple_regex("[z-a]").is_err());
        assert!(parse_simple_regex("[\u{0}-\u{10FFFF}]").is_err());
        assert!(parse_simple_regex("[a-z0-9_]").is_ok());
    }

    #[test]
    fn date_commands_evaluate_offline() {
        let seed = [0x42u8; 32];
        let now_ms = 1_766_900_000_000;
        let doy = eval_search_bar_command("/doy 2024-12-31", &seed, now_ms).unwrap();
        assert!(doy.output.contains("Day 366/366"));
        assert!(doy.output.contains("2025-W01"));
        assert!(doy.output.contains("Q4"));

        let calc = eval_search_bar_command("/date 2025-01-31 +1m 2d", &seed, now_ms).unwrap();
        assert_eq!(calc.output, "2025-03-02");
        // Mixed signs (+1m -2d) must apply per unit, not flip the whole expression.
        let mixed = eval_search_bar_command("/date 2026-01-01 +1m -2d", &seed, now_ms).unwrap();
        assert_eq!(mixed.output, "2026-01-30");
        // Invalid offset token returns empty output with actionable message.
        let bad = eval_search_bar_command("/date 2026-01-01 foo", &seed, now_ms).unwrap();
        assert!(bad.output.is_empty());

        let diff =
            eval_search_bar_command("/datediff 2026-01-01 2024-01-01", &seed, now_ms).unwrap();
        assert!(diff.output.starts_with("2y 0m 0d"));
        assert!(diff.output.contains("h, "));
        assert!(diff.subtitle.contains("anniversary"));
        assert!(diff.subtitle.contains("M"));

        let euro = eval_search_bar_command("/sym euro", &seed, now_ms).unwrap();
        assert_eq!(euro.output, "€");
        let arrow = eval_search_bar_command("/sym arrow", &seed, now_ms).unwrap();
        assert_eq!(arrow.output, "→");
        let pm = eval_search_bar_command("/sym pm", &seed, now_ms).unwrap();
        assert_eq!(pm.output, "±");
        let overview = eval_search_bar_command("/sym", &seed, now_ms).unwrap();
        assert!(overview.title.contains("€"));
        let miss = eval_search_bar_command("/sym zzznotfound", &seed, now_ms).unwrap();
        assert!(miss.output.is_empty());
    }
}
