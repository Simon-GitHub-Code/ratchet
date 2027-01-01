use std::collections::BTreeSet;

use super::super::lexer::{SourceLang, TokKind, Token, inner_span, skip_balanced};

fn collect_rust_use_roots(tokens: &[Token<'_>], i: usize, roots: &mut BTreeSet<String>) -> usize {
    let mut j = i + 1;
    if tokens.get(j).map(|t| t.kind) == Some(TokKind::DoubleColon) {
        j += 1;
    }
    let Some(first) = tokens.get(j).filter(|t| t.kind == TokKind::Ident) else {
        return j;
    };
    let seg0 = first.text;
    j += 1;
    if tokens.get(j).map(|t| t.kind) != Some(TokKind::DoubleColon) {
        roots.insert(seg0.to_owned());
        while j < tokens.len() && tokens[j].kind != TokKind::Semi {
            j += 1;
        }
        return j + 1;
    }
    j += 1;
    if tokens.get(j).map(|t| t.kind) == Some(TokKind::OpenBrace) {
        let end = skip_balanced(tokens, j, TokKind::OpenBrace, TokKind::CloseBrace);
        let inner = inner_span(tokens, j, end, TokKind::CloseBrace);
        let mut depth = 0usize;
        let mut at_start = true;
        for tok in inner {
            match tok.kind {
                TokKind::OpenBrace => depth += 1,
                TokKind::CloseBrace => depth = depth.saturating_sub(1),
                TokKind::Comma if depth == 0 => at_start = true,
                TokKind::Ident if depth == 0 && at_start => {
                    at_start = false;
                    if tok
                        .text
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_lowercase())
                        && tok.text != "self"
                    {
                        roots.insert(format!("{seg0}::{}", tok.text));
                    } else {
                        roots.insert(seg0.to_owned());
                    }
                }
                _ => {}
            }
        }
        return end;
    }
    if let Some(second) = tokens.get(j).filter(|t| t.kind == TokKind::Ident)
        && second
            .text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase())
    {
        roots.insert(format!("{seg0}::{}", second.text));
    } else {
        roots.insert(seg0.to_owned());
    }
    while j < tokens.len() && tokens[j].kind != TokKind::Semi {
        j += 1;
    }
    (j + 1).min(tokens.len())
}

fn extract_rust_imports(tokens: &[Token<'_>], i: usize, roots: &mut BTreeSet<String>) -> usize {
    if tokens[i].text == "use" {
        collect_rust_use_roots(tokens, i, roots)
    } else {
        i + 1
    }
}

fn extract_js_ts_imports(tokens: &[Token<'_>], i: usize, roots: &mut BTreeSet<String>) -> usize {
    if !matches!(tokens[i].text, "import" | "export") {
        return i + 1;
    }
    let mut j = i + 1;
    while j < tokens.len()
        && tokens[j].kind != TokKind::Semi
        && tokens[j].line <= tokens[i].line + 6
    {
        if tokens[j].text == "from"
            && let Some(lit) = tokens.get(j + 1).filter(|t| t.kind == TokKind::Literal)
        {
            roots.insert(lit.text.trim_matches(['"', '\'', '`']).to_owned());
            j += 2;
            break;
        } else if tokens[i].text == "import" && j == i + 1 && tokens[j].kind == TokKind::Literal {
            roots.insert(tokens[j].text.trim_matches(['"', '\'', '`']).to_owned());
            j += 1;
            break;
        }
        j += 1;
    }
    j
}

fn extract_python_imports(tokens: &[Token<'_>], i: usize, roots: &mut BTreeSet<String>) -> usize {
    if tokens[i].text == "from" {
        let mut mod_name = String::new();
        let mut j = i + 1;
        while j < tokens.len() && tokens[j].text != "import" && tokens[j].line == tokens[i].line {
            mod_name.push_str(tokens[j].text);
            j += 1;
        }
        if !mod_name.is_empty() {
            roots.insert(mod_name);
        }
        return j + 1;
    }
    if tokens[i].text == "import" {
        let line = tokens[i].line;
        let mut j = i + 1;
        let mut cur = String::new();
        while j < tokens.len() && tokens[j].line == line {
            if tokens[j].kind == TokKind::Comma {
                if !cur.is_empty() {
                    roots.insert(std::mem::take(&mut cur));
                }
            } else if tokens[j].text == "as" {
                j += 1;
            } else if tokens[j].kind == TokKind::Ident || tokens[j].text == "." {
                cur.push_str(tokens[j].text);
            }
            j += 1;
        }
        if !cur.is_empty() {
            roots.insert(cur);
        }
        return j;
    }
    i + 1
}

fn extract_go_imports(tokens: &[Token<'_>], i: usize, roots: &mut BTreeSet<String>) -> usize {
    if tokens[i].text != "import" {
        return i + 1;
    }
    if tokens.get(i + 1).map(|t| t.kind) == Some(TokKind::OpenParen) {
        let end = skip_balanced(tokens, i + 1, TokKind::OpenParen, TokKind::CloseParen);
        for tok in inner_span(tokens, i + 1, end, TokKind::CloseParen) {
            if tok.kind == TokKind::Literal {
                roots.insert(tok.text.trim_matches(['"', '`']).to_owned());
            }
        }
        return end;
    }
    if let Some(lit) = tokens.get(i + 1).and_then(|t| {
        if t.kind == TokKind::Literal {
            Some(t)
        } else {
            tokens.get(i + 2).filter(|t2| t2.kind == TokKind::Literal)
        }
    }) {
        roots.insert(lit.text.trim_matches(['"', '`']).to_owned());
    }
    i + 1
}

pub(super) fn compute_efferent_fanout(lang: SourceLang, tokens: &[Token<'_>]) -> usize {
    let mut roots: BTreeSet<String> = BTreeSet::new();
    let mut i = 0usize;
    while i < tokens.len() {
        i = match lang {
            SourceLang::Rust => extract_rust_imports(tokens, i, &mut roots),
            SourceLang::TsJs => extract_js_ts_imports(tokens, i, &mut roots),
            SourceLang::Python => extract_python_imports(tokens, i, &mut roots),
            SourceLang::Go => extract_go_imports(tokens, i, &mut roots),
        };
    }
    roots.len()
}
