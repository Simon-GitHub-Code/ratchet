use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::lexer::{
    SourceLang, TokKind, Token, classify_rust_raw_string, consume_quoted_string,
    consume_rust_char_literal, consume_rust_raw_string, inner_span, lex_source, skip_balanced,
    strip_comments_preserving_lines,
};
use super::{
    BINDING_REL, DEFAULT_TEST_PATTERNS, KIND_EARLY_RETURN_SKIP, KIND_MOCK_ONLY,
    KIND_SELF_COMPARISON, KIND_ZERO_ASSERTION, TamperFinding, TautologyFinding, TestTamperReport,
    collapse_ws, extract_backticked, git_raw_output, git_show_file, is_allowed_skip_reason,
    is_assertion_line, markdown_bullets, markdown_section, matches_any_glob, resolve_base_commit,
    split_top_level_args,
};

pub const KIND_VACUOUS_CONDITION: &str = "vacuous-condition";
pub const KIND_WEAK_ASSERTION: &str = "weak-assertion";
pub const KIND_SLEEP_IN_TEST: &str = "sleep-in-test";
pub const KIND_SILENT_CATCH: &str = "silent-catch";
pub const KIND_DISCARDED_VERDICT: &str = "discarded-verdict";

fn lang_for_label(label: &str) -> SourceLang {
    SourceLang::from_path(label).unwrap_or(SourceLang::TsJs)
}

fn brace_has_mock(body: &str) -> bool {
    [".toHaveBeenCalled", ".toHaveReturned", ".assert_called"]
        .iter()
        .any(|p| body.contains(p))
}

fn is_bare_ok_or_err_expr(cond: &str) -> bool {
    let trimmed = cond.trim();
    for suffix in [".is_ok()", ".is_err()"] {
        if let Some(stem) = trimmed.strip_suffix(suffix) {
            let s = stem.trim();
            if !s.is_empty() && !s.contains("&&") && !s.contains("||") && !s.contains("==") {
                return true;
            }
        }
    }
    false
}

fn skip_literal_at(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    if !prev_ident {
        if let Some((body_start, hashes)) = classify_rust_raw_string(bytes, i) {
            return Some(consume_rust_raw_string(bytes, body_start, hashes));
        }
        if let Some(end) = consume_rust_char_literal(text, i) {
            return Some(end);
        }
    }
    let b = bytes[i];
    if matches!(b, b'"' | b'`') {
        return Some(consume_quoted_string(bytes, i + 1, b, true));
    }
    None
}

fn find_matching_paren(text: &str, open_idx: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let (mut depth, mut i) = (0usize, open_idx);
    while i < bytes.len() {
        if let Some(next_i) = skip_literal_at(text, i) {
            i = next_i;
            continue;
        }
        if bytes[i] == b'(' {
            depth += 1;
        } else if bytes[i] == b')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn count_lf(bytes: &[u8]) -> usize {
    let mut n = 0usize;
    for &b in bytes {
        if b == b'\n' {
            n += 1;
        }
    }
    n
}

fn collect_balanced_calls<'a>(body: &'a str, prefixes: &[&str]) -> Vec<(usize, &'a str)> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut line_off = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next_i) = skip_literal_at(body, i) {
            line_off += count_lf(&bytes[i..next_i]);
            i = next_i;
            continue;
        }
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary
            && let Some(pref) = prefixes
                .iter()
                .find(|&&p| bytes[i..].starts_with(p.as_bytes()))
        {
            let open_paren = i + pref.len() - 1;
            if let Some(close_paren) = find_matching_paren(body, open_paren) {
                out.push((line_off, &body[open_paren + 1..close_paren]));
                line_off += count_lf(&bytes[i..=close_paren]);
                i = close_paren + 1;
                continue;
            }
        }
        if bytes[i] == b'\n' {
            line_off += 1;
        }
        i += 1;
    }
    out
}

fn classify_rust_macro_assert(text: &str) -> (bool, bool) {
    let macros = [
        "assert_matches!(",
        "prop_assert_eq!(",
        "prop_assert_ne!(",
        "assert_eq!(",
        "assert_ne!(",
        "debug_assert_eq!(",
        "debug_assert_ne!(",
    ];
    if macros.iter().any(|m| text.contains(m)) {
        return (true, true);
    }
    for snap in [
        "insta::assert_",
        "assert_snapshot!(",
        "assert_json_snapshot!(",
        "assert_debug_snapshot!(",
        "assert_yaml_snapshot!(",
        "assert_compact_json_snapshot!(",
    ] {
        if text.contains(snap) {
            return (true, true);
        }
    }
    let plains = ["prop_assert!(", "assert!(", "debug_assert!("];
    let mut any_obs = plains.iter().any(|p| text.contains(p));
    let mut any_strong = false;
    for (_, inner) in collect_balanced_calls(text, &plains) {
        any_obs = true;
        let first = split_top_level_args(inner)
            .into_iter()
            .next()
            .unwrap_or_default();
        if !is_bare_ok_or_err_expr(&collapse_ws(&first)) {
            any_strong = true;
        }
    }
    (any_obs, any_strong)
}

fn body_assertion_strength(body: &str, attrs: &str, helpers: &BTreeSet<String>) -> (bool, bool) {
    if attrs.contains("#[should_panic") {
        return (true, true);
    }
    let (mut any_obs, mut any_strong) = classify_rust_macro_assert(body);
    for raw in body.lines() {
        let t = raw.trim();
        if [
            ".unwrap_err(",
            ".expect_err(",
            "assert(",
            "fc.assert(",
            "t.Error",
            "t.Fatal",
            "t.Fail",
            "require.",
        ]
        .iter()
        .any(|p| t.contains(p))
            || t.find("expect(")
                .is_some_and(|i| !brace_has_mock(&t[i..]) && t[i..].contains(")."))
        {
            any_obs = true;
            any_strong = true;
        }
    }
    for helper in helpers {
        if contains_call(body, helper) {
            any_obs = true;
            any_strong = true;
        }
    }
    (any_obs, any_strong)
}

fn contains_call(body: &str, fn_name: &str) -> bool {
    let bytes = body.as_bytes();
    let needle = fn_name.as_bytes();
    if needle.is_empty() || bytes.len() <= needle.len() {
        return false;
    }
    let mut pos = 0usize;
    while let Some(rel) = body[pos..].find(fn_name) {
        let idx = pos + rel;
        let before_ok =
            idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
        let mut after = idx + needle.len();
        while after < bytes.len() && bytes[after].is_ascii_whitespace() {
            after += 1;
        }
        if before_ok
            && (bytes.get(after) == Some(&b'(')
                || (bytes.get(after) == Some(&b':')
                    && bytes.get(after + 1) == Some(&b':')
                    && bytes.get(after + 2) == Some(&b'<')))
        {
            return true;
        }
        pos = idx + needle.len();
    }
    false
}

fn extract_brace_span(text: &str, open_idx: usize) -> (&str, usize) {
    let bytes = text.as_bytes();
    let (mut depth, mut i) = (0usize, open_idx);
    while i < bytes.len() {
        if let Some(next_i) = skip_literal_at(text, i) {
            i = next_i;
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
        } else if bytes[i] == b'}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return (&text[open_idx + 1..i], i + 1);
            }
        }
        i += 1;
    }
    (&text[open_idx + 1..], bytes.len())
}

fn find_fn_open_brace(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let (mut nested, mut i) = (0usize, from);
    while i < bytes.len() {
        if let Some(next_i) = skip_literal_at(text, i) {
            i = next_i;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' => nested += 1,
            b')' | b']' => nested = nested.saturating_sub(1),
            b';' if nested == 0 => return None,
            b'{' if nested == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn collect_asserting_helpers(clean: &str) -> BTreeSet<String> {
    let mut fn_bodies: BTreeMap<String, &str> = BTreeMap::new();
    let mut pos = 0usize;
    while pos < clean.len() {
        let next_fn = clean[pos..]
            .find("fn ")
            .map(|i| (pos + i, 3usize))
            .into_iter()
            .chain(clean[pos..].find("function ").map(|i| (pos + i, 9usize)))
            .min_by_key(|(idx, _)| *idx);
        let Some((idx, kw_len)) = next_fn else {
            break;
        };
        let before_ok = idx == 0
            || !(clean.as_bytes()[idx - 1].is_ascii_alphanumeric()
                || clean.as_bytes()[idx - 1] == b'_');
        if !before_ok {
            pos = idx + kw_len;
            continue;
        }
        let after = clean[idx + kw_len..].trim_start();
        let name_end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let name = &after[..name_end];
        if !name.is_empty()
            && let Some(open) = find_fn_open_brace(clean, idx + kw_len)
        {
            let (body, end) = extract_brace_span(clean, open);
            fn_bodies.insert(name.to_owned(), body);
            pos = end;
            continue;
        }
        pos = idx + kw_len;
    }
    let empty = BTreeSet::new();
    let mut asserting: BTreeSet<String> = fn_bodies
        .iter()
        .filter(|(_, body)| body_assertion_strength(body, "", &empty).0)
        .map(|(name, _)| name.clone())
        .collect();
    loop {
        let mut added = false;
        for (name, body) in &fn_bodies {
            if !asserting.contains(name) && asserting.iter().any(|h| contains_call(body, h)) {
                asserting.insert(name.clone());
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    asserting
}

fn has_rust_test_attr(attrs: &str) -> bool {
    for raw in attrs.lines() {
        let t = raw.trim();
        let Some(inner) = t.strip_prefix("#[").and_then(|s| s.strip_suffix(']')) else {
            continue;
        };
        let head = inner.split('(').next().unwrap_or("").trim();
        if head == "test"
            || head.ends_with("::test")
            || head == "rstest"
            || head.ends_with("::rstest")
            || head == "test_case"
            || head.ends_with("::test_case")
        {
            return true;
        }
    }
    false
}

fn signature_returns_result(sig: &str) -> bool {
    sig.split_once("->")
        .is_some_and(|(_, ret)| ret.contains("Result"))
}

fn check_rust_vacuity_tokens(
    label: &str,
    fn_name: &str,
    base_line: usize,
    body: &str,
    returns_result: bool,
    helpers: &BTreeSet<String>,
    findings: &mut Vec<TautologyFinding>,
) {
    let toks = lex_source(SourceLang::Rust, body);
    let mut i = 0usize;
    while i < toks.len() {
        if toks[i].text == "let" {
            let mut j = i + 1;
            while j < toks.len() && toks[j].kind != TokKind::Semi {
                if toks[j].kind == TokKind::OpenBrace {
                    if j > i + 1 && toks[j - 1].text == "else" {
                        let end = skip_balanced(&toks, j, TokKind::OpenBrace, TokKind::CloseBrace);
                        let else_toks = inner_span(&toks, j, end, TokKind::CloseBrace);
                        if let Some(ret_pos) = else_toks.iter().position(|t| t.text == "return") {
                            let next_tok = else_toks.get(ret_pos + 1);
                            let returns_err =
                                returns_result && next_tok.is_some_and(|t| t.text == "Err");
                            if !returns_err {
                                let ln = base_line + (toks[j].line as usize).saturating_sub(1);
                                findings.push(TautologyFinding::new(
                                    label,
                                    ln,
                                    KIND_EARLY_RETURN_SKIP,
                                    fn_name,
                                    "silent let-else return skip in test",
                                ));
                            }
                        }
                        break;
                    }
                    j = skip_balanced(&toks, j, TokKind::OpenBrace, TokKind::CloseBrace);
                } else {
                    j += 1;
                }
            }
        }
        i += 1;
    }
    check_unguarded_if_let(label, fn_name, base_line, body, &toks, helpers, findings);
}

fn block_has_fail_or_assert(block_text: &str, helpers: &BTreeSet<String>) -> bool {
    body_assertion_strength(block_text, "", helpers).0
        || block_text.contains("panic!(")
        || block_text.contains("unreachable!(")
}

fn find_if_branch_open_brace(toks: &[Token<'_>], if_idx: usize) -> Option<usize> {
    let mut j = if_idx + 1;
    let mut seen_eq = true;
    while j < toks.len() {
        match toks[j].kind {
            TokKind::Ident if toks[j].text == "let" => {
                seen_eq = false;
                j += 1;
            }
            TokKind::OpenParen => {
                j = skip_balanced(toks, j, TokKind::OpenParen, TokKind::CloseParen);
            }
            TokKind::OpenBracket => {
                j = skip_balanced(toks, j, TokKind::OpenBracket, TokKind::CloseBracket);
            }
            TokKind::OpenBrace if !seen_eq => {
                j = skip_balanced(toks, j, TokKind::OpenBrace, TokKind::CloseBrace);
            }
            TokKind::OpenBrace => return Some(j),
            TokKind::Op if !seen_eq && toks[j].text == "=" => {
                seen_eq = true;
                j += 1;
            }
            TokKind::Semi => return None,
            _ => j += 1,
        }
    }
    None
}

fn check_unguarded_if_let(
    label: &str,
    fn_name: &str,
    base_line: usize,
    body: &str,
    toks: &[Token<'_>],
    helpers: &BTreeSet<String>,
    findings: &mut Vec<TautologyFinding>,
) {
    let mut i = 0usize;
    while i + 1 < toks.len() {
        if toks[i].text == "if" && toks[i + 1].text == "let" {
            let abs_if = toks[i].start;
            let Some(open_tok) = find_if_branch_open_brace(toks, i) else {
                i += 1;
                continue;
            };
            let (then_body, mut chain_end_byte) = extract_brace_span(body, toks[open_tok].start);
            let mut any_branch_assert = body_assertion_strength(then_body, "", helpers).0;
            let mut chain_end =
                skip_balanced(toks, open_tok, TokKind::OpenBrace, TokKind::CloseBrace);
            let mut has_else_guard = false;
            while toks.get(chain_end).is_some_and(|t| t.text == "else") {
                match toks.get(chain_end + 1) {
                    Some(tok) if tok.kind == TokKind::OpenBrace => {
                        let (else_body, after_else) = extract_brace_span(body, tok.start);
                        has_else_guard = block_has_fail_or_assert(else_body, helpers);
                        chain_end = skip_balanced(
                            toks,
                            chain_end + 1,
                            TokKind::OpenBrace,
                            TokKind::CloseBrace,
                        );
                        chain_end_byte = after_else;
                        break;
                    }
                    Some(tok) if tok.text == "if" => {
                        let Some(branch_open) = find_if_branch_open_brace(toks, chain_end + 1)
                        else {
                            break;
                        };
                        let (branch_body, after_branch) =
                            extract_brace_span(body, toks[branch_open].start);
                        any_branch_assert |= body_assertion_strength(branch_body, "", helpers).0;
                        chain_end = skip_balanced(
                            toks,
                            branch_open,
                            TokKind::OpenBrace,
                            TokKind::CloseBrace,
                        );
                        chain_end_byte = after_branch;
                    }
                    _ => break,
                }
            }
            if !has_else_guard && any_branch_assert {
                let outside = format!("{}\n{}", &body[..abs_if], &body[chain_end_byte..]);
                if !body_assertion_strength(&outside, "", helpers).0 {
                    let ln = base_line + (toks[i].line as usize).saturating_sub(1);
                    findings.push(TautologyFinding::new(
                        label,
                        ln,
                        KIND_VACUOUS_CONDITION,
                        fn_name,
                        "unguarded if-let block contains test's only assertions without else panic",
                    ));
                }
            }
            i = chain_end;
            continue;
        }
        i += 1;
    }
}

struct DiscoveredTest {
    name: String,
    attrs: String,
    sig: String,
    modifier: &'static str,
    base_line: usize,
    open_idx: usize,
}

fn try_discover_test_on_line(
    clean: &str,
    t: &str,
    offset: usize,
    idx: usize,
    attrs: String,
) -> Option<DiscoveredTest> {
    if let Some(rest) = t.strip_prefix("proptest!(")
        && rest.contains('|')
        && let Some(rel_open) = clean[offset..].find('{')
    {
        return Some(DiscoveredTest {
            name: String::from("proptest"),
            attrs,
            sig: String::new(),
            modifier: "",
            base_line: idx + 1,
            open_idx: offset + rel_open,
        });
    }
    if let Some(fp) = t.find("fn ")
        && (fp == 0 || t[..fp].ends_with("pub ") || t[..fp].ends_with("async "))
    {
        let after_fn = t[fp + 3..].trim_start();
        let name_end = after_fn
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after_fn.len());
        let name = &after_fn[..name_end];
        if !name.is_empty()
            && let Some(open) = find_fn_open_brace(clean, offset + fp + 3)
        {
            let sig = clean[offset..open].to_owned();
            let zero_params = sig
                .split_once('(')
                .and_then(|(_, r)| r.split_once(')'))
                .is_some_and(|(p, _)| p.trim().is_empty());
            if has_rust_test_attr(&attrs) || (name.starts_with("test_") && zero_params) {
                return Some(DiscoveredTest {
                    name: name.to_owned(),
                    attrs,
                    sig,
                    modifier: "",
                    base_line: idx + 1,
                    open_idx: open,
                });
            }
        }
        return None;
    }
    if let Some(rest) = t.strip_prefix("func Test") {
        let name = format!("Test{}", rest.split('(').next().unwrap_or("").trim());
        return find_fn_open_brace(clean, offset).map(|open| DiscoveredTest {
            name,
            attrs,
            sig: String::new(),
            modifier: "",
            base_line: idx + 1,
            open_idx: open,
        });
    }
    for (pref, modifier) in [
        ("test.skip(", "skip"),
        ("it.skip(", "skip"),
        ("test(", ""),
        ("it(", ""),
    ] {
        if let Some(rest) = t.strip_prefix(pref)
            && let Some(q) = rest
                .chars()
                .next()
                .filter(|c| matches!(c, '\'' | '"' | '`'))
            && let Some((name, _)) = rest[1..].split_once(q)
            && let Some(rel_b) = clean[offset..].find('{')
        {
            return Some(DiscoveredTest {
                name: name.to_owned(),
                attrs,
                sig: String::new(),
                modifier,
                base_line: idx + 1,
                open_idx: offset + rel_b,
            });
        }
    }
    None
}

fn discover_tests_in_clean(clean: &str) -> Vec<DiscoveredTest> {
    let mut out = Vec::new();
    let mut pending_attrs = String::new();
    let mut offset = 0usize;
    for (idx, raw) in clean.split('\n').enumerate() {
        let lead = raw.len() - raw.trim_start().len();
        let line_start = offset + lead;
        offset += raw.len() + 1;
        let t = raw.trim();
        if t.starts_with("#[") {
            pending_attrs.push_str(t);
            pending_attrs.push('\n');
            continue;
        }
        if t.is_empty() && !pending_attrs.is_empty() {
            continue;
        }
        let attrs = std::mem::take(&mut pending_attrs);
        if let Some(found) = try_discover_test_on_line(clean, t, line_start, idx, attrs) {
            out.push(found);
        }
    }
    out
}

fn check_anti_vacuity_patterns(
    label: &str,
    fn_name: &str,
    base_line: usize,
    body: &str,
    lang: SourceLang,
    bf: &mut Vec<TautologyFinding>,
) {
    let sleep_needles: &[&str] = match lang {
        SourceLang::Rust => &[
            "thread::sleep(",
            "std::thread::sleep(",
            "tokio::time::sleep(",
        ],
        SourceLang::Go => &["time.Sleep("],
        SourceLang::TsJs | SourceLang::Python => &["setTimeout(", "time.sleep("],
    };
    let discard_needles: &[&str] = &[
        ".verify(",
        ".check(",
        ".is_ok()",
        ".is_err()",
        "verify_",
        "check_",
        "run_audit(",
        "run_formal_",
        "assert_",
    ];
    for (off, raw) in body.lines().enumerate() {
        let bt = raw.trim();
        let ln = base_line + off;
        if sleep_needles.iter().any(|n| bt.contains(n)) {
            bf.push(TautologyFinding::new(
                label,
                ln,
                KIND_SLEEP_IN_TEST,
                fn_name,
                "sleep call inside test introduces flakiness",
            ));
        }
        if lang == SourceLang::Rust
            && let Some(rhs) = bt.strip_prefix("let _ =")
            && discard_needles.iter().any(|n| rhs.contains(n))
        {
            bf.push(TautologyFinding::new(
                label,
                ln,
                KIND_DISCARDED_VERDICT,
                fn_name,
                "discarded verdict or check result via 'let _ ='",
            ));
        }
        if lang == SourceLang::Go
            && let Some(rhs) = bt.strip_prefix("_ =")
            && [".verify(", ".check(", "verify(", "check("]
                .iter()
                .any(|n| rhs.contains(n))
        {
            bf.push(TautologyFinding::new(
                label,
                ln,
                KIND_DISCARDED_VERDICT,
                fn_name,
                "discarded verdict or check result via '_ ='",
            ));
        }
    }
    let compact: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if matches!(lang, SourceLang::TsJs)
        && (compact.contains("catch{}") || compact.contains(")catch{}"))
        || lang == SourceLang::Go && compact.contains("iferr!=nil{}")
    {
        bf.push(TautologyFinding::new(
            label,
            base_line,
            KIND_SILENT_CATCH,
            fn_name,
            "silent empty catch or error branch in test",
        ));
    }
    if matches!(lang, SourceLang::TsJs)
        && let Some(idx) = compact.find("catch(")
        && let Some(close) = compact[idx + 6..].find(')')
        && compact[idx + 6 + close + 1..].starts_with("{}")
    {
        bf.push(TautologyFinding::new(
            label,
            base_line,
            KIND_SILENT_CATCH,
            fn_name,
            "silent empty catch block in test",
        ));
    }
}

fn check_conditional_brace_assert(
    label: &str,
    fn_name: &str,
    base_line: usize,
    body: &str,
    lang: SourceLang,
    helpers: &BTreeSet<String>,
    bf: &mut Vec<TautologyFinding>,
) {
    let toks = lex_source(lang, body);
    let mut i = 0usize;
    while i < toks.len() {
        if toks[i].text == "if"
            && let Some(open_tok) = find_if_branch_open_brace(&toks, i)
        {
            let abs_if = toks[i].start;
            let (then_body, end_byte) = extract_brace_span(body, toks[open_tok].start);
            let close_tok = skip_balanced(&toks, open_tok, TokKind::OpenBrace, TokKind::CloseBrace);
            let has_else = toks.get(close_tok).is_some_and(|t| t.text == "else");
            if !has_else
                && body_assertion_strength(then_body, "", helpers).0
                && !body_assertion_strength(
                    &format!("{}\n{}", &body[..abs_if], &body[end_byte..]),
                    "",
                    helpers,
                )
                .0
            {
                let ln = base_line + (toks[i].line as usize).saturating_sub(1);
                bf.push(TautologyFinding::new(
                    label,
                    ln,
                    KIND_VACUOUS_CONDITION,
                    fn_name,
                    "unguarded conditional contains test's only assertions without else",
                ));
            }
            i = close_tok;
            continue;
        }
        i += 1;
    }
}

#[must_use]
pub fn check_brace_tautologies_upgraded(
    label: &str,
    text: &str,
    allow_skip_reasons: &[String],
) -> Vec<TautologyFinding> {
    let lang = lang_for_label(label);
    let clean = strip_comments_preserving_lines(lang, text);
    let helpers = collect_asserting_helpers(&clean);
    let mut findings = Vec::new();
    for test in discover_tests_in_clean(&clean) {
        let (body, _) = extract_brace_span(&clean, test.open_idx);
        let mut bf = Vec::new();
        if (test.modifier == "skip" || test.attrs.contains("#[ignore"))
            && !is_allowed_skip_reason(&format!("{} {}", test.attrs, test.name), allow_skip_reasons)
        {
            bf.push(TautologyFinding::new(
                label,
                test.base_line,
                KIND_EARLY_RETURN_SKIP,
                &test.name,
                "unconditional skip marker without ticket or owner",
            ));
        }
        check_early_return_and_self_cmp(label, &test.name, test.base_line, body, &helpers, &mut bf);
        check_anti_vacuity_patterns(label, &test.name, test.base_line, body, lang, &mut bf);
        if lang == SourceLang::Rust {
            check_rust_vacuity_tokens(
                label,
                &test.name,
                test.base_line,
                body,
                signature_returns_result(&test.sig),
                &helpers,
                &mut bf,
            );
        } else {
            check_conditional_brace_assert(
                label,
                &test.name,
                test.base_line,
                body,
                lang,
                &helpers,
                &mut bf,
            );
        }
        let has_mock = brace_has_mock(body);
        let (has_obs, has_strong) = body_assertion_strength(body, &test.attrs, &helpers);
        let has_skip = bf.iter().any(|f| f.kind == KIND_EARLY_RETURN_SKIP);
        if !has_obs && has_mock {
            bf.push(TautologyFinding::new(
                label,
                test.base_line,
                KIND_MOCK_ONLY,
                &test.name,
                "test only asserts mock calls with no observable state or output assertion",
            ));
        } else if !has_obs && !has_mock && !has_skip {
            bf.push(TautologyFinding::new(
                label,
                test.base_line,
                KIND_ZERO_ASSERTION,
                &test.name,
                "test has zero assertions",
            ));
        } else if has_obs && !has_strong && !has_skip {
            bf.push(TautologyFinding::new(
                label,
                test.base_line,
                KIND_WEAK_ASSERTION,
                &test.name,
                "sole assertion is bare .is_ok() or .is_err() without checking value or variant",
            ));
        }
        findings.extend(bf);
    }
    findings
}

fn is_self_eq_expr(expr: &str) -> bool {
    let c = collapse_ws(expr);
    if c.contains("&&") || c.contains("||") {
        return false;
    }
    c.split_once("==").is_some_and(|(lhs, rhs)| {
        let rhs_clean = rhs.strip_prefix('=').unwrap_or(rhs);
        !lhs.is_empty() && !rhs_clean.contains('=') && lhs == rhs_clean
    })
}

fn check_early_return_and_self_cmp(
    label: &str,
    name: &str,
    base_line: usize,
    body: &str,
    helpers: &BTreeSet<String>,
    bf: &mut Vec<TautologyFinding>,
) {
    let mut depth = 0isize;
    for (off, bl) in body.lines().enumerate() {
        let bt = bl.trim();
        if depth == 0 && (bt == "return;" || bt == "return" || bt.starts_with("return ")) {
            bf.push(TautologyFinding::new(
                label,
                base_line + off,
                KIND_EARLY_RETURN_SKIP,
                name,
                "unconditional return before assert",
            ));
            break;
        }
        if body_assertion_strength(bt, "", helpers).0 || brace_has_mock(bt) {
            break;
        }
        depth += isize::try_from(bt.bytes().filter(|&b| b == b'{').count()).unwrap_or(0)
            - isize::try_from(bt.bytes().filter(|&b| b == b'}').count()).unwrap_or(0);
    }
    for (off, inner) in collect_balanced_calls(
        body,
        &["prop_assert!(", "assert!(", "debug_assert!(", "assert("],
    ) {
        let first = split_top_level_args(inner)
            .into_iter()
            .next()
            .unwrap_or_default();
        let compact = collapse_ws(&first);
        if matches!(compact.as_str(), "true" | "True") || is_self_eq_expr(&first) {
            bf.push(TautologyFinding::new(
                label,
                base_line + off,
                KIND_SELF_COMPARISON,
                name,
                "tautological constant assertion",
            ));
        }
    }
    for (off, inner) in collect_balanced_calls(
        body,
        &[
            "assert_eq!(",
            "prop_assert_eq!(",
            "debug_assert_eq!(",
            "assert_eq(",
            "assertEqual(",
        ],
    ) {
        let args = split_top_level_args(inner);
        if args.len() >= 2 && collapse_ws(&args[0]) == collapse_ws(&args[1]) {
            bf.push(TautologyFinding::new(
                label,
                base_line + off,
                KIND_SELF_COMPARISON,
                name,
                "self-comparison assertion",
            ));
        }
    }
}

fn is_real_added_assertion(line: &str) -> bool {
    const COMMENTS: &[&str] = &["#", "//", "/*", "*", "--", "<!--", "'''", "\"\"\""];
    const IMPORTS: &[&str] = &[
        "import ",
        "from ",
        "use ",
        "using ",
        "package ",
        "#include ",
        "require '",
        "require \"",
    ];
    const TOKENS: &[&str] = &[
        "assert", "expect(", "should", "toBe", "toEqual", "toThrow", "raises", "t.Error",
        "t.Fatal", "require.", "verify", "rejects", "resolves", "check(",
    ];
    let t = line.trim();
    !t.is_empty()
        && !COMMENTS.iter().any(|p| t.starts_with(p))
        && !IMPORTS.iter().any(|p| t.starts_with(p))
        && TOKENS.iter().any(|tok| t.contains(tok))
}

fn is_tautological_added_assert(stmt: &str) -> bool {
    for (_, inner) in collect_balanced_calls(
        stmt,
        &["prop_assert!(", "assert!(", "debug_assert!(", "assert("],
    ) {
        let first = split_top_level_args(inner)
            .into_iter()
            .next()
            .unwrap_or_default();
        let compact = collapse_ws(&first);
        if matches!(compact.as_str(), "true" | "True") || is_self_eq_expr(&first) {
            return true;
        }
    }
    for (_, inner) in collect_balanced_calls(
        stmt,
        &[
            "assert_eq!(",
            "prop_assert_eq!(",
            "debug_assert_eq!(",
            "assert_eq(",
            "assertEqual(",
        ],
    ) {
        let args = split_top_level_args(inner);
        if args.len() >= 2 && collapse_ws(&args[0]) == collapse_ws(&args[1]) {
            return true;
        }
    }
    let compact = collapse_ws(stmt);
    compact == "assertTrue" || compact == "assertTrue;" || compact.starts_with("assertTrue#")
}

fn net_paren_delta(line: &str) -> isize {
    let opens =
        isize::try_from(line.bytes().filter(|&b| matches!(b, b'(' | b'[')).count()).unwrap_or(0);
    let closes =
        isize::try_from(line.bytes().filter(|&b| matches!(b, b')' | b']')).count()).unwrap_or(0);
    opens - closes
}

fn flush_tamper_hunk(
    path: &str,
    removed_stmts: &mut Vec<(usize, String)>,
    added_count: &mut usize,
    add_buf: &mut String,
    findings: &mut Vec<TamperFinding>,
) {
    if !add_buf.is_empty() {
        if !is_tautological_added_assert(add_buf) {
            *added_count += 1;
        }
        add_buf.clear();
    }
    if !path.is_empty() && *added_count < removed_stmts.len() {
        let drop_from = *added_count;
        for (ln, txt) in removed_stmts.iter().skip(drop_from) {
            findings.push(TamperFinding {
                path: path.to_owned(),
                line: *ln,
                text: txt.clone(),
                deleted_file: false,
            });
        }
    }
    removed_stmts.clear();
    *added_count = 0;
}

fn scan_tamper_diff(diff: &str, findings: &mut Vec<TamperFinding>) {
    let mut cur = String::new();
    let mut old_line = 0usize;
    let mut removed_stmts: Vec<(usize, String)> = Vec::new();
    let mut added_count = 0usize;
    let mut add_buf = String::new();
    let (mut rem_paren, mut add_paren) = (0isize, 0isize);

    for raw in diff.lines() {
        if let Some(p) = raw.strip_prefix("--- a/") {
            flush_tamper_hunk(
                &cur,
                &mut removed_stmts,
                &mut added_count,
                &mut add_buf,
                findings,
            );
            cur.clear();
            cur.push_str(p);
            rem_paren = 0;
            add_paren = 0;
        } else if let Some(rest) = raw.strip_prefix("@@ -") {
            flush_tamper_hunk(
                &cur,
                &mut removed_stmts,
                &mut added_count,
                &mut add_buf,
                findings,
            );
            old_line = rest
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or("0")
                .parse()
                .unwrap_or(0);
            rem_paren = 0;
            add_paren = 0;
        } else if !cur.is_empty() && raw.starts_with('-') && !raw.starts_with("---") {
            let content = &raw[1..];
            if rem_paren > 0 {
                rem_paren = (rem_paren + net_paren_delta(content)).max(0);
            } else if is_assertion_line(content) {
                removed_stmts.push((old_line, content.trim().to_owned()));
                rem_paren = net_paren_delta(content).max(0);
            }
            old_line += 1;
        } else if !cur.is_empty() && raw.starts_with('+') && !raw.starts_with("+++") {
            let content = &raw[1..];
            if add_paren > 0 {
                add_buf.push('\n');
                add_buf.push_str(content);
                add_paren = (add_paren + net_paren_delta(content)).max(0);
                if add_paren == 0 {
                    if !is_tautological_added_assert(&add_buf) {
                        added_count += 1;
                    }
                    add_buf.clear();
                }
            } else if is_real_added_assertion(content) {
                add_paren = net_paren_delta(content).max(0);
                if add_paren > 0 {
                    add_buf.clear();
                    add_buf.push_str(content);
                } else if !is_tautological_added_assert(content) {
                    added_count += 1;
                }
            }
        }
    }
    flush_tamper_hunk(
        &cur,
        &mut removed_stmts,
        &mut added_count,
        &mut add_buf,
        findings,
    );
}

#[must_use]
pub fn detect_test_tamper_upgraded(
    root: &Path,
    base: Option<&str>,
    head: Option<&str>,
) -> TestTamperReport {
    let head_label = head.unwrap_or("WORKTREE").to_owned();
    let Some(resolved_base) = resolve_base_commit(root, base) else {
        return TestTamperReport {
            base: None,
            head: head_label,
            findings: Vec::new(),
        };
    };
    let globs: Vec<String> = git_show_file(root, &resolved_base, BINDING_REL)
        .map(|b| {
            let bullets = markdown_bullets(&markdown_section(&b, "## Test paths"));
            ["Tests", "Generated"]
                .iter()
                .filter_map(|k| bullets.get(*k))
                .filter(|v| !v.starts_with("none:"))
                .flat_map(|v| extract_backticked(v))
                .collect::<Vec<_>>()
        })
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| {
            DEFAULT_TEST_PATTERNS
                .iter()
                .map(|s| (*s).to_owned())
                .collect()
        });

    let mut diff_args = vec![
        "diff",
        "--name-status",
        "--no-renames",
        "-z",
        &resolved_base,
    ];
    if let Some(h) = head {
        diff_args.push(h);
    }
    let raw_status = git_raw_output(root, &diff_args).unwrap_or_default();
    let fields: Vec<&str> = raw_status.split('\0').filter(|s| !s.is_empty()).collect();
    let (mut findings, mut modified) = (Vec::new(), Vec::new());
    for pair in fields.chunks_exact(2) {
        if pair[0] != "A" && matches_any_glob(pair[1], &globs) {
            if pair[0] == "D" {
                findings.push(TamperFinding {
                    path: pair[1].to_owned(),
                    line: 0,
                    text: String::from("(deleted test file)"),
                    deleted_file: true,
                });
            } else {
                modified.push(pair[1].to_owned());
            }
        }
    }
    if !modified.is_empty() {
        let mut args = vec![
            "-c",
            "core.quotepath=off",
            "--literal-pathspecs",
            "diff",
            "--unified=0",
            "--no-renames",
            &resolved_base,
        ];
        if let Some(h) = head {
            args.push(h);
        }
        args.push("--");
        args.extend(modified.iter().map(String::as_str));
        let diff = git_raw_output(root, &args).unwrap_or_default();
        scan_tamper_diff(&diff, &mut findings);
    }
    TestTamperReport {
        base: Some(resolved_base),
        head: head_label,
        findings,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_repo(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("rq-at-{tag}-{}-{ns}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let _ = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&dir)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.name", "T"])
            .current_dir(&dir)
            .output();
        let _ = Command::new("git")
            .args(["config", "user.email", "t@e"])
            .current_dir(&dir)
            .output();
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let _ = Command::new("git").args(args).current_dir(dir).output();
    }

    #[test]
    fn recognizes_modern_rust_test_attrs_helpers_and_catches_vacuous_patterns() {
        let good_rs = r#"
fn verify_row(v: i32) {
    assert_eq!(v, 42);
}

fn check_outer(v: i32) {
    verify_row(v);
}

#[tokio::test]
async fn async_helper_test() {
    check_outer(42);
}

#[sqlx::test]
async fn db_err_test(pool: Pool) {
    let err = run_query(&pool).unwrap_err();
    assert_matches!(err, DbErr::NotFound);
}

#[rstest]
#[test_case(42)]
fn snapshot_and_result_err_return(v: i32) -> Result<(), String> {
    let Some(x) = Some(v) else {
        return Err(String::from("unexpected None"));
    };
    insta::assert_debug_snapshot!(x);
    Ok(())
}

proptest! {
    #[test]
    fn prop_holds(x in 0..10i32) {
        prop_assert!(x < 10);
        prop_assert_eq!(x + 0, x);
    }
}

fn closure_proptest() {
    proptest!(|(x in 0..5i32)| {
        prop_assert!(x < 5);
    });
}

#[test]
fn guarded_if_let_with_else_panic() {
    if let Some(v) = Some(42) {
        assert_eq!(v, 42);
    } else {
        panic!("expected Some");
    }
}

#[test]
fn guarded_if_let_with_outside_assert() {
    let opt = Some(42);
    assert_ne!(opt, None);
    if let Some(v) = opt {
        assert_eq!(v, 42);
    }
}
"#;
        let good_findings = check_brace_tautologies_upgraded("tests/good.rs", good_rs, &[]);
        assert!(good_findings.is_empty(), "{good_findings:?}");
    }

    #[test]
    fn catches_vacuous_let_else_if_let_and_bare_is_ok_patterns() {
        let bad_rs = r#"
#[tokio::test]
async fn silent_let_else() {
    if true {
        let Some(v) = None::<i32> else { return; };
        assert_eq!(v, 1);
    }
}

#[test]
fn silent_let_else_ok_result() -> Result<(), String> {
    let Some(v) = None::<i32> else { return Ok(()); };
    assert_eq!(v, 1);
    Ok(())
}

#[sqlx::test]
async fn unguarded_if_let_only() {
    if let Some(v) = None::<i32> {
        assert_eq!(v, 42);
    }
}

#[test]
fn bare_is_ok_only() {
    let r: Result<i32, &str> = Ok(1);
    assert!(r.is_ok(), "must succeed");
}

#[test]
fn bare_is_err_only() {
    let r: Result<i32, &str> = Err("bad");
    prop_assert!(r.is_err());
}
"#;
        let bad_findings = check_brace_tautologies_upgraded("tests/bad.rs", bad_rs, &[]);
        assert!(
            bad_findings
                .iter()
                .any(|f| f.test_name == "silent_let_else" && f.kind == KIND_EARLY_RETURN_SKIP)
        );
        assert!(bad_findings.iter().any(
            |f| f.test_name == "silent_let_else_ok_result" && f.kind == KIND_EARLY_RETURN_SKIP
        ));
        assert!(bad_findings.iter().any(|f| f.test_name == "unguarded_if_let_only" && f.kind == KIND_VACUOUS_CONDITION));
        assert!(
            bad_findings
                .iter()
                .any(|f| f.test_name == "bare_is_ok_only" && f.kind == KIND_WEAK_ASSERTION)
        );
        assert!(
            bad_findings
                .iter()
                .any(|f| f.test_name == "bare_is_err_only" && f.kind == KIND_WEAK_ASSERTION)
        );

        let _ = check_brace_tautologies_upgraded(
            "snippet_go.GO",
            "func TestOk(t *testing.T) { t.Fatal(\"x\") }\n",
            &[],
        );
        let _ = check_brace_tautologies_upgraded(
            "unknown_ext",
            "function h(s = \"a\\\"{\") { expect(1).toBe(1); }\ntest('x', () => { const q = \"\\\"{\"; h(); });\n",
            &[],
        );
        let _ = check_brace_tautologies_upgraded(
            "decl.rs",
            "static defn : i32 = 1;\nfn ext_decl();\nfn verify_g<T>(v: T) { assert!(\n true \n); }\n#[\n#[test]\n\nfn edge_cases() {\n let r: Result<i32, &str> = Ok(defn);\n assert!(defn == 1 && r.is_ok());\n verify_g::<i32>(defn);\n if let Some(x) = Some(1) { assert_eq!(x, 1); } else { unreachable!(\"no\"); }\n}\nfn unclosed_eof(",
            &[],
        );
        let _ = check_brace_tautologies_upgraded(
            "unclosed.rs",
            "#[test]\nfn broken() {\n if let x = 1;\n",
            &[],
        );
    }

    #[test]
    fn hunk_paired_test_tamper_allows_renames_and_strengthening_while_catching_drops() {
        let dir = temp_repo("tamper");
        let _ = fs::create_dir_all(dir.join("tests"));
        let _ = fs::write(
            dir.join("tests/test_api.rs"),
            "\
#[test]
fn t1() {
    assert!(r.is_err());
    let pad = 1;
}

#[test]
fn t2() {
    assert_eq!(a, 1);
    assert_eq!(
        b,
        2
    );
}

#[test]
fn t3() {
    assert_eq!(c, 3);
}
",
        );
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "base"]);

        let _ = fs::write(
            dir.join("tests/test_api.rs"),
            "\
#[test]
fn t1() {
    assert!(
        matches!(r, Err(DomainError::Invalid))
    );
    let pad = 1;
}

#[test]
fn t2() {
    assert!(
        a == 1
    );
}

#[test]
fn t3() {
    assert!(true);
}
",
        );
        let rep = detect_test_tamper_upgraded(&dir, Some("HEAD"), None);
        assert_eq!(rep.findings.len(), 2, "{:?}", rep.findings);
        assert!(rep.findings.iter().any(|f| f.text.contains("assert_eq!(")));
        assert!(
            rep.findings
                .iter()
                .any(|f| f.text.contains("assert_eq!(c, 3)"))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn antitautology_handles_char_raw_literals_and_crlf_utf8() {
        let char_and_raw = r##"
#[test]
fn char_and_raw_strings_do_not_corrupt_braces() {
    let c = '}';
    let o = '{';
    let q = '"';
    let sq = '\'';
    let raw = r#" " { "#;
    assert_eq!(c, '}');
    assert_ne!(o, q);
    assert_ne!(sq, 'x');
    assert!(!raw.is_empty());
}
"##;
        let char_findings =
            check_brace_tautologies_upgraded("tests/literals.rs", char_and_raw, &[]);
        assert!(char_findings.is_empty(), "{char_findings:?}");

        let crlf_utf8 = "const LABEL: &str = \"日本語テスト\";\r\nconst MORE: &str = \"🚀✨\";\r\n#[test]\r\nfn crlf_empty_test() {\r\n    let _s = LABEL;\r\n}\r\n";
        let crlf_findings = check_brace_tautologies_upgraded("tests/crlf.rs", crlf_utf8, &[]);
        assert!(
            crlf_findings
                .iter()
                .any(|f| f.test_name == "crlf_empty_test" && f.kind == KIND_ZERO_ASSERTION),
            "{crlf_findings:?}"
        );
    }

    #[test]
    fn antitautology_handles_if_let_edge_cases_and_multiline_macros() {
        let if_let_edge = r#"
#[test]
fn if_let_with_diff_ident_and_struct_pat() {
    let diff = Foo { x: 1 };
    if let Event::X { id } = events[0] {
        assert_eq!(id, 1);
    }
}

#[test]
fn else_if_let_chain_without_unconditional_else() {
    if let Some(a) = opt_a() {
        assert_eq!(a, 1);
    } else if let Some(b) = opt_b() {
        assert_eq!(b, 2);
    }
}

#[test]
fn else_if_let_chain_with_final_else_panic() {
    if let Some(a) = opt_a() {
        assert_eq!(a, 1);
    } else if let Some(b) = opt_b() {
        assert_eq!(b, 2);
    } else {
        panic!("none matched");
    }
}

#[test]
fn multiline_weak_and_const_macros() {
    assert!(
        res.is_err(),
        "msg"
    );
}

#[test]
fn multiline_assert_true_and_padded() {
    assert!(
        true
    );
    assert!( true );
    assert!(1 == 1);
    assert_eq!(
        val,
        val
    );
}

#[test]
fn broken_else_if_no_brace() {
    if let Some(a) = opt_a() {
        assert_eq!(a, 1);
    } else if cond;
}

#[test]
fn broken_else_eof() {
    if let Some(a) = opt_a() {
        assert_eq!(a, 1);
    } else
}

#[test]
fn broken_if_let_eof() {
    if let Some(a) = opt_a
}
"#;
        let edge_findings = check_brace_tautologies_upgraded("tests/edges.rs", if_let_edge, &[]);
        assert!(
            edge_findings.iter().any(|f| {
                f.test_name == "if_let_with_diff_ident_and_struct_pat"
                    && f.kind == KIND_VACUOUS_CONDITION
            }),
            "{edge_findings:?}"
        );
        assert!(
            edge_findings.iter().any(|f| {
                f.test_name == "else_if_let_chain_without_unconditional_else"
                    && f.kind == KIND_VACUOUS_CONDITION
            }),
            "{edge_findings:?}"
        );
        assert!(
            !edge_findings
                .iter()
                .any(|f| f.test_name == "else_if_let_chain_with_final_else_panic"),
            "{edge_findings:?}"
        );
        assert!(
            edge_findings.iter().any(|f| {
                f.test_name == "multiline_weak_and_const_macros" && f.kind == KIND_WEAK_ASSERTION
            }),
            "{edge_findings:?}"
        );
        assert_eq!(
            edge_findings
                .iter()
                .filter(|f| {
                    f.test_name == "multiline_assert_true_and_padded"
                        && f.kind == KIND_SELF_COMPARISON
                })
                .count(),
            4,
            "{edge_findings:?}"
        );
    }

    #[test]
    fn tamper_diff_rejects_padded_true_self_eq_and_non_assert_eq_lines() {
        let dir = temp_repo("tamper-strict");
        let _ = fs::create_dir_all(dir.join("tests"));
        let _ = fs::write(
            dir.join("tests/test_strict.rs"),
            "\
#[test]
fn t1() {
    assert_eq!(a, 1);
}

#[test]
fn t2() {
    assert_eq!(b, 2);
}

#[test]
fn t3() {
    assert_eq!(c, 3);
}

#[test]
fn t4() {
    assert_eq!(d, 4);
}

#[test]
fn t5() {
    assert_eq!(
        e,
        5
    );
}

#[test]
fn t6() {
    assert_eq!(f, 6);
}
",
        );
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "base"]);

        let _ = fs::write(
            dir.join("tests/test_strict.rs"),
            "\
#[test]
fn t1() {
    assert!( true );
}

#[test]
fn t2() {
    assert_eq!(1, 1);
}

#[test]
fn t3() {
    let _ = 1 == 1;
}

#[test]
fn t4() {
    assert!(
        true
    );
}

#[test]
fn t5() {
    assert_ne!(
        e,
        5
    );
}

#[test]
fn t6() {
    assert_eq!(f, 7);
}
",
        );
        let rep = detect_test_tamper_upgraded(&dir, Some("HEAD"), None);
        assert_eq!(rep.findings.len(), 4, "{:?}", rep.findings);
        assert!(
            rep.findings
                .iter()
                .any(|f| f.text.contains("assert_eq!(a, 1)"))
        );
        assert!(
            rep.findings
                .iter()
                .any(|f| f.text.contains("assert_eq!(b, 2)"))
        );
        assert!(
            rep.findings
                .iter()
                .any(|f| f.text.contains("assert_eq!(c, 3)"))
        );
        assert!(
            rep.findings
                .iter()
                .any(|f| f.text.contains("assert_eq!(d, 4)"))
        );

        assert!(!is_self_eq_expr("a == a && b == b"));
        assert!(is_tautological_added_assert("assert True"));
        assert!(is_tautological_added_assert("assert!(1 == 1)"));
        assert!(!is_tautological_added_assert("assert!(a == 1)"));
        assert!(!is_tautological_added_assert("assert_eq!(a, 1)"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf8_and_empty_js_test_name_never_panic() {
        let dir = temp_repo("tamper-utf8");
        let _ = fs::create_dir_all(dir.join("tests"));
        let _ = fs::write(
            dir.join("tests/test_utf8.rs"),
            "#[test]\nfn t() {\n    assert_eq!(x, 0);\n}\n",
        );
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        let _ = fs::write(
            dir.join("tests/test_utf8.rs"),
            "#[test]\nfn t() {\n    assert_eq!(x, 1); // check -> café\n}\n",
        );
        let rep = detect_test_tamper_upgraded(&dir, Some("HEAD"), None);
        assert!(rep.findings.is_empty(), "{:?}", rep.findings);
        let _ = fs::remove_dir_all(&dir);

        let js_utf8 = "test('ok', () => { const s = 'café'; expect(s).toBe('café'); });\n";
        let js_findings = check_brace_tautologies_upgraded("tests/a.test.ts", js_utf8, &[]);
        assert!(js_findings.is_empty(), "{js_findings:?}");

        let rust_unicode_ident = "#[test]\nfn u() {\n    let α = 1;\n    assert_eq!(α, 1);\n}\n";
        let rs_findings = check_brace_tautologies_upgraded("tests/u.rs", rust_unicode_ident, &[]);
        assert!(rs_findings.is_empty(), "{rs_findings:?}");

        let js_empty_name = "test('', () => { expect(1).toBe(1); });\n";
        let _ = check_brace_tautologies_upgraded("tests/empty.test.ts", js_empty_name, &[]);

        let js_empty_zero = "test('', () => {});\n";
        let empty_findings =
            check_brace_tautologies_upgraded("tests/empty.test.ts", js_empty_zero, &[]);
        assert!(
            empty_findings
                .iter()
                .any(|f| f.kind == KIND_ZERO_ASSERTION && f.test_name.is_empty()),
            "{empty_findings:?}"
        );

        for truncated in [
            "#[test]\nfn t() {\n let Some(x) = f() else {",
            "#[test]\nfn t() {\n let Some(x) = f() else { return",
        ] {
            let _ = check_brace_tautologies_upgraded("tests/trunc.rs", truncated, &[]);
        }

        let mut flush_findings = Vec::new();
        scan_tamper_diff(
            "--- a/tests/t.rs\n+++ b/tests/t.rs\n@@ -1,2 +1,2 @@\n-assert_eq!(a, 1);\n+assert!(true); // [\n",
            &mut flush_findings,
        );
        assert_eq!(flush_findings.len(), 1);
    }

    #[test]
    fn catches_sleep_silent_catch_discarded_verdict_and_conditional_asserts() {
        let ts_bad = "\
test('sc1', () => { try { a(); } catch {} setTimeout(() => {}, 10); expect(1).toBe(2); });\n\
test('sc2', () => { try { a(); } catch (err) {} expect(1).toBe(2); });\n\
test('cond', () => { if (ok) { expect(a).toBe(1); } });\n";
        let ts_f = check_brace_tautologies_upgraded("tests/av.test.ts", ts_bad, &[]);
        assert!(ts_f.iter().any(|f| f.kind == KIND_SILENT_CATCH));
        assert!(ts_f.iter().any(|f| f.kind == KIND_SLEEP_IN_TEST));
        assert!(ts_f.iter().any(|f| f.kind == KIND_VACUOUS_CONDITION));

        let go_bad = "\
func TestGoAv(t *testing.T) {\n\
    time.Sleep(1)\n\
    _ = verify(x)\n\
    if err != nil {}\n\
    if cond {\n\
        t.Fatal(\"bad\")\n\
    }\n\
}\n";
        let go_f = check_brace_tautologies_upgraded("tests/av_test.go", go_bad, &[]);
        assert!(go_f.iter().any(|f| f.kind == KIND_SLEEP_IN_TEST));
        assert!(go_f.iter().any(|f| f.kind == KIND_DISCARDED_VERDICT));
        assert!(go_f.iter().any(|f| f.kind == KIND_SILENT_CATCH));
        assert!(go_f.iter().any(|f| f.kind == KIND_VACUOUS_CONDITION));

        let py_bad = r"def test_py_av():
    time.sleep(0.1)
    _ = check(x)
    try:
        work()
    except Exception:
        pass
    if ready:
        assert val == 1
def test_py_guarded():
    if ready:
        assert val == 1
    else:
        assert val == 2
";
        let py_f = crate::quality_ops::check_python_tautologies("tests/test_av.py", py_bad, &[]);
        assert!(py_f.iter().any(|f| f.kind == KIND_SLEEP_IN_TEST));
        assert!(py_f.iter().any(|f| f.kind == KIND_DISCARDED_VERDICT));
        assert!(py_f.iter().any(|f| f.kind == KIND_SILENT_CATCH));
        assert!(
            py_f.iter()
                .any(|f| f.test_name == "test_py_av" && f.kind == KIND_VACUOUS_CONDITION)
        );
        assert!(
            !py_f
                .iter()
                .any(|f| f.test_name == "test_py_guarded" && f.kind == KIND_VACUOUS_CONDITION)
        );
    }
}
