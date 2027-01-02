use std::path::Path;

use super::common::{GateOutcome, SimpleDate, git_raw, read_text_file, split_nul, tracked_paths};
use super::markers::DiffGateOptions;

const WAIVE_PREFIX: &str = "ratchet:waive";
const MAX_WAIVER_DAYS: i64 = 30;
const SKIP_EXTS: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".pdf", ".wasm"];

fn is_valid_rule_token(token: &str) -> bool {
    !token.is_empty()
        && !token.eq_ignore_ascii_case("expires:")
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'/' | b'-'))
}

fn find_waive_payload(line: &str) -> Option<&str> {
    let lower = line.to_ascii_lowercase();
    let idx = lower.find(WAIVE_PREFIX)?;
    Some(line[idx + WAIVE_PREFIX.len()..].trim_start())
}

fn parse_issue_paren(rest: &str) -> Option<(&str, &str)> {
    let inner = rest.strip_prefix("(#")?;
    let close = inner.find(')')?;
    let digits = &inner[..close];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((digits, inner[close + 1..].trim_start()))
}

fn validate_waiver_line(
    path: &str,
    lineno: usize,
    line: &str,
    today: SimpleDate,
) -> Option<String> {
    let payload = find_waive_payload(line)?;
    let (rule, after_rule) = payload
        .split_once(char::is_whitespace)
        .unwrap_or((payload, ""));
    if !is_valid_rule_token(rule) {
        return Some(format!(
            "{path}:{lineno}: invalid `ratchet:waive` rule (expected `ratchet:waive <rule> expires: YYYY-MM-DD (#<issue>) -- <reason>`)"
        ));
    }
    let after_rule = after_rule.trim_start();
    let after_exp_key = after_rule.strip_prefix("expires:").map(str::trim_start);
    let Some(after_exp_key) = after_exp_key else {
        return Some(format!(
            "{path}:{lineno}: `ratchet:waive {rule}` lacks `expires: YYYY-MM-DD (#<issue>) -- <reason>`"
        ));
    };
    let (date_tok, after_date) = after_exp_key
        .split_once(char::is_whitespace)
        .unwrap_or((after_exp_key, ""));
    let Some(date) = SimpleDate::parse_iso(date_tok) else {
        return Some(format!(
            "{path}:{lineno}: `ratchet:waive {rule}` has invalid date '{date_tok}' (expected YYYY-MM-DD)"
        ));
    };
    let after_date = after_date.trim_start();
    let Some((issue, after_issue)) = parse_issue_paren(after_date) else {
        return Some(format!(
            "{path}:{lineno}: `ratchet:waive {rule} expires: {date}` lacks required `(#<issue>)` link"
        ));
    };
    let Some(reason) = after_issue.strip_prefix("--").map(str::trim) else {
        return Some(format!(
            "{path}:{lineno}: `ratchet:waive {rule} expires: {date} (#{issue})` lacks required `-- <reason>`"
        ));
    };
    if reason.is_empty() {
        return Some(format!(
            "{path}:{lineno}: `ratchet:waive {rule} expires: {date} (#{issue})` has empty reason after `--`"
        ));
    }
    if date < today {
        return Some(format!(
            "{path}:{lineno}: `ratchet:waive {rule} expires: {date} (#{issue})` expired before {today}"
        ));
    }
    if date.to_epoch_days() - today.to_epoch_days() > MAX_WAIVER_DAYS {
        return Some(format!(
            "{path}:{lineno}: `ratchet:waive {rule} expires: {date} (#{issue})` exceeds {MAX_WAIVER_DAYS}-day limit from {today}"
        ));
    }
    None
}

fn collect_waiver_candidate_paths(root: &Path, staged: bool) -> Vec<String> {
    if staged && root.join(".git").exists() {
        let out = git_raw(
            root,
            &[
                "grep",
                "-I",
                "-l",
                "-z",
                "-i",
                "--cached",
                "-e",
                WAIVE_PREFIX,
                "--",
                ".",
            ],
        )
        .unwrap_or_default();
        return split_nul(&out);
    }
    if root.join(".git").exists()
        && git_raw(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_some()
    {
        let out = git_raw(
            root,
            &[
                "grep",
                "-I",
                "-l",
                "-z",
                "-i",
                "--untracked",
                "-e",
                WAIVE_PREFIX,
                "--",
                ".",
            ],
        )
        .unwrap_or_default();
        return split_nul(&out);
    }
    if root.join(".git").exists() {
        tracked_paths(root)
    } else {
        crate::triggers::list_tracked_files(root)
    }
}

#[must_use]
pub fn check_waivers(root: &Path, staged: bool, today_opt: Option<SimpleDate>) -> Vec<String> {
    let today = today_opt.unwrap_or_else(SimpleDate::today_utc);
    let mut problems = Vec::new();
    for path in collect_waiver_candidate_paths(root, staged) {
        if SKIP_EXTS.iter().any(|ext| path.ends_with(ext)) {
            continue;
        }
        let text = if staged && root.join(".git").exists() {
            git_raw(root, &["show", &format!(":{path}")]).unwrap_or_default()
        } else {
            read_text_file(&root.join(&path)).unwrap_or_default()
        };
        for (idx, line) in text.lines().enumerate() {
            if let Some(msg) = validate_waiver_line(&path, idx + 1, line, today) {
                problems.push(msg);
            }
        }
    }
    problems
}

#[must_use]
pub fn run_waivers(root: &Path, options: &DiffGateOptions) -> GateOutcome {
    let problems = check_waivers(root, options.staged, options.today);
    GateOutcome::report("waivers", problems, None)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{SimpleDate, check_waivers, run_waivers, validate_waiver_line};
    use crate::gates::DiffGateOptions;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-waivers-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn validates_waiver_syntax_expiry_window_and_issue_link() {
        let today = SimpleDate::parse_iso("2027-01-01").unwrap_or_else(SimpleDate::today_utc);
        assert_eq!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive clippy::too_many_lines expires: 2027-01-20 (#42) -- temporary migration",
                today
            ),
            None
        );
        assert_eq!(validate_waiver_line("a.rs", 1, "plain line", today), None);
        assert!(validate_waiver_line("a.rs", 1, "// ratchet:waive", today).is_some());
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive expires: 2027-01-10 (#1) -- x",
                today
            )
            .is_some()
        );
        assert!(validate_waiver_line("a.rs", 1, "// ratchet:waive lint no-date", today).is_some());
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive lint expires: bad-date (#1) -- x",
                today
            )
            .is_some()
        );
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive lint expires: 2027-01-10 -- x",
                today
            )
            .is_some()
        );
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive lint expires: 2027-01-10 (#abc) -- x",
                today
            )
            .is_some()
        );
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive lint expires: 2027-01-10 (#1) no-dash",
                today
            )
            .is_some()
        );
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive lint expires: 2027-01-10 (#1) --   ",
                today
            )
            .is_some()
        );
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive lint expires: 2026-12-31 (#1) -- expired",
                today
            )
            .is_some_and(|m| m.contains("expired"))
        );
        assert!(
            validate_waiver_line(
                "a.rs",
                1,
                "// ratchet:waive lint expires: 2027-02-15 (#1) -- too far",
                today
            )
            .is_some_and(|m| m.contains("30-day limit"))
        );
    }

    #[test]
    fn scans_non_git_unborn_staged_and_committed_repos() {
        let today = SimpleDate::parse_iso("2027-01-01").unwrap_or_else(SimpleDate::today_utc);
        let dir = temp_dir("scan");
        let _ = fs::write(
            dir.join("ok.rs"),
            "// ratchet:waive lint expires: 2027-01-15 (#7) -- safe\n",
        );
        let _ = fs::write(dir.join("img.png"), "ratchet:waive bad\n");
        let opts = DiffGateOptions {
            base: None,
            staged: false,
            today: Some(today),
        };
        assert!(run_waivers(&dir, &opts).passed);

        let _ = fs::write(
            dir.join("bad.rs"),
            "// ratchet:waive lint expires: 2026-12-01 (#7) -- old\n",
        );
        let outcome = run_waivers(&dir, &opts);
        assert!(!outcome.passed);
        assert_eq!(outcome.lines.len(), 1);

        let git_ok = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q", "-b", "main"])
            .status()
            .is_ok_and(|s| s.success());
        assert!(git_ok);
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["add", "."])
            .status();
        assert_eq!(check_waivers(&dir, false, Some(today)).len(), 1);
        assert_eq!(check_waivers(&dir, true, Some(today)).len(), 1);

        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args([
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "-m",
                "init",
            ])
            .status();
        assert_eq!(check_waivers(&dir, false, Some(today)).len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
