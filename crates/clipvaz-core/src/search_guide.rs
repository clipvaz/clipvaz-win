//! Single Source of Truth for Clipvaz's Search Bar triggers, filters, commands, and operators.
//! Provides a pure, deterministic Autocomplete Resolver with:
//! - Mid-query & start-of-query trigger detection (`invoice @im`, `@img @to`, `>pass`, `=`, `/`, `-`, `?`)
//! - Fuzzy/prefix filtering + dynamic `@app:<name>` suggestions from live history
//! - Persistent Last-Used boosting (top 2–3 recent triggers, zero duplicates)
//! - Strict keyboard navigation state machine (`Up`/`Down`/`Tab`/`Enter`/`Esc`)

/// Logical category for compact popover grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerCategory {
    Guide,
    TypeFilter,
    Filter,
    AppFilter,
    Command,
    Calculator,
    Operator,
}

impl TriggerCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Guide => "Quick Guide",
            Self::TypeFilter => "Types & Status",
            Self::Filter => "Time & Context",
            Self::AppFilter => "Source Apps",
            Self::Command => "Actions & Mini-Tools",
            Self::Calculator => "Calculator & Units",
            Self::Operator => "Operators",
        }
    }
}

/// What happens when the user accepts an autocomplete suggestion (`Enter` / `Tab` / click).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionBehavior {
    /// Replaces active token and appends a trailing space so user can keep typing (e.g. `@img `).
    AppendSpace,
    /// Replaces active token WITHOUT trailing space or keeps popover open for argument (e.g. `@app:`, `= `, `>`).
    KeepOpenForArg,
    /// Replaces active token and immediately executes the command/mini-tool (e.g. `>uuid`, `>pick`).
    ExecuteCommand,
}

/// Static definition of a supported search-bar trigger in the centralized registry.
#[derive(Debug, Clone, Copy)]
pub struct RegistryEntry {
    pub trigger: &'static str,
    pub category: TriggerCategory,
    pub icon: &'static str,
    pub description: &'static str,
    pub hint: &'static str,
    pub behavior: CompletionBehavior,
}

/// Centralized Single Source of Truth for ALL search-bar triggers in Clipvaz.
/// Universal mental model: `/` = Actions, `#` = Types/Tags, `@` = Source App & Time, `=` (or auto-smart) = Calc.
pub const SEARCH_REGISTRY: &[RegistryEntry] = &[
    // ── Quick Guide overview (`?`) ──
    RegistryEntry {
        trigger: "/",
        category: TriggerCategory::Guide,
        icon: "\u{E945}",
        description: "Run actions, mini-tools & generators",
        hint: "/pick /ocr /note /uuid /pass",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "#",
        category: TriggerCategory::Guide,
        icon: "\u{E8EC}",
        description: "Filter by clip type or favorite status",
        hint: "#img #file #url #code #fav",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "@",
        category: TriggerCategory::Guide,
        icon: "\u{E737}",
        description: "Filter by source app or time range",
        hint: "@today @3d @7d @app:",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "= ",
        category: TriggerCategory::Guide,
        icon: "\u{E8EF}",
        description: "Calculator & units (also auto-smart without =)",
        hint: "145000 * 1.11 · 75 kg to lb",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "~",
        category: TriggerCategory::Guide,
        icon: "\u{E943}",
        description: "Pattern search (Regex)",
        hint: "~^INV-[0-9]+",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "-",
        category: TriggerCategory::Guide,
        icon: "\u{E738}",
        description: "Exclude term or filter from results",
        hint: "-draft · -#fav",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    // ── `#` Type & Status Filters ──
    RegistryEntry {
        trigger: "#img",
        category: TriggerCategory::TypeFilter,
        icon: "\u{EB9F}",
        description: "Images & image files only",
        hint: "type",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "#file",
        category: TriggerCategory::TypeFilter,
        icon: "\u{E8B7}",
        description: "Files & folders",
        hint: "type",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "#url",
        category: TriggerCategory::TypeFilter,
        icon: "\u{E71B}",
        description: "Links & web URLs",
        hint: "type",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "#code",
        category: TriggerCategory::TypeFilter,
        icon: "\u{E943}",
        description: "Detected source code snippets",
        hint: "type",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "#fav",
        category: TriggerCategory::TypeFilter,
        icon: "\u{E735}",
        description: "Favorited clips only",
        hint: "saved",
        behavior: CompletionBehavior::AppendSpace,
    },
    // ── `@` Source App & Time Filters ──
    RegistryEntry {
        trigger: "@today",
        category: TriggerCategory::Filter,
        icon: "\u{E823}",
        description: "Copied in the last 24 hours",
        hint: "time",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "@3d",
        category: TriggerCategory::Filter,
        icon: "\u{E823}",
        description: "Copied in the last 3 days",
        hint: "time",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "@7d",
        category: TriggerCategory::Filter,
        icon: "\u{E823}",
        description: "Copied in the last 7 days",
        hint: "time",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "@app:",
        category: TriggerCategory::Filter,
        icon: "\u{E737}",
        description: "Filter by source application",
        hint: "@app:Code.exe",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    // ── `/` Actions, Mini-Tools & Generators ──
    RegistryEntry {
        trigger: "/pick",
        category: TriggerCategory::Command,
        icon: "\u{EF3C}",
        description: "Pick color from screen",
        hint: "screen",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/ocr",
        category: TriggerCategory::Command,
        icon: "\u{E8C1}",
        description: "Copy text from screen",
        hint: "drag area",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/snip",
        category: TriggerCategory::Command,
        icon: "\u{E722}",
        description: "Capture screen area as image",
        hint: "drag area",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/receive",
        category: TriggerCategory::Command,
        icon: "\u{ED14}",
        description: "Receive from phone via QR",
        hint: "Wi-Fi",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/note",
        category: TriggerCategory::Command,
        icon: "\u{E70B}",
        description: "Open quick scratchpad",
        hint: "[text]",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/uuid",
        category: TriggerCategory::Command,
        icon: "\u{E8B1}",
        description: "Generate random ID (UUID)",
        hint: "random",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/uuid7",
        category: TriggerCategory::Command,
        icon: "\u{E8B1}",
        description: "Generate time-sorted ID (v7)",
        hint: "sorted",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/ulid",
        category: TriggerCategory::Command,
        icon: "\u{E8B1}",
        description: "Generate short sorted ID (ULID)",
        hint: "26 chars",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    RegistryEntry {
        trigger: "/nanoid",
        category: TriggerCategory::Command,
        icon: "\u{E8B1}",
        description: "Generate URL-safe NanoID",
        hint: "[len=21]",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/pass",
        category: TriggerCategory::Command,
        icon: "\u{E72E}",
        description: "Generate strong random password",
        hint: "[len] [nosym]",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/lorem",
        category: TriggerCategory::Command,
        icon: "\u{E8A5}",
        description: "Generate Lorem Ipsum placeholder",
        hint: "[3p | 5s | 20w]",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/dummy",
        category: TriggerCategory::Command,
        icon: "\u{E943}",
        description: "Generate offline dummy test data",
        hint: "[json | csv | user | email]",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/chmod",
        category: TriggerCategory::Command,
        icon: "\u{E72E}",
        description: "Convert Unix permissions (755 ↔ rwxr-xr-x)",
        hint: "755 | rwxr-xr-x",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/ip",
        category: TriggerCategory::Command,
        icon: "\u{E774}",
        description: "Network range calculator",
        hint: "192.168.1.0/24",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/http",
        category: TriggerCategory::Command,
        icon: "\u{E946}",
        description: "Lookup HTTP status code meaning",
        hint: "429 | 502 | 422",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/epoch",
        category: TriggerCategory::Command,
        icon: "\u{E823}",
        description: "Convert timestamp ↔ date",
        hint: "now · 1735280000",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/date",
        category: TriggerCategory::Command,
        icon: "\u{E787}",
        description: "Add/subtract years, months, weeks & days",
        hint: "2025-01-31 +1m -2d",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/datediff",
        category: TriggerCategory::Command,
        icon: "\u{E787}",
        description: "Measure span, workdays & milestones between 2 dates",
        hint: "2024-01-01 2026-05-10",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/doy",
        category: TriggerCategory::Command,
        icon: "\u{E787}",
        description: "Day of year (1–366), ISO week & quarter",
        hint: "2026-12-28",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/slug",
        category: TriggerCategory::Command,
        icon: "\u{E71B}",
        description: "Convert text to safe URL/filename slug",
        hint: "Laporan Q4 Final!",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/unicode",
        category: TriggerCategory::Command,
        icon: "\u{E8D2}",
        description: "Inspect Unicode/Emoji codepoint & escapes",
        hint: "🚀",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/b64",
        category: TriggerCategory::Command,
        icon: "\u{E943}",
        description: "Encode or decode text (Base64)",
        hint: "hello | -d aGVsbG8=",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/url",
        category: TriggerCategory::Command,
        icon: "\u{E71B}",
        description: "Encode or decode URL text",
        hint: "a b&c | -d a%20b",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/srt",
        category: TriggerCategory::Command,
        icon: "\u{E8C1}",
        description: "Strip .srt/.vtt timestamps into clean text",
        hint: "<subtitle text>",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/ws",
        category: TriggerCategory::Command,
        icon: "\u{E821}",
        description: "Switch workspace context profile (or cycle)",
        hint: "[name]",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "/present",
        category: TriggerCategory::Command,
        icon: "\u{E706}",
        description: "Hide old history while sharing screen",
        hint: "Clean Mode",
        behavior: CompletionBehavior::ExecuteCommand,
    },
    // ── `=` Calculator & Unit Examples ──
    RegistryEntry {
        trigger: "145000 * 1.11",
        category: TriggerCategory::Calculator,
        icon: "\u{E8EF}",
        description: "Arithmetic expression (Enter to paste)",
        hint: "= 160,950",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "1500000 +ppn",
        category: TriggerCategory::Calculator,
        icon: "\u{E8C7}",
        description: "Add/split regional tax (+ppn, +sst, +gst, split ppn)",
        hint: "= Rp 1.665.000",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "100 usd to idr",
        category: TriggerCategory::Calculator,
        icon: "\u{E8C7}",
        description: "Live currency converter (cached ECB rates)",
        hint: "FX",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "2.5 gib to mb",
        category: TriggerCategory::Calculator,
        icon: "\u{E8EF}",
        description: "Data size conversion (kb/mb/gb/gib)",
        hint: "units",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "75 kg to lb",
        category: TriggerCategory::Calculator,
        icon: "\u{E8EF}",
        description: "Weight / length / temp (kg, km, c, f)",
        hint: "units",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "24 px to rem",
        category: TriggerCategory::Calculator,
        icon: "\u{E8EF}",
        description: "CSS pixel ↔ rem/pt conversion",
        hint: "1.5 rem",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    // ── `~` & `-` Operators ──
    RegistryEntry {
        trigger: "~pattern",
        category: TriggerCategory::Operator,
        icon: "\u{E943}",
        description: "Pattern match (Regex)",
        hint: "~^INV-[0-9]+",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
    RegistryEntry {
        trigger: "-#fav",
        category: TriggerCategory::Operator,
        icon: "\u{E738}",
        description: "Exclude favorited items",
        hint: "negation",
        behavior: CompletionBehavior::AppendSpace,
    },
    RegistryEntry {
        trigger: "-term",
        category: TriggerCategory::Operator,
        icon: "\u{E738}",
        description: "Exclude clips containing word",
        hint: "negation",
        behavior: CompletionBehavior::KeepOpenForArg,
    },
];

/// Concrete suggestion row ready for UI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestionItem {
    pub trigger: String,
    pub category: TriggerCategory,
    pub icon: &'static str,
    pub description: String,
    pub hint: String,
    pub behavior: CompletionBehavior,
    pub is_recent: bool,
}

/// Inputs to the pure autocomplete resolver.
pub struct AutocompleteContext<'a> {
    pub query: &'a str,
    pub dynamic_apps: &'a [String],
    pub last_used: &'a [String],
    pub active_tab_images: bool,
}

/// Resolved autocomplete state for the active search token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocompleteResult {
    pub token_start: usize,
    pub token_end: usize,
    pub items: Vec<SuggestionItem>,
    pub inline_ghost: Option<String>,
}

/// Resolves trigger-aware autocomplete suggestions for the active trailing token in `ctx.query`.
/// Works both at start-of-query (`>u`, `@im`, `?`, `/`, `=`) and mid-query (`invoice @im`, `@img @to`).
pub fn resolve_autocomplete(ctx: &AutocompleteContext<'_>) -> Option<AutocompleteResult> {
    let q = ctx.query;
    if q.is_empty() {
        return None;
    }

    // 1. Quick Discovery Guide (`?`)
    if q.trim() == "?" {
        let items: Vec<SuggestionItem> = SEARCH_REGISTRY
            .iter()
            .filter(|e| e.category == TriggerCategory::Guide)
            .map(entry_to_item)
            .collect();
        return Some(AutocompleteResult {
            token_start: 0,
            token_end: q.len(),
            items,
            inline_ghost: None,
        });
    }

    // 2. Calculator hint (`=` alone with no expression yet)
    if q.trim() == "=" {
        let items: Vec<SuggestionItem> = SEARCH_REGISTRY
            .iter()
            .filter(|e| e.category == TriggerCategory::Calculator)
            .map(entry_to_item)
            .collect();
        return Some(AutocompleteResult {
            token_start: 0,
            token_end: q.len(),
            items,
            inline_ghost: None,
        });
    }

    // 3. `/` Command palette (with `>` legacy alias, only active at start of query before args)
    let trimmed_start = q.trim_start();
    let is_closed_regex = trimmed_start.len() >= 3
        && trimmed_start.starts_with('/')
        && trimmed_start.ends_with('/')
        && !trimmed_start.contains(char::is_whitespace);
    if !is_closed_regex
        && (trimmed_start.starts_with('/') || trimmed_start.starts_with('>'))
        && !trimmed_start.contains(char::is_whitespace)
    {
        let token_start = q.len() - trimmed_start.len();
        let raw_lower = trimmed_start.to_ascii_lowercase();
        let needle = if let Some(rest) = raw_lower.strip_prefix('>') {
            format!("/{rest}")
        } else {
            raw_lower
        };
        let bare_trigger = needle == "/";
        let mut items: Vec<SuggestionItem> = Vec::new();
        for entry in SEARCH_REGISTRY
            .iter()
            .filter(|e| e.category == TriggerCategory::Command)
        {
            if bare_trigger || fuzzy_prefix_match(entry.trigger, &needle) {
                items.push(entry_to_item(entry));
            }
        }
        apply_last_used_boost(&mut items, ctx.last_used, bare_trigger);
        items.truncate(8);
        if items.is_empty() {
            return None;
        }
        let inline_ghost = compute_ghost(&needle, &items);
        return Some(AutocompleteResult {
            token_start,
            token_end: q.len(),
            items,
            inline_ghost,
        });
    }

    // 4. Mid-query or start-of-query active token (`#`, `@`, `~`, `-`)
    if q.ends_with(char::is_whitespace) {
        return None;
    }
    let token_start = q
        .char_indices()
        .rfind(|(_, c)| c.is_whitespace())
        .map_or(0, |(pos, ch)| pos + ch.len_utf8());
    let token = &q[token_start..];
    let lower = token.to_ascii_lowercase();

    if lower.starts_with('#') {
        let bare = lower == "#";
        let mut items: Vec<SuggestionItem> = Vec::new();
        for entry in SEARCH_REGISTRY
            .iter()
            .filter(|e| e.category == TriggerCategory::TypeFilter)
        {
            if bare || fuzzy_prefix_match(entry.trigger, &lower) {
                items.push(entry_to_item(entry));
            }
        }
        if bare && ctx.active_tab_images {
            items.sort_by_key(|i| match i.trigger.as_str() {
                "#fav" => 0,
                "#img" => 9,
                _ => 5,
            });
        }
        apply_last_used_boost(&mut items, ctx.last_used, bare);
        items.truncate(8);
        if items.is_empty() {
            return None;
        }
        let inline_ghost = compute_ghost(&lower, &items);
        return Some(AutocompleteResult {
            token_start,
            token_end: q.len(),
            items,
            inline_ghost,
        });
    }

    if lower.starts_with('@') {
        let bare = lower == "@";
        let mut items: Vec<SuggestionItem> = Vec::new();
        for entry in SEARCH_REGISTRY
            .iter()
            .filter(|e| e.category == TriggerCategory::Filter)
        {
            if bare || fuzzy_prefix_match(entry.trigger, &lower) {
                items.push(entry_to_item(entry));
            }
        }
        // Dynamic `@app:<name>` suggestions from actual history apps!
        let app_prefix = lower.strip_prefix("@app:");
        for app in ctx.dynamic_apps {
            let clean = app.trim();
            if clean.is_empty() {
                continue;
            }
            let full = format!("@app:{clean}");
            let matches = match app_prefix {
                Some(sub) => sub.is_empty() || clean.to_ascii_lowercase().contains(sub),
                None => bare || fuzzy_prefix_match(&full, &lower),
            };
            if matches && !items.iter().any(|i| i.trigger.eq_ignore_ascii_case(&full)) {
                items.push(SuggestionItem {
                    trigger: full,
                    category: TriggerCategory::AppFilter,
                    icon: "\u{E737}",
                    description: format!("Clips from {clean}"),
                    hint: "app".to_owned(),
                    behavior: CompletionBehavior::AppendSpace,
                    is_recent: false,
                });
            }
        }
        apply_last_used_boost(&mut items, ctx.last_used, bare);
        items.truncate(8);
        if items.is_empty() {
            return None;
        }
        let inline_ghost = compute_ghost(&lower, &items);
        return Some(AutocompleteResult {
            token_start,
            token_end: q.len(),
            items,
            inline_ghost,
        });
    }

    if lower == "~" {
        let items: Vec<SuggestionItem> = SEARCH_REGISTRY
            .iter()
            .filter(|e| e.trigger.starts_with('~'))
            .map(entry_to_item)
            .collect();
        return Some(AutocompleteResult {
            token_start,
            token_end: q.len(),
            items,
            inline_ghost: None,
        });
    }

    if lower == "-" || lower.starts_with("-#") || lower.starts_with("-@") {
        let mut items: Vec<SuggestionItem> = SEARCH_REGISTRY
            .iter()
            .filter(|e| e.trigger.starts_with('-') && fuzzy_prefix_match(e.trigger, &lower))
            .map(entry_to_item)
            .collect();
        if items.is_empty() {
            return None;
        }
        items.truncate(6);
        let inline_ghost = compute_ghost(&lower, &items);
        return Some(AutocompleteResult {
            token_start,
            token_end: q.len(),
            items,
            inline_ghost,
        });
    }

    None
}

/// Computes the inline ghost completion suffix for the currently highlighted suggestion.
/// Returns `Some(suffix)` when `selected.trigger` extends the active token prefix (case-insensitive).
pub fn selected_ghost_suffix(
    query: &str,
    result: &AutocompleteResult,
    selected_idx: usize,
) -> Option<String> {
    let item = result.items.get(selected_idx)?;
    let token = query.get(result.token_start..result.token_end)?;
    if token.is_empty() {
        return None;
    }
    let lower_tok = token.to_ascii_lowercase();
    let lower_trig = item.trigger.to_ascii_lowercase();
    if lower_trig.starts_with(&lower_tok) && item.trigger.len() > token.len() {
        Some(item.trigger[token.len()..].to_owned())
    } else {
        None
    }
}

/// Applies the selected autocomplete suggestion to `query`.
/// Returns `(updated_query, should_execute_immediately)`.
pub fn apply_suggestion(
    query: &str,
    result: &AutocompleteResult,
    selected_idx: usize,
) -> Option<(String, bool)> {
    let item = result.items.get(selected_idx)?;
    let prefix = &query[..result.token_start];
    let mut next = String::with_capacity(prefix.len() + item.trigger.len() + 2);
    next.push_str(prefix);
    next.push_str(&item.trigger);
    match item.behavior {
        CompletionBehavior::AppendSpace => {
            next.push(' ');
            Some((next, false))
        }
        CompletionBehavior::KeepOpenForArg => {
            // For commands like `>pass`, `>lorem`, `>dummy`, `>nanoid`, append space for argument.
            if item.category == TriggerCategory::Command && !item.trigger.ends_with(' ') {
                next.push(' ');
            }
            Some((next, false))
        }
        CompletionBehavior::ExecuteCommand => Some((next, true)),
    }
}

/// Records a used trigger into a bounded 3-item MRU list (no duplicates, newest first).
pub fn record_last_used(list: &mut Vec<String>, trigger: &str) {
    let clean = trigger.trim();
    if clean.is_empty() || matches!(clean, "@" | "#" | "/" | ">" | "?" | "~" | "-") {
        return;
    }
    list.retain(|x| !x.eq_ignore_ascii_case(clean));
    list.insert(0, clean.to_owned());
    list.truncate(3);
}

/// Pure keyboard transition outcomes for the autocomplete popover (prevents conflicts with main list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompleteKeyOutcome {
    /// Popover is closed; key should fall through to normal list / search handling.
    PassThrough,
    /// Selection moved inside popover (`Up` / `Down`).
    MovedSelection(usize),
    /// User pressed `Tab` — auto-fill the highlighted suggestion into search bar without auto-executing.
    AutoFill(usize),
    /// User accepted item at index (`Enter`).
    Accept(usize),
    /// User pressed `Esc` — close popover ONLY without clearing query or closing popup.
    DismissPopover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    Tab,
    Enter,
    Escape,
}

/// Pure state machine guaranteeing strict keyboard priority when the autocomplete popover is open.
pub fn handle_autocomplete_key(
    is_open: bool,
    item_count: usize,
    current_idx: usize,
    key: NavKey,
) -> AutocompleteKeyOutcome {
    if !is_open || item_count == 0 {
        return AutocompleteKeyOutcome::PassThrough;
    }
    match key {
        NavKey::Up => {
            let next = if current_idx == 0 {
                item_count - 1
            } else {
                current_idx - 1
            };
            AutocompleteKeyOutcome::MovedSelection(next)
        }
        NavKey::Down => {
            let next = (current_idx + 1) % item_count;
            AutocompleteKeyOutcome::MovedSelection(next)
        }
        NavKey::Tab => AutocompleteKeyOutcome::AutoFill(current_idx.min(item_count - 1)),
        NavKey::Enter => AutocompleteKeyOutcome::Accept(current_idx.min(item_count - 1)),
        NavKey::Escape => AutocompleteKeyOutcome::DismissPopover,
    }
}

fn entry_to_item(e: &RegistryEntry) -> SuggestionItem {
    SuggestionItem {
        trigger: e.trigger.to_owned(),
        category: e.category,
        icon: e.icon,
        description: e.description.to_owned(),
        hint: e.hint.to_owned(),
        behavior: e.behavior,
        is_recent: false,
    }
}

fn fuzzy_prefix_match(candidate: &str, needle_lower: &str) -> bool {
    let cand = candidate.to_ascii_lowercase();
    if cand.starts_with(needle_lower) || cand.contains(needle_lower) {
        return true;
    }
    // Subsequence fuzzy match (e.g. `>u7` matches `>uuid7`)
    let mut c_chars = cand.chars();
    for nc in needle_lower.chars() {
        if !c_chars.any(|cc| cc == nc) {
            return false;
        }
    }
    true
}

fn apply_last_used_boost(
    items: &mut Vec<SuggestionItem>,
    last_used: &[String],
    bare_trigger: bool,
) {
    if !bare_trigger || last_used.is_empty() {
        return;
    }
    let mut boosted = Vec::new();
    for recent in last_used.iter().take(3) {
        if let Some(pos) = items
            .iter()
            .position(|i| i.trigger.eq_ignore_ascii_case(recent))
        {
            let mut item = items.remove(pos);
            item.is_recent = true;
            boosted.push(item);
        }
    }
    for item in boosted.into_iter().rev() {
        items.insert(0, item);
    }
}

fn compute_ghost(needle_lower: &str, items: &[SuggestionItem]) -> Option<String> {
    if needle_lower.len() < 2 {
        return None;
    }
    let first = items.first()?;
    let lower_trig = first.trigger.to_ascii_lowercase();
    if lower_trig.starts_with(needle_lower) && first.trigger.len() > needle_lower.len() {
        Some(first.trigger[needle_lower.len()..].to_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_triggers_at_start_and_mid_query_including_multi_filters() {
        let apps = vec!["Code.exe".to_owned(), "msedge.exe".to_owned()];
        // Mid-query `#im` -> `#img`
        let r1 = resolve_autocomplete(&AutocompleteContext {
            query: "invoice #im",
            dynamic_apps: &apps,
            last_used: &[],
            active_tab_images: false,
        })
        .expect("mid-query #im");
        assert_eq!(r1.token_start, 8);
        assert_eq!(r1.items[0].trigger, "#img");
        assert_eq!(r1.inline_ghost.as_deref(), Some("g"));
        let (applied, exec) = apply_suggestion("invoice #im", &r1, 0).unwrap();
        assert_eq!(applied, "invoice #img ");
        assert!(!exec);

        // Multi-filter `#img @to` -> `@today`
        let r2 = resolve_autocomplete(&AutocompleteContext {
            query: "#img @to",
            dynamic_apps: &apps,
            last_used: &[],
            active_tab_images: false,
        })
        .expect("multi-filter @to");
        assert_eq!(r2.token_start, 5);
        assert_eq!(r2.items[0].trigger, "@today");
    }

    #[test]
    fn fuzzy_filtering_and_dynamic_app_suggestions_work() {
        let apps = vec!["Code.exe".to_owned(), "msedge.exe".to_owned()];
        let r_app = resolve_autocomplete(&AutocompleteContext {
            query: "@edge",
            dynamic_apps: &apps,
            last_used: &[],
            active_tab_images: false,
        })
        .expect("dynamic app @edge");
        assert!(r_app.items.iter().any(|i| i.trigger == "@app:msedge.exe"));

        // Fuzzy subsequence `/u7` -> `/uuid7`
        let r_cmd = resolve_autocomplete(&AutocompleteContext {
            query: "/u7",
            dynamic_apps: &apps,
            last_used: &[],
            active_tab_images: false,
        })
        .expect("fuzzy /u7");
        assert_eq!(r_cmd.items[0].trigger, "/uuid7");
        let (_, exec) = apply_suggestion("/u7", &r_cmd, 0).unwrap();
        assert!(exec);
    }

    #[test]
    fn last_used_boost_moves_recent_triggers_to_top_without_duplicates() {
        let mut recent = Vec::new();
        record_last_used(&mut recent, "@today");
        record_last_used(&mut recent, "@7d");
        record_last_used(&mut recent, "@today"); // re-used -> moves to index 0, no duplicate
        assert_eq!(recent, vec!["@today", "@7d"]);

        let res = resolve_autocomplete(&AutocompleteContext {
            query: "@",
            dynamic_apps: &[],
            last_used: &recent,
            active_tab_images: false,
        })
        .expect("bare @");
        assert_eq!(res.items[0].trigger, "@today");
        assert!(res.items[0].is_recent);
        assert_eq!(res.items[1].trigger, "@7d");
        assert!(res.items[1].is_recent);
        // Verify zero duplicate `@today` in list.
        let count_today = res.items.iter().filter(|i| i.trigger == "@today").count();
        assert_eq!(count_today, 1);
    }

    #[test]
    fn keyboard_state_machine_prioritizes_popover_and_esc_dismisses_only_popover() {
        assert_eq!(
            handle_autocomplete_key(false, 5, 0, NavKey::Down),
            AutocompleteKeyOutcome::PassThrough
        );
        assert_eq!(
            handle_autocomplete_key(true, 4, 0, NavKey::Down),
            AutocompleteKeyOutcome::MovedSelection(1)
        );
        assert_eq!(
            handle_autocomplete_key(true, 4, 0, NavKey::Up),
            AutocompleteKeyOutcome::MovedSelection(3)
        );
        assert_eq!(
            handle_autocomplete_key(true, 4, 2, NavKey::Tab),
            AutocompleteKeyOutcome::AutoFill(2)
        );
        assert_eq!(
            handle_autocomplete_key(true, 4, 2, NavKey::Enter),
            AutocompleteKeyOutcome::Accept(2)
        );
        assert_eq!(
            handle_autocomplete_key(true, 4, 2, NavKey::Escape),
            AutocompleteKeyOutcome::DismissPopover
        );
    }

    #[test]
    fn selected_ghost_suffix_tracks_highlighted_item() {
        let r = resolve_autocomplete(&AutocompleteContext {
            query: "/u",
            dynamic_apps: &[],
            last_used: &[],
            active_tab_images: false,
        })
        .expect("/u suggestions");
        assert!(r.items.len() >= 2);
        let s0 = selected_ghost_suffix("/u", &r, 0).expect("suffix for item 0");
        let s1 = selected_ghost_suffix("/u", &r, 1).expect("suffix for item 1");
        assert_ne!(s0, s1);
        assert!(r.items[0].trigger.ends_with(&s0));
        assert!(r.items[1].trigger.ends_with(&s1));
    }

    #[test]
    fn multibyte_whitespace_does_not_panic_autocomplete() {
        for q in [
            "Rp\u{00A0}100",
            "$100\u{00A0}#im",
            "harga\u{2003}@to",
            "a\u{00A0}~",
        ] {
            let _ = resolve_autocomplete(&AutocompleteContext {
                query: q,
                dynamic_apps: &[],
                last_used: &[],
                active_tab_images: false,
            });
        }
        let r = resolve_autocomplete(&AutocompleteContext {
            query: "$100\u{00A0}#im",
            dynamic_apps: &[],
            last_used: &[],
            active_tab_images: false,
        })
        .expect("#img after NBSP");
        assert_eq!(r.items[0].trigger, "#img");
        let (applied, _) = apply_suggestion("$100\u{00A0}#im", &r, 0).expect("apply");
        assert_eq!(applied, "$100\u{00A0}#img ");
    }
}
