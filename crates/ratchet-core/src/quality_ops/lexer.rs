use std::fs;
use std::path::Path;

use crate::config::glob_matches;
use crate::toml::{TomlValue, parse_toml};
use crate::workspace::{is_ignored_workspace_path, normalize_rel_path};

use super::{
    BINDING_REL, NON_PRODUCT_PATTERNS, THRESHOLDS_REL, extract_backticked, has_ext_ci,
    markdown_bullets, markdown_section,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLang {
    Rust,
    TsJs,
    Python,
    Go,
}

impl SourceLang {
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let lower = path.to_ascii_lowercase();
        if has_ext_ci(path, "rs") {
            Some(Self::Rust)
        } else if has_ext_ci(path, "py") {
            Some(Self::Python)
        } else if has_ext_ci(path, "go") {
            Some(Self::Go)
        } else if [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]
            .iter()
            .any(|ext| lower.ends_with(ext))
            && !lower.ends_with(".d.ts")
        {
            Some(Self::TsJs)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TsJs => "ts_js",
            Self::Python => "python",
            Self::Go => "go",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokKind {
    Ident,
    Literal,
    Op,
    OpenParen,
    CloseParen,
    OpenBracket,
    CloseBracket,
    OpenBrace,
    CloseBrace,
    Semi,
    Comma,
    Colon,
    DoubleColon,
    Arrow,
    FatArrow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: TokKind,
    pub text: &'a str,
    pub line: u32,
    pub start: usize,
}

#[must_use]
pub fn load_configured_test_globs(root: &Path) -> Vec<String> {
    let mut globs = Vec::new();
    if let Ok(binding) = fs::read_to_string(root.join(BINDING_REL)) {
        let bullets = markdown_bullets(&markdown_section(&binding, "## Test paths"));
        for key in ["Tests", "Generated"] {
            if let Some(val) = bullets.get(key)
                && !val.starts_with("none:")
            {
                globs.extend(extract_backticked(val));
            }
        }
    }
    for rel in ["ratchet.toml", THRESHOLDS_REL] {
        if let Ok(raw) = fs::read_to_string(root.join(rel))
            && let Ok(parsed) = parse_toml(&raw)
            && let Some(list) = parsed
                .get("metrics")
                .and_then(TomlValue::as_table)
                .and_then(|t| t.get("test_paths"))
                .and_then(TomlValue::as_string_list)
        {
            globs.extend(list);
        }
    }
    globs.sort();
    globs.dedup();
    globs
}

#[must_use]
pub fn is_product_exempt_test_path(rel_path: &str, extra_globs: &[String]) -> bool {
    let norm = normalize_rel_path(rel_path);
    if is_ignored_workspace_path(&norm)
        || NON_PRODUCT_PATTERNS.iter().any(|p| glob_matches(p, &norm))
        || extra_globs.iter().any(|p| glob_matches(p, &norm))
    {
        return true;
    }
    let fname = Path::new(&norm)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    norm.starts_with("tests/")
        || norm.starts_with("test/")
        || norm.contains("/tests/")
        || norm.contains("/__tests__/")
        || norm.starts_with("benches/")
        || norm.contains("/benches/")
        || norm.starts_with("examples/")
        || norm.contains("/examples/")
        || norm.starts_with("crates/test-support/")
        || norm.contains("/test-support/")
        || norm.contains("/test_support/")
        || matches!(fname, "build.rs" | "tests.rs" | "conftest.py")
        || fname.starts_with("test_")
        || fname.ends_with("_test.rs")
        || fname.ends_with("_tests.rs")
        || fname.ends_with("_test.py")
        || fname.ends_with("_test.go")
        || fname.contains(".test.")
        || fname.contains(".spec.")
        || fname.ends_with(".d.ts")
}

fn count_newlines(bytes: &[u8]) -> u32 {
    let mut n = 0u32;
    for &b in bytes {
        if b == b'\n' {
            n += 1;
        }
    }
    n
}

fn is_ident_start(b: u8, lang: SourceLang) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || (lang == SourceLang::TsJs && b == b'$')
}

fn is_ident_continue(b: u8, lang: SourceLang) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || (lang == SourceLang::TsJs && b == b'$')
}

pub(crate) fn classify_rust_raw_string(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let mut j = i;
    if matches!(bytes.get(j), Some(b'b' | b'c')) && bytes.get(j + 1) == Some(&b'r') {
        j += 2;
    } else if bytes.get(j) == Some(&b'r') {
        j += 1;
    } else {
        return None;
    }
    let hash_start = j;
    while bytes.get(j) == Some(&b'#') {
        j += 1;
    }
    let hashes = j - hash_start;
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    Some((j + 1, hashes))
}

pub(crate) fn consume_rust_raw_string(bytes: &[u8], body_start: usize, hashes: usize) -> usize {
    let mut j = body_start;
    while j < bytes.len() {
        if bytes[j] == b'"' {
            let mut k = 0;
            while k < hashes && bytes.get(j + 1 + k) == Some(&b'#') {
                k += 1;
            }
            if k == hashes {
                return j + 1 + hashes;
            }
        }
        j += 1;
    }
    bytes.len()
}

pub(crate) fn consume_rust_char_literal(src: &str, i: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let quote_idx = if bytes.get(i) == Some(&b'b') && bytes.get(i + 1) == Some(&b'\'') {
        i + 1
    } else if bytes.get(i) == Some(&b'\'') {
        i
    } else {
        return None;
    };
    let after = quote_idx + 1;
    if after >= bytes.len() {
        return None;
    }
    if bytes[after] == b'\\' {
        let mut j = after + 2;
        while j < bytes.len() && bytes[j - 1] != b'\n' && j <= after + 12 {
            if bytes[j] == b'\'' {
                return Some(j + 1);
            }
            j += 1;
        }
        return None;
    }
    let ch = src[after..].chars().next()?;
    if ch == '\'' || ch == '\n' || ch == '\r' {
        return None;
    }
    let close = after + ch.len_utf8();
    (bytes.get(close) == Some(&b'\'')).then_some(close + 1)
}

pub(crate) fn consume_quoted_string(
    bytes: &[u8],
    start: usize,
    quote: u8,
    allow_escape: bool,
) -> usize {
    let mut j = start;
    while j < bytes.len() {
        if allow_escape && bytes[j] == b'\\' {
            j = (j + 2).min(bytes.len());
            continue;
        }
        if bytes[j] == quote {
            return j + 1;
        }
        j += 1;
    }
    bytes.len()
}

fn consume_block_comment(bytes: &[u8], i: usize, nested: bool) -> usize {
    let mut j = i + 2;
    let mut depth = 1usize;
    while j < bytes.len() {
        if nested && j + 1 < bytes.len() && bytes[j] == b'/' && bytes[j + 1] == b'*' {
            depth += 1;
            j += 2;
        } else if j + 1 < bytes.len() && bytes[j] == b'*' && bytes[j + 1] == b'/' {
            depth -= 1;
            j += 2;
            if depth == 0 {
                return j;
            }
        } else {
            j += 1;
        }
    }
    bytes.len()
}

fn classify_py_string(bytes: &[u8], i: usize) -> Option<(usize, u8, bool)> {
    let mut j = i;
    while j < bytes.len()
        && j < i + 2
        && matches!(bytes[j].to_ascii_lowercase(), b'r' | b'b' | b'f' | b'u')
    {
        j += 1;
    }
    let q = *bytes.get(j)?;
    if !matches!(q, b'"' | b'\'') {
        return None;
    }
    if bytes.get(j + 1) == Some(&q) && bytes.get(j + 2) == Some(&q) {
        Some((j + 3, q, true))
    } else {
        Some((j + 1, q, false))
    }
}

fn consume_py_string(bytes: &[u8], body_start: usize, q: u8, triple: bool) -> usize {
    if !triple {
        return consume_quoted_string(bytes, body_start, q, true);
    }
    let mut j = body_start;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            j = (j + 2).min(bytes.len());
        } else if bytes[j] == q && bytes.get(j + 1) == Some(&q) && bytes.get(j + 2) == Some(&q) {
            return j + 3;
        } else {
            j += 1;
        }
    }
    bytes.len()
}

#[must_use]
pub fn strip_comments_preserving_lines(lang: SourceLang, src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if lang == SourceLang::Python && b == b'#' {
            while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if lang != SourceLang::Python && i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if lang != SourceLang::Python && i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            let end = consume_block_comment(bytes, i, lang == SourceLang::Rust);
            for &cb in &bytes[i..end] {
                out.push(if cb == b'\n' { '\n' } else { ' ' });
            }
            i = end;
            continue;
        }
        if lang == SourceLang::Rust {
            if let Some((body_start, hashes)) = classify_rust_raw_string(bytes, i) {
                let end = consume_rust_raw_string(bytes, body_start, hashes);
                out.push_str(&src[i..end]);
                i = end;
                continue;
            }
            if matches!(b, b'b' | b'c') && bytes.get(i + 1) == Some(&b'"') {
                let end = consume_quoted_string(bytes, i + 2, b'"', true);
                out.push_str(&src[i..end]);
                i = end;
                continue;
            }
            if let Some(end) = consume_rust_char_literal(src, i) {
                out.push_str(&src[i..end]);
                i = end;
                continue;
            }
            if b == b'\'' {
                out.push('\'');
                i += 1;
                while i < bytes.len() && is_ident_continue(bytes[i], SourceLang::Rust) {
                    out.push(bytes[i] as char);
                    i += 1;
                }
                continue;
            }
        }
        if lang == SourceLang::Python
            && let Some((body_start, q, triple)) = classify_py_string(bytes, i)
        {
            let end = consume_py_string(bytes, body_start, q, triple);
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }
        if b == b'"' || (lang != SourceLang::Rust && b == b'\'') {
            let end = consume_quoted_string(bytes, i + 1, b, true);
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }
        if matches!(lang, SourceLang::TsJs | SourceLang::Go) && b == b'`' {
            let end = consume_quoted_string(bytes, i + 1, b'`', lang == SourceLang::TsJs);
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }
        let ch = src[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn lex_operator(src: &str, i: usize) -> (TokKind, &str, usize) {
    const OPS3: &[&str] = &[
        "...", "..=", "<<=", ">>=", "===", "!==", "??=", "&&=", "||=",
    ];
    const OPS2: &[&str] = &[
        "::", "->", "=>", "?.", "??", "..", "&&", "||", "==", "!=", "<=", ">=", "<<", ">>", "+=",
        "-=", "*=", "/=", "%=", "&=", "|=", "^=", ":=", "**",
    ];
    for &op in OPS3 {
        if src[i..].starts_with(op) {
            return (TokKind::Op, &src[i..i + 3], i + 3);
        }
    }
    for &op in OPS2 {
        if src[i..].starts_with(op) {
            let kind = match op {
                "::" => TokKind::DoubleColon,
                "->" => TokKind::Arrow,
                "=>" => TokKind::FatArrow,
                _ => TokKind::Op,
            };
            return (kind, &src[i..i + 2], i + 2);
        }
    }
    let b = src.as_bytes()[i];
    let kind = match b {
        b'(' => TokKind::OpenParen,
        b')' => TokKind::CloseParen,
        b'[' => TokKind::OpenBracket,
        b']' => TokKind::CloseBracket,
        b'{' => TokKind::OpenBrace,
        b'}' => TokKind::CloseBrace,
        b';' => TokKind::Semi,
        b',' => TokKind::Comma,
        b':' => TokKind::Colon,
        _ => TokKind::Op,
    };
    let step = src[i..].chars().next().map_or(1, char::len_utf8);
    (kind, &src[i..i + step], i + step)
}

fn handle_py_line_indent(
    bytes: &[u8],
    mut i: usize,
    line: u32,
    indent_stack: &mut Vec<usize>,
    tokens: &mut Vec<Token<'static>>,
) -> (usize, bool) {
    let mut indent = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b' ' => {
                indent += 1;
                i += 1;
            }
            b'\t' => {
                indent += 4;
                i += 1;
            }
            _ => break,
        }
    }
    if i >= bytes.len() || matches!(bytes[i], b'\n' | b'\r' | b'#') {
        return (i, true);
    }
    let top = indent_stack.last().copied().unwrap_or(0);
    if indent > top {
        indent_stack.push(indent);
        tokens.push(Token {
            kind: TokKind::OpenBrace,
            text: "{",
            line,
            start: i,
        });
    } else {
        while indent_stack.last().copied().unwrap_or(0) > indent {
            indent_stack.pop();
            tokens.push(Token {
                kind: TokKind::CloseBrace,
                text: "}",
                line,
                start: i,
            });
        }
    }
    (i, false)
}

fn try_lex_rust_literal<'a>(
    src: &'a str,
    i: usize,
    line: &mut u32,
) -> Option<(Option<Token<'a>>, usize)> {
    let bytes = src.as_bytes();
    let b = bytes[i];
    if let Some((body_start, hashes)) = classify_rust_raw_string(bytes, i) {
        let end = consume_rust_raw_string(bytes, body_start, hashes);
        let start_line = *line;
        *line += count_newlines(&bytes[i..end]);
        return Some((
            Some(Token {
                kind: TokKind::Literal,
                text: &src[i..end],
                line: start_line,
                start: i,
            }),
            end,
        ));
    }
    if matches!(b, b'b' | b'c') && bytes.get(i + 1) == Some(&b'"') {
        let end = consume_quoted_string(bytes, i + 2, b'"', true);
        let start_line = *line;
        *line += count_newlines(&bytes[i..end]);
        return Some((
            Some(Token {
                kind: TokKind::Literal,
                text: &src[i..end],
                line: start_line,
                start: i,
            }),
            end,
        ));
    }
    if let Some(end) = consume_rust_char_literal(src, i) {
        return Some((
            Some(Token {
                kind: TokKind::Literal,
                text: &src[i..end],
                line: *line,
                start: i,
            }),
            end,
        ));
    }
    if b == b'\'' {
        let mut j = i + 1;
        while j < bytes.len() && is_ident_continue(bytes[j], SourceLang::Rust) {
            j += 1;
        }
        return Some((None, j));
    }
    None
}

fn try_lex_string_or_comment<'a>(
    lang: SourceLang,
    src: &'a str,
    i: usize,
    line: &mut u32,
) -> Option<(Option<Token<'a>>, usize)> {
    let bytes = src.as_bytes();
    let b = bytes[i];
    if lang == SourceLang::Python && b == b'#' {
        let mut j = i + 1;
        while j < bytes.len() && !matches!(bytes[j], b'\n' | b'\r') {
            j += 1;
        }
        return Some((None, j));
    }
    if lang != SourceLang::Python && i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        return Some((None, j));
    }
    if lang != SourceLang::Python && i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
        let end = consume_block_comment(bytes, i, lang == SourceLang::Rust);
        *line += count_newlines(&bytes[i..end]);
        return Some((None, end));
    }
    if lang == SourceLang::Rust
        && let Some(res) = try_lex_rust_literal(src, i, line)
    {
        return Some(res);
    }
    if lang == SourceLang::Python
        && let Some((body_start, q, triple)) = classify_py_string(bytes, i)
    {
        let end = consume_py_string(bytes, body_start, q, triple);
        let start_line = *line;
        *line += count_newlines(&bytes[i..end]);
        return Some((
            Some(Token {
                kind: TokKind::Literal,
                text: &src[i..end],
                line: start_line,
                start: i,
            }),
            end,
        ));
    }
    if b == b'"' || (lang != SourceLang::Rust && b == b'\'') {
        let end = consume_quoted_string(bytes, i + 1, b, true);
        let start_line = *line;
        *line += count_newlines(&bytes[i..end]);
        return Some((
            Some(Token {
                kind: TokKind::Literal,
                text: &src[i..end],
                line: start_line,
                start: i,
            }),
            end,
        ));
    }
    if matches!(lang, SourceLang::TsJs | SourceLang::Go) && b == b'`' {
        let end = consume_quoted_string(bytes, i + 1, b'`', lang == SourceLang::TsJs);
        let start_line = *line;
        *line += count_newlines(&bytes[i..end]);
        return Some((
            Some(Token {
                kind: TokKind::Literal,
                text: &src[i..end],
                line: start_line,
                start: i,
            }),
            end,
        ));
    }
    None
}

fn lex_number_or_ident(
    lang: SourceLang,
    src: &str,
    i: usize,
    line: u32,
) -> Option<(Token<'_>, usize)> {
    let bytes = src.as_bytes();
    let b = bytes[i];
    if b.is_ascii_digit() {
        let mut j = i + 1;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'.'))
        {
            if bytes[j] == b'.' && bytes.get(j + 1) == Some(&b'.') {
                break;
            }
            j += 1;
        }
        return Some((
            Token {
                kind: TokKind::Literal,
                text: &src[i..j],
                line,
                start: i,
            },
            j,
        ));
    }
    if is_ident_start(b, lang) {
        let mut j = i + 1;
        while j < bytes.len() && is_ident_continue(bytes[j], lang) {
            j += 1;
        }
        let word = &src[i..j];
        let kind = if matches!(
            word,
            "true" | "false" | "True" | "False" | "None" | "null" | "nil" | "undefined"
        ) {
            TokKind::Literal
        } else {
            TokKind::Ident
        };
        return Some((
            Token {
                kind,
                text: word,
                line,
                start: i,
            },
            j,
        ));
    }
    None
}

#[must_use]
pub fn lex_source(lang: SourceLang, src: &str) -> Vec<Token<'_>> {
    let bytes = src.as_bytes();
    let mut tokens: Vec<Token<'_>> = Vec::with_capacity(bytes.len() / 5);
    let mut i = 0usize;
    let mut line = 1u32;
    let mut at_line_start = true;
    let mut paren_depth = 0usize;
    let mut indent_stack = vec![0usize];

    while i < bytes.len() {
        if lang == SourceLang::Python && at_line_start && paren_depth == 0 {
            let mut virtual_toks = Vec::new();
            let (next_i, still_blank) =
                handle_py_line_indent(bytes, i, line, &mut indent_stack, &mut virtual_toks);
            tokens.extend(virtual_toks);
            i = next_i;
            at_line_start = still_blank;
            if i >= bytes.len() {
                break;
            }
        }
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            at_line_start = true;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if lang == SourceLang::Python
            && b == b'\\'
            && matches!(bytes.get(i + 1), Some(b'\n' | b'\r'))
        {
            let crlf = bytes.get(i + 1) == Some(&b'\r') && bytes.get(i + 2) == Some(&b'\n');
            i += 2 + usize::from(crlf);
            line += 1;
            continue;
        }
        if let Some((opt_tok, next_i)) = try_lex_string_or_comment(lang, src, i, &mut line) {
            if let Some(tok) = opt_tok {
                at_line_start = false;
                tokens.push(tok);
            }
            i = next_i;
            continue;
        }
        at_line_start = false;
        if let Some((tok, next_i)) = lex_number_or_ident(lang, src, i, line) {
            tokens.push(tok);
            i = next_i;
            continue;
        }
        let (kind, text, next_i) = lex_operator(src, i);
        match kind {
            TokKind::OpenParen | TokKind::OpenBracket => paren_depth += 1,
            TokKind::CloseParen | TokKind::CloseBracket => {
                paren_depth = paren_depth.saturating_sub(1);
            }
            _ => {}
        }
        tokens.push(Token {
            kind,
            text,
            line,
            start: i,
        });
        i = next_i;
    }
    if lang == SourceLang::Python {
        while indent_stack.len() > 1 {
            indent_stack.pop();
            tokens.push(Token {
                kind: TokKind::CloseBrace,
                text: "}",
                line,
                start: bytes.len(),
            });
        }
    }
    tokens
}

#[must_use]
pub fn skip_balanced(tokens: &[Token<'_>], start: usize, open: TokKind, close: TokKind) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < tokens.len() {
        if tokens[i].kind == open {
            depth += 1;
        } else if tokens[i].kind == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    tokens.len()
}

#[must_use]
pub(crate) fn inner_span<'a>(
    tokens: &'a [Token<'a>],
    open: usize,
    end: usize,
    close: TokKind,
) -> &'a [Token<'a>] {
    let start = open + 1;
    let stop = if end > start && tokens.get(end - 1).is_some_and(|t| t.kind == close) {
        end - 1
    } else {
        end
    };
    tokens.get(start..stop).unwrap_or(&[])
}

fn is_test_cfg_inner(inner: &[Token<'_>]) -> bool {
    if inner.len() == 1 && inner[0].text == "test" {
        return true;
    }
    if inner.len() >= 4
        && inner[0].text == "all"
        && inner[1].kind == TokKind::OpenParen
        && inner.last().is_some_and(|t| t.kind == TokKind::CloseParen)
    {
        let args = &inner[2..inner.len() - 1];
        let mut depth = 0usize;
        let mut seg_start = 0usize;
        for (idx, tok) in args.iter().enumerate() {
            match tok.kind {
                TokKind::OpenParen | TokKind::OpenBracket => depth += 1,
                TokKind::CloseParen | TokKind::CloseBracket => depth = depth.saturating_sub(1),
                TokKind::Comma if depth == 0 => {
                    if idx == seg_start + 1 && args[seg_start].text == "test" {
                        return true;
                    }
                    seg_start = idx + 1;
                }
                _ => {}
            }
        }
        if args.len() == seg_start + 1 && args[seg_start].text == "test" {
            return true;
        }
    }
    false
}

fn parse_rust_attr_end(tokens: &[Token<'_>], idx: usize) -> Option<(usize, bool)> {
    if tokens.get(idx)?.text != "#" {
        return None;
    }
    let open = if tokens.get(idx + 1)?.text == "!" {
        idx + 2
    } else {
        idx + 1
    };
    if tokens.get(open)?.kind != TokKind::OpenBracket {
        return None;
    }
    let end = skip_balanced(tokens, open, TokKind::OpenBracket, TokKind::CloseBracket);
    let body = inner_span(tokens, open, end, TokKind::CloseBracket);
    let is_cfg_test = body.len() >= 4
        && body[0].text == "cfg"
        && body[1].kind == TokKind::OpenParen
        && body.last().is_some_and(|t| t.kind == TokKind::CloseParen)
        && is_test_cfg_inner(&body[2..body.len() - 1]);
    Some((end, is_cfg_test))
}

fn skip_rust_item_after_attrs(tokens: &[Token<'_>], mut j: usize) -> usize {
    while let Some((next_j, _)) = parse_rust_attr_end(tokens, j) {
        j = next_j;
    }
    while let Some(tok) = tokens.get(j) {
        if tok.text == "pub" {
            j += 1;
            if tokens.get(j).is_some_and(|t| t.kind == TokKind::OpenParen) {
                j = skip_balanced(tokens, j, TokKind::OpenParen, TokKind::CloseParen);
            }
        } else if matches!(tok.text, "async" | "const" | "unsafe" | "extern")
            || tok.kind == TokKind::Literal
        {
            j += 1;
        } else {
            break;
        }
    }
    let semi_only = tokens
        .get(j)
        .is_some_and(|t| matches!(t.text, "use" | "type" | "static"));
    while j < tokens.len() {
        match tokens[j].kind {
            TokKind::Semi => return j + 1,
            TokKind::OpenParen => {
                j = skip_balanced(tokens, j, TokKind::OpenParen, TokKind::CloseParen);
            }
            TokKind::OpenBracket => {
                j = skip_balanced(tokens, j, TokKind::OpenBracket, TokKind::CloseBracket);
            }
            TokKind::OpenBrace => {
                let after = skip_balanced(tokens, j, TokKind::OpenBrace, TokKind::CloseBrace);
                if semi_only {
                    j = after;
                } else {
                    return after;
                }
            }
            _ => j += 1,
        }
    }
    tokens.len()
}

#[must_use]
pub fn strip_rust_cfg_test_tokens<'a>(tokens: &[Token<'a>]) -> Vec<Token<'a>> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if let Some((attr_end, true)) = parse_rust_attr_end(tokens, i) {
            i = skip_rust_item_after_attrs(tokens, attr_end);
            continue;
        }
        out.push(tokens[i]);
        i += 1;
    }
    out
}

fn skip_ascii_ws(bytes: &[u8], mut j: usize) -> usize {
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    j
}

fn skip_rust_non_code_at(src: &str, i: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(j);
    }
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
        return Some(consume_block_comment(bytes, i, true));
    }
    if let Some((body_start, hashes)) = classify_rust_raw_string(bytes, i) {
        return Some(consume_rust_raw_string(bytes, body_start, hashes));
    }
    if bytes[i] == b'"' {
        return Some(consume_quoted_string(bytes, i + 1, b'"', true));
    }
    consume_rust_char_literal(src, i)
}

fn find_rust_attr_close_bracket(src: &str, open_bracket: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut j = open_bracket;
    let mut depth = 0usize;
    while j < bytes.len() {
        if let Some(next_j) = skip_rust_non_code_at(src, j) {
            j = next_j;
            continue;
        }
        if bytes[j] == b'[' {
            depth += 1;
        } else if bytes[j] == b']' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(j);
            }
        }
        j += 1;
    }
    None
}

#[must_use]
pub fn rust_has_cfg_test(src: &str) -> bool {
    if !src.contains('#') || !src.contains('[') || !src.contains("cfg") || !src.contains("test") {
        return false;
    }
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next_i) = skip_rust_non_code_at(src, i) {
            i = next_i;
            continue;
        }
        if bytes[i] == b'#' {
            let attr_start = i;
            let mut j = skip_ascii_ws(bytes, i + 1);
            if bytes.get(j) == Some(&b'!') {
                j = skip_ascii_ws(bytes, j + 1);
            }
            if bytes.get(j) == Some(&b'[')
                && let Some(close) = find_rust_attr_close_bracket(src, j)
            {
                let slice = &src[attr_start..=close];
                if slice.contains("cfg") && slice.contains("test") {
                    let toks = lex_source(SourceLang::Rust, slice);
                    if parse_rust_attr_end(&toks, 0).is_some_and(|(_, is_test)| is_test) {
                        return true;
                    }
                }
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let p = std::env::temp_dir().join(format!("rq-lex-{tag}-{}-{ns}", std::process::id()));
        let _ = fs::create_dir_all(&p);
        p
    }

    #[test]
    fn source_lang_and_exempt_paths_cover_all_languages() {
        assert_eq!(
            SourceLang::from_path("a.rs").map(SourceLang::as_str),
            Some("rust")
        );
        assert_eq!(
            SourceLang::from_path("a.tsx").map(SourceLang::as_str),
            Some("ts_js")
        );
        assert_eq!(
            SourceLang::from_path("a.py").map(SourceLang::as_str),
            Some("python")
        );
        assert_eq!(
            SourceLang::from_path("a.go").map(SourceLang::as_str),
            Some("go")
        );
        assert_eq!(SourceLang::from_path("a.d.ts"), None);
        assert_eq!(SourceLang::from_path("README.md"), None);

        let dir = scratch_dir("globs");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join(BINDING_REL),
            "## Test paths\n- Tests: `custom_tests/**`\n- Generated: `none: none`\n",
        );
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[metrics]\ntest_paths = [\"extra_specs/**\"]\n",
        );
        let globs = load_configured_test_globs(&dir);
        assert!(is_product_exempt_test_path("custom_tests/foo.rs", &globs));
        assert!(is_product_exempt_test_path("extra_specs/bar.ts", &globs));
        assert!(is_product_exempt_test_path(
            "crates/a/src/foo_tests.rs",
            &globs
        ));
        assert!(is_product_exempt_test_path("crates/a/benches/b.rs", &globs));
        assert!(!is_product_exempt_test_path("crates/a/src/lib.rs", &globs));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rust_lexer_handles_lifetimes_raw_strings_nested_comments_and_cfg_test() {
        let src = r##"
/* outer /* nested */ comment */
pub fn prod<'a>(s: &'a str) -> char {
    let raw = r#"not #[cfg(test)] { }"#;
    let braw = br#"bytes"#;
    let bstr = b"hello\n\"world\"";
    let cstr = c"cstr";
    let esc_ch = '\n';
    let b_ch = b'x';
    let plain_ch = '{';
    let rng = 1..=10;
    let _ = (raw, braw, bstr, cstr, esc_ch, b_ch, plain_ch, rng);
    s.chars().next().unwrap_or('z')
}

#[cfg(test)]
use std::{fs, io};

#[cfg(all(unix, test))]
#[allow(dead_code)]
pub(crate) async fn test_only_helper() {
    if true {
        let _ = 1;
    }
}

#[cfg(feature = "extra")]
pub fn kept_feature_fn() -> i32 {
    42
}
"##;
        assert!(rust_has_cfg_test(src));
        assert!(rust_has_cfg_test("# [cfg(test)]\nmod t {}\n"));
        assert!(!rust_has_cfg_test(
            "// #[cfg(test)]\npub fn line_comment() {}"
        ));
        assert!(!rust_has_cfg_test(
            "#[attr([x])]\n#[cfg(feature = \"test\")]\npub fn nested_attr() {}"
        ));
        assert!(!rust_has_cfg_test("#[cfg(test"));
        assert!(!rust_has_cfg_test("pub fn plain() {}"));
        assert!(!rust_has_cfg_test(
            "#[cfg(feature = \"test_helper\")] pub fn f() {}"
        ));
        assert!(!rust_has_cfg_test(
            "#[cfg(all(not(windows), feature = \"test_x\"))] pub fn g() {}"
        ));
        let stripped_comments = strip_comments_preserving_lines(SourceLang::Rust, src);
        assert!(!stripped_comments.contains("nested"));
        assert!(stripped_comments.contains("kept_feature_fn"));

        let toks = lex_source(SourceLang::Rust, src);
        let prod_toks = strip_rust_cfg_test_tokens(&toks);
        assert!(prod_toks.iter().any(|t| t.text == "prod"));
        assert!(prod_toks.iter().any(|t| t.text == "kept_feature_fn"));
        assert!(!prod_toks.iter().any(|t| t.text == "test_only_helper"));
        assert!(!prod_toks.iter().any(|t| t.text == "io"));

        let edge_cfg = "\
#[cfg(all(test, not(windows)))]
pub fn arr_fn(x: [u8; 4]) {}
#[cfg(test)]
const TOP_ARR: [u8; 4] = [0; 4];
#[cfg(test)]
pub struct UnclosedEOF
";
        let edge_toks = strip_rust_cfg_test_tokens(&lex_source(SourceLang::Rust, edge_cfg));
        assert_eq!(edge_toks.len(), 0);
        let unclosed_attr = strip_rust_cfg_test_tokens(&lex_source(SourceLang::Rust, "#[cfg(test"));
        assert_eq!(unclosed_attr.len(), 5);
    }

    #[test]
    fn python_ts_and_go_lexers_handle_strings_comments_and_indents() {
        let py = "\
# comment
def calc(x):
\tif x > 0:
\t\ts = f\"\"\"multi\nline\\\"\"\"\"
\t\ts2 = 'single\\'q'
\t\ty = 1 + \\\n\t\t    2
\t\treturn True
\treturn None
  # trailing indented comment
    ";
        let py_clean = strip_comments_preserving_lines(SourceLang::Python, py);
        assert!(!py_clean.contains("# comment"));
        let py_toks = lex_source(SourceLang::Python, py);
        assert!(py_toks.iter().any(|t| t.kind == TokKind::OpenBrace));
        assert!(py_toks.iter().any(|t| t.kind == TokKind::CloseBrace));
        for cont in [
            "from thirdparty \\\r\n    import os\r\n",
            "from thirdparty \\\r    import os\r",
        ] {
            let texts: Vec<&str> = lex_source(SourceLang::Python, cont)
                .into_iter()
                .map(|t| t.text)
                .collect();
            assert_eq!(texts, vec!["from", "thirdparty", "import", "os"]);
        }
        let cr_comment = "# note\rimport thirdparty\r";
        let cr_texts: Vec<&str> = lex_source(SourceLang::Python, cr_comment)
            .into_iter()
            .map(|t| t.text)
            .collect();
        assert_eq!(cr_texts, vec!["import", "thirdparty"]);
        let cr_stripped = strip_comments_preserving_lines(SourceLang::Python, cr_comment);
        assert!(!cr_stripped.contains("# note"));
        assert!(cr_stripped.contains("import thirdparty"));

        let ts = "// c1\n/* c2 */\nconst $f = (x) => `tpl ${x}`; const ok = x === 1;\n";
        let ts_clean = strip_comments_preserving_lines(SourceLang::TsJs, ts);
        assert!(!ts_clean.contains("c1"));
        let ts_toks = lex_source(SourceLang::TsJs, ts);
        assert!(ts_toks.iter().any(|t| t.text == "==="));

        let go = "package p\nfunc f() string { return `raw\\n` }\n";
        let go_clean = strip_comments_preserving_lines(SourceLang::Go, go);
        assert!(go_clean.contains("`raw\\n`"));
        let go_toks = lex_source(SourceLang::Go, go);
        assert!(go_toks.iter().any(|t| t.text == "func"));

        let _ = strip_comments_preserving_lines(SourceLang::Rust, "r##\"inner \"# quote\"##");
        let _ = strip_comments_preserving_lines(SourceLang::Rust, "/* unclosed block");
        let _ = lex_source(SourceLang::Rust, "/* unclosed block");
        let _ = lex_source(
            SourceLang::Rust,
            "let q = '\\''; let u = '\\u{1F600}'; let e = ''; let nl = '\n'; let trail = '",
        );
        let _ = lex_source(SourceLang::Rust, "let bad_esc = '\\x");
        let _ = strip_comments_preserving_lines(SourceLang::Rust, "let a = r#\"unclosed");
        let _ = lex_source(SourceLang::Rust, "let b = \"unclosed");
        let _ = lex_source(SourceLang::Python, "s = \"\"\"unclosed");
        assert_eq!(
            skip_balanced(&go_toks, 0, TokKind::OpenBrace, TokKind::CloseBrace),
            go_toks.len()
        );
    }

    #[test]
    fn rust_attr_raw_strings_chars_comments_inner_and_truncated_eof() {
        assert!(rust_has_cfg_test(
            "#[doc = r#\"\\\"#]\n#[cfg(test)]\nmod t { const S: &str = \"a]\"; }"
        ));
        assert!(rust_has_cfg_test(
            "#[attr('[')]\n#[cfg(test)]\nmod t { const C: char = ']'; }"
        ));
        assert!(rust_has_cfg_test(
            "#[allow(\n // [note\n dead_code\n)]\n#[cfg(test)]\nmod t { /* ] */ }"
        ));
        assert!(rust_has_cfg_test(
            "#[allow(/* /* [ */ ] */ dead_code)]\n#[cfg(test)]\nmod t {}"
        ));
        assert!(rust_has_cfg_test("#![cfg(test)]\nfn test_only() {}"));
        assert!(rust_has_cfg_test("#! [cfg(test)]\nfn test_only() {}"));
        assert!(!rust_has_cfg_test("#![allow(dead_code)]\nfn prod() {}"));

        let inner_stripped =
            strip_rust_cfg_test_tokens(&lex_source(SourceLang::Rust, "#![cfg(test)]\nfn h() {}"));
        assert_eq!(inner_stripped.len(), 0);

        for truncated in ["#", "#!", "#foo", "#!foo", "#[", "#![", "#[cfg(test"] {
            let toks = lex_source(SourceLang::Rust, truncated);
            let _ = strip_rust_cfg_test_tokens(&toks);
            assert!(!rust_has_cfg_test(truncated));
        }
    }
}
