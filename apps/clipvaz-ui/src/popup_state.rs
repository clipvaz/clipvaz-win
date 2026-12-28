//! Pure popup state, selection-by-ID preservation (`NEG-47`), and P1 search grammar (`AC-16.9`).
//! Zero Win32 dependencies so every state transition is deterministically unit-testable.

use clipvaz_protocol::{CaptureMode, ClipSummaryDto, SessionSummaryDto, TemplateDto, WireClipKind};

const MAX_REGEX_CHARS: usize = 128;
const AT_SUGGESTIONS: &[&str] = &[
    "@fav", "@pin", "@img", "@file", "@url", "@code", "@today", "@3d", "@7d", "@app:", "-@fav",
    "@text", "@color", "@table",
];

/// Content-type filter triggered by category pills or `#text`/`#img`/`#url`/`#code`/`#file`/`#doc`/`#color`/`#table`/`#num`/`#contact`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipKindFilter {
    Text,
    Image,
    Url,
    Code,
    File,
    Docs,
    Color,
    Table,
    Numbers,
    Contacts,
}

impl ClipKindFilter {
    /// All categories evaluated for the collapsible filter strip (only `count > 0` pills are shown).
    pub const ALL: &'static [Self] = &[
        Self::Text,
        Self::Image,
        Self::Url,
        Self::Code,
        Self::File,
        Self::Docs,
        Self::Color,
        Self::Table,
        Self::Numbers,
        Self::Contacts,
    ];

    pub fn label(self, is_id: bool) -> &'static str {
        match (self, is_id) {
            (Self::Text, false) => "Text",
            (Self::Text, true) => "Teks",
            (Self::Image, false) => "Images",
            (Self::Image, true) => "Gambar",
            (Self::Url, false) => "Links",
            (Self::Url, true) => "Tautan",
            (Self::Code, false) => "Code",
            (Self::Code, true) => "Kode",
            (Self::File, _) => "Files",
            (Self::Docs, false) => "Docs",
            (Self::Docs, true) => "Dokumen",
            (Self::Color, false) => "Color",
            (Self::Color, true) => "Warna",
            (Self::Table, false) => "Table",
            (Self::Table, true) => "Tabel",
            (Self::Numbers, false) => "Numbers",
            (Self::Numbers, true) => "Angka",
            (Self::Contacts, false) => "Contacts",
            (Self::Contacts, true) => "Kontak",
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Self::Text => "#text",
            Self::Image => "#img",
            Self::Url => "#url",
            Self::Code => "#code",
            Self::File => "#file",
            Self::Docs => "#doc",
            Self::Color => "#color",
            Self::Table => "#table",
            Self::Numbers => "#num",
            Self::Contacts => "#contact",
        }
    }

    /// Evaluates whether a clip matches this content category.
    pub fn matches_item(self, item: &ClipSummaryDto) -> bool {
        match self {
            Self::Text => matches!(item.kind, WireClipKind::Text | WireClipKind::RichText),
            Self::Image => {
                item.kind == WireClipKind::Image
                    || (item.kind == WireClipKind::FileList
                        && clipvaz_core::file_list::classify_file_path(&item.preview)
                            == clipvaz_core::file_list::FilePreviewCategory::Image)
            }
            Self::File => item.kind == WireClipKind::FileList,
            Self::Docs => {
                item.kind == WireClipKind::FileList
                    && clipvaz_core::file_list::classify_file_path(&item.preview)
                        == clipvaz_core::file_list::FilePreviewCategory::Document
            }
            Self::Url => {
                !item.is_sensitive
                    && clipvaz_core::smart_content::detect_smart_kind(&item.preview)
                        == Some(clipvaz_core::smart_content::SmartKind::Url)
            }
            Self::Code => {
                !item.is_sensitive
                    && clipvaz_core::code_highlight::detect_code_language(&item.preview, None)
                        .is_some()
            }
            Self::Color => {
                !item.is_sensitive
                    && matches!(
                        clipvaz_core::smart_content::detect_smart_kind(&item.preview),
                        Some(clipvaz_core::smart_content::SmartKind::HexColor(_))
                    )
            }
            Self::Table => {
                item.kind == WireClipKind::Table
                    || (!item.is_sensitive
                        && clipvaz_core::rich_table::detect_tsv_table(&item.preview).is_some())
            }
            Self::Numbers => {
                !item.is_sensitive
                    && (clipvaz_core::finance_tools::is_financial_number(&item.preview)
                        || clipvaz_core::rich_preview::evaluate_math_preview(&item.preview)
                            .is_some()
                        || clipvaz_core::finance_tools::quick_sum_dirty_text(&item.preview)
                            .is_some())
            }
            Self::Contacts => {
                !item.is_sensitive
                    && (clipvaz_core::smart_content::detect_smart_kind(&item.preview)
                        == Some(clipvaz_core::smart_content::SmartKind::Email)
                        || (!item.preview.contains('\n')
                            && item.preview.len() <= 24
                            && clipvaz_core::role_tools::extract_and_normalize_phones_wa(
                                &item.preview,
                            )
                            .is_ok()))
            }
        }
    }
}

/// Per-category item counts computed before applying the active category filter so
/// switching between categories keeps live counts visible across all pills.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CategoryCounts {
    pub total: usize,
    pub text: usize,
    pub image: usize,
    pub url: usize,
    pub code: usize,
    pub file: usize,
    pub docs: usize,
    pub color: usize,
    pub table: usize,
    pub numbers: usize,
    pub contacts: usize,
}

impl CategoryCounts {
    pub fn from_items(items: &[ClipSummaryDto]) -> Self {
        let mut c = Self {
            total: items.len(),
            ..Self::default()
        };
        for item in items {
            if ClipKindFilter::Text.matches_item(item) {
                c.text += 1;
            }
            if ClipKindFilter::Image.matches_item(item) {
                c.image += 1;
            }
            if ClipKindFilter::Url.matches_item(item) {
                c.url += 1;
            }
            if ClipKindFilter::Code.matches_item(item) {
                c.code += 1;
            }
            if ClipKindFilter::File.matches_item(item) {
                c.file += 1;
            }
            if ClipKindFilter::Docs.matches_item(item) {
                c.docs += 1;
            }
            if ClipKindFilter::Color.matches_item(item) {
                c.color += 1;
            }
            if ClipKindFilter::Table.matches_item(item) {
                c.table += 1;
            }
            if ClipKindFilter::Numbers.matches_item(item) {
                c.numbers += 1;
            }
            if ClipKindFilter::Contacts.matches_item(item) {
                c.contacts += 1;
            }
        }
        c
    }

    pub fn get(&self, filter: Option<ClipKindFilter>) -> usize {
        match filter {
            None => self.total,
            Some(ClipKindFilter::Text) => self.text,
            Some(ClipKindFilter::Image) => self.image,
            Some(ClipKindFilter::Url) => self.url,
            Some(ClipKindFilter::Code) => self.code,
            Some(ClipKindFilter::File) => self.file,
            Some(ClipKindFilter::Docs) => self.docs,
            Some(ClipKindFilter::Color) => self.color,
            Some(ClipKindFilter::Table) => self.table,
            Some(ClipKindFilter::Numbers) => self.numbers,
            Some(ClipKindFilter::Contacts) => self.contacts,
        }
    }
}

/// Removes any `#kind` / `@kind` type-filter tokens from a raw search query while
/// preserving all free-text keywords, `@app:`, `@today`, `~regex`, and `-exclude` terms.
pub fn strip_kind_tokens_from_query(raw: &str) -> String {
    let mut kept = Vec::new();
    for token in raw.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        let is_kind = matches!(
            lower.as_str(),
            "#text"
                | "@text"
                | "#img"
                | "@img"
                | "#file"
                | "@file"
                | "#doc"
                | "@doc"
                | "#url"
                | "@url"
                | "#code"
                | "@code"
                | "#color"
                | "@color"
                | "#table"
                | "@table"
                | "#num"
                | "@num"
                | "#contact"
                | "@contact"
        );
        if !is_kind {
            kept.push(token);
        }
    }
    kept.join(" ")
}

/// Parsed P1 search query keeping reserved tokens, negation, regex, quoted literals, and free text separate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedQuery {
    pub text: String,
    pub excluded_terms: Vec<String>,
    pub pinned_only: bool,
    pub exclude_pinned: bool,
    pub kind_filter: Option<ClipKindFilter>,
    pub since_days: Option<u32>,
    pub source_app: Option<String>,
    pub regex_pattern: Option<String>,
    pub regex_error: Option<String>,
}

impl ParsedQuery {
    /// Returns active filter chip labels to render inline in the search bar.
    pub fn active_chips(&self) -> Vec<String> {
        let mut chips = Vec::new();
        if let Some(kf) = self.kind_filter {
            chips.push(kf.token().to_owned());
        }
        if self.pinned_only {
            chips.push("#fav".to_owned());
        }
        if self.exclude_pinned {
            chips.push("-#fav".to_owned());
        }
        if let Some(days) = self.since_days {
            let label = match days {
                1 => "@today",
                3 => "@3d",
                7 => "@7d",
                _ => "@today",
            };
            chips.push(label.to_owned());
        }
        if let Some(app) = &self.source_app {
            chips.push(format!("@app:{app}"));
        }
        chips
    }
}

/// Suggests an `@` filter completion for the active trailing token in `raw`.
/// Returns `(full_token, suffix_to_append)` when an incomplete `@` prefix matches.
pub fn suggest_at_completion(raw: &str) -> Option<(&'static str, &'static str)> {
    if raw.is_empty() || raw.ends_with(char::is_whitespace) {
        return None;
    }
    let token = raw.rsplit(char::is_whitespace).next()?;
    if !token.starts_with('@') && !token.starts_with("-@") {
        return None;
    }
    for &cand in AT_SUGGESTIONS {
        if cand.starts_with(token) && cand.len() > token.len() {
            return Some((cand, &cand[token.len()..]));
        }
    }
    None
}

/// Applies the current `@` autofill suggestion to `raw` (adding a trailing space unless `@app:`).
pub fn apply_at_completion(raw: &str) -> Option<String> {
    let (full, suffix) = suggest_at_completion(raw)?;
    let mut out = String::with_capacity(raw.len() + suffix.len() + 1);
    out.push_str(raw);
    out.push_str(suffix);
    if !full.ends_with(':') {
        out.push(' ');
    }
    Some(out)
}

/// Estimates visual wrapped lines (`1..=4`) and whether `preview` exceeds 4 lines.
pub fn estimate_preview_lines(preview: &str, chars_per_line: usize) -> (usize, bool) {
    let width = chars_per_line.max(12);
    let mut total_lines = 0usize;
    for segment in preview.split('\n') {
        let trimmed = segment.trim_end_matches('\r');
        let char_count = trimmed.chars().count();
        let wrapped = if char_count == 0 {
            1
        } else {
            char_count.div_ceil(width)
        };
        total_lines += wrapped;
        if total_lines > 4 {
            return (4, true);
        }
    }
    (total_lines.clamp(1, 4), false)
}

/// Linear-time bounded regex matcher (zero external deps, ReDoS-immune).
/// Supports `.`, `*`, `+`, `?`, `^`, `$`, `[a-z]`, `[^a-z]`, and `\` escapes.
#[derive(Debug, Clone)]
pub struct BoundedRegex {
    anchored_start: bool,
    anchored_end: bool,
    atoms: Vec<Atom>,
}

#[derive(Debug, Clone)]
struct Atom {
    matcher: CharMatcher,
    min: usize,
    max: Option<usize>,
}

#[derive(Debug, Clone)]
enum CharMatcher {
    Any,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl CharMatcher {
    fn matches(&self, c: char) -> bool {
        let cl = c.to_ascii_lowercase();
        match self {
            Self::Any => true,
            Self::Literal(target) => cl == target.to_ascii_lowercase(),
            Self::Class { negated, ranges } => {
                let hit = ranges.iter().any(|&(a, b)| {
                    let al = a.to_ascii_lowercase();
                    let bl = b.to_ascii_lowercase();
                    cl >= al && cl <= bl
                });
                if *negated { !hit } else { hit }
            }
        }
    }
}

impl BoundedRegex {
    pub fn compile(pattern: &str) -> Result<Self, String> {
        if pattern.is_empty() {
            return Err("Empty regex".to_owned());
        }
        if pattern.chars().count() > MAX_REGEX_CHARS {
            return Err("Regex too long (max 128 chars)".to_owned());
        }
        let chars: Vec<char> = pattern.chars().collect();
        let mut i = 0;
        let anchored_start = chars.first() == Some(&'^');
        if anchored_start {
            i += 1;
        }
        let mut anchored_end = false;
        let mut atoms = Vec::new();
        while i < chars.len() {
            let ch = chars[i];
            if ch == '$' && i + 1 == chars.len() {
                anchored_end = true;
                break;
            }
            if matches!(ch, '*' | '+' | '?') {
                return Err(format!("Unexpected quantifier '{ch}'"));
            }
            let matcher = if ch == '\\' {
                i += 1;
                let Some(&esc) = chars.get(i) else {
                    return Err("Trailing backslash in regex".to_owned());
                };
                i += 1;
                CharMatcher::Literal(esc)
            } else if ch == '.' {
                i += 1;
                CharMatcher::Any
            } else if ch == '[' {
                i += 1;
                let negated = chars.get(i) == Some(&'^');
                if negated {
                    i += 1;
                }
                let mut ranges = Vec::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == ']' {
                        closed = true;
                        i += 1;
                        break;
                    }
                    let start_c = if chars[i] == '\\' {
                        i += 1;
                        let Some(&esc) = chars.get(i) else {
                            return Err("Unterminated escape in character class".to_owned());
                        };
                        esc
                    } else {
                        chars[i]
                    };
                    i += 1;
                    if i + 1 < chars.len() && chars[i] == '-' && chars[i + 1] != ']' {
                        i += 1;
                        let end_c = chars[i];
                        i += 1;
                        if start_c > end_c {
                            return Err("Invalid character range in class".to_owned());
                        }
                        ranges.push((start_c, end_c));
                    } else {
                        ranges.push((start_c, start_c));
                    }
                }
                if !closed || ranges.is_empty() {
                    return Err("Unclosed or empty character class".to_owned());
                }
                CharMatcher::Class { negated, ranges }
            } else {
                i += 1;
                CharMatcher::Literal(ch)
            };

            let (min, max) = match chars.get(i) {
                Some('*') => {
                    i += 1;
                    (0, None)
                }
                Some('+') => {
                    i += 1;
                    (1, None)
                }
                Some('?') => {
                    i += 1;
                    (0, Some(1))
                }
                _ => (1, Some(1)),
            };
            atoms.push(Atom { matcher, min, max });
        }
        Ok(Self {
            anchored_start,
            anchored_end,
            atoms,
        })
    }

    /// Evaluates match in O(n * m) using DP over character positions (zero backtracking).
    pub fn is_match(&self, haystack: &str) -> bool {
        let text: Vec<char> = haystack.chars().collect();
        let start_positions: Box<dyn Iterator<Item = usize>> = if self.anchored_start {
            Box::new(std::iter::once(0))
        } else {
            Box::new(0..=text.len())
        };
        for start in start_positions {
            if self.matches_from(&text, start) {
                return true;
            }
        }
        false
    }

    fn matches_from(&self, text: &[char], start: usize) -> bool {
        let len = text.len();
        let mut reachable = vec![false; len + 1];
        reachable[start] = true;
        for atom in &self.atoms {
            let mut next = vec![false; len + 1];
            for pos in start..=len {
                if !reachable[pos] {
                    continue;
                }
                if atom.min == 0 {
                    next[pos] = true;
                }
                let mut cur = pos;
                let mut matched = 0usize;
                while cur < len && atom.matcher.matches(text[cur]) {
                    cur += 1;
                    matched += 1;
                    if matched >= atom.min {
                        next[cur] = true;
                    }
                    if let Some(lim) = atom.max
                        && matched >= lim
                    {
                        break;
                    }
                }
            }
            reachable = next;
            if !reachable.iter().any(|&v| v) {
                return false;
            }
        }
        if self.anchored_end {
            reachable[len]
        } else {
            reachable.iter().any(|&v| v)
        }
    }
}

/// Parses a P1 search box string according to `AC-16.9` rules:
/// - Quoted spans (`"..."`) stay literal text (including `@` and `/`, with `\"` and `\\` escapes).
/// - Unquoted `@pin`, `@today`, `@3d`, `@7d`, `@app:<name>` act as whole-token filters.
/// - Negation `-` applies to filters (`-@pin`) and free text terms (`-foo`).
/// - Unquoted `/pattern/` is validated as a bounded regex (`AC-16.1`, `AC-16.3`).
/// - Unknown `@tokens` remain literal text.
pub fn parse_query(raw: &str) -> ParsedQuery {
    let mut parsed = ParsedQuery::default();
    let mut terms = Vec::new();
    let mut chars = raw.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut literal = String::new();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(escaped) = chars.next() {
                        literal.push(escaped);
                    }
                } else if c == '"' {
                    break;
                } else {
                    literal.push(c);
                }
            }
            if !literal.is_empty() {
                terms.push(literal);
            }
            continue;
        }

        let mut token = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                break;
            }
            token.push(c);
            chars.next();
        }
        if token.len() >= 2 && token.starts_with('/') && token.ends_with('/') {
            let pat = &token[1..token.len() - 1];
            match BoundedRegex::compile(pat) {
                Ok(_) => parsed.regex_pattern = Some(pat.to_owned()),
                Err(err) => parsed.regex_error = Some(err),
            }
            continue;
        }
        if let Some(pat) = token.strip_prefix('~')
            && !pat.is_empty()
        {
            match BoundedRegex::compile(pat) {
                Ok(_) => parsed.regex_pattern = Some(pat.to_owned()),
                Err(err) => parsed.regex_error = Some(err),
            }
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("@app:") && token.len() > 5 {
            parsed.source_app = Some(token[5..].to_owned());
            continue;
        }
        match lower.as_str() {
            "#text" | "@text" => parsed.kind_filter = Some(ClipKindFilter::Text),
            "#img" | "@img" => parsed.kind_filter = Some(ClipKindFilter::Image),
            "#file" | "@file" => parsed.kind_filter = Some(ClipKindFilter::File),
            "#doc" | "@doc" => parsed.kind_filter = Some(ClipKindFilter::Docs),
            "#url" | "@url" => parsed.kind_filter = Some(ClipKindFilter::Url),
            "#code" | "@code" => parsed.kind_filter = Some(ClipKindFilter::Code),
            "#color" | "@color" => parsed.kind_filter = Some(ClipKindFilter::Color),
            "#table" | "@table" => parsed.kind_filter = Some(ClipKindFilter::Table),
            "#num" | "@num" => parsed.kind_filter = Some(ClipKindFilter::Numbers),
            "#contact" | "@contact" => parsed.kind_filter = Some(ClipKindFilter::Contacts),
            "#fav" | "#pin" | "@fav" | "@pin" => parsed.pinned_only = true,
            "-#fav" | "-#pin" | "-@fav" | "-@pin" => parsed.exclude_pinned = true,
            "@today" => parsed.since_days = Some(1),
            "@3d" => parsed.since_days = Some(3),
            "@7d" => parsed.since_days = Some(7),
            _ if token.starts_with('-') && token.len() > 1 => {
                parsed.excluded_terms.push(lower[1..].to_owned());
            }
            _ => terms.push(token),
        }
    }

    parsed.text = terms.join(" ");
    parsed
}

/// Applies client-side `AC-16.9` post-filters (negation & bounded regex) while keeping
/// sensitive items excluded from text/regex predicates.
pub fn filter_items(items: Vec<ClipSummaryDto>, parsed: &ParsedQuery) -> Vec<ClipSummaryDto> {
    let compiled = parsed
        .regex_pattern
        .as_deref()
        .and_then(|p| BoundedRegex::compile(p).ok());
    if !parsed.exclude_pinned
        && parsed.kind_filter.is_none()
        && parsed.excluded_terms.is_empty()
        && compiled.is_none()
    {
        return items;
    }
    items
        .into_iter()
        .filter(|item| {
            if parsed.exclude_pinned && item.pinned {
                return false;
            }
            if let Some(kf) = parsed.kind_filter
                && !kf.matches_item(item)
            {
                return false;
            }
            if !parsed.excluded_terms.is_empty() || compiled.is_some() {
                if item.is_sensitive {
                    return false;
                }
                let lower = item.preview.to_ascii_lowercase();
                if parsed
                    .excluded_terms
                    .iter()
                    .any(|term| lower.contains(term.as_str()))
                {
                    return false;
                }
                if let Some(re) = &compiled
                    && !re.is_match(&item.preview)
                {
                    return false;
                }
            }
            true
        })
        .collect()
}

/// Actionable popup status priority (English default UI per AGENTS.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupStatus {
    Ready,
    EmptyHistory,
    NoMatches,
    Disconnected,
    Error(String),
}

/// Maximum finite capacity of the single shared Paste / Form-Fill Queue (`P2-04`, `AC-10.5`, `NEG-25`).
pub const MAX_QUEUE_LEN: usize = 20;

/// Single shared ordered FIFO Paste Queue (`FR-10`, `FR-27`, `AC-10.5`).
/// Rejects enqueue at capacity without mutating order, ignores new clipboard copies,
/// and advances ONLY on explicit version-matched confirmation after `InsertionState::Full`.
/// Why the head step of `PasteQueue` could not be confirmed as accepted (`P2-06` / `NEG-25`/`NEG-26`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownPasteReason {
    Unknown,
    Partial,
    Zero,
    NotAttempted,
    TargetChanged,
    IpcError,
}

impl UnknownPasteReason {
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Unknown => "paste unclear",
            Self::Partial => "partial input sent",
            Self::Zero => "no input sent",
            Self::NotAttempted => "blocked or not sent",
            Self::TargetChanged => "target window changed",
            Self::IpcError => "connection interrupted",
        }
    }
}

/// Unresolved head step awaiting explicit user confirmation (`Mark Pasted →`, `Skip`, `Copy Only`, `Clear`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingQueueResolution {
    pub queue_version: u64,
    pub clip_id: u64,
    pub operation_id: u64,
    pub target_hwnd: u64,
    pub target_pid: u32,
    pub reason: UnknownPasteReason,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PasteQueue {
    version: u64,
    items: Vec<u64>,
    pending: Option<PendingQueueResolution>,
}

impl PasteQueue {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn peek(&self) -> Option<u64> {
        self.items.first().copied()
    }

    pub fn pending(&self) -> Option<&PendingQueueResolution> {
        self.pending.as_ref()
    }

    /// Records an unresolved paste attempt on the queue head without auto-advancing or retrying.
    /// Rejects stale `(queue_version, clip_id)` pairs (`NEG-25`/`NEG-26`).
    pub fn mark_pending(&mut self, step: PendingQueueResolution) -> bool {
        if self.version != step.queue_version || self.items.first().copied() != Some(step.clip_id) {
            return false;
        }
        self.pending = Some(step);
        true
    }

    /// Marks the pending step as `TargetChanged` when foreground target or reconnect peer shifted.
    pub fn mark_pending_target_changed(&mut self, current_hwnd: u64, current_pid: u32) {
        if let Some(p) = self.pending.as_mut()
            && (p.target_hwnd != current_hwnd || p.target_pid != current_pid)
        {
            p.reason = UnknownPasteReason::TargetChanged;
        }
    }

    /// Marks the pending step explicitly as `IpcError` on disconnect/reconnect without replaying.
    pub fn mark_pending_interrupted(&mut self) {
        if let Some(p) = self.pending.as_mut() {
            p.reason = UnknownPasteReason::IpcError;
        }
    }

    /// Explicitly confirms the pending head step was pasted manually and advances without dispatching input.
    pub fn resolve_pending_pasted(
        &mut self,
        expected_version: u64,
        clip_id: u64,
        operation_id: u64,
    ) -> bool {
        self.resolve_pending_inner(expected_version, clip_id, operation_id)
    }

    /// Explicitly skips the pending head step without claiming it was pasted.
    pub fn resolve_pending_skip(
        &mut self,
        expected_version: u64,
        clip_id: u64,
        operation_id: u64,
    ) -> bool {
        self.resolve_pending_inner(expected_version, clip_id, operation_id)
    }

    fn resolve_pending_inner(
        &mut self,
        expected_version: u64,
        clip_id: u64,
        operation_id: u64,
    ) -> bool {
        let Some(p) = self.pending else {
            return false;
        };
        if p.queue_version != expected_version
            || p.clip_id != clip_id
            || p.operation_id != operation_id
            || self.version != expected_version
            || self.items.first().copied() != Some(clip_id)
        {
            return false;
        }
        self.pending = None;
        self.items.remove(0);
        self.version = self.version.saturating_add(1);
        true
    }

    /// Returns the 1-based queue ordinal (`#1`, `#2`, ...) if `clip_id` is queued.
    pub fn position_of(&self, clip_id: u64) -> Option<usize> {
        self.items
            .iter()
            .position(|&id| id == clip_id)
            .map(|i| i + 1)
    }

    /// Adds `clip_id` if not present (rejecting at `MAX_QUEUE_LEN`), or removes it if already queued.
    /// Returns `Ok(Some(ordinal))` when added, `Ok(None)` when removed, `Err` when full.
    pub fn toggle(&mut self, clip_id: u64) -> Result<Option<usize>, &'static str> {
        if let Some(pos) = self.items.iter().position(|&id| id == clip_id) {
            self.items.remove(pos);
            if pos == 0 {
                self.pending = None;
            }
            self.version = self.version.saturating_add(1);
            return Ok(None);
        }
        if self.items.len() >= MAX_QUEUE_LEN {
            return Err("Queue full (max 20)");
        }
        self.items.push(clip_id);
        self.version = self.version.saturating_add(1);
        Ok(Some(self.items.len()))
    }

    /// Advances the head ONLY when `expected_version` and `clip_id` still match (`AC-27.2`)
    /// and no unresolved pending confirmation is blocking the queue.
    pub fn advance_if_matches(&mut self, expected_version: u64, clip_id: u64) -> bool {
        if self.pending.is_some()
            || self.version != expected_version
            || self.items.first().copied() != Some(clip_id)
        {
            return false;
        }
        self.items.remove(0);
        self.version = self.version.saturating_add(1);
        true
    }

    /// Clears all queued items and bumps version so any stale in-flight result is ignored.
    pub fn clear(&mut self) {
        if !self.items.is_empty() || self.pending.is_some() {
            self.items.clear();
            self.pending = None;
            self.version = self.version.saturating_add(1);
        }
    }
}

/// Active top-level tab in the popup (`[★] History ▾ | Sessions | Templates`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    #[default]
    History,
    Pinned,
    Sessions,
    Templates,
}

/// UI-owned state for the compact History popup.
#[derive(Debug)]
pub struct PopupState {
    pub revision: u64,
    pub search_generation: u64,
    pub capture: CaptureMode,
    pub paused_until_ms: Option<i64>,
    pub autostart_enabled: bool,
    pub locale: String,
    pub privacy_blur: bool,
    pub sort_most_used: bool,
    pub mini_mode: bool,
    pub active_tab: ActiveTab,
    pub category_filter: Option<ClipKindFilter>,
    pub category_bar_open: bool,
    pub category_counts: CategoryCounts,
    pub sessions: Vec<SessionSummaryDto>,
    pub selected_session_id: Option<u64>,
    pub hover_session_id: Option<u64>,
    pub active_session: Option<SessionSummaryDto>,
    pub templates: Vec<TemplateDto>,
    pub selected_template_id: Option<u64>,
    pub hover_template_id: Option<u64>,
    pub queue: PasteQueue,
    pub multi_selected: Vec<u64>,
    pub query: String,
    pub query_error: Option<String>,
    pub notice: Option<String>,
    pub items: Vec<ClipSummaryDto>,
    pub has_more_items: bool,
    pub selected_id: Option<u64>,
    pub hover_id: Option<u64>,
    pub scroll_offset: usize,
    pub status: PopupStatus,
}

impl Default for PopupState {
    fn default() -> Self {
        Self {
            revision: 0,
            search_generation: 0,
            capture: CaptureMode::Disabled,
            paused_until_ms: None,
            autostart_enabled: false,
            locale: "en".to_owned(),
            privacy_blur: false,
            sort_most_used: false,
            mini_mode: false,
            active_tab: ActiveTab::History,
            category_filter: None,
            category_bar_open: false,
            category_counts: CategoryCounts::default(),
            sessions: Vec::new(),
            selected_session_id: None,
            hover_session_id: None,
            active_session: None,
            templates: Vec::new(),
            selected_template_id: None,
            hover_template_id: None,
            queue: PasteQueue::default(),
            multi_selected: Vec::new(),
            query: String::new(),
            query_error: None,
            notice: None,
            items: Vec::new(),
            has_more_items: false,
            selected_id: None,
            hover_id: None,
            scroll_offset: 0,
            status: PopupStatus::EmptyHistory,
        }
    }
}

impl PopupState {
    /// Resolves the effective content-category filter without conflicting with search-bar
    /// `#kind` tokens: an explicit `#img`/`#url`/etc. in the search bar takes precedence,
    /// otherwise the selected category pill applies alongside all search keywords/operators.
    pub fn effective_kind_filter(&self, parsed: &ParsedQuery) -> Option<ClipKindFilter> {
        parsed.kind_filter.or(self.category_filter)
    }

    pub fn is_id(&self) -> bool {
        self.locale == "id"
    }

    /// Advances query generation so stale responses can be ignored (`NEG-33`).
    pub fn next_search_generation(&mut self) -> u64 {
        self.search_generation = self.search_generation.saturating_add(1);
        self.search_generation
    }

    /// Installs a fresh page if `gen` matches the latest query (`NEG-33`),
    /// preserving `selected_id` by identity (`NEG-47`).
    pub fn apply_page_for_generation(
        &mut self,
        generation: u64,
        revision: u64,
        items: Vec<ClipSummaryDto>,
    ) {
        if generation < self.search_generation {
            return;
        }
        self.apply_page(revision, items);
    }

    /// Installs a fresh page while preserving `selected_id` by identity (`NEG-47`).
    /// Falls back to the first visible row only if the prior ID is no longer present.
    pub fn apply_page(&mut self, revision: u64, items: Vec<ClipSummaryDto>) {
        self.revision = revision;
        self.items = items;
        if let Some(sel) = self.selected_id
            && !self.items.iter().any(|item| item.id == sel)
        {
            self.selected_id = self.items.first().map(|item| item.id);
        } else if self.selected_id.is_none() {
            self.selected_id = self.items.first().map(|item| item.id);
        }
        if let Some(hov) = self.hover_id
            && !self.items.iter().any(|item| item.id == hov)
        {
            self.hover_id = None;
        }
        if self.scroll_offset >= self.items.len() {
            self.scroll_offset = 0;
        }
        self.status = if self.items.is_empty() {
            if self.query.trim().is_empty() {
                PopupStatus::EmptyHistory
            } else {
                PopupStatus::NoMatches
            }
        } else {
            PopupStatus::Ready
        };
    }

    /// Marks the daemon disconnected and hides stale rows until resynchronized.
    pub fn mark_disconnected(&mut self) {
        self.items.clear();
        self.selected_id = None;
        self.hover_id = None;
        self.scroll_offset = 0;
        self.status = PopupStatus::Disconnected;
    }

    /// Moves selection up (`delta = -1`) or down (`delta = 1`) and keeps it in view.
    pub fn move_selection(&mut self, delta: isize, visible_rows: usize) {
        if self.items.is_empty() {
            self.selected_id = None;
            self.scroll_offset = 0;
            return;
        }
        let current_idx = self
            .selected_id
            .and_then(|id| self.items.iter().position(|item| item.id == id))
            .unwrap_or(0) as isize;
        let max_idx = (self.items.len() - 1) as isize;
        let next_idx = (current_idx + delta).clamp(0, max_idx) as usize;
        self.selected_id = Some(self.items[next_idx].id);
        let cap = visible_rows.max(1);
        if next_idx < self.scroll_offset {
            self.scroll_offset = next_idx;
        } else if next_idx >= self.scroll_offset + cap {
            self.scroll_offset = next_idx + 1 - cap;
        }
    }

    /// Formats a UTC epoch millisecond timestamp as a quiet relative age string.
    pub fn format_relative_age(captured_ms: i64, now_ms: i64) -> String {
        let diff_secs = (now_ms.saturating_sub(captured_ms)).max(0) / 1_000;
        match diff_secs {
            0..=59 => "just now".to_owned(),
            60..=3_599 => format!("{}m ago", diff_secs / 60),
            3_600..=86_399 => format!("{}h ago", diff_secs / 3_600),
            _ => format!("{}d ago", diff_secs / 86_400),
        }
    }

    /// Returns the currently selected item summary, if any.
    pub fn selected_item(&self) -> Option<&ClipSummaryDto> {
        let id = self.selected_id?;
        self.items.iter().find(|item| item.id == id)
    }

    /// Returns a concise English empty/recovery message for the main list area.
    pub fn status_message(&self) -> String {
        match &self.status {
            PopupStatus::Disconnected => {
                "Clipvaz background service isn't running.\nClick Reconnect to restart it automatically."
                    .to_owned()
            }
            PopupStatus::Error(msg) => format!("Something went wrong: {msg}"),
            PopupStatus::EmptyHistory => match self.capture {
                CaptureMode::Disabled => {
                    "Clipboard history is turned off.\nTurn it on to keep items you copy locally on this PC."
                        .to_owned()
                }
                CaptureMode::Active => {
                    if self.active_tab == ActiveTab::Pinned {
                        "No favorites yet.\nSelect any clip and press P to keep it here.".to_owned()
                    } else {
                        "History is empty.\nCopy text in any app to see it here.".to_owned()
                    }
                }
            },
            PopupStatus::NoMatches => {
                if self.active_tab == ActiveTab::Pinned {
                    "No matching favorites.\nClear search to view favorites.".to_owned()
                } else {
                    "No matching clips.\nClear search to view history.".to_owned()
                }
            }
            PopupStatus::Ready => String::new(),
        }
    }

    /// Returns a compact single-line footer hint (never duplicates the empty state).
    pub fn footer_hint(&self) -> String {
        match &self.status {
            PopupStatus::Disconnected => "Disconnected · F5 reconnect · Esc close".to_owned(),
            PopupStatus::Error(_) => "F5 retry · Esc close".to_owned(),
            PopupStatus::EmptyHistory => match self.capture {
                CaptureMode::Disabled => "Capture off · E enable · Esc close".to_owned(),
                CaptureMode::Active => "Capture on · F5 refresh · Esc close".to_owned(),
            },
            PopupStatus::NoMatches => "0 matches · Esc close".to_owned(),
            PopupStatus::Ready => format!(
                "{} clips · Enter paste · Space preview · ? help",
                self.items.len()
            ),
        }
    }
}

/// Returns true if `exe_name` belongs to a Windows terminal/shell host (`FR-11`, `AC-11.2`).
pub fn is_terminal_exe(exe_name: &str) -> bool {
    let base = exe_name
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "wt.exe"
            | "windowsterminal.exe"
            | "pwsh.exe"
            | "powershell.exe"
            | "cmd.exe"
            | "conhost.exe"
            | "mintty.exe"
            | "wezterm-gui.exe"
            | "alacritty.exe"
    )
}

/// Flattens multiline text into a single safe line for shell/terminal paste (`AC-11.2`).
/// Removes raw CR/LF newlines so intermediate lines cannot auto-execute.
#[cfg(test)]
pub fn flatten_for_terminal(text: &str) -> String {
    text.split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Shell-aware Safe Paste (1-Line): strips trailing newlines, merges shell line continuations
/// (`^` for CMD, `` ` `` for PowerShell, `\` for bash/WSL), and joins independent commands safely
/// with `&&` (or `;` for PowerShell) so multi-line snippets never auto-execute mid-paste.
pub fn flatten_for_terminal_shell(text: &str, target_exe: Option<&str>) -> String {
    let exe = target_exe
        .and_then(|p| p.rsplit(['\\', '/']).next())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_cmd = exe == "cmd.exe";
    let is_pwsh = exe == "pwsh.exe" || exe == "powershell.exe";
    let cont_char = if is_cmd {
        '^'
    } else if is_pwsh {
        '`'
    } else {
        '\\'
    };
    let joiner = if is_pwsh { "; " } else { " && " };

    let mut commands: Vec<String> = Vec::new();
    let mut current = String::new();
    for raw_line in text.split(['\r', '\n']) {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(stripped) = line.strip_suffix(cont_char) {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(stripped.trim_end());
        } else if !current.is_empty() {
            current.push(' ');
            current.push_str(line);
            commands.push(std::mem::take(&mut current));
        } else {
            commands.push(line.to_owned());
        }
    }
    if !current.is_empty() {
        commands.push(current);
    }
    commands.join(joiner)
}

/// Normalizes text to clean plain text (`Shift+Enter` Plain Text mode, `P2-02`):
/// normalizes CRLF/CR to LF and strips non-printable control characters except `\n` and `\t`.
pub fn normalize_plain_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .chars()
        .filter(|&ch| ch == '\n' || ch == '\t' || !ch.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipvaz_protocol::WireClipKind;

    fn sample(id: u64, text: &str) -> ClipSummaryDto {
        ClipSummaryDto {
            id,
            kind: WireClipKind::Text,
            preview: text.to_owned(),
            pinned: false,
            use_count: 1,
            latest_ms: id as i64 * 100,
            is_sensitive: false,
            source_app: None,
            source_ref: None,
            source_title: None,
            note: None,
            workspace_id: String::new(),
            is_global: false,
        }
    }

    #[test]
    fn parse_query_handles_reserved_tokens_quotes_and_unknown_at() {
        assert_eq!(
            parse_query("@pin @today @app:code jakarta -draft /inv-[0-9]+/"),
            ParsedQuery {
                text: "jakarta".to_owned(),
                excluded_terms: vec!["draft".to_owned()],
                pinned_only: true,
                exclude_pinned: false,
                kind_filter: None,
                since_days: Some(1),
                source_app: Some("code".to_owned()),
                regex_pattern: Some("inv-[0-9]+".to_owned()),
                regex_error: None,
            }
        );
        // Quoted @pin and /regex/ stay literal text, never activate filter.
        assert_eq!(
            parse_query("\"@pin\" \"/[abc/\" @unknown -@pin"),
            ParsedQuery {
                text: "@pin /[abc/ @unknown".to_owned(),
                excluded_terms: Vec::new(),
                pinned_only: false,
                exclude_pinned: true,
                kind_filter: None,
                since_days: None,
                source_app: None,
                regex_pattern: None,
                regex_error: None,
            }
        );
        // Invalid regex reports an error without panicking (AC-16.3).
        let bad = parse_query("/[abc/");
        assert!(bad.regex_error.is_some());
        assert!(bad.regex_pattern.is_none());
    }

    #[test]
    fn bounded_regex_and_negation_filter_items_and_reject_stale_generation() {
        let mut s1 = sample(1, "invoice-42 final");
        s1.pinned = true;
        let s2 = sample(2, "invoice-99 draft");
        let s3 = sample(3, "invoice-77 final");
        let mut s4 = sample(4, "invoice-88 final");
        s4.is_sensitive = true;

        let parsed = parse_query("-@pin -draft /invoice-[0-9]+/");
        let filtered = filter_items(vec![s1, s2, s3.clone(), s4], &parsed);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, 3);

        // Stale response with older generation is ignored (NEG-33).
        let mut state = PopupState::default();
        let g1 = state.next_search_generation();
        let g2 = state.next_search_generation();
        state.apply_page_for_generation(g2, 2, vec![s3]);
        state.apply_page_for_generation(g1, 1, vec![sample(99, "stale")]);
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].id, 3);
    }

    #[test]
    fn apply_page_preserves_selected_id_across_reordering() {
        let mut state = PopupState::default();
        state.apply_page(1, vec![sample(10, "a"), sample(20, "b")]);
        state.move_selection(1, 7);
        assert_eq!(state.selected_id, Some(20));

        // New clip 30 arrives at index 0; selection must stay on ID 20 (NEG-47).
        state.apply_page(2, vec![sample(30, "c"), sample(10, "a"), sample(20, "b")]);
        assert_eq!(state.selected_id, Some(20));
    }

    #[test]
    fn relative_age_formats_cleanly() {
        assert_eq!(PopupState::format_relative_age(10_000, 35_000), "just now");
        assert_eq!(PopupState::format_relative_age(0, 180_000), "3m ago");
        assert_eq!(PopupState::format_relative_age(0, 7_200_000), "2h ago");
        assert_eq!(PopupState::format_relative_age(0, 172_800_000), "2d ago");
    }

    #[test]
    fn at_chips_autofill_and_multiline_estimation_work() {
        let parsed = parse_query("#fav @today @app:code hello");
        assert_eq!(parsed.active_chips(), vec!["#fav", "@today", "@app:code"]);
        let parsed_fav = parse_query("#fav -#fav");
        assert!(parsed_fav.pinned_only && parsed_fav.exclude_pinned);

        assert_eq!(suggest_at_completion("@f"), Some(("@fav", "av")));
        assert_eq!(suggest_at_completion("@p"), Some(("@pin", "in")));
        assert_eq!(suggest_at_completion("foo @t"), Some(("@today", "oday")));
        assert_eq!(suggest_at_completion("@a"), Some(("@app:", "pp:")));
        assert_eq!(suggest_at_completion("@pin "), None);
        assert_eq!(
            apply_at_completion("hello @p"),
            Some("hello @pin ".to_owned())
        );
        assert_eq!(apply_at_completion("@a"), Some("@app:".to_owned()));

        assert_eq!(estimate_preview_lines("short line", 40), (1, false));
        assert_eq!(estimate_preview_lines("line 1\nline 2", 40), (2, false));
        assert_eq!(
            estimate_preview_lines("line 1\nline 2\nline 3", 40),
            (3, false)
        );
        assert_eq!(
            estimate_preview_lines("line 1\nline 2\nline 3\nline 4", 40),
            (4, false)
        );
        assert_eq!(
            estimate_preview_lines("line 1\nline 2\nline 3\nline 4\nline 5", 40),
            (4, true)
        );
        assert_eq!(estimate_preview_lines(&"a".repeat(170), 40), (4, true));
    }

    #[test]
    fn disconnect_clears_stale_rows_and_reports_recovery() {
        let mut state = PopupState::default();
        state.apply_page(1, vec![sample(10, "a")]);
        state.mark_disconnected();
        assert!(state.items.is_empty());
        assert_eq!(state.selected_id, None);
        assert!(
            state
                .status_message()
                .contains("Clipvaz background service")
        );
    }

    #[test]
    fn terminal_detection_flatten_and_plain_text_normalization_work() {
        assert!(is_terminal_exe("wt.exe"));
        assert!(is_terminal_exe(
            "C:\\Program Files\\PowerShell\\7\\pwsh.exe"
        ));
        assert!(is_terminal_exe("WindowsTerminal.exe"));
        assert!(is_terminal_exe("CMD.EXE"));
        assert!(!is_terminal_exe("notepad.exe"));
        assert!(!is_terminal_exe("Code.exe"));

        assert_eq!(
            flatten_for_terminal("echo hello\r\n  rm -rf /tmp/test  \n\n  ls -la\n"),
            "echo hello rm -rf /tmp/test ls -la"
        );
        assert!(!flatten_for_terminal("a\nb\rc").contains(['\r', '\n']));
        assert_eq!(
            flatten_for_terminal_shell(
                "curl -X GET \\\n  https://a.test\necho done",
                Some("wt.exe")
            ),
            "curl -X GET https://a.test && echo done"
        );
        assert_eq!(
            flatten_for_terminal_shell(
                "Get-ChildItem `\n  -Force\nWrite-Host ok",
                Some("pwsh.exe")
            ),
            "Get-ChildItem -Force; Write-Host ok"
        );
        assert_eq!(
            flatten_for_terminal_shell("dir ^\n  /w\necho ok", Some("cmd.exe")),
            "dir /w && echo ok"
        );

        assert_eq!(
            normalize_plain_text("hello\r\nworld\x07\t!\rnext"),
            "hello\nworld\t!\nnext"
        );
    }

    #[test]
    fn paste_queue_enforces_capacity_version_and_preserves_order_on_new_copies() {
        let mut q = PasteQueue::default();
        for id in 1..=(MAX_QUEUE_LEN as u64) {
            assert_eq!(q.toggle(id), Ok(Some(id as usize)));
        }
        // Capacity rejection preserves existing order (`NEG-25`).
        assert!(q.toggle(999).is_err());
        assert_eq!(q.len(), MAX_QUEUE_LEN);
        assert_eq!(q.peek(), Some(1));
        assert_eq!(q.position_of(1), Some(1));
        assert_eq!(q.position_of(20), Some(20));

        // Stale version never advances the queue (`AC-27.2`).
        let ver = q.version();
        assert!(!q.advance_if_matches(ver.saturating_sub(1), 1));
        assert_eq!(q.peek(), Some(1));

        // Matching version advances cleanly.
        assert!(q.advance_if_matches(ver, 1));
        assert_eq!(q.peek(), Some(2));
        assert_eq!(q.len(), MAX_QUEUE_LEN - 1);

        // New clipboard copies (`apply_page`) never alter the active queue (`P2-04`).
        let mut state = PopupState {
            queue: q,
            ..Default::default()
        };
        state.apply_page(5, vec![sample(500, "brand new copy")]);
        assert_eq!(state.queue.peek(), Some(2));
        assert_eq!(state.queue.len(), MAX_QUEUE_LEN - 1);

        // Clear cancels cleanly and bumps version.
        let v_before_clear = state.queue.version();
        state.queue.clear();
        assert!(state.queue.is_empty());
        assert!(state.queue.version() > v_before_clear);
    }

    #[test]
    fn paste_queue_pending_resolution_blocks_double_advance_and_stale_confirm() {
        let mut q = PasteQueue::default();
        assert_eq!(q.toggle(10), Ok(Some(1)));
        assert_eq!(q.toggle(11), Ok(Some(2)));
        let v0 = q.version();

        // Stale mark_pending rejected.
        assert!(!q.mark_pending(PendingQueueResolution {
            queue_version: v0.saturating_sub(1),
            clip_id: 10,
            operation_id: 100,
            target_hwnd: 1,
            target_pid: 42,
            reason: UnknownPasteReason::Unknown,
        }));
        assert!(q.pending().is_none());

        // Matching mark_pending blocks blind auto-advance (`NEG-25`/`NEG-26`).
        assert!(q.mark_pending(PendingQueueResolution {
            queue_version: v0,
            clip_id: 10,
            operation_id: 101,
            target_hwnd: 1,
            target_pid: 42,
            reason: UnknownPasteReason::Partial,
        }));
        assert!(!q.advance_if_matches(v0, 10));
        assert_eq!(q.peek(), Some(10));

        // Target change and reconnect switch reason without replaying or advancing.
        q.mark_pending_target_changed(2, 99);
        assert_eq!(
            q.pending().map(|p| p.reason),
            Some(UnknownPasteReason::TargetChanged)
        );
        q.mark_pending_interrupted();
        assert_eq!(
            q.pending().map(|p| p.reason),
            Some(UnknownPasteReason::IpcError)
        );

        // Stale operation_id / wrong clip_id / wrong version never advance head.
        assert!(!q.resolve_pending_pasted(v0, 10, 999));
        assert!(!q.resolve_pending_pasted(v0, 11, 101));
        assert!(!q.resolve_pending_skip(v0.saturating_add(1), 10, 101));
        assert_eq!(q.peek(), Some(10));

        // Explicit Mark Pasted advances exactly once and clears pending.
        assert!(q.resolve_pending_pasted(v0, 10, 101));
        assert!(q.pending().is_none());
        assert_eq!(q.peek(), Some(11));
        let v1 = q.version();
        assert!(v1 > v0);

        // Second identical-workflow field can be explicitly skipped after unknown.
        assert!(q.mark_pending(PendingQueueResolution {
            queue_version: v1,
            clip_id: 11,
            operation_id: 102,
            target_hwnd: 2,
            target_pid: 99,
            reason: UnknownPasteReason::Zero,
        }));
        assert!(q.resolve_pending_skip(v1, 11, 102));
        assert!(q.is_empty());
        assert!(q.pending().is_none());

        // Clear + recreate invalidates old pending confirmation (`NEG-26`).
        assert_eq!(q.toggle(10), Ok(Some(1)));
        let v2 = q.version();
        assert!(q.mark_pending(PendingQueueResolution {
            queue_version: v2,
            clip_id: 10,
            operation_id: 103,
            target_hwnd: 2,
            target_pid: 99,
            reason: UnknownPasteReason::Unknown,
        }));
        q.clear();
        assert_eq!(q.toggle(10), Ok(Some(1)));
        assert!(q.pending().is_none());
        assert!(!q.resolve_pending_pasted(v2, 10, 103));
        assert_eq!(q.peek(), Some(10));
    }

    #[test]
    fn locale_flag_switches_between_indonesian_and_english_fallback() {
        let mut s = PopupState::default();
        assert!(!s.is_id());
        s.locale = "id".to_owned();
        assert!(s.is_id());
        s.locale = "en".to_owned();
        assert!(!s.is_id());
        s.locale = "fr".to_owned();
        assert!(!s.is_id());
    }

    #[test]
    fn case_insensitive_at_filters_and_bg_op_tracker_handle_races_and_timeouts() {
        let p = parse_query("#IMG @Today @APP:Code.exe -#Fav ~^INV-[0-9]+ report");
        assert_eq!(p.kind_filter, Some(ClipKindFilter::Image));
        assert_eq!(p.since_days, Some(1));
        assert_eq!(p.source_app.as_deref(), Some("Code.exe"));
        assert!(p.exclude_pinned);
        assert_eq!(p.regex_pattern.as_deref(), Some("^INV-[0-9]+"));
        assert_eq!(p.text, "report");

        // Anti-double-trigger, stale request-ID rejection, cancel, and timeout reset.
        let mut tracker = BgOpTracker::default();
        let id1 = tracker.begin().expect("first op starts");
        assert!(tracker.begin().is_none(), "double-trigger must be blocked");
        assert!(tracker.is_active_id(id1));
        assert!(!tracker.is_active_id(id1 + 99));
        assert!(!tracker.is_timed_out(5_000, 30_000));
        assert!(tracker.is_timed_out(30_000, 30_000));

        // Cancelling clears active state and prevents stale id1 from committing.
        tracker.finish_or_cancel();
        assert!(!tracker.is_active_id(id1));
        let id2 = tracker.begin().expect("new op starts after cancel");
        assert!(id2 > id1);
        assert!(!tracker.is_active_id(id1));
        assert!(tracker.is_active_id(id2));

        // PlaceholderAnimator cycles cleanly with cubic ease-out and settles to idle.
        let mut anim = PlaceholderAnimator::default();
        assert!(anim.prev_text(false).is_none());
        let first = anim.current_text(false);
        anim.advance();
        assert_eq!(anim.prev_text(false), Some(first));
        assert_ne!(anim.current_text(false), first);
        assert!(anim.step(0.25));
        assert!(anim.eased() > 0.25 && anim.eased() < 1.0);
        while anim.step(0.25) {}
        assert!(anim.prev_text(false).is_none());
        assert_eq!(anim.eased(), 1.0);
    }
}

/// Pure request-ID & in-flight state tracker for non-blocking background UI operations.
/// Prevents double-triggers, rejects stale async responses, and enforces bounded timeouts.
#[derive(Debug, Default)]
pub struct BgOpTracker {
    next_id: u64,
    active_id: Option<u64>,
}

impl BgOpTracker {
    /// Starts a new operation if none is currently in flight. Returns `None` on double-trigger.
    pub fn begin(&mut self) -> Option<u64> {
        if self.active_id.is_some() {
            return None;
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.active_id = Some(self.next_id);
        Some(self.next_id)
    }

    /// Returns `true` only if `op_id` matches the currently active in-flight operation.
    pub fn is_active_id(&self, op_id: u64) -> bool {
        self.active_id == Some(op_id)
    }

    /// Returns `true` when an in-flight operation has exceeded `timeout_ms`.
    pub fn is_timed_out(&self, elapsed_ms: u128, timeout_ms: u128) -> bool {
        self.active_id.is_some() && elapsed_ms >= timeout_ms
    }

    /// Clears the active in-flight state on completion, error, timeout, or cancellation.
    pub fn finish_or_cancel(&mut self) {
        self.active_id = None;
    }
}

const PLACEHOLDER_HINTS_EN: &[&str] = &[
    "Search clips or type ? for help...",
    "Pick a color: /pick",
    "Grab text from screen: /ocr",
    "Calculate: 145000 * 1.11",
    "Convert: 75 kg to lb",
    "Filter: #img  #url  #fav",
    "By app or date: @today  @app:Code",
    "Quick tools: /uuid  /pass  /note",
];

const PLACEHOLDER_HINTS_ID: &[&str] = &[
    "Cari riwayat atau ketik ? untuk bantuan...",
    "Ambil warna layar: /pick",
    "Ambil teks dari layar: /ocr",
    "Hitung cepat: 145000 * 1.11",
    "Konversi: 75 kg to lb",
    "Filter: #img  #url  #fav",
    "Aplikasi/tanggal: @today  @app:Code",
    "Alat cepat: /uuid  /pass  /note",
];

/// Pure state machine driving the rotating search placeholder slide + fade transition.
#[derive(Debug, Clone)]
pub struct PlaceholderAnimator {
    index: usize,
    prev_index: Option<usize>,
    progress: f32,
}

impl Default for PlaceholderAnimator {
    fn default() -> Self {
        Self {
            index: 0,
            prev_index: None,
            progress: 1.0,
        }
    }
}

impl PlaceholderAnimator {
    /// Starts transitioning to the next hint in the rotating catalog.
    pub fn advance(&mut self) {
        let len = PLACEHOLDER_HINTS_EN.len();
        self.prev_index = Some(self.index);
        self.index = (self.index + 1) % len;
        self.progress = 0.0;
    }

    /// Advances the slide/fade animation by `dt_norm` (`0.0..=1.0`).
    /// Returns `true` while still animating, or `false` once settled (timer can be stopped).
    pub fn step(&mut self, dt_norm: f32) -> bool {
        if self.prev_index.is_none() {
            self.progress = 1.0;
            return false;
        }
        self.progress = (self.progress + dt_norm).min(1.0);
        if self.progress >= 1.0 {
            self.prev_index = None;
            return false;
        }
        true
    }

    /// Cubic ease-out curve (`1 - (1 - t)^3`) for smooth physical motion.
    pub fn eased(&self) -> f32 {
        let inv = 1.0 - self.progress.clamp(0.0, 1.0);
        1.0 - inv * inv * inv
    }

    pub fn current_text(&self, is_id: bool) -> &'static str {
        let list = if is_id {
            PLACEHOLDER_HINTS_ID
        } else {
            PLACEHOLDER_HINTS_EN
        };
        list[self.index % list.len()]
    }

    pub fn prev_text(&self, is_id: bool) -> Option<&'static str> {
        let prev = self.prev_index?;
        let list = if is_id {
            PLACEHOLDER_HINTS_ID
        } else {
            PLACEHOLDER_HINTS_EN
        };
        Some(list[prev % list.len()])
    }

    /// Static hint shown while the search box is not focused (pressing `Space` or `/` focuses it).
    pub const fn unfocused_text(is_id: bool) -> &'static str {
        if is_id {
            "Tekan Space untuk cari / perintah"
        } else {
            "Press Space for search / commands"
        }
    }
}

#[cfg(test)]
mod category_filter_tests {
    use super::*;

    fn mk(id: u64, kind: WireClipKind, preview: &str) -> ClipSummaryDto {
        ClipSummaryDto {
            id,
            kind,
            preview: preview.to_owned(),
            pinned: false,
            is_sensitive: false,
            source_app: None,
            source_ref: None,
            source_title: None,
            note: None,
            use_count: 1,
            latest_ms: 1_700_000_000_000 + id as i64,
            workspace_id: String::new(),
            is_global: false,
        }
    }

    #[test]
    fn strip_kind_tokens_preserves_search_text_and_other_operators() {
        assert_eq!(
            strip_kind_tokens_from_query("invoice #img @app:edge -draft"),
            "invoice @app:edge -draft"
        );
        assert_eq!(
            strip_kind_tokens_from_query("#url @code #text #color #table"),
            ""
        );
        assert_eq!(strip_kind_tokens_from_query("plain search"), "plain search");
    }

    #[test]
    fn category_counts_and_effective_filter_do_not_conflict_with_search_bar() {
        let items = vec![
            mk(1, WireClipKind::Text, "hello world"),
            mk(2, WireClipKind::Image, "image.png"),
            mk(3, WireClipKind::Text, "https://example.com/invoice"),
            mk(4, WireClipKind::FileList, r"C:\docs\report.pdf"),
            mk(5, WireClipKind::Text, "#10B981"),
            mk(6, WireClipKind::Table, "a\tb\n1\t2"),
        ];
        let counts = CategoryCounts::from_items(&items);
        assert_eq!(counts.total, 6);
        assert_eq!(counts.image, 1);
        assert_eq!(counts.url, 1);
        assert_eq!(counts.file, 1);
        assert_eq!(counts.color, 1);
        assert_eq!(counts.table, 1);

        let mut st = PopupState {
            category_filter: Some(ClipKindFilter::Image),
            ..PopupState::default()
        };
        // Free-text query composes with category pill without conflict.
        let p_text = parse_query("invoice");
        assert_eq!(
            st.effective_kind_filter(&p_text),
            Some(ClipKindFilter::Image)
        );
        // Explicit `#url` in search bar overrides pill cleanly.
        let p_url = parse_query("invoice #url");
        assert_eq!(st.effective_kind_filter(&p_url), Some(ClipKindFilter::Url));
        // Clearing category pill restores unfiltered when search has no `#kind`.
        st.category_filter = None;
        assert_eq!(st.effective_kind_filter(&p_text), None);
    }

    #[test]
    fn all_ten_categories_filter_count_and_token_roundtrip() {
        let mut items = vec![
            mk(1, WireClipKind::Text, "plain greeting"),
            mk(2, WireClipKind::Image, "image.png"),
            mk(3, WireClipKind::FileList, "screenshot.png (+2 more)"),
            mk(4, WireClipKind::Text, "https://clipvaz.app/docs?id=1"),
            mk(5, WireClipKind::Text, "fn main() { println!(\"hi\"); }"),
            mk(6, WireClipKind::FileList, "spec.pdf (+1 more)"),
            mk(7, WireClipKind::Text, "#3b82f6"),
            mk(8, WireClipKind::Table, "col1\tcol2\n1\t2"),
            mk(9, WireClipKind::Text, "Rp 1.500.000"),
            mk(10, WireClipKind::Text, "0812-3456-7890"),
        ];
        let mut sens = mk(11, WireClipKind::Text, "https://secret.local");
        sens.is_sensitive = true;
        items.push(sens);

        let counts = CategoryCounts::from_items(&items);
        assert_eq!(counts.total, 11);
        for &kf in ClipKindFilter::ALL {
            assert!(
                counts.get(Some(kf)) >= 1,
                "category {kf:?} must have at least 1 matching item"
            );
            let q = format!("keep {}", kf.token());
            let parsed = parse_query(&q);
            assert_eq!(parsed.kind_filter, Some(kf), "token roundtrip for {kf:?}");
            assert_eq!(strip_kind_tokens_from_query(&q), "keep");
        }
        // Multi-file PNG and PDF match Images and Docs after suffix stripping.
        assert!(ClipKindFilter::Image.matches_item(&items[2]));
        assert!(ClipKindFilter::Docs.matches_item(&items[5]));
        // Sensitive URL never leaks into Links category.
        assert!(!ClipKindFilter::Url.matches_item(&items[10]));
        assert!(!ClipKindFilter::Contacts.matches_item(&items[8]));
        assert!(ClipKindFilter::Contacts.matches_item(&items[9]));
    }

    #[test]
    fn unfocused_placeholder_prompts_space_to_focus() {
        assert_eq!(
            PlaceholderAnimator::unfocused_text(false),
            "Press Space for search / commands"
        );
        assert_eq!(
            PlaceholderAnimator::unfocused_text(true),
            "Tekan Space untuk cari / perintah"
        );
    }
}
