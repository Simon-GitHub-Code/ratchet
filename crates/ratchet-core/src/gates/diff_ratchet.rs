use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::json::{JsonValue, parse_json};

static WT_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq)]
pub struct DiffFinding {
    pub rule: String,
    pub file: String,
    pub definition: String,
    pub line: usize,
    pub magnitude: Option<f64>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffRatchetOptions {
    pub base: String,
    pub head: Option<String>,
    pub shadow: bool,
    pub enforce_rules: Vec<String>,
    pub base_json: Option<PathBuf>,
    pub head_json: Option<PathBuf>,
    pub cmd: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffRegressionKind {
    New,
    Growth,
}

impl DiffRegressionKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Growth => "growth",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiffRegression {
    pub kind: DiffRegressionKind,
    pub rule: String,
    pub file: String,
    pub definition: String,
    pub line: usize,
    pub base_magnitude: Option<f64>,
    pub head_magnitude: Option<f64>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiffRatchetReport {
    pub exit_code: i32,
    pub passed: bool,
    pub shadow: bool,
    pub regressions: Vec<DiffRegression>,
    pub enforced_regressions: usize,
    pub credit_preserved: usize,
    pub error: Option<String>,
}

impl DiffRatchetReport {
    fn error(msg: String) -> Self {
        Self {
            exit_code: 2,
            passed: false,
            shadow: false,
            regressions: Vec::new(),
            enforced_regressions: 0,
            credit_preserved: 0,
            error: Some(msg),
        }
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(err) = &self.error {
            return format!("diff-ratchet: error: {err}\n");
        }
        let mut out = String::new();
        for r in &self.regressions {
            let _ = writeln!(
                out,
                "[{}] {} {}:{} ({}) {}",
                r.kind.as_str(),
                r.rule,
                r.file,
                r.line,
                r.definition,
                r.message
            );
        }
        let status = if self.passed {
            if self.shadow && !self.regressions.is_empty() {
                "shadow"
            } else {
                "green"
            }
        } else {
            "red"
        };
        let _ = writeln!(
            out,
            "diff-ratchet: {status} (regressions={}, enforced={}, credit_preserved={})",
            self.regressions.len(),
            self.enforced_regressions,
            self.credit_preserved
        );
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let regs: Vec<JsonValue> = self
            .regressions
            .iter()
            .map(|r| {
                JsonValue::Object(vec![
                    (
                        String::from("kind"),
                        JsonValue::Str(String::from(r.kind.as_str())),
                    ),
                    (String::from("rule"), JsonValue::Str(r.rule.clone())),
                    (String::from("file"), JsonValue::Str(r.file.clone())),
                    (
                        String::from("definition"),
                        JsonValue::Str(r.definition.clone()),
                    ),
                    (String::from("line"), JsonValue::U64(r.line as u64)),
                    (
                        String::from("base_magnitude"),
                        r.base_magnitude
                            .map_or(JsonValue::Null, |m| JsonValue::Float(format!("{m}"))),
                    ),
                    (
                        String::from("head_magnitude"),
                        r.head_magnitude
                            .map_or(JsonValue::Null, |m| JsonValue::Float(format!("{m}"))),
                    ),
                    (String::from("message"), JsonValue::Str(r.message.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (
                String::from("exit_code"),
                JsonValue::I64(i64::from(self.exit_code)),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("shadow"), JsonValue::Bool(self.shadow)),
            (
                String::from("enforced_regressions"),
                JsonValue::U64(self.enforced_regressions as u64),
            ),
            (
                String::from("credit_preserved"),
                JsonValue::U64(self.credit_preserved as u64),
            ),
            (String::from("regressions"), JsonValue::Array(regs)),
            (
                String::from("error"),
                self.error
                    .as_deref()
                    .map_or(JsonValue::Null, |e| JsonValue::Str(e.to_owned())),
            ),
        ])
        .to_json()
    }
}

fn norm_path(raw: &str) -> String {
    let s = raw.replace('\\', "/");
    s.strip_prefix("./").unwrap_or(&s).to_owned()
}

fn crate_root_of(file: &str) -> String {
    let parts: Vec<&str> = file.split('/').collect();
    if parts.len() >= 2 && parts[0] == "crates" {
        format!("{}/{}", parts[0], parts[1])
    } else if parts.len() >= 2 {
        parts[0].to_owned()
    } else {
        String::new()
    }
}

fn parse_finding_item(item: &JsonValue, idx: usize) -> Result<DiffFinding, String> {
    let rule = item
        .get("rule")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("findings[{idx}]: missing string 'rule'"))?;
    let file = item
        .get("file")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("findings[{idx}]: missing string 'file'"))?;
    let definition = item
        .get("definition")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_owned();
    let line = item
        .get("line")
        .and_then(JsonValue::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    let magnitude = item.get("magnitude").and_then(JsonValue::as_f64);
    let message = item
        .get("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_owned();
    Ok(DiffFinding {
        rule: rule.to_owned(),
        file: norm_path(file),
        definition,
        line,
        magnitude,
        message,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_findings_json(raw: &str) -> Result<Vec<DiffFinding>, String> {
    let val = parse_json(raw).map_err(|e| format!("invalid findings JSON: {e}"))?;
    let items = if let Some(arr) = val.as_array() {
        arr
    } else if let Some(arr) = val.get("findings").and_then(JsonValue::as_array) {
        arr
    } else {
        return Err(String::from(
            "findings JSON must be an array or an object with a 'findings' array",
        ));
    };
    items
        .iter()
        .enumerate()
        .map(|(idx, item)| parse_finding_item(item, idx))
        .collect()
}

fn bucket_file_for(
    file: &str,
    renames: &BTreeMap<String, String>,
    base_files: &BTreeSet<String>,
) -> String {
    let norm = norm_path(file);
    let mapped = renames.get(&norm).map_or(norm.as_str(), String::as_str);
    if base_files.contains(mapped) {
        return mapped.to_owned();
    }
    if let Some((parent, leaf)) = mapped.rsplit_once('/')
        && let Some((_, ext)) = leaf.rsplit_once('.')
    {
        let candidate = format!("{parent}.{ext}");
        if base_files.contains(&candidate) {
            return candidate;
        }
    }
    mapped.to_owned()
}

fn sort_findings(list: &mut [DiffFinding]) {
    list.sort_by(|a, b| {
        a.magnitude
            .unwrap_or(0.0)
            .total_cmp(&b.magnitude.unwrap_or(0.0))
            .then_with(|| a.line.cmp(&b.line))
    });
}

#[allow(clippy::type_complexity)]
fn compare_finding_multisets(
    base: &[DiffFinding],
    head: &[DiffFinding],
    renames: &BTreeMap<String, String>,
    base_tree: &BTreeSet<String>,
    shadow: bool,
    enforce_rules: &[String],
) -> DiffRatchetReport {
    let mut base_files = base_tree.clone();
    base_files.extend(base.iter().map(|f| f.file.clone()));

    let mut base_map: BTreeMap<(String, String, String), Vec<DiffFinding>> = BTreeMap::new();
    for f in base {
        let key = (f.rule.clone(), f.file.clone(), f.definition.clone());
        base_map.entry(key).or_default().push(f.clone());
    }
    let mut head_map: BTreeMap<(String, String, String), Vec<DiffFinding>> = BTreeMap::new();
    for f in head {
        let bucket = bucket_file_for(&f.file, renames, &base_files);
        let key = (f.rule.clone(), bucket, f.definition.clone());
        head_map.entry(key).or_default().push(f.clone());
    }

    let mut regressions = Vec::new();
    let mut credit_preserved = 0_usize;
    let mut surplus_base: BTreeMap<(String, String, String), Vec<DiffFinding>> = BTreeMap::new();
    let mut candidate_new: Vec<DiffFinding> = Vec::new();

    let all_keys: BTreeSet<(String, String, String)> =
        base_map.keys().chain(head_map.keys()).cloned().collect();
    for key in all_keys {
        let mut b_items = base_map.remove(&key).unwrap_or_default();
        let mut h_items = head_map.remove(&key).unwrap_or_default();
        sort_findings(&mut b_items);
        sort_findings(&mut h_items);
        let paired = b_items.len().min(h_items.len());
        credit_preserved += paired;
        for idx in 0..paired {
            let (bf, hf) = (&b_items[idx], &h_items[idx]);
            if let (Some(bm), Some(hm)) = (bf.magnitude, hf.magnitude)
                && hm > bm + 1e-9
            {
                regressions.push(DiffRegression {
                    kind: DiffRegressionKind::Growth,
                    rule: hf.rule.clone(),
                    file: hf.file.clone(),
                    definition: hf.definition.clone(),
                    line: hf.line,
                    base_magnitude: Some(bm),
                    head_magnitude: Some(hm),
                    message: format!("magnitude grew from {bm} to {hm}"),
                });
            }
        }
        if b_items.len() > paired {
            let move_key = (key.0.clone(), crate_root_of(&key.1), key.2.clone());
            surplus_base
                .entry(move_key)
                .or_default()
                .extend(b_items.into_iter().skip(paired));
        }
        candidate_new.extend(h_items.into_iter().skip(paired));
    }

    for hf in candidate_new {
        let move_key = (
            hf.rule.clone(),
            crate_root_of(&hf.file),
            hf.definition.clone(),
        );
        let matched = (!hf.definition.is_empty())
            .then(|| surplus_base.get_mut(&move_key).and_then(Vec::pop))
            .flatten();
        if let Some(bf) = matched {
            credit_preserved += 1;
            if let (Some(bm), Some(hm)) = (bf.magnitude, hf.magnitude)
                && hm > bm + 1e-9
            {
                regressions.push(DiffRegression {
                    kind: DiffRegressionKind::Growth,
                    rule: hf.rule,
                    file: hf.file,
                    definition: hf.definition,
                    line: hf.line,
                    base_magnitude: Some(bm),
                    head_magnitude: Some(hm),
                    message: format!("moved definition magnitude grew from {bm} to {hm}"),
                });
            }
        } else {
            regressions.push(DiffRegression {
                kind: DiffRegressionKind::New,
                rule: hf.rule,
                file: hf.file,
                definition: hf.definition,
                line: hf.line,
                base_magnitude: None,
                head_magnitude: hf.magnitude,
                message: hf.message,
            });
        }
    }

    let enforced_regressions = regressions
        .iter()
        .filter(|r| enforce_rules.is_empty() || enforce_rules.contains(&r.rule))
        .count();
    let passed = shadow || enforced_regressions == 0;
    let exit_code = i32::from(!passed);
    DiffRatchetReport {
        exit_code,
        passed,
        shadow,
        regressions,
        enforced_regressions,
        credit_preserved,
        error: None,
    }
}

fn cmd_output(cmd: &mut Command, label: &str) -> Result<std::process::Output, String> {
    cmd.output().map_err(|e| format!("{label}: {e}"))
}

struct ScratchWorktree {
    repo: PathBuf,
    path: PathBuf,
}

impl ScratchWorktree {
    fn create(repo: &Path, rev: &str) -> Result<Self, String> {
        let seq = WT_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ratchet-diff-wt-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(repo)
            .args(["worktree", "add", "--detach"])
            .arg(&path)
            .arg(rev);
        let out = cmd_output(&mut cmd, "git worktree add failed")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "git worktree add '{rev}' failed: {}",
                stderr.trim()
            ));
        }
        Ok(Self {
            repo: repo.to_path_buf(),
            path,
        })
    }
}

impl Drop for ScratchWorktree {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .output();
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn git_stdout(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(args);
    let out = cmd_output(&mut cmd, "git failed")?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn parse_rename_map(diff_output: &str) -> BTreeMap<String, String> {
    diff_output
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let status = cols.next()?;
            let old_p = cols.next()?;
            let new_p = cols.next()?;
            status
                .starts_with('R')
                .then(|| (norm_path(new_p), norm_path(old_p)))
        })
        .collect()
}

fn load_git_move_context(
    root: &Path,
    base: &str,
    head: Option<&str>,
) -> (BTreeMap<String, String>, BTreeSet<String>) {
    let mut diff_args = vec!["diff", "--name-status", "-M", base];
    diff_args.extend(head);
    let renames = git_stdout(root, &diff_args)
        .map(|s| parse_rename_map(&s))
        .unwrap_or_default();
    let tree = git_stdout(root, &["ls-tree", "-r", "--name-only", base])
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(norm_path)
                .collect()
        })
        .unwrap_or_default();
    (renames, tree)
}

fn run_analyzer(cmd: &str, cwd: &Path) -> Result<Vec<DiffFinding>, String> {
    let mut sh = Command::new("sh");
    sh.arg("-c").arg(cmd).current_dir(cwd);
    let out = cmd_output(&mut sh, &format!("failed to execute analyzer '{cmd}'"))?;
    if !out.status.success() {
        return Err(format!(
            "analyzer failed in {} (exit {}): {}",
            cwd.display(),
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_findings_json(&String::from_utf8_lossy(&out.stdout))
}

fn read_findings_file(root: &Path, path: &Path) -> Result<Vec<DiffFinding>, String> {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let text = fs::read_to_string(&resolved)
        .map_err(|e| format!("cannot read {}: {e}", resolved.display()))?;
    parse_findings_json(&text)
}

#[must_use]
pub fn run_diff_ratchet(root: &Path, opts: &DiffRatchetOptions) -> DiffRatchetReport {
    if let (Some(base_p), Some(head_p)) = (&opts.base_json, &opts.head_json) {
        let base_f = match read_findings_file(root, base_p) {
            Ok(f) => f,
            Err(e) => return DiffRatchetReport::error(e),
        };
        let head_f = match read_findings_file(root, head_p) {
            Ok(f) => f,
            Err(e) => return DiffRatchetReport::error(e),
        };
        let (renames, base_tree) = if opts.base.is_empty() {
            (BTreeMap::new(), BTreeSet::new())
        } else {
            load_git_move_context(root, &opts.base, opts.head.as_deref())
        };
        return compare_finding_multisets(
            &base_f,
            &head_f,
            &renames,
            &base_tree,
            opts.shadow,
            &opts.enforce_rules,
        );
    }

    if opts.base.trim().is_empty() {
        return DiffRatchetReport::error(String::from("--base <ref> is required"));
    }
    let Some(cmd) = opts.cmd.as_deref().filter(|s| !s.trim().is_empty()) else {
        return DiffRatchetReport::error(String::from(
            "provide --cmd <analyzer> or both --base-json and --head-json",
        ));
    };
    if let Err(e) = git_stdout(root, &["rev-parse", "--verify", &opts.base]) {
        return DiffRatchetReport::error(e);
    }
    let (renames, base_tree) = load_git_move_context(root, &opts.base, opts.head.as_deref());
    let base_wt = match ScratchWorktree::create(root, &opts.base) {
        Ok(wt) => wt,
        Err(e) => return DiffRatchetReport::error(e),
    };
    let base_f = match run_analyzer(cmd, &base_wt.path) {
        Ok(f) => f,
        Err(e) => return DiffRatchetReport::error(e),
    };
    let head_wt = match opts.head.as_deref() {
        Some(rev) => match ScratchWorktree::create(root, rev) {
            Ok(wt) => Some(wt),
            Err(e) => return DiffRatchetReport::error(e),
        },
        None => None,
    };
    let head_cwd = head_wt.as_ref().map_or(root, |w| w.path.as_path());
    let head_f = match run_analyzer(cmd, head_cwd) {
        Ok(f) => f,
        Err(e) => return DiffRatchetReport::error(e),
    };
    compare_finding_multisets(
        &base_f,
        &head_f,
        &renames,
        &base_tree,
        opts.shadow,
        &opts.enforce_rules,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = WT_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-dr-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output();
        assert!(out.is_ok_and(|o| o.status.success()));
    }

    fn f(rule: &str, file: &str, def: &str, line: usize, mag: Option<f64>) -> DiffFinding {
        DiffFinding {
            rule: rule.to_owned(),
            file: file.to_owned(),
            definition: def.to_owned(),
            line,
            magnitude: mag,
            message: String::from("msg"),
        }
    }

    #[test]
    fn diff_ratchet_preserves_moves_rejects_masking_and_detects_growth() {
        assert!(parse_findings_json("{").is_err());
        assert!(parse_findings_json("{}").is_err());
        assert!(parse_findings_json("[{\"file\":\"a.rs\"}]").is_err());
        assert!(parse_findings_json("[{\"rule\":\"r\"}]").is_err());
        assert!(parse_findings_json("{\"findings\":[{\"rule\":\"r\",\"file\":\"a.rs\"}]}").is_ok());
        assert_eq!(crate_root_of("root.rs"), "");
        assert_eq!(crate_root_of("src/a.rs"), "src");
        assert_eq!(crate_root_of("crates/core/src/a.rs"), "crates/core");

        let renames = parse_rename_map(
            "M\tcrates/core/src/other.rs\nR100\tcrates/core/src/old.rs\tcrates/core/src/new.rs\n",
        );
        let base_tree: BTreeSet<String> = [String::from("crates/core/src/split.rs")]
            .into_iter()
            .collect();

        let cross_mask = compare_finding_multisets(
            &[f("r1", "crates/core/src/a.rs", "fn_a", 1, None)],
            &[f("r1", "crates/core/src/b.rs", "fn_b", 1, None)],
            &BTreeMap::new(),
            &BTreeSet::new(),
            false,
            &[],
        );
        assert_eq!(cross_mask.exit_code, 1);
        assert!(cross_mask.format_text().contains("[new]"));
        assert!(cross_mask.to_json().contains("\"kind\":\"new\""));

        let shifted_and_split = compare_finding_multisets(
            &[
                f("r1", "crates/core/src/old.rs", "fn_old", 10, Some(5.0)),
                f("r1", "crates/core/src/split.rs", "fn_s", 20, Some(4.0)),
                f("r1", "crates/core/src/orig.rs", "fn_move", 5, Some(3.0)),
            ],
            &[
                f("r1", "crates/core/src/new.rs", "fn_old", 99, Some(5.0)),
                f("r1", "crates/core/src/split/part.rs", "fn_s", 1, Some(4.0)),
                f("r1", "crates/core/src/dest.rs", "fn_move", 2, Some(3.0)),
            ],
            &renames,
            &base_tree,
            false,
            &[],
        );
        assert_eq!(shifted_and_split.exit_code, 0);
        assert_eq!(shifted_and_split.credit_preserved, 3);
        assert!(shifted_and_split.format_text().contains("green"));

        let grown = compare_finding_multisets(
            &[f("r1", "crates/core/src/a.rs", "fn_a", 1, Some(5.0))],
            &[f("r1", "crates/core/src/a.rs", "fn_a", 1, Some(8.0))],
            &BTreeMap::new(),
            &BTreeSet::new(),
            false,
            &[],
        );
        assert_eq!(grown.exit_code, 1);
        assert_eq!(grown.regressions[0].kind, DiffRegressionKind::Growth);
        assert!(grown.format_text().contains("[growth]"));
        assert!(grown.to_json().contains("\"growth\""));

        let same_bucket_sorted = compare_finding_multisets(
            &[
                f("r1", "crates/core/src/a.rs", "fn_a", 10, Some(3.0)),
                f("r1", "crates/core/src/a.rs", "fn_a", 2, Some(3.0)),
            ],
            &[
                f("r1", "crates/core/src/a.rs", "fn_a", 1, Some(3.0)),
                f("r1", "crates/core/src/a.rs", "fn_a", 20, Some(3.0)),
            ],
            &BTreeMap::new(),
            &BTreeSet::new(),
            false,
            &[],
        );
        assert_eq!(same_bucket_sorted.exit_code, 0);
        assert_eq!(same_bucket_sorted.credit_preserved, 2);

        let moved_grown = compare_finding_multisets(
            &[f("r1", "crates/core/src/a.rs", "fn_m", 1, Some(2.0))],
            &[f("r1", "crates/core/src/b.rs", "fn_m", 1, Some(4.0))],
            &BTreeMap::new(),
            &BTreeSet::new(),
            false,
            &[],
        );
        assert_eq!(moved_grown.exit_code, 1);
        assert_eq!(moved_grown.regressions[0].kind, DiffRegressionKind::Growth);

        let shadow = compare_finding_multisets(
            &[],
            &[f("r_new", "a.rs", "x", 1, None)],
            &BTreeMap::new(),
            &BTreeSet::new(),
            true,
            &[],
        );
        assert_eq!(shadow.exit_code, 0);
        assert!(shadow.format_text().contains("shadow"));

        let filtered_ok = compare_finding_multisets(
            &[],
            &[f("r_soft", "a.rs", "x", 1, None)],
            &BTreeMap::new(),
            &BTreeSet::new(),
            false,
            &[String::from("r_hard")],
        );
        assert_eq!(filtered_ok.exit_code, 0);
        assert_eq!(filtered_ok.enforced_regressions, 0);
    }

    #[test]
    fn diff_ratchet_worktree_mode_leaves_live_tree_untouched_and_handles_errors() {
        let dir = temp_dir("wt");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::write(dir.join("findings.json"), "[]\n");
        let _ = fs::write(dir.join("a.rs"), "fn a() {}\n");
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "base"]);
        let _ = fs::write(
            dir.join("findings.json"),
            "[{\"rule\":\"r1\",\"file\":\"a.rs\",\"definition\":\"a\",\"line\":1,\"magnitude\":1.0}]\n",
        );
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "head"]);
        let _ = fs::write(dir.join("untracked.txt"), "keep me\n");

        let rep = run_diff_ratchet(
            &dir,
            &DiffRatchetOptions {
                base: String::from("HEAD~1"),
                head: Some(String::from("HEAD")),
                cmd: Some(String::from("cat findings.json")),
                ..DiffRatchetOptions::default()
            },
        );
        assert_eq!(rep.exit_code, 1);
        assert!(dir.join("untracked.txt").is_file());

        let wt_head_none = run_diff_ratchet(
            &dir,
            &DiffRatchetOptions {
                base: String::from("HEAD~1"),
                cmd: Some(String::from("cat findings.json")),
                ..DiffRatchetOptions::default()
            },
        );
        assert_eq!(wt_head_none.exit_code, 1);

        let _ = fs::write(dir.join("b.json"), "[]\n");
        let _ = fs::write(dir.join("h.json"), "[]\n");
        let json_ok = run_diff_ratchet(
            &dir,
            &DiffRatchetOptions {
                base: String::from("HEAD~1"),
                base_json: Some(PathBuf::from("b.json")),
                head_json: Some(PathBuf::from("h.json")),
                ..DiffRatchetOptions::default()
            },
        );
        assert_eq!(json_ok.exit_code, 0);
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base_json: Some(dir.join("b.json")),
                    head_json: Some(dir.join("h.json")),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            0
        );
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base_json: Some(PathBuf::from("missing.json")),
                    head_json: Some(PathBuf::from("h.json")),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            2
        );
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base_json: Some(PathBuf::from("b.json")),
                    head_json: Some(PathBuf::from("missing.json")),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            2
        );
        assert_eq!(
            run_diff_ratchet(&dir, &DiffRatchetOptions::default()).exit_code,
            2
        );
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base: String::from("HEAD"),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            2
        );
        let bad_base = run_diff_ratchet(
            &dir,
            &DiffRatchetOptions {
                base: String::from("no-such-ref-xyz"),
                cmd: Some(String::from("cat findings.json")),
                ..DiffRatchetOptions::default()
            },
        );
        assert_eq!(bad_base.exit_code, 2);
        assert!(bad_base.format_text().contains("error:"));
        assert!(bad_base.to_json().contains("\"error\":"));
        assert!(cmd_output(&mut Command::new("__no_such_cmd_ratchet__"), "spawn").is_err());
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base: String::from("HEAD"),
                    cmd: Some(String::from("false")),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            2
        );
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base: String::from("HEAD~1"),
                    head: Some(String::from("no-such-head")),
                    cmd: Some(String::from("cat findings.json")),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            2
        );
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base: String::from("HEAD~1"),
                    cmd: Some(String::from(
                        "sh -c 'if [ \"$(cat a.rs)\" ]; then exit 0; fi'"
                    )),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            2
        );
        assert_eq!(
            run_diff_ratchet(
                &dir,
                &DiffRatchetOptions {
                    base: String::from("HEAD~1"),
                    cmd: Some(String::from(
                        "if [ -f untracked.txt ]; then exit 1; else echo '[]'; fi"
                    )),
                    ..DiffRatchetOptions::default()
                },
            )
            .exit_code,
            2
        );
        assert_eq!(
            bucket_file_for(
                "crates/core/src/no_parent/child.rs",
                &BTreeMap::new(),
                &BTreeSet::new()
            ),
            "crates/core/src/no_parent/child.rs"
        );
        let blob_base = run_diff_ratchet(
            &dir,
            &DiffRatchetOptions {
                base: String::from("HEAD:a.rs"),
                cmd: Some(String::from("cat findings.json")),
                ..DiffRatchetOptions::default()
            },
        );
        assert_eq!(blob_base.exit_code, 2);
        assert!(ScratchWorktree::create(&dir, "no-such-wt").is_err());
        assert!(run_analyzer("__missing_analyzer_bin__", &dir).is_err());
        assert!(git_stdout(Path::new("/__no_such_repo__"), &["status"]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
