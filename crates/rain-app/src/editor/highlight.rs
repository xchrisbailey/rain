//! Zero-dependency syntax highlighting for code blocks using Rune inline marks.

use rune::{Mark, MarkRange};

use crate::editor::model::{EditorBlockKind, EditorDoc};

/// Semantic token category produced by the lightweight lexer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Keyword,
    String,
    Comment,
    Number,
    Type,
    Macro,
    Key,
}

/// Theme-aware syntax colours (lowercase `#rrggbb`) for light and dark surfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeSyntaxPalette {
    pub keyword: &'static str,
    pub string: &'static str,
    pub comment: &'static str,
    pub number: &'static str,
    pub ty: &'static str,
    pub macro_token: &'static str,
    pub key: &'static str,
}

impl CodeSyntaxPalette {
    /// Resolves syntax colours for the active light/dark scheme.
    #[must_use]
    pub const fn for_dark(is_dark: bool) -> Self {
        if is_dark {
            Self {
                keyword: "#c4a7ff",
                string: "#8fd694",
                comment: "#8a8577",
                number: "#f2b56b",
                ty: "#6fd3e0",
                macro_token: "#f49ac1",
                key: "#8ab4f8",
            }
        } else {
            Self {
                keyword: "#6d28d9",
                string: "#15803d",
                comment: "#8a8172",
                number: "#b45309",
                ty: "#0e7490",
                macro_token: "#be185d",
                key: "#1d4ed8",
            }
        }
    }

    /// Alias documenting the bool parameter explicitly.
    #[must_use]
    pub const fn from_is_dark(is_dark: bool) -> Self {
        Self::for_dark(is_dark)
    }

    /// Hex colour for a token category.
    #[must_use]
    pub const fn color(self, kind: TokenKind) -> &'static str {
        match kind {
            TokenKind::Keyword => self.keyword,
            TokenKind::String => self.string,
            TokenKind::Comment => self.comment,
            TokenKind::Number => self.number,
            TokenKind::Type => self.ty,
            TokenKind::Macro => self.macro_token,
            TokenKind::Key => self.key,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Js,
    Python,
    Shell,
    Json,
    Sql,
    Config,
    Clike,
}

/// Highlights `code` for `language` and returns canonical, sorted Rune inline marks.
///
/// Unknown, missing, or `plain` languages return an empty vector.
#[must_use]
pub fn highlight_code(language: Option<&str>, code: &str, is_dark: bool) -> Vec<MarkRange> {
    let Some(lang) = language.and_then(resolve_language) else {
        return Vec::new();
    };
    if code.is_empty() {
        return Vec::new();
    }
    let palette = CodeSyntaxPalette::for_dark(is_dark);
    let tokens = tokenize(lang, code);
    let mut marks = Vec::with_capacity(tokens.len() + 4);
    for (start, end, kind) in tokens {
        if start >= end
            || end > code.len()
            || !code.is_char_boundary(start)
            || !code.is_char_boundary(end)
        {
            continue;
        }
        marks.push(MarkRange {
            start,
            end,
            mark: Mark::Color(palette.color(kind).to_owned()),
        });
        if kind == TokenKind::Comment {
            marks.push(MarkRange {
                start,
                end,
                mark: Mark::Italic,
            });
        }
    }
    marks.sort_by_key(|m| (m.start, m.end, mark_order(&m.mark)));
    marks
}

/// Recomputes and applies syntax highlighting marks to every Code block in `doc` without
/// touching the raw code text or caret positions.
pub fn apply_code_highlights(doc: &mut EditorDoc, is_dark: bool) {
    for block in &mut doc.blocks {
        let language = match &block.kind {
            EditorBlockKind::Code { language } => language.clone(),
            _ => continue,
        };
        let marks = highlight_code(language.as_deref(), &block.edit.text, is_dark);
        let anchor = clamp_char_boundary(&block.edit.text, block.edit.anchor);
        let focus = clamp_char_boundary(&block.edit.text, block.edit.focus);
        block.edit.set_marks(marks);
        block.edit.anchor = anchor;
        block.edit.focus = focus;
    }
    doc.highlight_dark = Some(is_dark);
}

fn clamp_char_boundary(text: &str, mut idx: usize) -> usize {
    idx = idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn mark_order(mark: &Mark) -> u8 {
    match mark {
        Mark::Bold => 0,
        Mark::Italic => 1,
        Mark::Underline => 2,
        Mark::Strike => 3,
        Mark::Code => 4,
        Mark::Link(_) => 5,
        Mark::Pill(_) => 6,
        Mark::Color(_) => 7,
        _ => 8,
    }
}

fn resolve_language(language: &str) -> Option<Lang> {
    let name = language.trim().to_ascii_lowercase();
    match name.as_str() {
        "" | "plain" | "text" | "txt" | "plaintext" => None,
        "rust" | "rs" => Some(Lang::Rust),
        "typescript" | "ts" | "tsx" | "javascript" | "js" | "jsx" | "mjs" | "cjs" => Some(Lang::Js),
        "python" | "py" | "python3" => Some(Lang::Python),
        "shell" | "sh" | "bash" | "zsh" | "fish" => Some(Lang::Shell),
        "json" | "jsonc" => Some(Lang::Json),
        "sql" => Some(Lang::Sql),
        "toml" | "yaml" | "yml" => Some(Lang::Config),
        "go" | "c" | "cpp" | "c++" | "cc" | "cxx" | "h" | "hpp" | "swift" => Some(Lang::Clike),
        _ => None,
    }
}

fn tokenize(lang: Lang, code: &str) -> Vec<(usize, usize, TokenKind)> {
    let len = code.len();
    let bytes = code.as_bytes();
    let mut out: Vec<(usize, usize, TokenKind)> = Vec::new();
    let mut i = 0usize;
    let mut line_only_ws = true;

    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line_only_ws = true;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let at_line_start = line_only_ws;
        line_only_ws = false;

        // Line comments.
        if let Some(prefix) = line_comment_prefix(lang)
            && code[i..].starts_with(prefix)
        {
            let start = i;
            let end = code[i..].find('\n').map_or(len, |off| i + off);
            out.push((start, end, TokenKind::Comment));
            i = end;
            continue;
        }

        // Block comments.
        if supports_block_comments(lang) && code[i..].starts_with("/*") {
            let start = i;
            let mut end = i + 2;
            while end < len {
                if code[end..].starts_with("*/") {
                    end += 2;
                    break;
                }
                end += char_len_at(code, end);
            }
            out.push((start, end, TokenKind::Comment));
            i = end;
            continue;
        }

        // C-family preprocessor / Rust attribute marker.
        if b == b'#' && matches!(lang, Lang::Clike | Lang::Rust) {
            let start = i;
            let mut end = i + 1;
            if end < len && bytes[end] == b'!' {
                end += 1;
            }
            while end < len && is_ident_continue(code[end..].chars().next().unwrap_or(' ')) {
                end += char_len_at(code, end);
            }
            out.push((start, end, TokenKind::Macro));
            i = end;
            continue;
        }

        // Python / Swift decorators and attributes.
        if b == b'@' && matches!(lang, Lang::Python | Lang::Clike) {
            let start = i;
            let mut end = i + 1;
            while end < len {
                let ch = code[end..].chars().next().unwrap_or(' ');
                if is_ident_continue(ch) || ch == '.' {
                    end += ch.len_utf8();
                } else {
                    break;
                }
            }
            if end > start + 1 {
                out.push((start, end, TokenKind::Macro));
                i = end;
                continue;
            }
        }

        // Shell variables.
        if b == b'$' && lang == Lang::Shell {
            let start = i;
            let mut end = i + 1;
            if end < len && bytes[end] == b'{' {
                end += 1;
                while end < len && bytes[end] != b'}' && bytes[end] != b'\n' {
                    end += char_len_at(code, end);
                }
                if end < len && bytes[end] == b'}' {
                    end += 1;
                }
            } else if end < len {
                let ch = code[end..].chars().next().unwrap_or(' ');
                if is_ident_start(ch) {
                    while end < len && is_ident_continue(code[end..].chars().next().unwrap_or(' '))
                    {
                        end += char_len_at(code, end);
                    }
                } else if matches!(ch, '?' | '@' | '*' | '#' | '$' | '!' | '-' | '0'..='9') {
                    end += ch.len_utf8();
                }
            }
            if end > start + 1 {
                out.push((start, end, TokenKind::Macro));
                i = end;
                continue;
            }
        }

        // TOML table headers.
        if b == b'[' && lang == Lang::Config && at_line_start {
            let start = i;
            let mut end = i + 1;
            while end < len && bytes[end] != b']' && bytes[end] != b'\n' {
                end += char_len_at(code, end);
            }
            if end < len && bytes[end] == b']' {
                end += 1;
            }
            out.push((start, end, TokenKind::Key));
            i = end;
            continue;
        }

        // Rust raw strings.
        if lang == Lang::Rust
            && b == b'r'
            && let Some(end) = try_scan_rust_raw_string(code, i)
        {
            out.push((i, end, TokenKind::String));
            i = end;
            continue;
        }

        // Triple-quoted Python strings.
        if lang == Lang::Python && (code[i..].starts_with("\"\"\"") || code[i..].starts_with("'''"))
        {
            let quote = &code[i..i + 3];
            let start = i;
            let mut end = i + 3;
            while end < len {
                if code[end..].starts_with(quote) {
                    end += 3;
                    break;
                }
                if bytes[end] == b'\\' && end + 1 < len {
                    end += 1 + char_len_at(code, end + 1);
                } else {
                    end += char_len_at(code, end);
                }
            }
            out.push((start, end, TokenKind::String));
            i = end;
            continue;
        }

        // Strings.
        if b == b'"' || b == b'\'' || (b == b'`' && matches!(lang, Lang::Js | Lang::Shell)) {
            if lang == Lang::Rust && b == b'\'' && !looks_like_char_literal(code, i) {
                i += 1;
                continue;
            }
            let quote = b;
            let start = i;
            let multiline = matches!(quote, b'`') && lang == Lang::Js;
            let end = scan_quoted(code, i, quote, multiline, lang);
            let kind = if is_key_context(lang, code, end) {
                TokenKind::Key
            } else {
                TokenKind::String
            };
            out.push((start, end, kind));
            i = end;
            continue;
        }

        // Numbers.
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            let end = scan_number(code, i);
            out.push((start, end, TokenKind::Number));
            i = end;
            continue;
        }

        // Identifiers, keywords, types, and macros.
        let ch = code[i..].chars().next().unwrap_or(' ');
        let js_dollar_ident = lang == Lang::Js && ch == '$';
        if is_ident_start(ch) || js_dollar_ident {
            let start = i;
            let mut end = i + ch.len_utf8();
            while end < len && is_ident_continue(code[end..].chars().next().unwrap_or(' ')) {
                end += char_len_at(code, end);
            }
            let word = &code[start..end];
            if lang == Lang::Rust
                && end < len
                && bytes[end] == b'!'
                && !(end + 1 < len && bytes[end + 1] == b'=')
            {
                out.push((start, end + 1, TokenKind::Macro));
                i = end + 1;
                continue;
            }
            let kind = classify_word(lang, word, code, end);
            if let Some(kind) = kind {
                out.push((start, end, kind));
            }
            i = end;
            continue;
        }

        i += char_len_at(code, i);
    }
    out
}

fn line_comment_prefix(lang: Lang) -> Option<&'static str> {
    match lang {
        Lang::Rust | Lang::Js | Lang::Clike => Some("//"),
        Lang::Python | Lang::Shell | Lang::Config => Some("#"),
        Lang::Sql => Some("--"),
        Lang::Json => Some("//"),
    }
}

fn supports_block_comments(lang: Lang) -> bool {
    matches!(
        lang,
        Lang::Rust | Lang::Js | Lang::Clike | Lang::Json | Lang::Sql
    )
}

fn is_ident_start(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '?'
}

fn char_len_at(code: &str, idx: usize) -> usize {
    code[idx..].chars().next().map_or(1, char::len_utf8)
}

fn scan_quoted(code: &str, start: usize, quote: u8, allow_newline: bool, lang: Lang) -> usize {
    let bytes = code.as_bytes();
    let len = code.len();
    let mut end = start + 1;
    while end < len {
        let b = bytes[end];
        if b == b'\n' && !allow_newline {
            return end;
        }
        if b == quote {
            if lang == Lang::Sql && quote == b'\'' && end + 1 < len && bytes[end + 1] == b'\'' {
                end += 2;
                continue;
            }
            return end + 1;
        }
        if b == b'\\' && !(lang == Lang::Shell && quote == b'\'') && end + 1 < len {
            let next = char_len_at(code, end + 1);
            end += 1 + next;
        } else {
            end += char_len_at(code, end);
        }
    }
    end
}

fn try_scan_rust_raw_string(code: &str, start: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let len = code.len();
    let mut j = start + 1;
    let mut hashes = 0usize;
    while j < len && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= len || bytes[j] != b'"' {
        return None;
    }
    j += 1;
    while j < len {
        if bytes[j] == b'"' {
            let mut k = j + 1;
            let mut closing = 0usize;
            while k < len && bytes[k] == b'#' && closing < hashes {
                closing += 1;
                k += 1;
            }
            if closing == hashes {
                return Some(k);
            }
        }
        j += char_len_at(code, j);
    }
    Some(len)
}

fn looks_like_char_literal(code: &str, start: usize) -> bool {
    let bytes = code.as_bytes();
    let len = code.len();
    let mut j = start + 1;
    let mut steps = 0usize;
    while j < len && steps < 8 {
        match bytes[j] {
            b'\n' => return false,
            b'\\' => {
                if j + 1 >= len {
                    return false;
                }
                j += 1 + char_len_at(code, j + 1);
                steps += 2;
            }
            b'\'' => return j > start + 1,
            _ => {
                j += char_len_at(code, j);
                steps += 1;
            }
        }
    }
    false
}

fn is_key_context(lang: Lang, code: &str, end: usize) -> bool {
    match lang {
        Lang::Json => next_non_ws_byte(code, end).is_some_and(|b| b == b':'),
        Lang::Config => next_non_ws_byte(code, end).is_some_and(|b| b == b':' || b == b'='),
        _ => false,
    }
}

fn next_non_ws_byte(code: &str, mut idx: usize) -> Option<u8> {
    let bytes = code.as_bytes();
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b' ' || b == b'\t' || b == b'\r' {
            idx += 1;
        } else {
            return Some(b);
        }
    }
    None
}

fn scan_number(code: &str, start: usize) -> usize {
    let bytes = code.as_bytes();
    let len = code.len();
    let mut i = start;
    if bytes[i] == b'0' && i + 1 < len {
        match bytes[i + 1] {
            b'x' | b'X' => {
                i += 2;
                while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
                    i += 1;
                }
                return consume_number_suffix(code, i);
            }
            b'b' | b'B' => {
                i += 2;
                while i < len && matches!(bytes[i], b'0' | b'1' | b'_') {
                    i += 1;
                }
                return consume_number_suffix(code, i);
            }
            b'o' | b'O' => {
                i += 2;
                while i < len && (matches!(bytes[i], b'0'..=b'7') || bytes[i] == b'_') {
                    i += 1;
                }
                return consume_number_suffix(code, i);
            }
            _ => {}
        }
    }
    while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if i < len
        && bytes[i] == b'.'
        && !(i + 1 < len && bytes[i + 1] == b'.')
        && (i + 1 >= len
            || bytes[i + 1].is_ascii_digit()
            || bytes[i + 1] == b'e'
            || bytes[i + 1] == b'E')
    {
        i += 1;
        while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < len && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < len && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        if j < len && bytes[j].is_ascii_digit() {
            i = j;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
        }
    }
    consume_number_suffix(code, i)
}

fn consume_number_suffix(code: &str, mut i: usize) -> usize {
    let len = code.len();
    while i < len && (code.as_bytes()[i].is_ascii_alphanumeric() || code.as_bytes()[i] == b'_') {
        i += 1;
    }
    i
}

fn is_pascal_case(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_uppercase() && word.chars().any(|c| c.is_lowercase())
}

fn classify_word(lang: Lang, word: &str, code: &str, end: usize) -> Option<TokenKind> {
    if lang == Lang::Config && is_key_context(lang, code, end) {
        return Some(TokenKind::Key);
    }
    if is_keyword(lang, word) {
        return Some(TokenKind::Keyword);
    }
    if is_type(lang, word) {
        return Some(TokenKind::Type);
    }
    if matches!(lang, Lang::Rust | Lang::Js | Lang::Python | Lang::Clike) && is_pascal_case(word) {
        return Some(TokenKind::Type);
    }
    None
}

fn is_keyword(lang: Lang, word: &str) -> bool {
    let lower;
    let w = if lang == Lang::Sql || lang == Lang::Config {
        lower = word.to_ascii_lowercase();
        lower.as_str()
    } else {
        word
    };
    match lang {
        Lang::Rust => matches!(
            w,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
                | "macro_rules"
        ),
        Lang::Js => matches!(
            w,
            "abstract"
                | "as"
                | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "declare"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "get"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "is"
                | "keyof"
                | "let"
                | "namespace"
                | "new"
                | "null"
                | "of"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "satisfies"
                | "set"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
                | "yield"
        ),
        Lang::Python => matches!(
            w,
            "False"
                | "None"
                | "True"
                | "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "case"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "self"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        Lang::Shell => matches!(
            w,
            "case"
                | "cd"
                | "do"
                | "done"
                | "echo"
                | "elif"
                | "else"
                | "esac"
                | "exit"
                | "export"
                | "false"
                | "fi"
                | "for"
                | "function"
                | "if"
                | "in"
                | "local"
                | "readonly"
                | "return"
                | "set"
                | "source"
                | "then"
                | "true"
                | "unset"
                | "while"
        ),
        Lang::Json => matches!(w, "true" | "false" | "null"),
        Lang::Sql => matches!(
            w,
            "add"
                | "all"
                | "alter"
                | "and"
                | "as"
                | "asc"
                | "between"
                | "by"
                | "case"
                | "constraint"
                | "create"
                | "default"
                | "delete"
                | "desc"
                | "distinct"
                | "drop"
                | "else"
                | "end"
                | "exists"
                | "false"
                | "foreign"
                | "from"
                | "group"
                | "having"
                | "if"
                | "in"
                | "index"
                | "inner"
                | "insert"
                | "into"
                | "is"
                | "join"
                | "key"
                | "left"
                | "like"
                | "limit"
                | "not"
                | "null"
                | "offset"
                | "on"
                | "or"
                | "order"
                | "outer"
                | "primary"
                | "references"
                | "returning"
                | "right"
                | "select"
                | "set"
                | "table"
                | "then"
                | "true"
                | "union"
                | "unique"
                | "update"
                | "values"
                | "when"
                | "where"
                | "with"
        ),
        Lang::Config => matches!(w, "true" | "false" | "null" | "yes" | "no" | "on" | "off"),
        Lang::Clike => matches!(
            w,
            "actor"
                | "as"
                | "associatedtype"
                | "async"
                | "auto"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "chan"
                | "class"
                | "const"
                | "constexpr"
                | "convenience"
                | "continue"
                | "debug"
                | "defer"
                | "default"
                | "delete"
                | "deinit"
                | "do"
                | "dynamic"
                | "else"
                | "enum"
                | "extension"
                | "extern"
                | "fallthrough"
                | "false"
                | "fileprivate"
                | "final"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "guard"
                | "if"
                | "import"
                | "in"
                | "init"
                | "inline"
                | "inout"
                | "interface"
                | "internal"
                | "is"
                | "lazy"
                | "let"
                | "map"
                | "mutating"
                | "namespace"
                | "new"
                | "nil"
                | "noexcept"
                | "null"
                | "nullptr"
                | "open"
                | "operator"
                | "override"
                | "package"
                | "private"
                | "protected"
                | "protocol"
                | "public"
                | "range"
                | "repeat"
                | "required"
                | "return"
                | "select"
                | "self"
                | "Self"
                | "sizeof"
                | "some"
                | "static"
                | "struct"
                | "subscript"
                | "super"
                | "switch"
                | "template"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typealias"
                | "typedef"
                | "typename"
                | "unowned"
                | "using"
                | "var"
                | "virtual"
                | "weak"
                | "where"
                | "while"
                | "willSet"
                | "didSet"
        ),
    }
}

fn is_type(lang: Lang, word: &str) -> bool {
    let lower;
    let w = if lang == Lang::Sql {
        lower = word.to_ascii_lowercase();
        lower.as_str()
    } else {
        word
    };
    match lang {
        Lang::Rust => matches!(
            w,
            "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Box"
                | "Arc"
                | "Rc"
                | "Cell"
                | "RefCell"
                | "HashMap"
                | "HashSet"
                | "BTreeMap"
                | "BTreeSet"
                | "Path"
                | "PathBuf"
                | "str"
                | "bool"
                | "char"
                | "usize"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "f32"
                | "f64"
        ),
        Lang::Js => matches!(
            w,
            "any"
                | "boolean"
                | "never"
                | "number"
                | "object"
                | "string"
                | "symbol"
                | "unknown"
                | "bigint"
                | "Array"
                | "Promise"
                | "Record"
                | "Map"
                | "Set"
                | "Date"
                | "RegExp"
                | "Error"
                | "Object"
                | "String"
                | "Number"
                | "Boolean"
        ),
        Lang::Python => matches!(
            w,
            "int"
                | "float"
                | "str"
                | "bool"
                | "list"
                | "dict"
                | "set"
                | "tuple"
                | "bytes"
                | "object"
                | "Optional"
                | "List"
                | "Dict"
                | "Tuple"
                | "Set"
                | "Any"
                | "Union"
                | "Callable"
                | "Iterable"
                | "Iterator"
        ),
        Lang::Sql => matches!(
            w,
            "int"
                | "integer"
                | "bigint"
                | "smallint"
                | "text"
                | "varchar"
                | "char"
                | "boolean"
                | "bool"
                | "date"
                | "time"
                | "timestamp"
                | "real"
                | "numeric"
                | "decimal"
                | "blob"
                | "serial"
                | "uuid"
                | "json"
                | "jsonb"
        ),
        Lang::Clike => matches!(
            w,
            "bool"
                | "char"
                | "double"
                | "float"
                | "int"
                | "long"
                | "short"
                | "signed"
                | "unsigned"
                | "void"
                | "size_t"
                | "ssize_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "string"
                | "any"
                | "error"
                | "String"
                | "Int"
                | "Double"
                | "Float"
                | "Bool"
                | "Error"
                | "Any"
                | "Void"
        ),
        Lang::Shell | Lang::Json | Lang::Config => false,
    }
}
