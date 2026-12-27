//! Pure-Rust, zero-dependency programming language auto-detector and token-level syntax lexer.
//! Designed for sub-millisecond highlighting in both compact list cards and the preview panel.

/// Supported programming / scripting languages for auto-detection and syntax coloring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeLang {
    TypeScript,
    JavaScript,
    Rust,
    Python,
    Sql,
    Json,
    Html,
    Css,
    Go,
    Shell,
    CSharp,
    Cpp,
}

impl CodeLang {
    /// Short 2–4 character pill label rendered on compact list cards.
    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::TypeScript => "TS",
            Self::JavaScript => "JS",
            Self::Rust => "RS",
            Self::Python => "PY",
            Self::Sql => "SQL",
            Self::Json => "JSON",
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::Go => "GO",
            Self::Shell => "SH",
            Self::CSharp => "C#",
            Self::Cpp => "C++",
        }
    }

    /// Human-readable language name for sublines and preview headers.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::TypeScript => "TypeScript",
            Self::JavaScript => "JavaScript",
            Self::Rust => "Rust",
            Self::Python => "Python",
            Self::Sql => "SQL",
            Self::Json => "JSON",
            Self::Html => "HTML",
            Self::Css => "CSS",
            Self::Go => "Go",
            Self::Shell => "Shell",
            Self::CSharp => "C#",
            Self::Cpp => "C++",
        }
    }

    /// Signature language accent color (`0xRRGGBB`) for the tiny card language pill.
    pub const fn badge_color(self) -> u32 {
        match self {
            Self::TypeScript => 0x3178c6,
            Self::JavaScript => 0xeab308,
            Self::Rust => 0xf97316,
            Self::Python => 0x3b82f6,
            Self::Sql => 0x06b6d4,
            Self::Json => 0x38bdf8,
            Self::Html => 0xea580c,
            Self::Css => 0xa855f7,
            Self::Go => 0x00add8,
            Self::Shell => 0x22c55e,
            Self::CSharp => 0x9333ea,
            Self::Cpp => 0x60a5fa,
        }
    }
}

/// Syntax token category for per-span coloring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Keyword,
    TypeName,
    Function,
    String,
    Number,
    Comment,
    Operator,
    Plain,
}

/// Single borrowed slice of a code line with its syntax category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeToken<'a> {
    pub text: &'a str,
    pub kind: TokenKind,
}

/// Maps a syntax token category to a readable RGB color for Dark Mode or Light Mode.
pub const fn token_color_hex(kind: TokenKind, dark_mode: bool) -> u32 {
    if dark_mode {
        match kind {
            TokenKind::Keyword => 0xc792ea, // Vibrant lavender/purple (const, fn, return, await)
            TokenKind::TypeName => 0x4ec9b0, // Teal/emerald (RegExp, React, String, Option)
            TokenKind::Function => 0x79c0ff, // Crisp sky blue (useState, validateEmail)
            TokenKind::String => 0xebd07d,  // Warm amber-gold ("...", '...', /regex/)
            TokenKind::Number => 0xf59e0b,  // Bright amber (42, 0xff)
            TokenKind::Comment => 0x6b7280, // Muted slate (// ...)
            TokenKind::Operator => 0x94a3b8, // Quiet cool gray (=>, {}, (), ;)
            TokenKind::Plain => 0xe5e7eb,   // Clean off-white identifiers
        }
    } else {
        match kind {
            TokenKind::Keyword => 0x8250df,
            TokenKind::TypeName => 0x0f766e,
            TokenKind::Function => 0x0550ae,
            TokenKind::String => 0x9a3412,
            TokenKind::Number => 0xb45309,
            TokenKind::Comment => 0x6e7781,
            TokenKind::Operator => 0x57606a,
            TokenKind::Plain => 0x1f2328,
        }
    }
}

/// Detects language from a filename extension if known.
pub fn lang_from_filename(path: &str) -> Option<CodeLang> {
    let lower = path
        .trim()
        .split(" (+")
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = lower.rsplit('.').next()?;
    match ext {
        "ts" | "tsx" | "mts" | "cts" => Some(CodeLang::TypeScript),
        "js" | "jsx" | "mjs" | "cjs" => Some(CodeLang::JavaScript),
        "rs" => Some(CodeLang::Rust),
        "py" | "pyw" => Some(CodeLang::Python),
        "sql" => Some(CodeLang::Sql),
        "json" | "jsonc" => Some(CodeLang::Json),
        "html" | "htm" | "xml" | "svg" => Some(CodeLang::Html),
        "css" | "scss" | "sass" | "less" => Some(CodeLang::Css),
        "go" => Some(CodeLang::Go),
        "sh" | "bash" | "zsh" | "ps1" | "bat" | "cmd" => Some(CodeLang::Shell),
        "cs" => Some(CodeLang::CSharp),
        "cpp" | "cc" | "cxx" | "c" | "h" | "hpp" => Some(CodeLang::Cpp),
        _ => None,
    }
}

/// Auto-detects the programming language of a clipboard snippet (multi-line or strong single-line).
/// Returns `None` for normal prose, plain URLs, emails, or non-code text.
pub fn detect_code_language(text: &str, filename_hint: Option<&str>) -> Option<CodeLang> {
    if let Some(hint) = filename_hint
        && let Some(lang) = lang_from_filename(hint)
    {
        return Some(lang);
    }

    let trimmed = text.trim();
    if trimmed.len() < 8 {
        return None;
    }
    // Bound inspection to the first 32 lines / 3000 chars for sub-millisecond speed.
    let sample: String = trimmed.chars().take(3000).collect();

    // Fast path: valid-looking JSON object/array.
    if ((sample.starts_with('{') && sample.ends_with('}'))
        || (sample.starts_with('[') && sample.ends_with(']')))
        && sample.contains("\":")
    {
        return Some(CodeLang::Json);
    }

    // Fast path: HTML/XML document or markup snippet.
    let lower = sample.to_ascii_lowercase();
    if lower.starts_with("<!doctype")
        || lower.starts_with("<html")
        || (sample.starts_with('<')
            && sample.contains("</")
            && (lower.contains("<div")
                || lower.contains("<span")
                || lower.contains("<section")
                || lower.contains("<script")
                || lower.contains("<svg")
                || lower.contains("<form")
                || lower.contains("<table")))
    {
        return Some(CodeLang::Html);
    }

    // Weighted scoring across languages.
    let mut ts: i32 = 0;
    let mut js: i32 = 0;
    let mut rs: i32 = 0;
    let mut py: i32 = 0;
    let mut sql: i32 = 0;
    let mut css: i32 = 0;
    let mut go: i32 = 0;
    let mut sh: i32 = 0;
    let mut cs: i32 = 0;
    let mut cpp: i32 = 0;

    let lines: Vec<&str> = sample.lines().take(32).collect();

    if sample.starts_with("#!/") {
        if lower.contains("python") {
            py += 6;
        } else {
            sh += 6;
        }
    }

    for line in &lines {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }

        // Rust signals
        if t.starts_with("fn ") || t.starts_with("pub fn ") || t.starts_with("async fn ") {
            rs += 5;
        }
        if t.starts_with("pub struct ")
            || t.starts_with("struct ")
            || t.starts_with("pub enum ")
            || t.starts_with("impl ")
            || t.starts_with("use ") && t.contains("::")
            || t.contains("let mut ")
            || t.contains("println!(")
            || t.contains("-> Result<")
            || t.contains("-> Option<")
        {
            rs += 4;
        }

        // TypeScript signals
        if t.starts_with("interface ")
            || t.starts_with("export interface ")
            || t.starts_with("type ") && t.contains(" = ")
            || t.contains(": string")
            || t.contains(": number")
            || t.contains(": boolean")
            || t.contains(": void")
            || t.contains("React.")
            || t.contains("HTMLElement")
            || t.contains("HTMLInputElement")
        {
            ts += 5;
        }

        // JavaScript / shared JS+TS signals
        if t.starts_with("const ")
            || t.starts_with("let ")
            || t.starts_with("function ")
            || t.starts_with("export default ")
            || t.starts_with("export const ")
            || t.starts_with("export function ")
            || t.starts_with("import ") && t.contains(" from ")
            || t.contains("new RegExp(")
            || t.contains("console.log(")
            || t.contains("useState(")
            || t.contains("useEffect(")
            || t.contains(" => ")
            || t.contains("document.querySelector")
        {
            js += 4;
            ts += 2;
        }

        // Python signals
        if t.starts_with("def ") && t.contains('(') && t.ends_with(':') {
            py += 6;
        }
        if (t.starts_with("from ") && t.contains(" import "))
            || t.starts_with("elif ")
            || t.contains("self.")
            || t.contains("print(")
            || t.starts_with("if __name__")
            || (t.starts_with("import ") && !t.contains(" from ") && !t.ends_with(';'))
        {
            py += 4;
        }

        // SQL signals
        let upper = t.to_ascii_uppercase();
        if upper.starts_with("SELECT ")
            || upper.starts_with("INSERT INTO ")
            || upper.starts_with("UPDATE ") && upper.contains(" SET ")
            || upper.starts_with("DELETE FROM ")
            || upper.starts_with("CREATE TABLE ")
            || upper.starts_with("ALTER TABLE ")
            || upper.contains(" INNER JOIN ")
            || upper.contains(" LEFT JOIN ")
            || upper.contains(" GROUP BY ")
            || upper.contains(" ORDER BY ")
        {
            sql += 5;
        }
        if upper.contains(" FROM ") && (upper.contains("SELECT ") || upper.contains(" WHERE ")) {
            sql += 3;
        }

        // Go signals
        if t.starts_with("package ")
            || t.starts_with("func ")
            || t.contains(" := ")
            || t.contains("fmt.Print")
        {
            go += 4;
        }

        // CSS signals
        if t.starts_with("@media ")
            || t.starts_with("@keyframes ")
            || t.contains("display: flex")
            || t.contains("display: grid")
            || t.contains("background-color:")
            || t.contains("font-size:")
            || t.contains("border-radius:")
        {
            css += 4;
        }

        // Shell / CLI signals
        if t.starts_with("export ") && t.contains('=') && !t.contains("const ")
            || t.starts_with("curl ")
            || t.starts_with("git ")
            || t.starts_with("cargo ")
            || t.starts_with("npm ")
            || t.starts_with("docker ")
            || t.starts_with("kubectl ")
        {
            sh += 4;
        }

        // C# signals
        if t.starts_with("using System")
            || t.starts_with("namespace ")
            || t.contains("public async Task")
            || t.contains("Console.WriteLine(")
        {
            cs += 5;
        }

        // C/C++ signals
        if t.starts_with("#include ")
            || t.contains("std::")
            || t.contains("nullptr")
            || t.starts_with("int main(")
        {
            cpp += 5;
        }
    }

    // Pick highest-scoring language with threshold >= 4 so everyday prose isn't false-positive.
    let min_score = 4;
    let candidates = [
        (CodeLang::TypeScript, ts),
        (CodeLang::JavaScript, js),
        (CodeLang::Rust, rs),
        (CodeLang::Python, py),
        (CodeLang::Sql, sql),
        (CodeLang::Css, css),
        (CodeLang::Go, go),
        (CodeLang::Shell, sh),
        (CodeLang::CSharp, cs),
        (CodeLang::Cpp, cpp),
    ];
    let mut best: Option<(CodeLang, i32)> = None;
    for (lang, score) in candidates {
        if score >= min_score && best.is_none_or(|(_, b)| score > b) {
            best = Some((lang, score));
        }
    }
    best.map(|(lang, _)| lang)
}

/// Tokenizes a single line of code into colored spans (bounded to 240 chars for instant painting).
pub fn tokenize_code_line(line: &str, lang: CodeLang) -> Vec<CodeToken<'_>> {
    let mut tokens = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len().min(320);
    let mut i = 0usize;
    let mut prev_non_ws: u8 = 0;

    while i < len {
        let b = bytes[i];

        // 1. Whitespace run
        if b.is_ascii_whitespace() {
            let start = i;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            tokens.push(CodeToken {
                text: &line[start..i],
                kind: TokenKind::Plain,
            });
            continue;
        }

        // 2. Line comments (`//`, `#` for Python/Shell, `--` for SQL)
        if (b == b'/' && i + 1 < len && bytes[i + 1] == b'/')
            || (b == b'#' && matches!(lang, CodeLang::Python | CodeLang::Shell))
            || (b == b'-' && i + 1 < len && bytes[i + 1] == b'-' && lang == CodeLang::Sql)
        {
            tokens.push(CodeToken {
                text: &line[i..len],
                kind: TokenKind::Comment,
            });
            break;
        }

        // 3. Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            tokens.push(CodeToken {
                text: &line[start..i],
                kind: TokenKind::Comment,
            });
            continue;
        }

        // 4. Quoted strings (`"..."`, `'...'`, `` `...` ``)
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            tokens.push(CodeToken {
                text: &line[start..i],
                kind: TokenKind::String,
            });
            prev_non_ws = quote;
            continue;
        }

        // 5. JS/TS Regex literal `/pattern/flags` when preceded by `(`, `=`, `,`, `:`
        if b == b'/'
            && matches!(lang, CodeLang::JavaScript | CodeLang::TypeScript)
            && matches!(prev_non_ws, b'(' | b'=' | b',' | b':' | 0)
            && i + 1 < len
            && bytes[i + 1] != b'/'
            && bytes[i + 1] != b'*'
        {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'/' {
                    i += 1;
                    while i < len && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    break;
                }
                i += 1;
            }
            tokens.push(CodeToken {
                text: &line[start..i],
                kind: TokenKind::String,
            });
            prev_non_ws = b'/';
            continue;
        }

        // 6. Numbers (`123`, `0xff`, `3.14`)
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            tokens.push(CodeToken {
                text: &line[start..i],
                kind: TokenKind::Number,
            });
            prev_non_ws = b'0';
            continue;
        }

        // 7. Identifiers, Keywords, Types, Function calls
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            let word = &line[start..i];
            let next_is_paren = i < len && bytes[i] == b'(';
            let kind = classify_word(word, lang, next_is_paren);
            tokens.push(CodeToken { text: word, kind });
            prev_non_ws = bytes[i - 1];
            continue;
        }

        // 8. UTF-8 multi-byte or ASCII operator/punctuation
        let start = i;
        if b < 0x80 {
            i += 1;
            let kind = if b.is_ascii_punctuation() {
                TokenKind::Operator
            } else {
                TokenKind::Plain
            };
            tokens.push(CodeToken {
                text: &line[start..i],
                kind,
            });
            prev_non_ws = b;
        } else {
            let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
            i = (i + ch_len).min(len);
            tokens.push(CodeToken {
                text: &line[start..i],
                kind: TokenKind::Plain,
            });
        }
    }
    tokens
}

fn classify_word(word: &str, lang: CodeLang, next_is_paren: bool) -> TokenKind {
    if lang == CodeLang::Sql {
        let up = word.to_ascii_uppercase();
        if matches!(
            up.as_str(),
            "SELECT"
                | "FROM"
                | "WHERE"
                | "INSERT"
                | "INTO"
                | "VALUES"
                | "UPDATE"
                | "SET"
                | "DELETE"
                | "CREATE"
                | "TABLE"
                | "ALTER"
                | "DROP"
                | "JOIN"
                | "INNER"
                | "LEFT"
                | "RIGHT"
                | "ON"
                | "AS"
                | "AND"
                | "OR"
                | "NOT"
                | "NULL"
                | "PRIMARY"
                | "KEY"
                | "ORDER"
                | "GROUP"
                | "BY"
                | "LIMIT"
                | "DISTINCT"
        ) {
            return TokenKind::Keyword;
        }
    }

    if matches!(
        word,
        "const"
            | "let"
            | "var"
            | "function"
            | "return"
            | "await"
            | "async"
            | "if"
            | "else"
            | "elif"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "switch"
            | "case"
            | "break"
            | "continue"
            | "import"
            | "export"
            | "from"
            | "default"
            | "new"
            | "class"
            | "interface"
            | "type"
            | "enum"
            | "struct"
            | "impl"
            | "trait"
            | "pub"
            | "fn"
            | "mut"
            | "use"
            | "mod"
            | "def"
            | "try"
            | "catch"
            | "finally"
            | "throw"
            | "true"
            | "false"
            | "null"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "self"
            | "this"
            | "package"
            | "func"
            | "defer"
            | "go"
            | "namespace"
            | "using"
            | "public"
            | "private"
            | "static"
            | "void"
            | "in"
            | "of"
            | "as"
    ) {
        return TokenKind::Keyword;
    }

    if matches!(
        word,
        "string"
            | "number"
            | "boolean"
            | "any"
            | "unknown"
            | "never"
            | "usize"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "f32"
            | "f64"
            | "bool"
            | "str"
            | "int"
            | "float"
            | "char"
    ) {
        return TokenKind::TypeName;
    }

    let first_upper = word.chars().next().is_some_and(|c| c.is_ascii_uppercase());
    if first_upper && word.len() > 1 && word.chars().any(|c| c.is_ascii_lowercase()) {
        return TokenKind::TypeName;
    }
    if next_is_paren {
        return TokenKind::Function;
    }
    TokenKind::Plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_languages_for_multiline_and_single_line_code_without_false_positives() {
        assert_eq!(
            detect_code_language(
                "function validateEmail(email: string): boolean {\n  return true;\n}",
                None
            ),
            Some(CodeLang::TypeScript)
        );
        assert_eq!(
            detect_code_language("const url = new RegExp(/https?:\\/\\//g)", None),
            Some(CodeLang::JavaScript)
        );
        assert_eq!(
            detect_code_language("pub fn add(a: i32, b: i32) -> i32 { a + b }", None),
            Some(CodeLang::Rust)
        );
        assert_eq!(
            detect_code_language("def greet(name):\n    print(name)\n", None),
            Some(CodeLang::Python)
        );
        assert_eq!(
            detect_code_language("SELECT id, name FROM users WHERE active = 1", None),
            Some(CodeLang::Sql)
        );
        assert_eq!(
            detect_code_language(r#"{"name": "clipvaz", "fast": true}"#, None),
            Some(CodeLang::Json)
        );
        // Plain prose must never be misclassified as code.
        assert_eq!(
            detect_code_language(
                "Meeting notes for tomorrow afternoon with the design team.",
                None
            ),
            None
        );
    }

    #[test]
    fn tokenizes_js_ts_line_into_expected_syntax_kinds() {
        let tokens = tokenize_code_line(
            "const url = new RegExp(/https/g) // match",
            CodeLang::JavaScript,
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.text == "const" && t.kind == TokenKind::Keyword)
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.text == "new" && t.kind == TokenKind::Keyword)
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.text == "RegExp" && t.kind == TokenKind::TypeName)
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.text == "/https/g" && t.kind == TokenKind::String)
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.text.starts_with("//") && t.kind == TokenKind::Comment)
        );
    }
}
