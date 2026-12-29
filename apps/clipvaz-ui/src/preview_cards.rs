//! Smart Contextual Inspector cards for the right Preview Panel.
//! Pure resolvers (`TextStats`, `ValueCardCell`, `TableConvertFmt`, `FileCardInfo`) stay
//! zero-Win32 so every card rule is deterministically unit-tested.

use std::path::Path;

use clipvaz_core::context_tools::{detect_aspect_ratio, iso_to_unix_secs, ulid_to_iso_utc};
use clipvaz_core::file_list::is_unc_network_path;
use clipvaz_core::finance_tools::{
    FinanceRegion, apply_add_regional_tax, apply_split_regional_tax, extract_raw_number,
    format_dirty_sum_total, format_terbilang_for_region, is_financial_number, quick_sum_dirty_text,
    swap_us_id_number,
};
use clipvaz_core::rich_table::{
    detect_tsv_table, table_to_csv, table_to_csv_semicolon, table_to_json, table_to_markdown,
    table_to_sql_in,
};
use clipvaz_core::role_tools::extract_and_normalize_phones_wa;

/// Compact text statistics for the Preview Panel sticky footer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStats {
    pub chars: usize,
    pub words: usize,
    pub lines: usize,
    pub est_tokens: usize,
}

impl TextStats {
    pub fn compute(text: &str) -> Self {
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        let lines = if text.is_empty() {
            0
        } else {
            text.lines().count().max(1)
        };
        let est_tokens = chars.div_ceil(4);
        Self {
            chars,
            words,
            lines,
            est_tokens,
        }
    }

    /// Formats compact, human-friendly footer stats (e.g. `1,240 chars · 198 words · 12 lines`).
    pub fn format_footer(&self) -> String {
        let word_lbl = if self.words == 1 { "word" } else { "words" };
        if self.lines > 1 {
            format!(
                "{} chars · {} {word_lbl} · {} lines",
                format_thousands(self.chars),
                format_thousands(self.words),
                self.lines
            )
        } else {
            format!(
                "{} chars · {} {word_lbl}",
                format_thousands(self.chars),
                format_thousands(self.words)
            )
        }
    }
}

fn format_thousands(n: usize) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// One 1-click copyable cell in the Interactive Value Grid (2-column card).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueCardCell {
    pub key: String,
    pub label: String,
    pub display: String,
    pub copy_value: String,
}

/// Returns `true` when `text` resolves as a CSS / Print unit (`px`, `rem`, `em`, `pt`, `vw`, `vh`).
pub fn is_css_unit_text(text: &str) -> bool {
    clipvaz_core::unit_engine::resolve_standalone_conversion(
        text.trim(),
        clipvaz_core::unit_engine::UnitContext::default(),
    )
    .is_some_and(|b| b.dimension == clipvaz_core::unit_engine::UnitDimension::Css)
}

/// Resolves up to 6 contextual 1-click value cells for numbers, finance, timestamps,
/// ULIDs, aspect ratios, or phone numbers. Returns empty when no structured value applies.
pub fn resolve_value_cards(
    text: &str,
    region: FinanceRegion,
    unit_ctx: clipvaz_core::unit_engine::UnitContext,
) -> Vec<ValueCardCell> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return Vec::new();
    }
    let mut out = Vec::new();

    // 1. Single financial number -> Raw, +Tax, Split DPP/Tax, Swap US<->ID, Words/Terbilang.
    if is_financial_number(trimmed) {
        if let Ok(raw) = extract_raw_number(trimmed) {
            out.push(ValueCardCell {
                key: "fin_raw".to_owned(),
                label: "Plain Number".to_owned(),
                display: raw.clone(),
                copy_value: raw,
            });
        }
        if let Ok(added) = apply_add_regional_tax(trimmed, region) {
            out.push(ValueCardCell {
                key: "fin_add_tax".to_owned(),
                label: format!("+{} ({}%)", region.tax_name(), region.tax_rate_pct()),
                display: added.clone(),
                copy_value: added,
            });
        }
        if let Ok(split) = apply_split_regional_tax(trimmed, region) {
            let compact = split
                .replace("DPP: ", "")
                .replace(
                    &format!(" ({:.0}%): ", region.effective_tax_rate_pct()),
                    ": ",
                )
                .replace(" | ", " · ");
            out.push(ValueCardCell {
                key: "fin_split_tax".to_owned(),
                label: format!("Split {}", region.tax_name()),
                display: truncate_preview(&compact, 38),
                copy_value: split,
            });
        }
        if let Ok(swapped) = swap_us_id_number(trimmed)
            && swapped != trimmed
        {
            out.push(ValueCardCell {
                key: "fin_swap".to_owned(),
                label: "Swap 1,000.50 ↔ 1.000,50".to_owned(),
                display: swapped.clone(),
                copy_value: swapped,
            });
        }
        if let Ok(words) = format_terbilang_for_region(trimmed, region) {
            out.push(ValueCardCell {
                key: "fin_words".to_owned(),
                label: if region == FinanceRegion::Id {
                    "Terbilang".to_owned()
                } else {
                    "In Words".to_owned()
                },
                display: truncate_preview(&words, 32),
                copy_value: words,
            });
        }
    } else if let Some(dirty) = quick_sum_dirty_text(trimmed)
        && let Ok(total_str) = format_dirty_sum_total(trimmed, region)
    {
        // 2. Multi-line dirty price list -> Total Sum + Count.
        out.push(ValueCardCell {
            key: "fin_dirty_sum".to_owned(),
            label: format!("Quick Sum ({} items)", dirty.count),
            display: total_str.clone(),
            copy_value: total_str,
        });
    }

    // 3. Aspect Ratio (`1920x1080` -> `16:9`, 50%, 200%).
    if let Some(ar) = detect_aspect_ratio(trimmed) {
        let ratio = ar.ratio_label();
        out.push(ValueCardCell {
            key: "ar_ratio".to_owned(),
            label: "Aspect Ratio".to_owned(),
            display: ratio.clone(),
            copy_value: ratio,
        });
        let s50 = ar.scaled(1, 2);
        out.push(ValueCardCell {
            key: "ar_50".to_owned(),
            label: "50% Scale".to_owned(),
            display: s50.clone(),
            copy_value: s50,
        });
        let s200 = ar.scaled(2, 1);
        out.push(ValueCardCell {
            key: "ar_200".to_owned(),
            label: "200% Scale".to_owned(),
            display: s200.clone(),
            copy_value: s200,
        });
    }

    // 4. ISO-8601 timestamp -> Unix seconds & milliseconds.
    if let Some(secs) = iso_to_unix_secs(trimmed) {
        let s = secs.to_string();
        let ms = (secs * 1000).to_string();
        out.push(ValueCardCell {
            key: "ts_unix_s".to_owned(),
            label: "Timestamp (s)".to_owned(),
            display: s.clone(),
            copy_value: s,
        });
        out.push(ValueCardCell {
            key: "ts_unix_ms".to_owned(),
            label: "Timestamp (ms)".to_owned(),
            display: ms.clone(),
            copy_value: ms,
        });
    }

    // 5. ULID -> UTC ISO timestamp.
    if let Some(iso) = ulid_to_iso_utc(trimmed) {
        out.push(ValueCardCell {
            key: "ulid_iso".to_owned(),
            label: "ID Created".to_owned(),
            display: iso.clone(),
            copy_value: iso,
        });
    }

    // 6. Local/International Phone (`08xx` / `+62`) -> WhatsApp normalized number.
    if !trimmed.contains('\n')
        && trimmed.len() <= 24
        && let Ok(wa) = extract_and_normalize_phones_wa(trimmed)
        && !wa.contains('\n')
    {
        let display = if wa.starts_with('+') {
            wa.clone()
        } else {
            format!("+{wa}")
        };
        out.push(ValueCardCell {
            key: "phone_wa".to_owned(),
            label: "WhatsApp".to_owned(),
            display,
            copy_value: wa,
        });
    }

    // 7. IPv4 / CIDR (`192.168.1.0/24`) -> Network, Broadcast, Netmask, Usable Hosts.
    if let Some(cidr) = clipvaz_core::type_registry::parse_ipv4_cidr(trimmed) {
        out.push(ValueCardCell {
            key: "cidr_net".to_owned(),
            label: "Network Range".to_owned(),
            display: format!("{} ({})", cidr.network, cidr.netmask),
            copy_value: cidr.network,
        });
        out.push(ValueCardCell {
            key: "cidr_range".to_owned(),
            label: format!("Usable ({})", cidr.usable_hosts),
            display: format!("{} – {}", cidr.first_host, cidr.last_host),
            copy_value: format!("{}-{}", cidr.first_host, cidr.last_host),
        });
        out.push(ValueCardCell {
            key: "cidr_bcast".to_owned(),
            label: "Last Address".to_owned(),
            display: cidr.broadcast.clone(),
            copy_value: cidr.broadcast,
        });
    }

    // 8. HTTP Status code (`429`, `502`, `HTTP 404`) -> Meaning & Category.
    if let Some(http) = clipvaz_core::type_registry::lookup_http_status(trimmed) {
        out.push(ValueCardCell {
            key: "http_status".to_owned(),
            label: format!("HTTP {} ({})", http.code, http.category),
            display: format!("{} — {}", http.name, http.hint),
            copy_value: format!("{} {}", http.code, http.name),
        });
    }

    // 9. Git Diff / Patch -> +N/-M summary & 1-click Copy Clean (New Version).
    if let Some((added, removed, clean_new)) = extract_clean_new_from_diff(trimmed) {
        out.push(ValueCardCell {
            key: "diff_clean".to_owned(),
            label: format!("Diff (+{added} / -{removed})"),
            display: "Copy Clean (New Version)".to_owned(),
            copy_value: clean_new,
        });
    }

    // 10. Base64 UTF-8 string -> Decoded preview.
    if clipvaz_core::smart_content::detect_smart_kind(trimmed)
        == Some(clipvaz_core::smart_content::SmartKind::Base64)
        && let Ok(decoded) = clipvaz_core::smart_content::apply_transform(
            trimmed,
            clipvaz_core::smart_content::TransformOp::DecodeBase64,
        )
    {
        out.push(ValueCardCell {
            key: "b64_dec".to_owned(),
            label: "Base64 Decoded".to_owned(),
            display: truncate_preview(&decoded.replace('\n', " "), 32),
            copy_value: decoded,
        });
    }

    // 11. Wave C: Image Data URI (`data:image/*;base64,...`).
    if let Some(uri) = clipvaz_core::type_registry::parse_image_data_uri(trimmed) {
        let kb = uri.est_decoded_bytes.div_ceil(1024);
        out.push(ValueCardCell {
            key: "data_uri_meta".to_owned(),
            label: format!("Data URI ({})", uri.mime),
            display: format!("~{kb} KB · Copy Payload"),
            copy_value: uri.payload,
        });
    }

    // 12. Wave C: Wi-Fi QR Payload (`WIFI:S:...;T:WPA;P:...;;`).
    if let Some(wifi) = clipvaz_core::type_registry::parse_wifi_payload(trimmed) {
        out.push(ValueCardCell {
            key: "wifi_ssid".to_owned(),
            label: format!("Wi-Fi ({})", wifi.security),
            display: wifi.ssid.clone(),
            copy_value: wifi.ssid,
        });
        if !wifi.password.is_empty() {
            out.push(ValueCardCell {
                key: "wifi_pass".to_owned(),
                label: "Wi-Fi Password".to_owned(),
                display: "•••••••• (Copy)".to_owned(),
                copy_value: wifi.password,
            });
        }
    }

    // 13. Wave C: X.509 PEM Certificate (non-private key).
    if let Some(pem) = clipvaz_core::type_registry::parse_pem_block(trimmed)
        && !pem.is_private_key
    {
        let fp = clipvaz_core::dev_tools::sha256_hex(trimmed.as_bytes());
        out.push(ValueCardCell {
            key: "pem_fp".to_owned(),
            label: format!("Certificate ({})", truncate_preview(&pem.label, 16)),
            display: format!("SHA-256: {}…", &fp[..12]),
            copy_value: fp,
        });
    }

    // 14. Wave C: Stack Trace -> Top `file:line` frame for IDE jump.
    if let Some(st) = clipvaz_core::type_registry::parse_stack_trace_top_frame(trimmed) {
        out.push(ValueCardCell {
            key: "stack_top".to_owned(),
            label: format!("Error Location ({} total)", st.frame_count),
            display: truncate_preview(&st.top_frame, 30),
            copy_value: st.top_frame,
        });
    }

    // 15. Wave C: Unicode / Emoji Codepoint Inspector.
    if let Some(uni) = clipvaz_core::type_registry::inspect_unicode_glyph(trimmed) {
        out.push(ValueCardCell {
            key: "uni_cp".to_owned(),
            label: "Character Code".to_owned(),
            display: format!("{} ({})", uni.codepoint, uni.utf8_hex),
            copy_value: uni.codepoint,
        });
        out.push(ValueCardCell {
            key: "uni_html".to_owned(),
            label: "HTML Entity".to_owned(),
            display: uni.html_entity.clone(),
            copy_value: uni.html_entity,
        });
        out.push(ValueCardCell {
            key: "uni_css".to_owned(),
            label: "CSS Code".to_owned(),
            display: uni.css_escape.clone(),
            copy_value: uni.css_escape,
        });
    }

    // 16. Wave C: vCard / iCal quick contact/event fields.
    if let Some(vc) = clipvaz_core::type_registry::parse_vcard_or_ical(trimmed) {
        out.push(ValueCardCell {
            key: "vc_title".to_owned(),
            label: vc.kind.to_owned(),
            display: truncate_preview(&vc.title, 28),
            copy_value: vc.title,
        });
        if let Some(phone) = vc.phone {
            out.push(ValueCardCell {
                key: "vc_phone".to_owned(),
                label: "Phone".to_owned(),
                display: phone.clone(),
                copy_value: phone,
            });
        }
        if let Some(email) = vc.email {
            out.push(ValueCardCell {
                key: "vc_email".to_owned(),
                label: "Email".to_owned(),
                display: truncate_preview(&email, 28),
                copy_value: email,
            });
        }
    }

    // 17. Wave C: Subtitle `.srt`/`.vtt` -> Clean transcript.
    if let Some((cues, clean)) = clipvaz_core::type_registry::strip_subtitle_timestamps(trimmed) {
        out.push(ValueCardCell {
            key: "srt_clean".to_owned(),
            label: format!("Subtitle ({cues} cues)"),
            display: "Copy Clean Transcript".to_owned(),
            copy_value: clean,
        });
    }

    // 18. Wave C: `.env` Config -> 1-click Strip Secret Values (`.env.example`).
    if clipvaz_core::mini_tools::looks_like_env_file(trimmed)
        && let Ok(stripped) = clipvaz_core::mini_tools::strip_env_values(trimmed)
    {
        out.push(ValueCardCell {
            key: "env_strip".to_owned(),
            label: "Hide .env Values".to_owned(),
            display: "Copy Safe (.env.example)".to_owned(),
            copy_value: stripped,
        });
    }

    // 19. Canonical Base-Unit & Number Converter (`36.5c`, `0.25`, `24px`, `2 ons`, `5' 11"`, `2^10`, `210x297mm`).
    if out.is_empty()
        && let Some(bundle) =
            clipvaz_core::unit_engine::resolve_standalone_conversion(trimmed, unit_ctx)
    {
        for t in bundle.targets.into_iter().take(6) {
            out.push(ValueCardCell {
                key: format!("u_{}", t.key),
                label: t.label,
                display: t.display,
                copy_value: t.copy_value,
            });
        }
    }

    // 20. Batch Convert All Units (`>= 2` Imperial or Metric units inside long text).
    if out.is_empty()
        && let Some(batch) =
            clipvaz_core::unit_engine::batch_convert_units_in_text(trimmed, unit_ctx, false)
    {
        out.push(ValueCardCell {
            key: "u_batch_conv".to_owned(),
            label: batch.summary,
            display: "Copy Converted Text".to_owned(),
            copy_value: batch.converted_text,
        });
    }

    // 21. Daily Tools Auto-Rendered Cards (MD->WA/Plain, Noise Cleaners, Anonymizer, DSN,
    //     JSON->Type, cURL->Axios/Reqwest, SQL, Git Repo, Date Countdown, YouTube, GMaps,
    //     Readable Number Chunking, Stack Paths, Ad-Hoc Placeholders).
    if out.len() < 6 {
        use clipvaz_core::daily_tools as dt;
        if let Some(dsn) = dt::parse_dsn(trimmed) {
            out.push(ValueCardCell {
                key: "dsn_host".to_owned(),
                label: format!("{} Host", dsn.scheme.to_ascii_uppercase()),
                display: if dsn.port.is_empty() {
                    dsn.host.clone()
                } else {
                    format!("{}:{}", dsn.host, dsn.port)
                },
                copy_value: dsn.host,
            });
            out.push(ValueCardCell {
                key: "dsn_clean".to_owned(),
                label: "Sanitized DSN".to_owned(),
                display: truncate_preview(&dsn.sanitized, 28),
                copy_value: dsn.sanitized,
            });
        }
        if let Some(repo) = dt::parse_git_repo_url(trimmed) {
            out.push(ValueCardCell {
                key: "git_ssh".to_owned(),
                label: "SSH URL".to_owned(),
                display: truncate_preview(&repo.ssh_url, 28),
                copy_value: repo.ssh_url,
            });
            out.push(ValueCardCell {
                key: "git_https".to_owned(),
                label: "HTTPS URL".to_owned(),
                display: truncate_preview(&repo.https_url, 28),
                copy_value: repo.https_url,
            });
            out.push(ValueCardCell {
                key: "git_clone".to_owned(),
                label: "Clone Cmd".to_owned(),
                display: truncate_preview(&repo.clone_cmd, 28),
                copy_value: repo.clone_cmd,
            });
            out.push(ValueCardCell {
                key: "git_slug".to_owned(),
                label: "owner/repo".to_owned(),
                display: repo.slug.clone(),
                copy_value: repo.slug,
            });
        }
        if let Some(yt) = dt::parse_youtube_url(trimmed) {
            out.push(ValueCardCell {
                key: "yt_std".to_owned(),
                label: "Standard URL".to_owned(),
                display: truncate_preview(&yt.standard_url, 28),
                copy_value: yt.standard_url,
            });
            out.push(ValueCardCell {
                key: "yt_thumb".to_owned(),
                label: "Thumbnail URL".to_owned(),
                display: "maxresdefault.jpg".to_owned(),
                copy_value: yt.thumbnail_url,
            });
        }
        if let Some((_, _, coords)) = dt::extract_gmaps_coords(trimmed) {
            out.push(ValueCardCell {
                key: "gmaps_coord".to_owned(),
                label: "Coordinates".to_owned(),
                display: coords.clone(),
                copy_value: coords,
            });
        }
        if let Some((chunked, raw_digits)) = dt::chunk_long_digits(trimmed) {
            out.push(ValueCardCell {
                key: "num_chunk".to_owned(),
                label: "4-Digit Blocks".to_owned(),
                display: chunked.clone(),
                copy_value: chunked,
            });
            out.push(ValueCardCell {
                key: "num_raw".to_owned(),
                label: "Strip Spaces".to_owned(),
                display: raw_digits.clone(),
                copy_value: raw_digits,
            });
        }
        if let Some(today_ymd) = current_utc_ymd()
            && let Some(dc) = dt::inspect_iso_date(trimmed, today_ymd)
        {
            out.push(ValueCardCell {
                key: "dt_rel".to_owned(),
                label: format!("{} · {} workdays", dc.weekday, dc.working_days.abs()),
                display: dc.relative.clone(),
                copy_value: format!("{} ({})", dc.weekday, dc.relative),
            });
            out.push(ValueCardCell {
                key: "dt_p7".to_owned(),
                label: "+7 Days".to_owned(),
                display: dc.plus_7d.clone(),
                copy_value: dc.plus_7d,
            });
            out.push(ValueCardCell {
                key: "dt_p30".to_owned(),
                label: "+30 Days".to_owned(),
                display: dc.plus_30d.clone(),
                copy_value: dc.plus_30d,
            });
            let total_yr = if dc.meta.is_leap_year { 366 } else { 365 };
            let meta_val = format!(
                "DOY {}/{total_yr} · {}-W{:02} · Q{}",
                dc.meta.day_of_year, dc.meta.iso_week_year, dc.meta.iso_week, dc.meta.quarter
            );
            out.push(ValueCardCell {
                key: "dt_meta".to_owned(),
                label: if dc.meta.is_leap_year {
                    "Leap year · ISO".to_owned()
                } else {
                    "Common year · ISO".to_owned()
                },
                display: meta_val.clone(),
                copy_value: meta_val,
            });
        }
        if dt::looks_like_markdown_rich(trimmed) {
            out.push(ValueCardCell {
                key: "md_wa".to_owned(),
                label: "WhatsApp Format".to_owned(),
                display: "Copy for WhatsApp".to_owned(),
                copy_value: dt::markdown_to_whatsapp(trimmed),
            });
            out.push(ValueCardCell {
                key: "md_plain".to_owned(),
                label: "Plain Text".to_owned(),
                display: "Strip Markdown".to_owned(),
                copy_value: dt::strip_markdown_plain(trimmed),
            });
        }
        if dt::has_ansi_codes(trimmed) {
            out.push(ValueCardCell {
                key: "clean_ansi".to_owned(),
                label: "ANSI Codes".to_owned(),
                display: "Strip Color Codes".to_owned(),
                copy_value: dt::strip_ansi_codes(trimmed),
            });
        }
        if dt::has_line_numbers_or_diff(trimmed) {
            out.push(ValueCardCell {
                key: "clean_lnum".to_owned(),
                label: "Line # / Diff".to_owned(),
                display: "Strip Prefixes".to_owned(),
                copy_value: dt::strip_line_numbers_and_diff(trimmed),
            });
        }
        if dt::has_curly_quotes(trimmed) {
            out.push(ValueCardCell {
                key: "clean_quotes".to_owned(),
                label: "Curly Quotes".to_owned(),
                display: "Fix to ASCII \" ' -".to_owned(),
                copy_value: dt::normalize_curly_quotes(trimmed),
            });
        }
        if trimmed.len() >= 18 {
            let (anon, n) = dt::anonymize_pii_and_secrets(trimmed);
            if n > 0 {
                out.push(ValueCardCell {
                    key: "pii_anon".to_owned(),
                    label: format!("Anonymize ({n})"),
                    display: "Copy Safe Tokens".to_owned(),
                    copy_value: anon,
                });
            }
        }
        if let Ok(semi) = dt::extract_emails_with_delimiter(trimmed, "; ")
            && semi.contains(';')
        {
            out.push(ValueCardCell {
                key: "em_semi".to_owned(),
                label: "Emails (Outlook)".to_owned(),
                display: truncate_preview(&semi, 28),
                copy_value: semi,
            });
        }
        if trimmed.starts_with('{') && trimmed.ends_with('}') {
            for target in dt::JsonCodeTarget::ALL {
                if out.len() >= 6 {
                    break;
                }
                if let Ok(code) = dt::json_to_typed_code(trimmed, target) {
                    out.push(ValueCardCell {
                        key: format!("jt_{}", target.label()),
                        label: target.label().to_owned(),
                        display: "Copy Generated".to_owned(),
                        copy_value: code,
                    });
                }
            }
        }
        if clipvaz_core::context_tools::is_curl_command(trimmed) {
            if let Ok(ax) = dt::curl_to_axios(trimmed) {
                out.push(ValueCardCell {
                    key: "curl_ax".to_owned(),
                    label: "cURL → Axios".to_owned(),
                    display: "Copy JS Snippet".to_owned(),
                    copy_value: ax,
                });
            }
            if let Ok(rq) = dt::curl_to_reqwest(trimmed) {
                out.push(ValueCardCell {
                    key: "curl_rq".to_owned(),
                    label: "cURL → reqwest".to_owned(),
                    display: "Copy Rust Snippet".to_owned(),
                    copy_value: rq,
                });
            }
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("SELECT ") && upper.contains(" FROM ") {
            out.push(ValueCardCell {
                key: "sql_fmt".to_owned(),
                label: "Format SQL".to_owned(),
                display: "Copy Readable Query".to_owned(),
                copy_value: dt::format_sql_readable(trimmed),
            });
        }
        if trimmed.contains('\t')
            && trimmed.lines().count() >= 2
            && let Ok(ins) = dt::tsv_to_sql_insert(trimmed, "my_table")
        {
            out.push(ValueCardCell {
                key: "tsv_ins".to_owned(),
                label: "SQL INSERT".to_owned(),
                display: "Copy INSERT INTO".to_owned(),
                copy_value: ins,
            });
        }
        for (i, sp) in dt::extract_stack_paths(trimmed)
            .into_iter()
            .take(2)
            .enumerate()
        {
            out.push(ValueCardCell {
                key: format!("st_{i}"),
                label: "Stack Path".to_owned(),
                display: truncate_preview(&sp, 28),
                copy_value: sp,
            });
        }
        let ph = dt::detect_adhoc_placeholders(trimmed);
        if !ph.is_empty() {
            out.push(ValueCardCell {
                key: "adhoc_ph".to_owned(),
                label: format!("Placeholders ({})", ph.len()),
                display: "Fill & Paste…".to_owned(),
                copy_value: ph.join("\n"),
            });
        }
        // Space Remover / Collapse Spaces (never suggest on indented code blocks)
        let is_code = clipvaz_core::code_highlight::detect_code_language(trimmed, None).is_some();
        if !is_code && (trimmed.contains("  ") || trimmed.contains('\t')) {
            out.push(ValueCardCell {
                key: "sp_collapse".to_owned(),
                label: "Collapse Spaces".to_owned(),
                display: "Single Space Clean".to_owned(),
                copy_value: dt::collapse_spaces(trimmed),
            });
        }
        if !trimmed.contains('\n') && trimmed.contains(' ') && trimmed.len() <= 48 {
            out.push(ValueCardCell {
                key: "sp_remove".to_owned(),
                label: "Remove Spaces".to_owned(),
                display: truncate_preview(&dt::remove_all_spaces(trimmed), 28),
                copy_value: dt::remove_all_spaces(trimmed),
            });
        }
        // Numeric List Sort (Asc / Desc)
        if dt::looks_like_number_list(trimmed) {
            if let Ok(asc) = dt::sort_numbers(trimmed, true) {
                out.push(ValueCardCell {
                    key: "num_sort_asc".to_owned(),
                    label: "Sort Numbers ↑".to_owned(),
                    display: truncate_preview(&asc.replace('\n', ", "), 28),
                    copy_value: asc,
                });
            }
            if let Ok(desc) = dt::sort_numbers(trimmed, false) {
                out.push(ValueCardCell {
                    key: "num_sort_desc".to_owned(),
                    label: "Sort Numbers ↓".to_owned(),
                    display: truncate_preview(&desc.replace('\n', ", "), 28),
                    copy_value: desc,
                });
            }
        }
    }

    out.truncate(6);
    out
}

fn current_utc_ymd() -> Option<(i32, u32, u32)> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    Some((y as i32, m as u32, d as u32))
}

use clipvaz_core::truncate_ellipsis as truncate_preview;

/// Output format switcher for the Tabular Converter Card (`TSV` / `CSV`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TableConvertFmt {
    #[default]
    Markdown,
    CsvComma,
    CsvSemicolon,
    Json,
    SqlIn,
}

impl TableConvertFmt {
    pub const ALL: &'static [Self] = &[
        Self::Markdown,
        Self::CsvComma,
        Self::CsvSemicolon,
        Self::Json,
        Self::SqlIn,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Markdown => "MD",
            Self::CsvComma => "CSV ,",
            Self::CsvSemicolon => "CSV ;",
            Self::Json => "JSON",
            Self::SqlIn => "SQL IN",
        }
    }

    /// Converts TSV or simple CSV text into the selected output format.
    pub fn convert_text(self, text: &str) -> Option<String> {
        let table = detect_tsv_table(text)?;
        match self {
            Self::Markdown => table_to_markdown(&table),
            Self::CsvComma => table_to_csv(&table),
            Self::CsvSemicolon => table_to_csv_semicolon(&table),
            Self::Json => table_to_json(&table),
            Self::SqlIn => table_to_sql_in(&table),
        }
    }
}

/// Returns up to `max_lines` preview lines of a converted snippet for compact inline display.
pub fn preview_snippet_lines(converted: &str, max_lines: usize) -> Vec<String> {
    converted
        .lines()
        .take(max_lines)
        .map(|l| truncate_preview(l, 52))
        .collect()
}

/// Parsed file/folder card metadata for `CF_HDROP` clips (`FileList`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCardInfo {
    pub primary_path: String,
    pub basename: String,
    /// `Some(true)` exists on disk, `Some(false)` missing, `None` for UNC network paths (unprobed).
    pub exists: Option<bool>,
    /// True when Windows marks the file as OneDrive/Cloud-Only (`FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`).
    pub cloud_only: bool,
    pub extra_count: usize,
    pub is_pdf: bool,
}

impl FileCardInfo {
    pub fn is_batch(&self) -> bool {
        self.extra_count > 0
    }
}

#[cfg(windows)]
fn is_cloud_only_placeholder(path: &str) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, GetFileAttributesW,
        INVALID_FILE_ATTRIBUTES,
    };
    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    attrs != INVALID_FILE_ATTRIBUTES
        && (attrs & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE)) != 0
}

#[cfg(not(windows))]
fn is_cloud_only_placeholder(_path: &str) -> bool {
    false
}

/// Extracts primary path, existence status (UNC & Cloud-Only safe), batch count, and PDF flag.
pub fn parse_file_card_info(preview: &str) -> FileCardInfo {
    let trimmed = preview.trim();
    let (primary, extra_count) = if let Some((head, tail)) = trimmed.rsplit_once(" (+") {
        let n = tail
            .split_whitespace()
            .next()
            .and_then(|s| s.trim_end_matches(')').parse::<usize>().ok())
            .unwrap_or(0);
        (head.trim(), n)
    } else {
        (trimmed, 0)
    };
    let basename = primary
        .rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or(primary)
        .to_owned();
    let is_pdf = basename.to_ascii_lowercase().ends_with(".pdf");
    let (exists, cloud_only) = if primary.is_empty() || is_unc_network_path(primary) {
        (None, false)
    } else {
        let ex = Path::new(primary).exists();
        let cloud = ex && is_cloud_only_placeholder(primary);
        (Some(ex), cloud)
    };
    FileCardInfo {
        primary_path: primary.to_owned(),
        basename,
        exists,
        cloud_only,
        extra_count,
        is_pdf,
    }
}

/// Parsed URL breakdown for interactive per-parameter toggling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlQueryBreakdown {
    pub base: String,
    pub fragment: Option<String>,
    /// `(key, value, is_tracker)`
    pub params: Vec<(String, String, bool)>,
}

impl UrlQueryBreakdown {
    /// Rebuilds the URL excluding any parameter indices present in `disabled`.
    pub fn rebuild_without(&self, disabled: &[usize]) -> String {
        let mut out = self.base.clone();
        let active: Vec<String> = self
            .params
            .iter()
            .enumerate()
            .filter(|(idx, _)| !disabled.contains(idx))
            .map(|(_, (k, v, _))| {
                if v.is_empty() {
                    k.clone()
                } else {
                    format!("{k}={v}")
                }
            })
            .collect();
        if !active.is_empty() {
            out.push('?');
            out.push_str(&active.join("&"));
        }
        if let Some(ref frag) = self.fragment {
            out.push('#');
            out.push_str(frag);
        }
        out
    }
}

/// Parses an HTTP(S) URL with query parameters into a toggleable breakdown.
pub fn parse_url_query_params(raw: &str) -> Option<UrlQueryBreakdown> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        || trimmed.contains(char::is_whitespace)
    {
        return None;
    }
    let (without_frag, fragment) = match trimmed.split_once('#') {
        Some((l, r)) => (l, Some(r.to_owned())),
        None => (trimmed, None),
    };
    let (base, query) = without_frag.split_once('?')?;
    if query.is_empty() {
        return None;
    }
    let params: Vec<(String, String, bool)> = query
        .split('&')
        .filter(|seg| !seg.is_empty())
        .map(|seg| {
            let (k, v) = seg.split_once('=').unwrap_or((seg, ""));
            let tracker = clipvaz_core::smart_content::is_url_tracking_param(k);
            (k.to_owned(), v.to_owned(), tracker)
        })
        .collect();
    if params.is_empty() {
        return None;
    }
    Some(UrlQueryBreakdown {
        base: base.to_owned(),
        fragment,
        params,
    })
}

/// Extracts up to 5 visually distinct dominant `#RRGGBB` colors from a premultiplied BGRA image buffer.
/// Uses strided 5-bit quantized bucketing (< 0.5 ms on any preview thumbnail).
pub fn extract_dominant_palette(bgra_premul: &[u8], w: u32, h: u32) -> Vec<u32> {
    let pixel_count = (w as usize).saturating_mul(h as usize);
    if pixel_count == 0 || bgra_premul.len() < pixel_count * 4 {
        return Vec::new();
    }
    let step = (pixel_count / 1200).max(1);
    let mut buckets: std::collections::HashMap<u16, (u64, u64, u64, u64)> =
        std::collections::HashMap::new();
    let mut idx = 0usize;
    while idx < pixel_count {
        let off = idx * 4;
        let a = bgra_premul[off + 3];
        if a >= 180 {
            let b = bgra_premul[off] as u64;
            let g = bgra_premul[off + 1] as u64;
            let r = bgra_premul[off + 2] as u64;
            let key = (((r >> 3) as u16) << 10) | (((g >> 3) as u16) << 5) | ((b >> 3) as u16);
            let entry = buckets.entry(key).or_insert((0, 0, 0, 0));
            entry.0 += 1;
            entry.1 += r;
            entry.2 += g;
            entry.3 += b;
        }
        idx += step;
    }
    let mut ranked: Vec<(u64, u32)> = buckets
        .into_values()
        .map(|(cnt, rs, gs, bs)| {
            let r = (rs / cnt).min(255) as u32;
            let g = (gs / cnt).min(255) as u32;
            let b = (bs / cnt).min(255) as u32;
            (cnt, (r << 16) | (g << 8) | b)
        })
        .collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut palette = Vec::with_capacity(5);
    for (_, rgb) in ranked {
        let distinct = palette
            .iter()
            .all(|&existing| color_dist_sq(existing, rgb) >= 1800);
        if distinct {
            palette.push(rgb);
            if palette.len() >= 5 {
                break;
            }
        }
    }
    palette
}

fn color_dist_sq(a: u32, b: u32) -> i32 {
    let dr = ((a >> 16) & 0xFF) as i32 - ((b >> 16) & 0xFF) as i32;
    let dg = ((a >> 8) & 0xFF) as i32 - ((b >> 8) & 0xFF) as i32;
    let db = (a & 0xFF) as i32 - (b & 0xFF) as i32;
    dr * dr + dg * dg + db * db
}

/// Selectable color harmony scheme inside the Smart Color Inspector & main card preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HarmonyScheme {
    #[default]
    Complementary,
    Analogous,
    Triadic,
    SplitComp,
    Tetradic,
}

impl HarmonyScheme {
    pub const ALL: [Self; 5] = [
        Self::Complementary,
        Self::Analogous,
        Self::Triadic,
        Self::SplitComp,
        Self::Tetradic,
    ];

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Complementary => "Comp",
            Self::Analogous => "Analog",
            Self::Triadic => "Triad",
            Self::SplitComp => "Split",
            Self::Tetradic => "Tetrad",
        }
    }
}

/// Computes color harmony swatches for the requested `HarmonyScheme` (always includes base swatch or shifted peers).
pub fn compute_harmony_scheme(rgb: u32, scheme: HarmonyScheme) -> Vec<(&'static str, u32)> {
    let (h, s, l) = rgb_to_hsl(rgb);
    let shift = |deg: f64, dl: f64| {
        let nh = (h + deg).rem_euclid(360.0);
        let nl = (l + dl).clamp(0.08, 0.92);
        clipvaz_core::color::hsl_to_rgb_u32(nh, s, nl)
    };
    match scheme {
        HarmonyScheme::Complementary => vec![
            ("Base", rgb & 0x00FF_FFFF),
            ("Light", shift(0.0, 0.16)),
            ("Dark", shift(0.0, -0.16)),
            ("Comp", shift(180.0, 0.0)),
            ("Comp+", shift(180.0, 0.14)),
        ],
        HarmonyScheme::Analogous => vec![
            ("-60°", shift(-60.0, 0.0)),
            ("-30°", shift(-30.0, 0.0)),
            ("Base", rgb & 0x00FF_FFFF),
            ("+30°", shift(30.0, 0.0)),
            ("+60°", shift(60.0, 0.0)),
        ],
        HarmonyScheme::Triadic => vec![
            ("Base", rgb & 0x00FF_FFFF),
            ("+120°", shift(120.0, 0.0)),
            ("+240°", shift(240.0, 0.0)),
        ],
        HarmonyScheme::SplitComp => vec![
            ("Base", rgb & 0x00FF_FFFF),
            ("+150°", shift(150.0, 0.0)),
            ("+210°", shift(210.0, 0.0)),
        ],
        HarmonyScheme::Tetradic => vec![
            ("Base", rgb & 0x00FF_FFFF),
            ("+90°", shift(90.0, 0.0)),
            ("+180°", shift(180.0, 0.0)),
            ("+270°", shift(270.0, 0.0)),
        ],
    }
}

/// Computes 5 classic color harmonies (Complementary, Analogous ±30°, Triadic ±120°).
#[cfg(test)]
pub fn compute_color_harmonies(rgb: u32) -> [(&'static str, u32); 5] {
    let (h, s, l) = rgb_to_hsl(rgb);
    let shift = |deg: f64| {
        let nh = (h + deg).rem_euclid(360.0);
        clipvaz_core::color::hsl_to_rgb_u32(nh, s, l)
    };
    [
        ("Comp", shift(180.0)),
        ("Ana-", shift(-30.0)),
        ("Ana+", shift(30.0)),
        ("Tri1", shift(120.0)),
        ("Tri2", shift(240.0)),
    ]
}

use clipvaz_core::color::rgb_to_hsl_f64 as rgb_to_hsl;

#[cfg(test)]
use clipvaz_core::type_registry::{lookup_http_status, parse_ipv4_cidr};

/// Extracts `(+added, -removed, clean_new_text)` from a unified git diff/patch snippet.
pub fn extract_clean_new_from_diff(raw: &str) -> Option<(usize, usize, String)> {
    let has_hunk = raw
        .lines()
        .any(|l| l.starts_with("@@ ") && l.contains(" @@"));
    if !has_hunk {
        return None;
    }
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut clean_lines = Vec::new();
    for line in raw.lines() {
        if line.starts_with("diff --git")
            || line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("@@ ")
        {
            continue;
        }
        if let Some(rest) = line.strip_prefix('+') {
            added += 1;
            clean_lines.push(rest);
        } else if line.starts_with('-') {
            removed += 1;
        } else if let Some(rest) = line.strip_prefix(' ') {
            clean_lines.push(rest);
        } else {
            clean_lines.push(line);
        }
    }
    if added == 0 && removed == 0 {
        return None;
    }
    Some((added, removed, clean_lines.join("\n")))
}

/// Single line inside a bounded 2-text Multi-Select inline diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Same(String),
    Removed(String),
    Added(String),
}

/// Bounded LCS line diff (max 48 lines per side) for instant Multi-Select 2-text comparison.
pub fn compute_bounded_line_diff(a: &str, b: &str) -> Vec<DiffLine> {
    let la: Vec<&str> = a.lines().take(48).collect();
    let lb: Vec<&str> = b.lines().take(48).collect();
    let m = la.len();
    let n = lb.len();
    let mut dp = vec![vec![0u16; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if la[i] == lb[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < m && j < n {
        if la[i] == lb[j] {
            out.push(DiffLine::Same(la[i].to_owned()));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(DiffLine::Removed(la[i].to_owned()));
            i += 1;
        } else {
            out.push(DiffLine::Added(lb[j].to_owned()));
            j += 1;
        }
    }
    while i < m {
        out.push(DiffLine::Removed(la[i].to_owned()));
        i += 1;
    }
    while j < n {
        out.push(DiffLine::Added(lb[j].to_owned()));
        j += 1;
    }
    out
}

/// Lightweight pure-Rust SVG visual metadata, safety report & optimization summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvgCardInfo {
    pub dims_label: String,
    pub primitive_count: usize,
    pub colors: Vec<u32>,
    pub orig_bytes: usize,
    pub opt_bytes: usize,
    pub safe_to_render: bool,
    pub safety_note: Option<&'static str>,
}

pub fn parse_svg_card_info(raw: &str) -> Option<SvgCardInfo> {
    if !clipvaz_core::rich_table::is_valid_svg(raw) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let dims_label = extract_svg_attr(&lower, "viewbox")
        .and_then(|vb| {
            let nums: Vec<&str> = vb
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .collect();
            if nums.len() == 4 {
                Some(format!("{}×{}", nums[2], nums[3]))
            } else {
                None
            }
        })
        .unwrap_or_else(|| "SVG".to_owned());

    let mut primitive_count = 0usize;
    for tag in ["<path", "<circle", "<rect", "<line", "<polygon", "<ellipse"] {
        primitive_count += lower.matches(tag).count();
    }

    let mut colors = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i + 6 < bytes.len() && colors.len() < 4 {
        if bytes[i] == b'#' {
            let candidate = &raw[i..(i + 7).min(raw.len())];
            if let Some(rgb) = clipvaz_core::color::parse_hex_rgb(candidate)
                && !colors.contains(&rgb)
            {
                colors.push(rgb);
                i += 7;
                continue;
            }
        }
        i += 1;
    }

    let orig_bytes = raw.len();
    let opt_bytes = clipvaz_core::role_tools::optimize_svg(raw)
        .map(|s| s.len())
        .unwrap_or(orig_bytes);

    let safety = clipvaz_core::type_registry::sanitize_svg_for_preview(raw);
    Some(SvgCardInfo {
        dims_label,
        primitive_count,
        colors,
        orig_bytes,
        opt_bytes,
        safe_to_render: safety.safe_to_render,
        safety_note: safety.blocked_reasons.first().copied(),
    })
}

fn extract_svg_attr<'a>(lower_svg: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = lower_svg.find(&needle)? + needle.len();
    let rest = &lower_svg[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// Regex literal inspector (`/pattern/flags`) backed by ReDoS-safe `BoundedRegex`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexCardInfo {
    pub pattern: String,
    pub flags_summary: String,
    pub valid: bool,
}

pub fn parse_regex_card_info(raw: &str) -> Option<RegexCardInfo> {
    let trimmed = raw.trim();
    if trimmed.contains('\n')
        || trimmed.len() < 3
        || trimmed.len() > 160
        || !trimmed.starts_with('/')
    {
        return None;
    }
    let last_slash = trimmed.rfind('/')?;
    if last_slash == 0 {
        return None;
    }
    let pattern = &trimmed[1..last_slash];
    let flags = &trimmed[last_slash + 1..];
    if pattern.is_empty()
        || !flags
            .bytes()
            .all(|b| matches!(b, b'g' | b'i' | b'm' | b's' | b'u' | b'y'))
    {
        return None;
    }
    let has_meta = pattern.chars().any(|c| {
        matches!(
            c,
            '^' | '$' | '[' | ']' | '(' | ')' | '*' | '+' | '?' | '\\' | '|' | '{'
        )
    });
    if flags.is_empty() && !has_meta {
        return None;
    }
    let mut parts = Vec::new();
    if flags.contains('g') {
        parts.push("Global");
    }
    if flags.contains('i') {
        parts.push("IgnoreCase");
    }
    if flags.contains('m') {
        parts.push("Multiline");
    }
    if flags.contains('s') {
        parts.push("DotAll");
    }
    let flags_summary = if parts.is_empty() {
        "No flags".to_owned()
    } else {
        parts.join(" · ")
    };
    let valid = crate::popup_state::BoundedRegex::compile(pattern).is_ok();
    Some(RegexCardInfo {
        pattern: pattern.to_owned(),
        flags_summary,
        valid,
    })
}

/// Safely tests a sample string against a regex pattern using `BoundedRegex`.
pub fn test_regex_sample(pattern: &str, sample: &str) -> Result<bool, &'static str> {
    let re = crate::popup_state::BoundedRegex::compile(pattern).map_err(|_| "Invalid regex")?;
    Ok(re.is_match(sample))
}

/// CSS visual preview kind (smooth gradient or elevated box-shadow).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CssVisualKind {
    Gradient(u32, u32),
    BoxShadow(u32),
}

pub fn detect_css_visual_card(raw: &str) -> Option<CssVisualKind> {
    if let Some((a, b)) = clipvaz_core::context_tools::parse_css_gradient_stops(raw) {
        return Some(CssVisualKind::Gradient(a, b));
    }
    if let Some(col) = clipvaz_core::context_tools::detect_css_box_shadow(raw) {
        return Some(CssVisualKind::BoxShadow(col));
    }
    None
}

/// Linearly interpolates two `0xRRGGBB` colors by `t` in `[0.0, 1.0]`.
pub fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let r = (((a >> 16) & 0xFF) as f32 * (1.0 - t) + ((b >> 16) & 0xFF) as f32 * t).round() as u32;
    let g = (((a >> 8) & 0xFF) as f32 * (1.0 - t) + ((b >> 8) & 0xFF) as f32 * t).round() as u32;
    let bl = ((a & 0xFF) as f32 * (1.0 - t) + (b & 0xFF) as f32 * t).round() as u32;
    ((r.min(255)) << 16) | ((g.min(255)) << 8) | bl.min(255)
}

/// Interactive click targets registered while painting Smart Cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewCardAction {
    CopyValue {
        key: String,
        value: String,
    },
    SelectTableFmt(TableConvertFmt),
    CopyTableConverted(TableConvertFmt),
    ToggleTableTranspose,
    CycleTableSort,
    SensitiveRevealToggle(u64),
    SensitiveCopyMasked(u64),
    FileCopyPath(String),
    FileOpenFolder(String),
    FileVerifyHash(u64),
    StartConvert {
        kind: clipvaz_protocol::WireConvertKind,
        path: String,
    },
    OpenConvertPrompt {
        mode: crate::view_router::ConvertPromptMode,
        path: String,
    },
    BatchConvert {
        kind: clipvaz_protocol::WireConvertKind,
    },
    CancelConvert,
    SaveConvertNext,
    InstallFfmpegAddon,
    CancelFfmpegAddon,
    UrlToggleParam(usize),
    UrlCopyRebuilt,
    UrlShowQr(u64),
    ImageWebP(u64),
    ImageAutoTrim(u64),
    CurlAction {
        op: &'static str,
    },
    BatchMergePaste,
    BatchStitchImages {
        vertical: bool,
    },
    OpenAdhocPlaceholders,
    SvgOptimize,
    SvgDataUri,
    RegexPromptTest,
    DataUriSaveImage(u64),
    FileLoadCloudPreview(u64),
    UndoPreviewTransform,
    CopyPreviewText,
    PastePreviewText,
    CycleUnitRootPx,
    CycleUnitDpi,
    OpenOverflow(Vec<(String, PreviewCardAction)>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_stats_counts_and_token_estimate() {
        let s = TextStats::compute("Hello world\nSecond line");
        assert_eq!(s.chars, 23);
        assert_eq!(s.words, 4);
        assert_eq!(s.lines, 2);
        assert_eq!(s.est_tokens, 6);
        assert!(s.format_footer().contains("23 chars"));
        assert!(s.format_footer().contains("2 lines"));

        let empty = TextStats::compute("");
        assert_eq!(empty.lines, 0);
        assert_eq!(empty.est_tokens, 0);
    }

    #[test]
    fn resolve_value_cards_for_finance_aspect_timestamp_and_phone() {
        let uctx = clipvaz_core::unit_engine::UnitContext::default();
        let fin = resolve_value_cards("1500000", FinanceRegion::Id, uctx);
        assert!(fin.iter().any(|c| c.key == "fin_raw"));
        assert!(fin.iter().any(|c| c.key == "fin_add_tax"));
        assert!(fin.iter().any(|c| c.key == "fin_split_tax"));
        assert!(fin.iter().any(|c| c.key == "fin_words"));
        assert!(fin.len() <= 6);

        let ar = resolve_value_cards("1920x1080", FinanceRegion::Id, uctx);
        assert_eq!(ar[0].display, "16:9");
        assert_eq!(ar[1].display, "960x540");

        let ts = resolve_value_cards("2026-12-27T06:00:00Z", FinanceRegion::Id, uctx);
        assert!(ts.iter().any(|c| c.key == "ts_unix_s"));

        let wa = resolve_value_cards("0812-3456-7890", FinanceRegion::Id, uctx);
        assert!(
            wa.iter()
                .any(|c| c.key == "phone_wa" && c.copy_value.contains("62812"))
        );

        assert!(is_css_unit_text("32px"));
        assert!(!is_css_unit_text("36.5c"));
        let css16 = resolve_value_cards("32px", FinanceRegion::Id, uctx);
        assert!(css16.iter().any(|c| c.display == "2rem"));
        let css32 = resolve_value_cards(
            "32px",
            FinanceRegion::Id,
            clipvaz_core::unit_engine::UnitContext {
                root_px: 32.0,
                ..uctx
            },
        );
        assert!(css32.iter().any(|c| c.display == "1rem"));
    }

    #[test]
    fn convert_table_snippet_all_5_formats() {
        let tsv = "name\tprice\nCoffee\t25000\nTea\t15000";
        for &fmt in TableConvertFmt::ALL {
            let out = fmt.convert_text(tsv).expect("valid TSV should convert");
            assert!(!out.is_empty());
            let lines = preview_snippet_lines(&out, 3);
            assert!(!lines.is_empty() && lines.len() <= 3);
        }
    }

    #[test]
    fn file_card_info_detects_pdf_batch_and_unc_guard() {
        let pdf = parse_file_card_info(r"C:\docs\invoice.pdf");
        assert!(pdf.is_pdf);
        assert!(!pdf.is_batch());
        assert_eq!(pdf.basename, "invoice.pdf");

        let batch = parse_file_card_info(r"C:\docs\a.png (+3 more)");
        assert!(batch.is_batch());
        assert_eq!(batch.extra_count, 3);

        let unc = parse_file_card_info(r"\\fileserver\share\secret.pdf");
        assert_eq!(unc.exists, None);
    }

    #[test]
    fn url_query_params_toggle_and_rebuild_cleanly() {
        let url = "https://shop.example.com/item?id=42&utm_source=ig&fbclid=xyz#top";
        let bd = parse_url_query_params(url).expect("should parse query params");
        assert_eq!(bd.params.len(), 3);
        assert!(!bd.params[0].2);
        assert!(bd.params[1].2);
        assert!(bd.params[2].2);
        assert_eq!(
            bd.rebuild_without(&[1, 2]),
            "https://shop.example.com/item?id=42#top"
        );
        assert_eq!(
            bd.rebuild_without(&[0, 1, 2]),
            "https://shop.example.com/item#top"
        );
    }

    #[test]
    fn dominant_palette_and_color_harmonies_work() {
        // 4x2 BGRA image: half emerald (#10B981), half crimson (#DC2626).
        let mut buf = Vec::new();
        for _ in 0..4 {
            buf.extend_from_slice(&[0x81, 0xB9, 0x10, 0xFF]);
        }
        for _ in 0..4 {
            buf.extend_from_slice(&[0x26, 0x26, 0xDC, 0xFF]);
        }
        let pal = extract_dominant_palette(&buf, 4, 2);
        assert_eq!(pal.len(), 2);

        let harm = compute_color_harmonies(0x10B981);
        assert_eq!(harm.len(), 5);
        assert_eq!(harm[0].0, "Comp");

        for scheme in HarmonyScheme::ALL {
            let sw = compute_harmony_scheme(0x10B981, scheme);
            assert!(
                sw.len() >= 3,
                "scheme {scheme:?} should yield >= 3 swatches"
            );
            for &(_, rgb) in &sw {
                assert!(rgb <= 0x00FF_FFFF);
            }
        }
        assert_eq!(
            compute_harmony_scheme(0x10B981, HarmonyScheme::Triadic).len(),
            3
        );
        assert_eq!(
            compute_harmony_scheme(0x10B981, HarmonyScheme::Tetradic).len(),
            4
        );
    }

    #[test]
    fn cidr_http_status_git_diff_and_line_diff_work() {
        let cidr = parse_ipv4_cidr("192.168.1.0/24").expect("valid CIDR");
        assert_eq!(cidr.network, "192.168.1.0/24");
        assert_eq!(cidr.broadcast, "192.168.1.255");
        assert_eq!(cidr.usable_hosts, 254);

        let st = lookup_http_status("502").expect("502 known");
        assert_eq!(st.name, "Bad Gateway");
        assert!(lookup_http_status("999").is_none());

        let patch = "@@ -1,2 +1,2 @@\n-old line\n+new line\n same\n";
        let (add, rem, clean) = extract_clean_new_from_diff(patch).expect("valid diff");
        assert_eq!((add, rem), (1, 1));
        assert_eq!(clean, "new line\nsame");

        let diff = compute_bounded_line_diff("a\nb\nc", "a\nx\nc");
        assert!(diff.contains(&DiffLine::Removed("b".to_owned())));
        assert!(diff.contains(&DiffLine::Added("x".to_owned())));
    }

    #[test]
    fn wave3_svg_regex_and_css_visual_resolvers_work() {
        let svg = r##"<svg viewBox="0 0 24 24"><path fill="#10B981" d="M0 0h24v24H0z"/><circle cx="12" cy="12" r="5" stroke="#3B82F6"/></svg>"##;
        let info = parse_svg_card_info(svg).expect("valid SVG");
        assert_eq!(info.dims_label, "24×24");
        assert_eq!(info.primitive_count, 2);
        assert_eq!(info.colors, vec![0x10B981, 0x3B82F6]);

        let rx = parse_regex_card_info(r"/^[a-z0-9]+@example\.com$/i").expect("valid regex");
        assert!(rx.valid);
        assert!(rx.flags_summary.contains("IgnoreCase"));
        assert_eq!(
            test_regex_sample(&rx.pattern, "user1@example.com"),
            Ok(true)
        );
        assert_eq!(test_regex_sample(&rx.pattern, "nope"), Ok(false));
        assert!(parse_regex_card_info("/usr/local/bin").is_none());

        assert!(matches!(
            detect_css_visual_card("linear-gradient(90deg, #10B981, #3B82F6)"),
            Some(CssVisualKind::Gradient(_, _))
        ));
        assert_eq!(lerp_rgb(0x000000, 0xFFFFFF, 0.5), 0x808080);
    }
}
