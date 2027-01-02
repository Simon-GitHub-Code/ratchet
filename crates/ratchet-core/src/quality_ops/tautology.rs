#[allow(clippy::wildcard_imports)]
use super::*;
use crate::crypto::sha256_hex;
use crate::json::{JsonValue, parse_json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(test)]
pub(super) fn extract_brace_body_from(text: &str, open_idx: usize) -> &str {
    let bytes = text.as_bytes();
    let (mut depth, mut quote, mut i) = (0usize, None, open_idx);
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'"' | b'\'' | b'`') {
            quote = Some(b);
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return &text[open_idx + 1..i];
            }
        }
        i += 1;
    }
    &text[open_idx + 1..]
}

#[must_use]
pub fn check_brace_tautologies(
    label: &str,
    text: &str,
    allow_skip_reasons: &[String],
) -> Vec<TautologyFinding> {
    antitautology_ext::check_brace_tautologies_upgraded(label, text, allow_skip_reasons)
}

#[must_use]
pub fn check_anti_tautology_paths(
    paths: &[PathBuf],
    root: Option<&Path>,
    allow_skip_reasons: &[String],
    base: Option<&str>,
) -> AntiTautologyReport {
    let mut files = Vec::new();
    let mut gt_skipped = 0usize;
    for target in paths {
        if target.is_dir() {
            let mut walked = Vec::new();
            walk_files_recursive(target, &mut walked);
            for child in walked {
                if is_ground_truth_path(&child) {
                    gt_skipped += 1;
                } else {
                    let s = child.to_string_lossy();
                    if has_ext_ci(&s, "py") || BRACE_SUFFIXES.iter().any(|e| s.ends_with(e)) {
                        files.push(child);
                    }
                }
            }
        } else if target.is_file() {
            if is_ground_truth_path(target) {
                gt_skipped += 1;
            } else {
                files.push(target.clone());
            }
        }
    }
    let resolved_root = root.map(canon_or_keep);
    let mut findings = Vec::new();
    for f in files {
        let Ok(text) = fs::read_to_string(&f) else {
            continue;
        };
        let label = resolved_root.as_ref().map_or_else(
            || path_to_posix(&f),
            |rr| {
                canon_or_keep(&f)
                    .strip_prefix(rr)
                    .map_or_else(|_| path_to_posix(&f), path_to_posix)
            },
        );
        if has_ext_ci(&label, "py") {
            findings.extend(check_python_tautologies(&label, &text, allow_skip_reasons));
        } else {
            findings.extend(check_brace_tautologies(&label, &text, allow_skip_reasons));
        }
    }
    if let (Some(b), Some(r)) = (base, root) {
        let raw = git_raw_output(r, &["diff", "--name-status", "--no-renames", "-z", b])
            .unwrap_or_default();
        let fields: Vec<&str> = raw.split('\0').filter(|s| !s.is_empty()).collect();
        for pair in fields.chunks_exact(2) {
            if pair[0] != "A" && is_ground_truth_path(Path::new(pair[1])) {
                findings.push(TautologyFinding::new(
                    pair[1],
                    0,
                    KIND_GROUND_TRUTH_MUTATED,
                    "<ground-truth>",
                    &format!(
                        "ground-truth fixture is immutable once committed (git status {})",
                        pair[0]
                    ),
                ));
            }
        }
    }
    AntiTautologyReport {
        passed: findings.is_empty(),
        ground_truth_preserved: gt_skipped,
        findings,
    }
}

pub(super) fn tokenize_for_independence(text: &str) -> Vec<String> {
    const KEYWORDS: &[&str] = &[
        "if", "else", "elif", "for", "while", "return", "def", "fn", "func", "function", "match",
        "true", "false", "let", "const", "var", "mut", "and", "or", "not", "in",
    ];
    let mut cleaned = String::new();
    for line in strip_c_comments(text).lines() {
        cleaned.push_str(line.split('#').next().unwrap_or(line));
        cleaned.push('\n');
    }
    let bytes = cleaned.as_bytes();
    let (mut tokens, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if matches!(b, b'"' | b'\'' | b'`') {
            i += 1;
            while i < bytes.len() && bytes[i] != b {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(bytes.len());
            tokens.push(String::from("STR"));
        } else if b.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            tokens.push(String::from("NUM"));
        } else if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &cleaned[start..i];
            tokens.push(if KEYWORDS.contains(&word.to_ascii_lowercase().as_str()) {
                word.to_owned()
            } else {
                String::from("ID")
            });
        } else {
            tokens.push((b as char).to_string());
            i += 1;
        }
    }
    tokens
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn check_oracle_independence(
    oracle_path: &Path,
    impl_path: &Path,
    max_similarity: f64,
    shingle_size: usize,
) -> IndependenceResult {
    let (Ok(ot), Ok(it)) = (
        fs::read_to_string(oracle_path),
        fs::read_to_string(impl_path),
    ) else {
        return IndependenceResult {
            oracle: path_to_posix(oracle_path),
            impl_path: path_to_posix(impl_path),
            similarity: 0.0,
            max_similarity,
            passed: false,
            mode: String::from("none"),
            error: Some(String::from("oracle or implementation file missing")),
        };
    };
    let size = shingle_size.max(1);
    let shingles = |s: &str| -> BTreeSet<Vec<String>> {
        let toks = tokenize_for_independence(s);
        if toks.is_empty() {
            BTreeSet::new()
        } else if toks.len() < size {
            BTreeSet::from([toks])
        } else {
            toks.windows(size).map(<[String]>::to_vec).collect()
        }
    };
    let (left, right) = (shingles(&ot), shingles(&it));
    let union = left.union(&right).count();
    let sim = if union == 0 {
        0.0
    } else {
        round_four_decimals(left.intersection(&right).count() as f64 / union as f64)
    };
    IndependenceResult {
        oracle: path_to_posix(oracle_path),
        impl_path: path_to_posix(impl_path),
        similarity: sim,
        max_similarity,
        passed: sim <= max_similarity,
        mode: String::from("tokens"),
        error: None,
    }
}

#[must_use]
pub fn verify_oracle(oracle_path: &Path, cmd: &[String], root: &Path) -> VerifyOracleResult {
    let make = |passed: bool, mutation: Option<&str>, detail: String| VerifyOracleResult {
        oracle: path_to_posix(oracle_path),
        passed,
        mutation: mutation.map(str::to_owned),
        detail,
    };
    let resolved_root = canon_or_keep(root);
    let resolved_oracle = canon_or_keep(oracle_path);
    let Ok(text) = fs::read_to_string(&resolved_oracle) else {
        return make(
            false,
            None,
            format!("{}: oracle file missing", oracle_path.display()),
        );
    };
    let mutated = [
        ("==", "!=", "== -> !="),
        ("!=", "==", "!= -> =="),
        ("True", "False", "True -> False"),
        ("true", "false", "true -> false"),
    ]
    .into_iter()
    .find_map(|(old, new, desc)| {
        let idx = text.find(old)?;
        Some((
            format!("{}{new}{}", &text[..idx], &text[idx + old.len()..]),
            desc,
        ))
    });
    let Some((mutated_text, desc)) = mutated else {
        return make(
            false,
            None,
            String::from("no deterministic fault could be planted in oracle"),
        );
    };
    let src_dir = if resolved_oracle.starts_with(&resolved_root) {
        resolved_root.clone()
    } else {
        resolved_oracle
            .parent()
            .map_or(resolved_root, Path::to_path_buf)
    };
    let rel = resolved_oracle
        .strip_prefix(&src_dir)
        .unwrap_or(oracle_path);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_root =
        std::env::temp_dir().join(format!("ratchet-oracle-{}-{stamp}", std::process::id()));
    let mut disk = Vec::new();
    walk_files_recursive(&src_dir, &mut disk);
    for (f, r) in disk
        .iter()
        .filter_map(|f| f.strip_prefix(&src_dir).ok().map(|r| (f, r)))
    {
        let dst = tmp_root.join(r);
        let _ = dst.parent().map(fs::create_dir_all);
        let _ = fs::copy(f, &dst);
    }
    let tmp_oracle = tmp_root.join(rel);
    let rewritten: Vec<String> = cmd
        .iter()
        .map(|a| {
            a.replace(
                resolved_oracle.to_string_lossy().as_ref(),
                tmp_oracle.to_string_lossy().as_ref(),
            )
            .replace(
                src_dir.to_string_lossy().as_ref(),
                tmp_root.to_string_lossy().as_ref(),
            )
        })
        .collect();
    let clean_ok =
        run_process_with_timeout(&rewritten, &tmp_root, None, Duration::from_secs(60), &[])
            .is_ok_and(|o| o.exit_code == Some(0) && !o.timed_out);
    if !clean_ok {
        let _ = fs::remove_dir_all(&tmp_root);
        return make(
            false,
            Some(desc),
            String::from("verification command failed on clean oracle before mutation"),
        );
    }
    let _ = fs::write(&tmp_oracle, mutated_text);
    let stayed_green = run_process_with_timeout(
        &rewritten,
        &tmp_root,
        None,
        Duration::from_secs(60),
        &[("RATCHET_ORACLE_MUTATED", "1")],
    )
    .is_ok_and(|o| o.exit_code == Some(0) && !o.timed_out);
    let _ = fs::remove_dir_all(&tmp_root);
    if stayed_green {
        make(
            false,
            Some(desc),
            format!("test suite stayed green after planting fault ({desc}) in oracle"),
        )
    } else {
        make(
            true,
            Some(desc),
            format!("test suite caught planted fault ({desc}) in oracle"),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TamperFinding {
    pub path: String,
    pub line: usize,
    pub text: String,
    pub deleted_file: bool,
}

impl TamperFinding {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.deleted_file {
            format!("{}: {}", self.path, self.text)
        } else {
            format!("{}:{}: {}", self.path, self.line, self.text)
        }
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("path"), JsonValue::Str(self.path.clone())),
            (String::from("line"), JsonValue::U64(self.line as u64)),
            (String::from("text"), JsonValue::Str(self.text.clone())),
            (
                String::from("deleted_file"),
                JsonValue::Bool(self.deleted_file),
            ),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct TestTamperReport {
    pub base: Option<String>,
    pub head: String,
    pub findings: Vec<TamperFinding>,
}

impl TestTamperReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.base.is_none() {
            return String::from(
                "test-tamper: none: there is no commit to compare the tree with\n",
            );
        }
        if self.findings.is_empty() {
            return String::from("test-tamper: none\n");
        }
        format!(
            "{}\n",
            self.findings
                .iter()
                .map(TamperFinding::format_text)
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("base"),
                self.base
                    .as_ref()
                    .map_or(JsonValue::Null, |b| JsonValue::Str(b.clone())),
            ),
            (String::from("head"), JsonValue::Str(self.head.clone())),
            (
                String::from("findings"),
                JsonValue::Array(
                    self.findings
                        .iter()
                        .map(TamperFinding::to_json_value)
                        .collect(),
                ),
            ),
        ])
        .to_json()
    }
}

#[must_use]
pub fn is_assertion_line(line: &str) -> bool {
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
        "t.Fatal", "require.", "verify", "rejects", "resolves", "check(", "==", "!=",
    ];
    let t = line.trim();
    !t.is_empty()
        && !COMMENTS.iter().any(|p| t.starts_with(p))
        && !IMPORTS.iter().any(|p| t.starts_with(p))
        && TOKENS.iter().any(|tok| t.contains(tok))
}

#[must_use]
pub fn detect_test_tamper(root: &Path, base: Option<&str>, head: Option<&str>) -> TestTamperReport {
    antitautology_ext::detect_test_tamper_upgraded(root, base, head)
}

#[derive(Debug, Clone)]
pub struct HoldoutLockOptions {
    pub slug: String,
    pub paths: Vec<String>,
    pub prove_red_cmd: Option<Vec<String>>,
    pub expect: Option<String>,
    pub verdict_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HoldoutResult {
    pub exit_code: u8,
    pub text: String,
    pub json: String,
}

impl HoldoutResult {
    fn err(msg: &str) -> Self {
        Self {
            exit_code: 1,
            text: format!("holdout: {msg}\n"),
            json: JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(false)),
                (String::from("error"), JsonValue::Str(msg.to_owned())),
            ])
            .to_json(),
        }
    }
}

pub(super) fn check_holdout_digests(
    root: &Path,
    lock: &JsonValue,
) -> (Vec<JsonValue>, Vec<(String, String, JsonValue)>) {
    let paths: Vec<String> = lock
        .get("paths")
        .and_then(JsonValue::as_array)
        .map(|a| {
            a.iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let digests: BTreeMap<String, String> = lock
        .get("digests")
        .and_then(JsonValue::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let (mut verified, mut mismatches) = (Vec::new(), Vec::new());
    for rel in paths {
        let expected = digests.get(&rel).cloned().unwrap_or_default();
        let target = root.join(&rel);
        let (status, actual) = match fs::read(&target) {
            Ok(bytes) => {
                let hex = sha256_hex(&bytes);
                (if hex == expected { "ok" } else { "modified" }, hex)
            }
            Err(_) => ("missing", String::new()),
        };
        let entry = JsonValue::Object(vec![
            (String::from("path"), JsonValue::Str(rel.clone())),
            (String::from("status"), JsonValue::Str(String::from(status))),
            (String::from("expected"), JsonValue::Str(expected)),
            (String::from("actual"), JsonValue::Str(actual)),
        ]);
        if status == "ok" {
            verified.push(entry);
        } else {
            mismatches.push((String::from(status), rel, entry));
        }
    }
    (verified, mismatches)
}

#[must_use]
pub fn holdout_lock(root: &Path, options: &HoldoutLockOptions) -> HoldoutResult {
    let slug = options.slug.trim();
    if slug.is_empty() {
        return HoldoutResult::err("slug must be non-empty");
    }
    let mut ordered = BTreeSet::new();
    for raw in &options.paths {
        let Some(rel) = normalize_rel_within_root(raw, root) else {
            return HoldoutResult::err(&format!("holdout path escapes repository root: {raw}"));
        };
        if !root.join(&rel).is_file() {
            return HoldoutResult::err(&format!("holdout path does not exist: {rel}"));
        }
        ordered.insert(rel);
    }
    if ordered.is_empty() {
        return HoldoutResult::err("at least one holdout path is required");
    }
    let paths: Vec<String> = ordered.into_iter().collect();
    let digests: Vec<(String, JsonValue)> = paths
        .iter()
        .map(|rel| {
            let hex = fs::read(root.join(rel))
                .map(|b| sha256_hex(&b))
                .unwrap_or_default();
            (rel.clone(), JsonValue::Str(hex))
        })
        .collect();
    let (mut proved_red, mut excerpt) = (false, String::new());
    if let Some(ref cmd) = options.prove_red_cmd {
        let argv = if cmd.len() == 1 {
            shlex_split(&cmd[0])
        } else {
            cmd.clone()
        };
        match run_process_with_timeout(&argv, root, None, Duration::from_secs(120), &[]) {
            Err(e) => return HoldoutResult::err(&format!("red-proof command could not run: {e}")),
            Ok(out) if out.exit_code == Some(0) && !out.timed_out => {
                return HoldoutResult::err(
                    "holdout tests passed green before implementation; refusing to lock",
                );
            }
            Ok(out) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if let Some(ref expect) = options.expect
                    && !combined.contains(expect.as_str())
                {
                    return HoldoutResult::err(&format!(
                        "red-proof output did not match expected pattern {expect:?}"
                    ));
                }
                proved_red = true;
                excerpt = combined.trim().chars().take(1000).collect();
            }
        }
    }
    let paths_json = json_strings(&paths);
    let digests_json = JsonValue::Object(digests);
    let lock_data = JsonValue::Object(vec![
        (String::from("active"), JsonValue::Bool(true)),
        (String::from("created_at"), JsonValue::Str(utc_now_iso())),
        (String::from("digests"), digests_json.clone()),
        (String::from("paths"), paths_json.clone()),
        (String::from("proved_red"), JsonValue::Bool(proved_red)),
        (String::from("red_output_excerpt"), JsonValue::Str(excerpt)),
        (String::from("slug"), JsonValue::Str(slug.to_owned())),
        (String::from("version"), JsonValue::U64(1)),
    ]);
    let _ = safe_atomic_write(
        &root.join(HOLDOUT_LOCK_REL),
        &format!("{}\n", lock_data.to_json()),
    );
    let verdict_target = options
        .verdict_path
        .as_deref()
        .and_then(|v| normalize_rel_within_root(v, root))
        .map(|rel| root.join(rel))
        .or_else(|| {
            let d = root.join("docs/features").join(slug);
            d.is_dir().then(|| d.join("verdict.json"))
        });
    let verdict_rel = verdict_target.map(|t| {
        let mut pairs = fs::read_to_string(&t)
            .ok()
            .and_then(|s| parse_json(&s).ok())
            .and_then(|v| match v {
                JsonValue::Object(e) => Some(e),
                _ => None,
            })
            .unwrap_or_default();
        let summary = JsonValue::Object(vec![
            (String::from("slug"), JsonValue::Str(slug.to_owned())),
            (String::from("paths"), paths_json),
            (String::from("digests"), digests_json),
            (String::from("proved_red"), JsonValue::Bool(proved_red)),
        ]);
        pairs.retain(|(k, _)| k != "holdouts");
        pairs.push((String::from("holdouts"), summary));
        let _ = safe_atomic_write(&t, &format!("{}\n", JsonValue::Object(pairs).to_json()));
        path_to_posix(t.strip_prefix(root).unwrap_or(&t))
    });
    let payload = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (
            String::from("lock_path"),
            JsonValue::Str(String::from(HOLDOUT_LOCK_REL)),
        ),
        (
            String::from("verdict_path"),
            verdict_rel.map_or(JsonValue::Null, JsonValue::Str),
        ),
        (String::from("lock"), lock_data),
    ]);
    HoldoutResult {
        exit_code: 0,
        text: format!(
            "holdout: locked {} file(s) for {slug} (proved_red={proved_red}) in {HOLDOUT_LOCK_REL}\n",
            paths.len()
        ),
        json: payload.to_json(),
    }
}

#[must_use]
pub fn holdout_verify(root: &Path, slug: Option<&str>) -> HoldoutResult {
    let lock = fs::read_to_string(root.join(HOLDOUT_LOCK_REL))
        .ok()
        .and_then(|t| parse_json(&t).ok())
        .filter(|v| v.get("active").and_then(JsonValue::as_bool) == Some(true));
    let Some(lock) = lock else {
        return HoldoutResult::err("no active holdout lock");
    };
    let lock_slug = lock.get("slug").and_then(JsonValue::as_str).unwrap_or("");
    if let Some(exp) = slug
        && lock_slug != exp
    {
        return HoldoutResult::err(&format!(
            "active holdout slug is '{lock_slug}', not '{exp}'"
        ));
    }
    let (verified, mismatches) = check_holdout_digests(root, &lock);
    let ok = mismatches.is_empty();
    let mut text = format!(
        "holdout: active slug={lock_slug} verified={} mismatches={}\n",
        verified.len(),
        mismatches.len()
    );
    for (st, p, _) in &mismatches {
        let _ = writeln!(text, "holdout: {st}: {p}");
    }
    let payload = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(ok)),
        (String::from("slug"), JsonValue::Str(lock_slug.to_owned())),
        (String::from("verified"), JsonValue::Array(verified)),
        (
            String::from("mismatches"),
            JsonValue::Array(mismatches.into_iter().map(|(_, _, e)| e).collect()),
        ),
    ]);
    HoldoutResult {
        exit_code: u8::from(!ok),
        text,
        json: payload.to_json(),
    }
}

#[must_use]
pub fn holdout_status(root: &Path) -> HoldoutResult {
    let lock_file = root.join(HOLDOUT_LOCK_REL);
    if !lock_file.is_file() {
        return HoldoutResult {
            exit_code: 0,
            text: String::from("holdout: inactive (no lockfile)\n"),
            json: JsonValue::Object(vec![
                (String::from("lock_exists"), JsonValue::Bool(false)),
                (String::from("active"), JsonValue::Bool(false)),
            ])
            .to_json(),
        };
    }
    let Some(lock) = fs::read_to_string(&lock_file)
        .ok()
        .and_then(|t| parse_json(&t).ok())
        .filter(|v| v.as_object().is_some())
    else {
        return HoldoutResult::err("malformed holdout lock");
    };
    let active = lock.get("active").and_then(JsonValue::as_bool) == Some(true);
    let slug = lock.get("slug").and_then(JsonValue::as_str).unwrap_or("");
    let (verified, mismatches) = check_holdout_digests(root, &lock);
    let exit_code = u8::from(active && !mismatches.is_empty());
    let state = if active { "active" } else { "inactive" };
    let text = format!(
        "holdout: {state} slug={slug} verified={} mismatches={}\n",
        verified.len(),
        mismatches.len()
    );
    let payload = JsonValue::Object(vec![
        (String::from("lock_exists"), JsonValue::Bool(true)),
        (String::from("active"), JsonValue::Bool(active)),
        (String::from("slug"), JsonValue::Str(slug.to_owned())),
        (String::from("verified"), JsonValue::Array(verified)),
        (
            String::from("mismatches"),
            JsonValue::Array(mismatches.into_iter().map(|(_, _, e)| e).collect()),
        ),
    ]);
    HoldoutResult {
        exit_code,
        text,
        json: payload.to_json(),
    }
}

#[must_use]
pub fn holdout_unlock(root: &Path, slug: &str, dispute: Option<&str>) -> HoldoutResult {
    let lock_file = root.join(HOLDOUT_LOCK_REL);
    let Some(JsonValue::Object(mut pairs)) = fs::read_to_string(&lock_file)
        .ok()
        .and_then(|t| parse_json(&t).ok())
    else {
        return HoldoutResult::err("no holdout lock found");
    };
    let lock_slug = pairs
        .iter()
        .find(|(k, _)| k == "slug")
        .and_then(|(_, v)| v.as_str())
        .unwrap_or("")
        .to_owned();
    if lock_slug != slug {
        return HoldoutResult::err(&format!(
            "active holdout slug is '{lock_slug}', not '{slug}'"
        ));
    }
    let dispute_rel = if let Some(d) = dispute {
        let Some(rel) = normalize_rel_within_root(d, root).filter(|r| root.join(r).is_file())
        else {
            return HoldoutResult::err(&format!("dispute file does not exist: {d}"));
        };
        Some(rel)
    } else {
        None
    };
    pairs.retain(|(k, _)| !matches!(k.as_str(), "active" | "unlocked_at" | "dispute"));
    pairs.push((String::from("active"), JsonValue::Bool(false)));
    pairs.push((String::from("unlocked_at"), JsonValue::Str(utc_now_iso())));
    if let Some(ref drel) = dispute_rel {
        pairs.push((String::from("dispute"), JsonValue::Str(drel.clone())));
    }
    let _ = safe_atomic_write(
        &lock_file,
        &format!("{}\n", JsonValue::Object(pairs).to_json()),
    );
    HoldoutResult {
        exit_code: 0,
        text: format!("holdout: unlocked {lock_slug} in {HOLDOUT_LOCK_REL}\n"),
        json: JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(true)),
            (String::from("slug"), JsonValue::Str(lock_slug)),
            (String::from("active"), JsonValue::Bool(false)),
            (
                String::from("dispute"),
                dispute_rel.map_or(JsonValue::Null, JsonValue::Str),
            ),
        ])
        .to_json(),
    }
}

#[must_use]
pub fn holdout_context(
    root: &Path,
    ticket: &str,
    glossary: Option<&str>,
    adr_dir: Option<&str>,
    interfaces: &[String],
) -> HoldoutResult {
    let Some(trel) = normalize_rel_within_root(ticket, root) else {
        return HoldoutResult::err(&format!("ticket does not exist: {ticket}"));
    };
    let Ok(tcontent) = fs::read_to_string(root.join(&trel)) else {
        return HoldoutResult::err(&format!("ticket does not exist: {ticket}"));
    };
    let glossary_doc = match glossary {
        Some(g) => {
            let Some(rel) = normalize_rel_within_root(g, root) else {
                return HoldoutResult::err(&format!("file does not exist: {g}"));
            };
            let Ok(c) = fs::read_to_string(root.join(&rel)) else {
                return HoldoutResult::err(&format!("file does not exist: {g}"));
            };
            Some((rel, c))
        }
        None => fs::read_to_string(root.join("GLOSSARY.md"))
            .ok()
            .map(|c| (String::from("GLOSSARY.md"), c)),
    };
    let mut adr_docs = Vec::new();
    let adir = adr_dir
        .and_then(|d| normalize_rel_within_root(d, root).map(|r| root.join(r)))
        .unwrap_or_else(|| root.join("docs/adr"));
    if adir.is_dir() {
        let mut paths: Vec<PathBuf> = fs::read_dir(&adir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "md"))
            .collect();
        paths.sort();
        for p in paths {
            if let Ok(c) = fs::read_to_string(&p) {
                adr_docs.push((path_to_posix(p.strip_prefix(root).unwrap_or(&p)), c));
            }
        }
    }
    let mut ifaces = Vec::new();
    for raw in interfaces {
        let Some(rel) = normalize_rel_within_root(raw, root) else {
            return HoldoutResult::err(&format!("interface file does not exist: {raw}"));
        };
        if rel.starts_with(".scratch/") {
            return HoldoutResult::err(&format!("draft path excluded from blind context: {rel}"));
        }
        let Ok(c) = fs::read_to_string(root.join(&rel)) else {
            return HoldoutResult::err(&format!("interface file does not exist: {raw}"));
        };
        if INTERFACE_SUFFIXES.iter().any(|s| rel.ends_with(s)) {
            ifaces.push((rel, String::from("verbatim"), c));
        } else {
            let sigs: Vec<&str> = c
                .lines()
                .filter(|l| {
                    let t = l.trim_start();
                    [
                        "export ",
                        "pub fn ",
                        "pub struct ",
                        "pub enum ",
                        "def ",
                        "class ",
                        "func ",
                    ]
                    .iter()
                    .any(|p| t.starts_with(p))
                        && !t.starts_with("def _")
                })
                .collect();
            ifaces.push((rel, String::from("signatures"), sigs.join("\n")));
        }
    }
    let mut md = format!(
        "# Blind Spec-Test Author Context\n\n## Ticket ({trel})\n\n{}",
        tcontent.trim_end()
    );
    if let Some((ref gp, ref gc)) = glossary_doc {
        let _ = write!(md, "\n\n## Glossary ({gp})\n\n{}", gc.trim_end());
    }
    for (ap, ac) in &adr_docs {
        let _ = write!(md, "\n\n### {ap}\n\n{}", ac.trim_end());
    }
    for (ip, im, ic) in &ifaces {
        let _ = write!(md, "\n\n### {ip} ({im})\n\n{}", ic.trim_end());
    }
    md.push('\n');
    let payload = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (String::from("blind"), JsonValue::Bool(true)),
        (String::from("ticket"), JsonValue::Str(trel)),
        (String::from("adrs"), JsonValue::U64(adr_docs.len() as u64)),
        (
            String::from("interfaces"),
            JsonValue::U64(ifaces.len() as u64),
        ),
    ]);
    HoldoutResult {
        exit_code: 0,
        text: md,
        json: payload.to_json(),
    }
}

#[derive(Debug, Clone)]
pub struct UniverseReport {
    pub exit_code: u8,
    pub ok: bool,
    pub product_files: usize,
    pub accounted: Vec<(String, String)>,
    pub excluded: Vec<(String, String, String)>,
    pub unaccounted: Vec<String>,
    pub errors: Vec<String>,
    pub fatal_error: Option<String>,
}

impl UniverseReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(ref e) = self.fatal_error {
            return format!("universe: {e}\n");
        }
        let mut out = String::new();
        for e in &self.errors {
            let _ = writeln!(out, "universe: config error: {e}");
        }
        for p in &self.unaccounted {
            let _ = writeln!(out, "universe: unaccounted product file: {p}");
        }
        if self.exit_code == 0 {
            let _ = writeln!(
                out,
                "universe: ok ({} product file(s): {} accounted, {} excluded)",
                self.product_files,
                self.accounted.len(),
                self.excluded.len()
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        if let Some(ref e) = self.fatal_error {
            return JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(false)),
                (String::from("error"), JsonValue::Str(e.clone())),
            ])
            .to_json();
        }
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("product_files"),
                JsonValue::U64(self.product_files as u64),
            ),
            (
                String::from("accounted"),
                JsonValue::Array(
                    self.accounted
                        .iter()
                        .map(|(path, group)| {
                            JsonValue::Object(vec![
                                (String::from("group"), JsonValue::Str(group.clone())),
                                (String::from("path"), JsonValue::Str(path.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                String::from("excluded"),
                JsonValue::Array(
                    self.excluded
                        .iter()
                        .map(|(path, reason, source)| {
                            JsonValue::Object(vec![
                                (String::from("path"), JsonValue::Str(path.clone())),
                                (String::from("reason"), JsonValue::Str(reason.clone())),
                                (String::from("source"), JsonValue::Str(source.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (String::from("unaccounted"), json_strings(&self.unaccounted)),
            (String::from("errors"), json_strings(&self.errors)),
        ])
        .to_json()
    }
}
