//! Unicode-aware fuzzy & typo-tolerant search scorer for Clipvaz powered by `nucleo-matcher`.
//! Supports:
//! - Exact/prefix/word-boundary substring scoring (`1000+`)
//! - `nucleo-matcher` Smith-Waterman subsequence matching with Unicode normalization, smart-case,
//!   path-aware scoring (`MatchMode::Path` for `ClipKind::FileList`), and `fzf`/Nucleo pattern
//!   modifiers (`^prefix`, `suffix$`, `'exact`, `!exclude`, multi-term AND)
//! - Bounded 1-edit Damerau-Levenshtein typo tolerance (`invoce` -> `invoice`)
//! - Character match indices for UI highlight rendering.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// Maximum candidate bytes scanned per row (prevents unbounded work on giant clips).
const MAX_SCAN_BYTES: usize = 4096;
/// Maximum character indices returned for UI match highlighting.
const MAX_HIGHLIGHT_INDICES: usize = 64;

/// Selects standard prose/code matching or path-optimized matching (`FileList` clips).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchMode {
    #[default]
    Text,
    Path,
}

/// Reusable scratch buffers for scoring many candidates with zero per-row heap allocation.
pub struct FuzzyScorer {
    text_matcher: Matcher,
    path_matcher: Matcher,
    hay_buf: Vec<char>,
}

impl Default for FuzzyScorer {
    fn default() -> Self {
        Self::new()
    }
}

impl FuzzyScorer {
    pub fn new() -> Self {
        Self {
            text_matcher: Matcher::new(Config::DEFAULT),
            path_matcher: Matcher::new(Config::DEFAULT.match_paths()),
            hay_buf: Vec::with_capacity(256),
        }
    }

    /// Scores `query` against `candidate` in `MatchMode::Text`.
    pub fn score(&mut self, query: &str, candidate: &str) -> Option<u32> {
        self.score_with_mode(query, candidate, MatchMode::Text)
    }

    /// Scores `query` against `candidate` using the requested `MatchMode` (`Text` or `Path`).
    pub fn score_with_mode(
        &mut self,
        query: &str,
        candidate: &str,
        mode: MatchMode,
    ) -> Option<u32> {
        self.score_internal(query, candidate, mode, None)
    }

    /// Scores `query` against `candidate` and returns sorted char offsets (UTF-32 indices into
    /// `candidate`) suitable for UI match highlighting.
    pub fn score_with_indices(&mut self, query: &str, candidate: &str) -> Option<(u32, Vec<u32>)> {
        self.score_with_indices_mode(query, candidate, MatchMode::Text)
    }

    /// Mode-aware variant returning `(score, char_indices)` for UI match highlighting.
    pub fn score_with_indices_mode(
        &mut self,
        query: &str,
        candidate: &str,
        mode: MatchMode,
    ) -> Option<(u32, Vec<u32>)> {
        let mut indices = Vec::new();
        let score = self.score_internal(query, candidate, mode, Some(&mut indices))?;
        indices.sort_unstable();
        indices.dedup();
        indices.truncate(MAX_HIGHLIGHT_INDICES);
        Some((score, indices))
    }

    fn score_internal(
        &mut self,
        query: &str,
        candidate: &str,
        mode: MatchMode,
        mut out_indices: Option<&mut Vec<u32>>,
    ) -> Option<u32> {
        let trimmed = query.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return None;
        }
        let hay_slice = bounded_utf8_prefix(candidate, MAX_SCAN_BYTES);
        if hay_slice.is_empty() {
            return None;
        }

        let has_modifiers = has_nucleo_modifiers(trimmed);

        // 1. Exact case-insensitive substring (skipped when using `fzf`/Nucleo modifiers
        //    such as `^prefix`, `suffix$`, `'exact`, `!exclude`, or in `MatchMode::Path` where
        //    nucleo's path-bonus weighting should decide filename vs directory priority).
        if !has_modifiers && mode == MatchMode::Text {
            let q_lower = trimmed.to_lowercase();
            let hay_lower = hay_slice.to_lowercase();
            if let Some(byte_pos) = hay_lower.find(&q_lower) {
                let mut score = 1000u32;
                if byte_pos == 0 {
                    score += 200;
                } else if hay_lower[..byte_pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_alphanumeric())
                {
                    score += 120;
                }
                if let Some(ref mut idx) = out_indices
                    && hay_slice.chars().count() == hay_lower.chars().count()
                {
                    let start_char = hay_lower[..byte_pos].chars().count();
                    let match_chars = q_lower.chars().count();
                    for offset in 0..match_chars.min(MAX_HIGHLIGHT_INDICES) {
                        idx.push((start_char + offset) as u32);
                    }
                }
                return Some(score.saturating_sub((byte_pos.min(200)) as u32));
            }
        }

        // 2. `nucleo-matcher` optimal Smith-Waterman subsequence with Unicode normalization,
        //    path-aware scoring, and full `fzf` pattern syntax (`^`, `$`, `'`, `!`, multi-term AND).
        let pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
        self.hay_buf.clear();
        let hay_u32 = Utf32Str::new(hay_slice, &mut self.hay_buf);
        let matcher = match mode {
            MatchMode::Text => &mut self.text_matcher,
            MatchMode::Path => &mut self.path_matcher,
        };
        let nucleo_raw = if let Some(ref mut idx) = out_indices {
            pattern.indices(hay_u32, matcher, idx)
        } else {
            pattern.score(hay_u32, matcher)
        };
        if let Some(raw_score) = nucleo_raw {
            let mapped = 400u32.saturating_add((raw_score / 4).min(550));
            return Some(mapped);
        }

        // 3. Bounded 1-edit typo tolerance on ASCII word tokens (single plain token >= 4 chars).
        if !has_modifiers && trimmed.len() >= 4 && !trimmed.contains(' ') && trimmed.is_ascii() {
            let q_ascii = trimmed.to_ascii_lowercase();
            let mut char_cursor = 0usize;
            for part in hay_slice.split_inclusive(|c: char| !c.is_ascii_alphanumeric()) {
                let word_raw = part.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
                if word_raw.len() >= 4
                    && word_raw.is_ascii()
                    && word_raw.len().abs_diff(q_ascii.len()) <= 1
                {
                    let word_lower = word_raw.to_ascii_lowercase();
                    if within_one_edit(q_ascii.as_bytes(), word_lower.as_bytes()) {
                        if let Some(ref mut idx) = out_indices {
                            for offset in 0..word_raw.len().min(MAX_HIGHLIGHT_INDICES) {
                                idx.push((char_cursor + offset) as u32);
                            }
                        }
                        return Some(300);
                    }
                }
                char_cursor += part.chars().count();
            }
        }

        None
    }
}

/// Returns `true` when `query` uses `fzf`/Nucleo pattern modifiers (`^prefix`, `suffix$`, `'exact`, `!exclude`).
pub fn has_nucleo_modifiers(query: &str) -> bool {
    query.split_whitespace().any(|tok| {
        tok.len() >= 2
            && (tok.starts_with('^')
                || tok.starts_with('\'')
                || tok.starts_with('!')
                || tok.ends_with('$'))
    })
}

/// Convenience one-shot scorer for single candidate evaluation.
pub fn score_fuzzy_match(query: &str, candidate: &str) -> Option<u32> {
    let mut scorer = FuzzyScorer::new();
    scorer.score(query, candidate)
}

/// Convenience one-shot scorer returning `(score, char_indices)` for UI match highlighting.
pub fn score_fuzzy_match_with_indices(query: &str, candidate: &str) -> Option<(u32, Vec<u32>)> {
    let mut scorer = FuzzyScorer::new();
    scorer.score_with_indices(query, candidate)
}

/// Extracts the plain search term for UI character highlighting, ignoring commands (`=`, `/`, `>`)
/// and stripping leading `@filter` tokens (e.g. `@pin invoice` -> `Some("invoice")`).
pub fn extract_highlight_query(raw_query: &str) -> Option<&str> {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() || trimmed.starts_with(['=', '/', '>']) {
        return None;
    }
    let mut rest = trimmed;
    while rest.starts_with('@') {
        let ws = rest.find(char::is_whitespace)?;
        rest = rest[ws..].trim_start();
    }
    if rest.is_empty() { None } else { Some(rest) }
}

/// Splits `text` into contiguous `(slice, is_highlighted)` spans from sorted UTF-32 `indices`.
pub fn split_highlight_spans<'a>(text: &'a str, indices: &[u32]) -> Vec<(&'a str, bool)> {
    if text.is_empty() || indices.is_empty() {
        return vec![(text, false)];
    }
    let mut spans = Vec::with_capacity(8);
    let mut seg_start = 0usize;
    let mut seg_hl = false;
    let mut idx_pos = 0usize;
    let mut started = false;

    for (char_idx, (byte_idx, _)) in text.char_indices().enumerate() {
        while idx_pos < indices.len() && (indices[idx_pos] as usize) < char_idx {
            idx_pos += 1;
        }
        let is_hl = idx_pos < indices.len() && (indices[idx_pos] as usize) == char_idx;
        if !started {
            seg_start = byte_idx;
            seg_hl = is_hl;
            started = true;
        } else if is_hl != seg_hl {
            spans.push((&text[seg_start..byte_idx], seg_hl));
            seg_start = byte_idx;
            seg_hl = is_hl;
        }
    }
    if started && seg_start < text.len() {
        spans.push((&text[seg_start..], seg_hl));
    }
    spans
}

use crate::bounded_utf8_prefix;

/// Returns `true` if `a` and `b` are within 1 insertion, deletion, substitution, or adjacent swap.
fn within_one_edit(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    let (la, lb) = (a.len(), b.len());
    if la.abs_diff(lb) > 1 {
        return false;
    }
    let mut i = 0;
    while i < la && i < lb && a[i] == b[i] {
        i += 1;
    }
    if la == lb {
        if a[i + 1..] == b[i + 1..] {
            return true;
        }
        i + 1 < la && a[i] == b[i + 1] && a[i + 1] == b[i] && a[i + 2..] == b[i + 2..]
    } else if la < lb {
        a[i..] == b[i + 1..]
    } else {
        a[i + 1..] == b[i..]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_exact_above_subsequence_above_typo_and_rejects_unrelated() {
        let s_exact = score_fuzzy_match("invoice", "invoice #402").expect("exact");
        let s_word = score_fuzzy_match("invoice", "pay invoice now").expect("word");
        let s_sub = score_fuzzy_match("invc", "invoice #402").expect("subseq");
        let s_typo = score_fuzzy_match("invoize", "Monthly invoice #402").expect("1-edit typo");
        let s_swap = score_fuzzy_match("invoiec", "Monthly invoice #402").expect("transpose typo");

        assert!(s_exact > s_word);
        assert!(s_word > s_sub);
        assert!(s_sub > s_typo);
        assert_eq!(s_typo, s_swap);
        assert!(score_fuzzy_match("zzzzz", "invoice #402").is_none());
        assert!(score_fuzzy_match("", "invoice").is_none());
    }

    #[test]
    fn unicode_normalization_and_match_indices_are_accurate() {
        let (score_uni, idx_uni) =
            score_fuzzy_match_with_indices("cafe", "Café Latte").expect("normalized unicode");
        assert!(score_uni >= 400);
        assert_eq!(idx_uni, vec![0, 1, 2, 3]);

        let (score_sub, idx_sub) =
            score_fuzzy_match_with_indices("clpvz", "ClipVaz App").expect("subseq indices");
        assert!(score_sub >= 400);
        assert_eq!(idx_sub, vec![0, 1, 3, 4, 6]);
    }

    #[test]
    fn path_mode_and_fzf_modifiers_work_precisely() {
        let mut scorer = FuzzyScorer::new();
        // Path mode prefers filename boundary match over deep folder match.
        let s_file = scorer
            .score_with_mode(
                "invoice",
                r"C:\Users\demo\docs\invoice.pdf",
                MatchMode::Path,
            )
            .expect("file match");
        let s_dir = scorer
            .score_with_mode(
                "invoice",
                r"C:\invoice_archive\misc\notes.txt",
                MatchMode::Path,
            )
            .expect("dir match");
        assert!(s_file >= s_dir, "file={s_file} dir={s_dir}");

        // fzf modifiers: prefix `^`, suffix `$`, negation `!`, exact `'`.
        assert!(scorer.score("^https", "https://clipvaz.dev").is_some());
        assert!(
            scorer
                .score("^https", "visit https://clipvaz.dev")
                .is_none()
        );
        assert!(scorer.score(".pdf$", "report_2026.pdf").is_some());
        assert!(scorer.score(".pdf$", "report.pdf.bak").is_none());
        assert!(
            scorer
                .score("invoice !draft", "Final invoice #42")
                .is_some()
        );
        assert!(
            scorer
                .score("invoice !draft", "Draft invoice #42")
                .is_none()
        );
        assert!(scorer.score("'inv", "Monthly invoice").is_some());
        assert!(scorer.score("'invc", "Monthly invoice").is_none());
    }

    #[test]
    fn rejects_overlong_query_and_reuses_scorer_cleanly() {
        let mut scorer = FuzzyScorer::new();
        let huge = "a".repeat(129);
        assert!(scorer.score(&huge, "aaaaaaaa").is_none());
        assert!(scorer.score("rust", "Rust Cargo Workspace").is_some());
        assert!(scorer.score("zzzz", "Rust Cargo Workspace").is_none());
    }
}
