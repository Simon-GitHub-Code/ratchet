use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub(super) fn read_justfile_with_imports(root: &Path) -> Option<String> {
    let first = root.join("justfile");
    if !first.is_file() {
        return None;
    }
    let mut combined = String::new();
    let mut visited = BTreeSet::new();
    let mut queue = vec![first];
    while let Some(path) = queue.pop() {
        let Ok(key) = fs::canonicalize(&path) else {
            continue;
        };
        if !visited.insert(key) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("import")
                && let Some(start) = rest.find('\'').or_else(|| rest.find('"'))
            {
                let quote = rest.as_bytes()[start] as char;
                if let Some(end) = rest[start + 1..].find(quote) {
                    let rel = &rest[start + 1..start + 1 + end];
                    queue.push(path.parent().unwrap_or(root).join(rel));
                }
            }
        }
        combined.push_str(&text);
        combined.push('\n');
    }
    Some(combined)
}

pub(super) fn parse_justfile_recipes(justfile: &str) -> BTreeSet<String> {
    let mut recipes = BTreeSet::new();
    for line in justfile.lines() {
        if line.is_empty()
            || line.starts_with([' ', '\t', '#', '['])
            || line.starts_with("set ")
            || line.starts_with("export ")
            || line.starts_with("import")
            || line.starts_with("alias ")
        {
            continue;
        }
        let cleaned = line.strip_prefix('@').unwrap_or(line);
        let Some((head, tail)) = cleaned.split_once(':') else {
            continue;
        };
        if tail.starts_with('=') {
            continue;
        }
        let name = head.split_whitespace().next().unwrap_or("");
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            recipes.insert(name.to_owned());
        }
    }
    recipes
}

fn split_just_concat(expr: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quote: Option<char> = None;
    let mut start = 0;
    for (idx, ch) in expr.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '+' => {
                parts.push(&expr[start..idx]);
                start = idx + 1;
            }
            Some(_) | None => {}
        }
    }
    parts.push(&expr[start..]);
    parts
}

fn eval_just_expr(expr: &str, raw: &BTreeMap<String, String>, depth: usize) -> String {
    let mut out = String::new();
    for piece in split_just_concat(expr) {
        let tok = piece.trim();
        let is_quoted = tok.len() >= 2
            && ((tok.starts_with('"') && tok.ends_with('"'))
                || (tok.starts_with('\'') && tok.ends_with('\'')));
        if is_quoted {
            out.push_str(&tok[1..tok.len() - 1]);
        } else if depth < 8
            && let Some(val) = raw.get(tok)
        {
            out.push_str(&eval_just_expr(val, raw, depth + 1));
        } else {
            out.push_str(tok.trim_matches('"').trim_matches('\''));
        }
    }
    out
}

pub(super) fn parse_justfile_vars(justfile: &str) -> BTreeMap<String, String> {
    let mut raw = BTreeMap::new();
    for line in justfile.lines() {
        if line.starts_with([' ', '\t', '#']) {
            continue;
        }
        let cleaned = line.strip_prefix("export ").unwrap_or(line);
        if let Some((name, rhs)) = cleaned.split_once(":=") {
            let key = name.trim();
            if !key.is_empty() {
                raw.insert(key.to_owned(), rhs.trim().to_owned());
            }
        }
    }
    raw.iter()
        .map(|(k, v)| (k.clone(), eval_just_expr(v, &raw, 0)))
        .collect()
}

pub(super) fn extract_justfile_recipe_body(justfile: &str, recipe: &str) -> String {
    let mut body = Vec::new();
    let mut in_recipe = false;
    for line in justfile.lines() {
        if !in_recipe {
            let cleaned = line.strip_prefix('@').unwrap_or(line);
            if let Some((head, tail)) = cleaned.split_once(':')
                && !tail.starts_with('=')
                && head.split_whitespace().next() == Some(recipe)
            {
                in_recipe = true;
            }
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
            body.push(line);
        } else {
            break;
        }
    }
    body.join("\n")
}

pub(super) fn extract_just_recipe(cmd: &str) -> Option<String> {
    let mut parts = cmd.split_whitespace();
    if parts.next() != Some("just") {
        return None;
    }
    let next = parts.next()?.trim_start_matches('@');
    (!next.is_empty()).then(|| next.to_owned())
}

pub(super) fn workflow_invokes_recipe(wf_text: &str, recipe: &str) -> bool {
    for line in wf_text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        for win in tokens.windows(2) {
            if win[0] == "just" && win[1].trim_matches(['"', '\'']) == recipe {
                return true;
            }
        }
        for win in tokens.windows(3) {
            if win[0] == "just" && win[1] == "ci-job" && win[2].trim_matches(['"', '\'']) == recipe
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn find_unsafe_timeouts(justfile: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut current_recipe = String::new();
    for line in justfile.lines() {
        if !line.starts_with([' ', '\t']) {
            let cleaned = line.strip_prefix('@').unwrap_or(line);
            if let Some((head, tail)) = cleaned.split_once(':')
                && !tail.starts_with('=')
            {
                head.split_whitespace()
                    .next()
                    .unwrap_or("")
                    .clone_into(&mut current_recipe);
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.starts_with('#')
            || trimmed.contains("timed.py")
            || trimmed.contains("ratchet timed")
            || trimmed.contains(" timed ")
        {
            continue;
        }
        let has_timeout_cmd = trimmed.split_whitespace().any(|w| w == "timeout");
        if has_timeout_cmd
            && (!trimmed.contains("--foreground") || !trimmed.contains("--kill-after"))
        {
            found.push((current_recipe.clone(), trimmed.to_owned()));
        }
    }
    found
}
