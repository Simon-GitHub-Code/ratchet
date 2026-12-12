use std::collections::BTreeSet;
use std::path::Path;

use super::common::{
    BINDING_PATH, GateOutcome, base_commit, extract_backticks, git_show, markdown_section,
    markdown_tables, matches_any, read_text_file, tracked_paths,
};

const IMAGE_SECTIONS: [&str; 2] = ["## Image pins", "## Container images"];
const WORKFLOWS_PREFIX: &str = ".github/workflows/";
const NONE_PREFIX: &str = "none:";
const MIN_NONE_REASON: usize = 10;

fn is_workflow(path: &str) -> bool {
    path.starts_with(WORKFLOWS_PREFIX)
        && Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml"))
}

fn has_sha_pin(action: &str) -> bool {
    let bytes = action.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'@' && idx + 41 <= bytes.len() {
            let candidate = &bytes[idx + 1..idx + 41];
            let all_hex = candidate
                .iter()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'));
            let end_boundary = bytes
                .get(idx + 41)
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
            if all_hex && end_boundary {
                return true;
            }
        }
    }
    false
}

fn has_digest_pin(reference: &str) -> bool {
    let Some((_, after_at)) = reference.rsplit_once('@') else {
        return false;
    };
    let Some((algo, hex)) = after_at.split_once(':') else {
        return false;
    };
    let algo_ok = !algo.is_empty()
        && algo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'));
    let hex_ok = !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    algo_ok && hex_ok
}

pub(crate) fn has_version_comment(line: &str) -> bool {
    let mut rest = line;
    while let Some(pos) = rest.find('#') {
        let after = rest[pos + 1..].trim_start();
        let digits = after.strip_prefix('v').unwrap_or(after);
        if digits.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
            return true;
        }
        rest = &rest[pos + 1..];
    }
    false
}

pub(crate) fn extract_yaml_key_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let trimmed = line.trim_start();
    let after_dash = trimmed.strip_prefix('-').map_or(trimmed, str::trim_start);
    let after_key = after_dash.strip_prefix(key)?;
    let val_start = after_key.trim_start();
    let unquoted = val_start
        .strip_prefix('"')
        .or_else(|| val_start.strip_prefix('\''))
        .unwrap_or(val_start);
    let token = unquoted
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '#'))
        .next()
        .unwrap_or("");
    (!token.is_empty()).then_some(token)
}

#[must_use]
pub fn check_workflow(path: &str, text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let has_top_permissions = text.lines().any(|line| line.starts_with("permissions:"));
    if !has_top_permissions {
        problems.push(format!("{path}: no top-level permissions block"));
    }
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if let Some(action) = extract_yaml_key_value(line, "uses:") {
            if action.starts_with("./") {
                continue;
            }
            if action.contains("://") {
                if !has_digest_pin(action) {
                    problems.push(format!(
                        "{path}:{line_no}: image {action} is not pinned by digest"
                    ));
                }
            } else if !has_sha_pin(action) {
                problems.push(format!(
                    "{path}:{line_no}: action {action} is not pinned to a commit"
                ));
            } else if !has_version_comment(line) {
                problems.push(format!(
                    "{path}:{line_no}: pinned action lacks a version comment"
                ));
            }
        }
        if let Some(image) = extract_yaml_key_value(line, "image:")
            && !has_digest_pin(image)
        {
            problems.push(format!(
                "{path}:{line_no}: image {image} is not pinned by digest"
            ));
        }
    }
    problems
}

pub(crate) fn is_pinned_workflow_uses_line(path: &str, line: &str) -> bool {
    is_workflow(path)
        && extract_yaml_key_value(line, "uses:")
            .is_some_and(|action| has_sha_pin(action) && has_version_comment(line))
}

enum ImageMatcherKind {
    DockerfileFrom,
    YamlImage,
    LinePrefix(String),
}

struct ImageRule {
    files: Vec<String>,
    matcher: ImageMatcherKind,
}

fn infer_matcher(pattern: &str) -> ImageMatcherKind {
    let lower = pattern.to_ascii_lowercase();
    if lower.contains("from") {
        ImageMatcherKind::DockerfileFrom
    } else if lower.contains("image:") {
        ImageMatcherKind::YamlImage
    } else {
        let prefix = pattern
            .split('(')
            .next()
            .unwrap_or("")
            .trim_start_matches('^')
            .trim_start_matches("\\s*")
            .trim();
        ImageMatcherKind::LinePrefix(prefix.to_owned())
    }
}

fn parse_image_rules(binding: &str) -> Option<Vec<ImageRule>> {
    let section = IMAGE_SECTIONS
        .iter()
        .find_map(|heading| markdown_section(binding, heading))?;
    let table = markdown_tables(&section)
        .into_iter()
        .find(|t| t.header.len() == 2 && t.header[0] == "Files" && t.header[1] == "Reference")?;
    let mut rules = Vec::new();
    for row in table.rows {
        let files_cell = row[0].as_str();
        let ref_cell = row[1].as_str();
        let plain = files_cell.trim_matches(|c| c == '`' || c == ' ');
        if files_cell.starts_with('<') || ref_cell.starts_with('<') {
            return None;
        }
        if plain.to_ascii_lowercase().starts_with(NONE_PREFIX) {
            if plain[NONE_PREFIX.len()..].trim().chars().count() < MIN_NONE_REASON {
                return None;
            }
            continue;
        }
        let globs: Vec<String> = extract_backticks(files_cell)
            .into_iter()
            .flat_map(|cell| {
                cell.split(',')
                    .map(|g| g.trim().to_owned())
                    .filter(|g| !g.is_empty())
                    .collect::<Vec<_>>()
            })
            .collect();
        let ticked_ref = extract_backticks(ref_cell);
        if globs.is_empty() || ticked_ref.len() != 1 {
            return None;
        }
        let raw_ref = ticked_ref[0].replace("\\|", "|");
        rules.push(ImageRule {
            files: globs,
            matcher: infer_matcher(&raw_ref),
        });
    }
    Some(rules)
}

fn extract_dockerfile_from(line: &str) -> Option<(String, Option<String>)> {
    let mut tokens = line.split_whitespace();
    let kw = tokens.next()?;
    if !kw.eq_ignore_ascii_case("FROM") {
        return None;
    }
    let mut image = None;
    for tok in tokens.by_ref() {
        if tok.starts_with("--") {
            continue;
        }
        image = Some(tok.to_owned());
        break;
    }
    let image = image?;
    let alias = match (tokens.next(), tokens.next()) {
        (Some(as_kw), Some(name)) if as_kw.eq_ignore_ascii_case("AS") => Some(name.to_owned()),
        _ => None,
    };
    Some((image, alias))
}

fn check_image_rule(path: &str, text: &str, rule: &ImageRule) -> Vec<String> {
    let mut stages = BTreeSet::new();
    let mut problems = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let extracted = match &rule.matcher {
            ImageMatcherKind::DockerfileFrom => extract_dockerfile_from(line),
            ImageMatcherKind::YamlImage => {
                extract_yaml_key_value(line, "image:").map(|img| (img.to_owned(), None))
            }
            ImageMatcherKind::LinePrefix(prefix) => {
                if prefix.is_empty() {
                    None
                } else {
                    let trimmed = line.trim_start();
                    trimmed.strip_prefix(prefix.as_str()).and_then(|rest| {
                        let tok = rest
                            .trim_start()
                            .trim_matches(|c| matches!(c, '"' | '\''))
                            .split_whitespace()
                            .next()?;
                        Some((tok.to_owned(), None))
                    })
                }
            }
        };
        let Some((image, alias)) = extracted else {
            continue;
        };
        if let Some(stage_name) = alias {
            stages.insert(stage_name.to_ascii_lowercase());
        }
        if stages.contains(&image.to_ascii_lowercase())
            || image.starts_with('$')
            || image.eq_ignore_ascii_case("scratch")
        {
            continue;
        }
        if !has_digest_pin(&image) {
            problems.push(format!(
                "{path}:{line_no}: image {image} is not pinned by digest"
            ));
        }
    }
    problems
}

fn rules_in_force(root: &Path) -> Option<Vec<ImageRule>> {
    let base = base_commit(root, None);
    if let Some(rev) = base
        && let Some(text) = git_show(root, &rev, BINDING_PATH)
        && let Some(rules) = parse_image_rules(&text)
    {
        return Some(rules);
    }
    read_text_file(&root.join(BINDING_PATH)).and_then(|text| parse_image_rules(&text))
}

#[must_use]
pub fn run_pins(root: &Path) -> GateOutcome {
    let mut problems = Vec::new();
    let rules = rules_in_force(root).unwrap_or_default();
    for path in tracked_paths(root) {
        let Some(text) = read_text_file(&root.join(&path)) else {
            continue;
        };
        if is_workflow(&path) {
            problems.extend(check_workflow(&path, &text));
        }
        for rule in &rules {
            if matches_any(&path, &rule.files) {
                problems.extend(check_image_rule(&path, &text, rule));
            }
        }
    }
    GateOutcome::report("pins", problems, None)
}
