//! Pure local template parsing, escaping, and bounded placeholder rendering (P4-03 / FR-21).
//!
//! No I/O, no clock access, no clipboard access, no global hooks.

pub const MAX_TEMPLATE_TITLE_BYTES: usize = 120;
pub const MAX_TEMPLATE_SHORTCUT_BYTES: usize = 48;
pub const MAX_TEMPLATE_CATEGORY_BYTES: usize = 48;
pub const MAX_TEMPLATE_TAGS_BYTES: usize = 160;
pub const MAX_TEMPLATE_BODY_BYTES: usize = 64 * 1024;
pub const MAX_PLACEHOLDER_TOKENS: usize = 32;
pub const MAX_FIELD_VALUE_BYTES: usize = 4096;
pub const MAX_RENDERED_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateError {
    BodyTooLarge,
    MalformedPlaceholder,
    InvalidPlaceholderName,
    TooManyPlaceholders,
    MissingClipSnapshot,
    MissingVariable(String),
    ValueTooLarge,
    OutputTooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateToken {
    Literal(String),
    Date,
    Time,
    DateTime,
    Day,
    Iso,
    Unix,
    Uuid,
    Clip,
    User,
    Var(String),
    VarDefault { name: String, default: String },
    Choice { name: String, options: Vec<String> },
    MultiChoice { name: String, options: Vec<String> },
}

/// Interactive prompt metadata extracted from a parsed template body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateFieldSpec {
    pub name: String,
    pub default: Option<String>,
    pub options: Vec<String>,
    /// `true` when defined with `{{name+a+b+c}}` (multi-select, joined with `", "`).
    pub multi: bool,
}

/// Maximum selectable options allowed inside `{{field|A|B|...}}`.
pub const MAX_CHOICE_OPTIONS: usize = 12;
/// Maximum UTF-8 bytes allowed per choice option or default value.
pub const MAX_FIELD_OPTION_BYTES: usize = 64;

/// Metadata for a built-in or suggested template variable (Single Source of Truth for `@` / `{{` mentions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplateVarSpec {
    pub name: &'static str,
    pub token: &'static str,
    pub icon: &'static str,
    pub description: &'static str,
    pub is_builtin: bool,
}

/// Complete registry of built-in dynamic variables and popular interactive prompt variables.
pub const TEMPLATE_VARIABLES: &[TemplateVarSpec] = &[
    TemplateVarSpec {
        name: "date",
        token: "{{date}}",
        icon: "\u{E787}",
        description: "Today's date (YYYY-MM-DD)",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "time",
        token: "{{time}}",
        icon: "\u{E823}",
        description: "Current local time (HH:MM)",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "datetime",
        token: "{{datetime}}",
        icon: "\u{E787}",
        description: "Local date & time (YYYY-MM-DD HH:MM)",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "day",
        token: "{{day}}",
        icon: "\u{E787}",
        description: "Day of week (Monday..Sunday)",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "iso",
        token: "{{iso}}",
        icon: "\u{E823}",
        description: "ISO 8601 UTC timestamp",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "unix",
        token: "{{unix}}",
        icon: "\u{E823}",
        description: "Unix epoch seconds",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "uuid",
        token: "{{uuid}}",
        icon: "\u{E8B1}",
        description: "Fresh random UUID v4",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "clip",
        token: "{{clip}}",
        icon: "\u{E77F}",
        description: "Latest clipboard text",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "user",
        token: "{{user}}",
        icon: "\u{E77B}",
        description: "Current Windows username",
        is_builtin: true,
    },
    TemplateVarSpec {
        name: "name",
        token: "{{name}}",
        icon: "\u{E77B}",
        description: "Prompt: person or recipient name",
        is_builtin: false,
    },
    TemplateVarSpec {
        name: "email",
        token: "{{email}}",
        icon: "\u{E715}",
        description: "Prompt: email address",
        is_builtin: false,
    },
    TemplateVarSpec {
        name: "company",
        token: "{{company}}",
        icon: "\u{E731}",
        description: "Prompt: company or team",
        is_builtin: false,
    },
    TemplateVarSpec {
        name: "subject",
        token: "{{subject}}",
        icon: "\u{E8A5}",
        description: "Prompt: topic or subject line",
        is_builtin: false,
    },
    TemplateVarSpec {
        name: "note",
        token: "{{note}}",
        icon: "\u{E70B}",
        description: "Prompt: custom note or comment",
        is_builtin: false,
    },
];

/// Concrete mention suggestion item for `@` / `{{` autocomplete inside the template Body editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionItem {
    pub name: String,
    pub token: String,
    pub icon: &'static str,
    pub description: String,
    pub is_builtin: bool,
}

/// Active `@...` or `{{...` mention state at the current UTF-16 caret offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionMatch {
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub items: Vec<MentionItem>,
}

/// Resolves `@...` or `{{...` mention autocomplete at `caret_utf16` inside `body` (CRLF-normalized).
pub fn resolve_template_mentions(body: &str, caret_utf16: usize) -> Option<MentionMatch> {
    // Convert UTF-16 offset to byte index in `body` (counting `\n` as 2 UTF-16 units if CRLF in Win32 EDIT).
    let mut u16_pos = 0usize;
    let mut byte_pos = 0usize;
    for (idx, ch) in body.char_indices() {
        if u16_pos >= caret_utf16 {
            byte_pos = idx;
            break;
        }
        u16_pos += ch.len_utf16();
        byte_pos = idx + ch.len_utf16().min(ch.len_utf8());
    }
    if u16_pos < caret_utf16 {
        byte_pos = body.len();
    }
    let before = &body[..byte_pos];

    // Find nearest `@` or `{{` in the current trailing token (no whitespace or closing `}`).
    let mut trigger_byte: Option<usize> = None;
    let mut trigger_len = 0usize;
    for (idx, ch) in before.char_indices().rev() {
        if ch.is_whitespace() || ch == '}' {
            break;
        }
        if ch == '@' {
            let prev_alnum = idx > 0
                && before[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(|p| p.is_ascii_alphanumeric());
            if !prev_alnum {
                trigger_byte = Some(idx);
                trigger_len = 1;
            }
            break;
        }
        if ch == '{' && idx > 0 && before.as_bytes().get(idx - 1) == Some(&b'{') {
            trigger_byte = Some(idx - 1);
            trigger_len = 2;
            break;
        }
    }
    let start_byte = trigger_byte?;
    let needle = before[start_byte + trigger_len..].to_ascii_lowercase();
    let start_utf16: usize = body[..start_byte].chars().map(char::len_utf16).sum();
    let end_utf16: usize = before.chars().map(char::len_utf16).sum();

    let mut items: Vec<MentionItem> = Vec::new();
    for spec in TEMPLATE_VARIABLES {
        if needle.is_empty()
            || spec.name.starts_with(&needle)
            || spec.name.contains(&needle)
            || spec.description.to_ascii_lowercase().contains(&needle)
        {
            items.push(MentionItem {
                name: spec.name.to_owned(),
                token: spec.token.to_owned(),
                icon: spec.icon,
                description: spec.description.to_owned(),
                is_builtin: spec.is_builtin,
            });
        }
    }
    // Also surface any custom variables already written in the template body.
    if let Ok(parsed) = parse_template(body) {
        for v in parsed.variables {
            if !items.iter().any(|i| i.name == v) && (needle.is_empty() || v.contains(&needle)) {
                items.push(MentionItem {
                    token: format!("{{{{{v}}}}}"),
                    name: v,
                    icon: "\u{E8EC}",
                    description: "Custom variable in this template".to_owned(),
                    is_builtin: false,
                });
            }
        }
    }
    // Offer explicit custom-variable creation options when `needle` is a valid identifier
    // that doesn't exactly match an existing built-in or template variable.
    let is_new_var = !needle.is_empty()
        && is_valid_var_name(&needle)
        && !items.iter().any(|i| i.name.eq_ignore_ascii_case(&needle));
    if is_new_var {
        items.push(MentionItem {
            name: needle.clone(),
            token: format!("{{{{{needle}}}}}"),
            icon: "\u{E710}",
            description: format!("Add variable \"{needle}\" (single input)"),
            is_builtin: false,
        });
        items.push(MentionItem {
            name: format!("{needle}|choice"),
            token: format!("{{{{{needle}|Option A|Option B}}}}"),
            icon: "\u{E762}",
            description: format!("Add \"{needle}\" as single choice (a|b|c)"),
            is_builtin: false,
        });
        items.push(MentionItem {
            name: format!("{needle}+multi"),
            token: format!("{{{{{needle}+Item A+Item B}}}}"),
            icon: "\u{E73A}",
            description: format!("Add \"{needle}\" as multi-select (a+b+c)"),
            is_builtin: false,
        });
    }
    if items.is_empty() {
        return None;
    }
    items.truncate(8);
    Some(MentionMatch {
        start_utf16,
        end_utf16,
        items,
    })
}

/// Runtime values supplied by the daemon when rendering built-in template tokens.
#[derive(Debug, Clone, Default)]
pub struct TemplateRenderContext<'a> {
    pub date_str: &'a str,
    pub time_str: &'a str,
    pub day_str: &'a str,
    pub iso_str: &'a str,
    pub unix_str: &'a str,
    pub uuid_str: &'a str,
    pub user_str: &'a str,
    pub clip_snapshot: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTemplate {
    pub tokens: Vec<TemplateToken>,
    /// Distinct interactive variable names in first-appearance order.
    pub variables: Vec<String>,
    pub uses_clip: bool,
    pub uses_date: bool,
    pub uses_time: bool,
}

/// Escapes literal `\`, `{`, and `}` so converted clips containing `{{...}}`
/// reproduce verbatim without reading the clipboard or prompting for fields.
pub fn escape_template_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '{' | '}' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn is_valid_var_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Parses a bounded template body once, rejecting malformed, nested, or invalid placeholders.
pub fn parse_template(body: &str) -> Result<ParsedTemplate, TemplateError> {
    if body.len() > MAX_TEMPLATE_BODY_BYTES {
        return Err(TemplateError::BodyTooLarge);
    }

    let mut tokens: Vec<TemplateToken> = Vec::new();
    let mut variables: Vec<String> = Vec::new();
    let mut uses_clip = false;
    let mut uses_date = false;
    let mut uses_time = false;
    let mut placeholder_count = 0usize;

    let mut lit = String::new();
    let mut chars = body.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('\\' | '{' | '}') => {
                    lit.push(chars.next().unwrap_or(ch));
                }
                _ => lit.push('\\'),
            }
            continue;
        }

        if ch == '{' && chars.peek() == Some(&'{') {
            chars.next(); // consume second '{'
            if !lit.is_empty() {
                tokens.push(TemplateToken::Literal(std::mem::take(&mut lit)));
            }

            let mut name = String::new();
            let mut closed = false;
            while let Some(inner) = chars.next() {
                if inner == '{' {
                    return Err(TemplateError::MalformedPlaceholder);
                }
                if inner == '}' {
                    if chars.peek() == Some(&'}') {
                        chars.next();
                        closed = true;
                        break;
                    }
                    return Err(TemplateError::MalformedPlaceholder);
                }
                name.push(inner);
            }
            if !closed {
                return Err(TemplateError::MalformedPlaceholder);
            }

            placeholder_count += 1;
            if placeholder_count > MAX_PLACEHOLDER_TOKENS {
                return Err(TemplateError::TooManyPlaceholders);
            }

            match name.as_str() {
                "date" => {
                    uses_date = true;
                    tokens.push(TemplateToken::Date);
                }
                "time" => {
                    uses_time = true;
                    tokens.push(TemplateToken::Time);
                }
                "datetime" => {
                    uses_date = true;
                    uses_time = true;
                    tokens.push(TemplateToken::DateTime);
                }
                "day" => {
                    uses_date = true;
                    tokens.push(TemplateToken::Day);
                }
                "iso" => {
                    uses_date = true;
                    uses_time = true;
                    tokens.push(TemplateToken::Iso);
                }
                "unix" => {
                    uses_time = true;
                    tokens.push(TemplateToken::Unix);
                }
                "uuid" => {
                    tokens.push(TemplateToken::Uuid);
                }
                "clip" => {
                    uses_clip = true;
                    tokens.push(TemplateToken::Clip);
                }
                "user" => {
                    tokens.push(TemplateToken::User);
                }
                _ => {
                    if let Some((var_name, opts_raw)) = name.split_once('|') {
                        if !is_valid_var_name(var_name) {
                            return Err(TemplateError::InvalidPlaceholderName);
                        }
                        let mut options = Vec::new();
                        for part in opts_raw.split('|') {
                            let opt = part.trim();
                            if opt.is_empty()
                                || opt.len() > MAX_FIELD_OPTION_BYTES
                                || opt.contains(['\0', '\r', '\n'])
                                || options.iter().any(|o: &String| o == opt)
                            {
                                return Err(TemplateError::MalformedPlaceholder);
                            }
                            options.push(opt.to_owned());
                            if options.len() > MAX_CHOICE_OPTIONS {
                                return Err(TemplateError::MalformedPlaceholder);
                            }
                        }
                        if options.len() < 2 {
                            return Err(TemplateError::MalformedPlaceholder);
                        }
                        if !variables.iter().any(|v| v == var_name) {
                            variables.push(var_name.to_owned());
                        }
                        tokens.push(TemplateToken::Choice {
                            name: var_name.to_owned(),
                            options,
                        });
                    } else if let Some((var_name, opts_raw)) = name.split_once('+') {
                        if !is_valid_var_name(var_name) {
                            return Err(TemplateError::InvalidPlaceholderName);
                        }
                        let mut options = Vec::new();
                        for part in opts_raw.split('+') {
                            let opt = part.trim();
                            if opt.is_empty()
                                || opt.len() > MAX_FIELD_OPTION_BYTES
                                || opt.contains(['\0', '\r', '\n'])
                                || options.iter().any(|o: &String| o == opt)
                            {
                                return Err(TemplateError::MalformedPlaceholder);
                            }
                            options.push(opt.to_owned());
                            if options.len() > MAX_CHOICE_OPTIONS {
                                return Err(TemplateError::MalformedPlaceholder);
                            }
                        }
                        if options.len() < 2 {
                            return Err(TemplateError::MalformedPlaceholder);
                        }
                        if !variables.iter().any(|v| v == var_name) {
                            variables.push(var_name.to_owned());
                        }
                        tokens.push(TemplateToken::MultiChoice {
                            name: var_name.to_owned(),
                            options,
                        });
                    } else if let Some((var_name, def_raw)) = name.split_once('=') {
                        if !is_valid_var_name(var_name) {
                            return Err(TemplateError::InvalidPlaceholderName);
                        }
                        let def = def_raw.trim();
                        if def.len() > MAX_FIELD_OPTION_BYTES || def.contains(['\0', '\r', '\n']) {
                            return Err(TemplateError::MalformedPlaceholder);
                        }
                        if !variables.iter().any(|v| v == var_name) {
                            variables.push(var_name.to_owned());
                        }
                        tokens.push(TemplateToken::VarDefault {
                            name: var_name.to_owned(),
                            default: def.to_owned(),
                        });
                    } else {
                        if !is_valid_var_name(&name) {
                            return Err(TemplateError::InvalidPlaceholderName);
                        }
                        if !variables.iter().any(|v| v == &name) {
                            variables.push(name.clone());
                        }
                        tokens.push(TemplateToken::Var(name));
                    }
                }
            }
            continue;
        }

        lit.push(ch);
    }

    if !lit.is_empty() {
        tokens.push(TemplateToken::Literal(lit));
    }

    Ok(ParsedTemplate {
        tokens,
        variables,
        uses_clip,
        uses_date,
        uses_time,
    })
}

impl ParsedTemplate {
    /// Extracts ordered interactive field specifications (preserving first-seen choices/defaults).
    pub fn field_specs(&self) -> Vec<TemplateFieldSpec> {
        let mut out: Vec<TemplateFieldSpec> = Vec::new();
        for tok in &self.tokens {
            match tok {
                TemplateToken::Var(name) => {
                    if !out.iter().any(|f| &f.name == name) {
                        out.push(TemplateFieldSpec {
                            name: name.clone(),
                            default: None,
                            options: Vec::new(),
                            multi: false,
                        });
                    }
                }
                TemplateToken::VarDefault { name, default } => {
                    if let Some(existing) = out.iter_mut().find(|f| &f.name == name) {
                        if existing.default.is_none() && !default.is_empty() {
                            existing.default = Some(default.clone());
                        }
                    } else {
                        out.push(TemplateFieldSpec {
                            name: name.clone(),
                            default: (!default.is_empty()).then(|| default.clone()),
                            options: Vec::new(),
                            multi: false,
                        });
                    }
                }
                TemplateToken::Choice { name, options } => {
                    if let Some(existing) = out.iter_mut().find(|f| &f.name == name) {
                        if existing.options.is_empty() {
                            existing.options = options.clone();
                        }
                    } else {
                        out.push(TemplateFieldSpec {
                            name: name.clone(),
                            default: options.first().cloned(),
                            options: options.clone(),
                            multi: false,
                        });
                    }
                }
                TemplateToken::MultiChoice { name, options } => {
                    if let Some(existing) = out.iter_mut().find(|f| &f.name == name) {
                        if existing.options.is_empty() {
                            existing.options = options.clone();
                            existing.multi = true;
                        }
                    } else {
                        out.push(TemplateFieldSpec {
                            name: name.clone(),
                            default: options.first().cloned(),
                            options: options.clone(),
                            multi: true,
                        });
                    }
                }
                _ => {}
            }
        }
        out
    }
}

fn push_bounded(out: &mut String, part: &str) -> Result<(), TemplateError> {
    if out.len().saturating_add(part.len()) > MAX_RENDERED_BYTES {
        return Err(TemplateError::OutputTooLarge);
    }
    out.push_str(part);
    Ok(())
}

/// Renders a parsed template using the full `TemplateRenderContext` (all built-in variables + prompts).
pub fn render_template_with_ctx(
    parsed: &ParsedTemplate,
    ctx: &TemplateRenderContext<'_>,
    values: &[(String, String)],
) -> Result<String, TemplateError> {
    let mut out = String::new();
    for token in &parsed.tokens {
        match token {
            TemplateToken::Literal(s) => push_bounded(&mut out, s)?,
            TemplateToken::Date => push_bounded(&mut out, ctx.date_str)?,
            TemplateToken::Time => push_bounded(&mut out, ctx.time_str)?,
            TemplateToken::DateTime => {
                push_bounded(&mut out, ctx.date_str)?;
                push_bounded(&mut out, " ")?;
                push_bounded(&mut out, ctx.time_str)?;
            }
            TemplateToken::Day => push_bounded(&mut out, ctx.day_str)?,
            TemplateToken::Iso => push_bounded(&mut out, ctx.iso_str)?,
            TemplateToken::Unix => push_bounded(&mut out, ctx.unix_str)?,
            TemplateToken::Uuid => push_bounded(&mut out, ctx.uuid_str)?,
            TemplateToken::User => push_bounded(&mut out, ctx.user_str)?,
            TemplateToken::Clip => {
                let clip = ctx
                    .clip_snapshot
                    .ok_or(TemplateError::MissingClipSnapshot)?;
                push_bounded(&mut out, clip)?;
            }
            TemplateToken::Var(name) => {
                let val = values
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| TemplateError::MissingVariable(name.clone()))?;
                if val.len() > MAX_FIELD_VALUE_BYTES {
                    return Err(TemplateError::ValueTooLarge);
                }
                push_bounded(&mut out, val)?;
            }
            TemplateToken::VarDefault { name, default } => {
                let val = values
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or(default.as_str());
                if val.is_empty() {
                    return Err(TemplateError::MissingVariable(name.clone()));
                }
                if val.len() > MAX_FIELD_VALUE_BYTES {
                    return Err(TemplateError::ValueTooLarge);
                }
                push_bounded(&mut out, val)?;
            }
            TemplateToken::Choice { name, options }
            | TemplateToken::MultiChoice { name, options } => {
                let val = values
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .or_else(|| options.first().map(String::as_str))
                    .ok_or_else(|| TemplateError::MissingVariable(name.clone()))?;
                push_bounded(&mut out, val)?;
            }
        }
    }
    Ok(out)
}

/// Renders a parsed template in a single pass with literal substitution (no second parsing pass).
pub fn render_template(
    parsed: &ParsedTemplate,
    date_str: &str,
    time_str: &str,
    clip_snapshot: Option<&str>,
    values: &[(String, String)],
) -> Result<String, TemplateError> {
    render_template_with_ctx(
        parsed,
        &TemplateRenderContext {
            date_str,
            time_str,
            day_str: "Sunday",
            iso_str: "",
            unix_str: "0",
            uuid_str: "",
            user_str: "",
            clip_snapshot,
        },
        values,
    )
}

/// Maximum `VK_LEFT` caret steps allowed for Espanso-style `{cursor}` / `$|$` hints.
pub const MAX_CURSOR_LEFT_STEPS: u32 = 256;
/// Maximum number of target app basenames scoped to a single template.
pub const MAX_TEMPLATE_TARGET_APPS: usize = 16;

/// Extracts the first Espanso-style cursor hint (`{cursor}` or `$|$`) from rendered template text.
/// Returns `(clean_text, Some(left_steps))` when a cursor hint is present and the trailing text
/// is single-line and within `MAX_CURSOR_LEFT_STEPS`; strips any extra cursor markers cleanly.
pub fn extract_cursor_hint(rendered: &str) -> (String, Option<u32>) {
    let pos_brace = rendered.find("{cursor}").map(|p| (p, "{cursor}".len()));
    let pos_espanso = rendered.find("$|$").map(|p| (p, "$|$".len()));
    let first = match (pos_brace, pos_espanso) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let Some((pos, len)) = first else {
        return (rendered.to_owned(), None);
    };

    let prefix = &rendered[..pos];
    let suffix_raw = &rendered[pos + len..];
    let suffix = suffix_raw.replace("{cursor}", "").replace("$|$", "");
    let clean = format!("{prefix}{suffix}");

    if suffix.is_empty() || suffix.contains(['\r', '\n']) {
        return (clean, None);
    }
    let steps = suffix.chars().count();
    if steps == 0 || steps > MAX_CURSOR_LEFT_STEPS as usize {
        return (clean, None);
    }
    (clean, Some(steps as u32))
}

/// Normalizes and bounds optional app-scoped target executable names (e.g. `["Code.exe"]` -> `["code.exe"]`).
pub fn normalize_target_apps(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let norm = item.trim().to_ascii_lowercase();
        if norm.is_empty()
            || norm.len() > 64
            || norm.contains(['\\', '/', '\0', '\r', '\n', ','])
            || out.contains(&norm)
        {
            continue;
        }
        out.push(norm);
        if out.len() >= MAX_TEMPLATE_TARGET_APPS {
            break;
        }
    }
    out.sort();
    out
}

/// Returns `true` when an app-scoped template matches the currently active foreground app.
pub fn template_matches_target_app(target_apps: &[String], active_app: Option<&str>) -> bool {
    if target_apps.is_empty() {
        return false;
    }
    let Some(app) = active_app else {
        return false;
    };
    let app_lower = app.trim().to_ascii_lowercase();
    target_apps.iter().any(|t| t == &app_lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_builtin_and_deduplicated_interactive_placeholders() {
        let parsed = parse_template(
            "Halo {{nama}}, tiket {{nama}} pada {{date}} {{time}} — {{clip}} ({{ticket_id}})",
        )
        .expect("valid template");
        assert!(parsed.uses_date);
        assert!(parsed.uses_time);
        assert!(parsed.uses_clip);
        assert_eq!(parsed.variables, vec!["nama", "ticket_id"]);

        let rendered = render_template(
            &parsed,
            "2026-12-27",
            "07:15",
            Some("Order #99"),
            &[
                ("nama".to_owned(), "Budi".to_owned()),
                ("ticket_id".to_owned(), "CS-42".to_owned()),
            ],
        )
        .expect("render");
        assert_eq!(
            rendered,
            "Halo Budi, tiket Budi pada 2026-12-27 07:15 — Order #99 (CS-42)"
        );

        // Extended built-in variants (`datetime`, `day`, `iso`, `unix`, `uuid`, `user`) + mention resolver.
        let ext = parse_template("{{day}} {{datetime}} {{iso}} {{unix}} {{uuid}} @{{user}}")
            .expect("extended builtins");
        assert!(ext.variables.is_empty());
        let out_ext = render_template_with_ctx(
            &ext,
            &TemplateRenderContext {
                date_str: "2026-12-27",
                time_str: "12:30",
                day_str: "Sunday",
                iso_str: "2026-12-27T05:30:00Z",
                unix_str: "1798349400",
                uuid_str: "123e4567-e89b-42d3-a456-426614174000",
                user_str: "demo",
                clip_snapshot: None,
            },
            &[],
        )
        .expect("render extended");
        assert_eq!(
            out_ext,
            "Sunday 2026-12-27 12:30 2026-12-27T05:30:00Z 1798349400 123e4567-e89b-42d3-a456-426614174000 @demo"
        );

        // `@` and `{{` mention detection inside Body
        let m1 = resolve_template_mentions("Halo @da", 8).expect("@da mention");
        assert_eq!((m1.start_utf16, m1.end_utf16), (5, 8));
        assert!(m1.items.iter().any(|i| i.token == "{{date}}"));
        assert!(m1.items.iter().any(|i| i.token == "{{datetime}}"));
        assert!(m1.items.iter().any(|i| i.token == "{{day}}"));

        let m2 = resolve_template_mentions("ID={{uu", 7).expect("{{uu mention");
        assert_eq!((m2.start_utf16, m2.end_utf16), (3, 7));
        assert_eq!(m2.items[0].token, "{{uuid}}");
    }

    #[test]
    fn escaped_literal_clip_roundtrips_without_clip_or_var_lookup() {
        let raw = r"Path C:\Users\demo & literal {{clip}} and {{nama}}";
        let escaped = escape_template_literal(raw);
        let parsed = parse_template(&escaped).expect("parse escaped");
        assert!(!parsed.uses_clip);
        assert!(parsed.variables.is_empty());
        let rendered = render_template(&parsed, "2026-12-27", "07:15", None, &[]).expect("render");
        assert_eq!(rendered, raw);
    }

    #[test]
    fn repeated_var_containing_token_syntax_stays_literal() {
        let parsed = parse_template("A={{x}}, B={{x}}").expect("parse");
        assert!(!parsed.uses_clip);
        let rendered = render_template(
            &parsed,
            "2026-12-27",
            "07:15",
            None,
            &[("x".to_owned(), "{{clip}}".to_owned())],
        )
        .expect("render");
        assert_eq!(rendered, "A={{clip}}, B={{clip}}");
    }

    #[test]
    fn rejects_malformed_nested_invalid_and_oversized_templates() {
        assert_eq!(
            parse_template("Hello {{unclosed"),
            Err(TemplateError::MalformedPlaceholder)
        );
        assert_eq!(
            parse_template("Hello {{a{{b}}}}"),
            Err(TemplateError::MalformedPlaceholder)
        );
        assert_eq!(
            parse_template("Hello {{UPPER}}"),
            Err(TemplateError::InvalidPlaceholderName)
        );
        assert_eq!(
            parse_template("Hello {{123bad}}"),
            Err(TemplateError::InvalidPlaceholderName)
        );
        assert_eq!(
            parse_template("Hello {{}}"),
            Err(TemplateError::InvalidPlaceholderName)
        );

        let too_many = "{{x}}".repeat(MAX_PLACEHOLDER_TOKENS + 1);
        assert_eq!(
            parse_template(&too_many),
            Err(TemplateError::TooManyPlaceholders)
        );

        // Output bound check: clip snapshot (256 KiB) + 1 byte literal > MAX_RENDERED_BYTES.
        let parsed = parse_template("{{clip}}x").expect("parse");
        let full_clip = "A".repeat(MAX_RENDERED_BYTES);
        assert_eq!(
            render_template(&parsed, "", "", Some(&full_clip), &[]),
            Err(TemplateError::OutputTooLarge)
        );
    }

    #[test]
    fn ac21_6_placeholder_fixture_v1_f01_to_f12_and_f14() {
        // F01: Single timestamp read reused across repeated {{date}} {{time}} {{date}}.
        let p_f01 = parse_template("{{date}} {{time}} {{date}}").expect("f01");
        assert_eq!(
            render_template(&p_f01, "2026-02-01", "00:00:01", None, &[]).expect("r f01"),
            "2026-02-01 00:00:01 2026-02-01"
        );
        // F02: {{clip}}/{{clip}} reuses one snapshot.
        let p_f02 = parse_template("{{clip}}/{{clip}}").expect("f02");
        assert_eq!(
            render_template(&p_f02, "", "", Some("A"), &[]).expect("r f02"),
            "A/A"
        );
        // F03: Literal {{clip}} inside user variable value is NOT re-parsed.
        let p_f03 = parse_template("{{nama}}/{{nama}}").expect("f03");
        assert_eq!(
            render_template(
                &p_f03,
                "",
                "",
                None,
                &[("nama".to_owned(), "{{clip}}".to_owned())]
            )
            .expect("r f03"),
            "{{clip}}/{{clip}}"
        );
        // F04: Escaped literal braces and backslash.
        let p_f04 = parse_template(r"\{\{clip\}\} and \\").expect("f04");
        assert_eq!(
            render_template(&p_f04, "", "", None, &[]).expect("r f04"),
            r"{{clip}} and \"
        );
        // F05: Invalid names and malformed syntax rejected.
        for bad in ["{{Nama}}", "{{a-b}}", "{{1}}", "{{a", "{{a{{b}}}}", "{{}}"] {
            assert!(parse_template(bad).is_err(), "expected err for {bad}");
        }
        // F06: 32-char name accepted, 33-char rejected.
        assert!(parse_template(&format!("{{{{{}}}}}", "a".repeat(32))).is_ok());
        assert_eq!(
            parse_template(&format!("{{{{{}}}}}", "a".repeat(33))),
            Err(TemplateError::InvalidPlaceholderName)
        );
        // F10: 32 occurrences accepted, 33 rejected.
        let p_f10 = parse_template(&"{{a}}".repeat(32)).expect("f10 32 ok");
        assert_eq!(
            render_template(&p_f10, "", "", None, &[("a".to_owned(), "x".to_owned())])
                .expect("r f10"),
            "x".repeat(32)
        );
        assert_eq!(
            parse_template(&"{{a}}".repeat(33)),
            Err(TemplateError::TooManyPlaceholders)
        );
        // F11: 4096 UTF-8 bytes accepted (`é` x 2048), 4097 rejected.
        let p_f11 = parse_template("{{a}}").expect("f11");
        let ok_4096 = "é".repeat(2048);
        assert_eq!(ok_4096.len(), 4096);
        assert!(
            render_template(&p_f11, "", "", None, &[("a".to_owned(), ok_4096.clone())]).is_ok()
        );
        let bad_4097 = format!("{ok_4096}x");
        assert_eq!(
            render_template(&p_f11, "", "", None, &[("a".to_owned(), bad_4097)]),
            Err(TemplateError::ValueTooLarge)
        );
        // F12: Exact MAX_RENDERED_BYTES safety ceiling (256 KiB).
        let p_f12 = parse_template("{{clip}}x").expect("f12");
        let fit = "A".repeat(MAX_RENDERED_BYTES - 1);
        assert!(render_template(&p_f12, "", "", Some(&fit), &[]).is_ok());
        // F14: Missing clip snapshot fails closed without dispatching empty string.
        assert_eq!(
            render_template(&p_f12, "", "", None, &[]),
            Err(TemplateError::MissingClipSnapshot)
        );
    }

    #[test]
    fn blocks_missing_required_value_or_missing_clip_snapshot() {
        let parsed = parse_template("Hi {{nama}} {{clip}}").expect("parse");
        assert_eq!(
            render_template(&parsed, "", "", Some("ok"), &[]),
            Err(TemplateError::MissingVariable("nama".to_owned()))
        );
        assert_eq!(
            render_template(
                &parsed,
                "",
                "",
                None,
                &[("nama".to_owned(), "Siti".to_owned())],
            ),
            Err(TemplateError::MissingClipSnapshot)
        );
    }

    #[test]
    fn cursor_hint_and_app_scoped_templates_work_and_enforce_bounds() {
        assert_eq!(
            extract_cursor_hint("<div>{cursor}</div>"),
            ("<div></div>".to_owned(), Some(6))
        );
        assert_eq!(
            extract_cursor_hint("SELECT * FROM $|$ WHERE id = 1;"),
            ("SELECT * FROM  WHERE id = 1;".to_owned(), Some(14))
        );
        // Multiple markers strip cleanly and use first marker position.
        assert_eq!(
            extract_cursor_hint("a{cursor}b$|$c"),
            ("abc".to_owned(), Some(2))
        );
        // Trailing newline disables single-line VK_LEFT displacement safely.
        assert_eq!(
            extract_cursor_hint("line1{cursor}\nline2"),
            ("line1\nline2".to_owned(), None)
        );

        let apps = normalize_target_apps(&[
            " Code.EXE ".to_owned(),
            "dbeaver.exe".to_owned(),
            "bad/path.exe".to_owned(),
            "code.exe".to_owned(),
        ]);
        assert_eq!(apps, vec!["code.exe", "dbeaver.exe"]);
        assert!(template_matches_target_app(&apps, Some("CODE.exe")));
        assert!(!template_matches_target_app(&apps, Some("notepad.exe")));
    }

    #[test]
    fn choice_and_default_placeholders_parse_render_and_reject_invalid() {
        let parsed =
            parse_template("Status: {{status|Draft|Review|Final}} — By {{owner=Budi}} on {{date}}")
                .expect("parse choice + default");
        let specs = parsed.field_specs();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].name, "status");
        assert_eq!(specs[0].options, vec!["Draft", "Review", "Final"]);
        assert_eq!(specs[1].name, "owner");
        assert_eq!(specs[1].default.as_deref(), Some("Budi"));

        // Defaults used when values are omitted.
        let rendered_default =
            render_template(&parsed, "2026-12-27", "10:00", None, &[]).expect("render default");
        assert_eq!(rendered_default, "Status: Draft — By Budi on 2026-12-27");

        // Explicit values override defaults & choice first option.
        let rendered_custom = render_template(
            &parsed,
            "2026-12-27",
            "10:00",
            None,
            &[
                ("status".to_owned(), "Final".to_owned()),
                ("owner".to_owned(), "Siti".to_owned()),
            ],
        )
        .expect("render custom");
        assert_eq!(rendered_custom, "Status: Final — By Siti on 2026-12-27");

        // Invalid syntax rejected fail-closed.
        assert_eq!(
            parse_template("{{status|OnlyOne}}"),
            Err(TemplateError::MalformedPlaceholder)
        );
        assert_eq!(
            parse_template("{{status|A|}}"),
            Err(TemplateError::MalformedPlaceholder)
        );
        assert_eq!(
            parse_template("{{status|A|A}}"),
            Err(TemplateError::MalformedPlaceholder)
        );
    }

    #[test]
    fn parses_multi_choice_and_offers_add_variable_mention() {
        let parsed = parse_template("Tags: {{tags+React+Rust+SQL}}").expect("parse multi");
        let specs = parsed.field_specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "tags");
        assert!(specs[0].multi);
        assert_eq!(specs[0].options, vec!["React", "Rust", "SQL"]);

        let rendered = render_template(
            &parsed,
            "2026-12-28",
            "07:20",
            None,
            &[("tags".to_owned(), "React, Rust".to_owned())],
        )
        .expect("render multi");
        assert_eq!(rendered, "Tags: React, Rust");

        let m = resolve_template_mentions("Hi @customer", 12).expect("mention match");
        assert!(
            m.items.iter().any(|i| i.token == "{{customer}}"
                && i.description.contains("Add variable \"customer\""))
        );
        assert!(m.items.iter().any(|i| i.token.contains("|Option A|")));
        assert!(m.items.iter().any(|i| i.token.contains("+Item A+")));
    }
}
