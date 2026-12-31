use std::io::Write;
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::conformance::{check_incidents, run_conformance};
use ratchet_core::owed::read_ledger;
use ratchet_core::triggers::{
    format_owed_reviews_json, judge_triggers, scan_owed_reviews, scan_repo_triggers,
};
use ratchet_core::upgrade::{UpgradeOptions, run_upgrade};

fn write_out(stdout: &mut dyn Write, text: &str, trailing_newline: bool) -> ExitCode {
    let ok = if trailing_newline {
        writeln!(stdout, "{text}").is_ok()
    } else {
        write!(stdout, "{text}").is_ok()
    };
    if ok { ExitCode::Ok } else { ExitCode::Error }
}

fn next_flag_value<'a>(
    args: &[&'a str],
    idx: usize,
    cmd: &str,
    flag: &str,
    stderr: &mut dyn Write,
) -> Option<&'a str> {
    let val = args.get(idx + 1).copied();
    if val.is_none() {
        let _ = writeln!(stderr, "ratchet {cmd}: {flag} requires a value");
    }
    val
}

pub fn run_triggers_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut json_mode = false;
    let mut reviews_mode = false;
    let mut count_mode = false;
    let mut base: Option<String> = None;
    let mut root = cwd.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--reviews" => {
                reviews_mode = true;
                i += 1;
            }
            "--count" => {
                count_mode = true;
                i += 1;
            }
            "--base" => {
                let Some(val) = next_flag_value(args, i, "triggers", "--base", stderr) else {
                    return ExitCode::Usage;
                };
                base = Some(val.to_owned());
                i += 2;
            }
            "--root" => {
                let Some(val) = next_flag_value(args, i, "triggers", "--root", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet triggers: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    if reviews_mode {
        let owed = scan_owed_reviews(&root);
        return write_out(stdout, &format_owed_reviews_json(&owed), true);
    }
    if count_mode {
        let report = scan_repo_triggers(&root);
        return write_out(stdout, &report.format_count_text(), false);
    }
    if json_mode {
        let report = scan_repo_triggers(&root);
        return write_out(stdout, &report.to_json(), true);
    }
    let outcome = judge_triggers(&root, base.as_deref());
    let written = write_out(stdout, &outcome.format_text(), false);
    if written != ExitCode::Ok {
        return written;
    }
    if outcome.passed {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

pub fn run_owed_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut fill_first = false;
    let mut comments_mode = false;
    let mut json_mode = false;
    let mut root = cwd.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--fill-first" => {
                fill_first = true;
                i += 1;
            }
            "--comments" => {
                comments_mode = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--root" => {
                let Some(val) = next_flag_value(args, i, "owed", "--root", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet owed: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let ledger = read_ledger(&root);
    if comments_mode {
        if json_mode {
            let filtered = ratchet_core::owed::Ledger {
                entries: ledger.comments_ordered(),
                problems: ledger.problems.clone(),
            };
            return write_out(stdout, &filtered.to_json(false, &[]), true);
        }
        return write_out(stdout, &ledger.format_comments(), false);
    }
    let waiting = if ledger.entries.is_empty() {
        Vec::new()
    } else {
        run_conformance(&root).waiting
    };
    if json_mode {
        return write_out(stdout, &ledger.to_json(fill_first, &waiting), true);
    }
    if fill_first {
        return write_out(stdout, &ledger.format_fill_first(), false);
    }
    if let Some(summary) = ledger.summary(&waiting) {
        return write_out(stdout, &summary, true);
    }
    ExitCode::Ok
}

pub fn run_conformance_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut incidents_mode = false;
    let mut json_mode = false;
    let mut root = cwd.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--incidents" => {
                incidents_mode = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--root" => {
                let Some(val) = next_flag_value(args, i, "conformance", "--root", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet conformance: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    if incidents_mode {
        let report = check_incidents(&root);
        let code = if json_mode {
            write_out(stdout, &report.to_json(), true)
        } else {
            write_out(stdout, &report.format_text(), false)
        };
        if code != ExitCode::Ok {
            return code;
        }
        return if report.is_green() {
            ExitCode::Ok
        } else {
            ExitCode::Error
        };
    }
    let report = run_conformance(&root);
    let code = if json_mode {
        write_out(stdout, &report.to_json(), true)
    } else {
        write_out(stdout, &report.format_text(), false)
    };
    if code != ExitCode::Ok {
        return code;
    }
    if report.is_green() {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

pub fn run_upgrade_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut options = UpgradeOptions::default();
    let mut json_mode = false;
    let mut root = cwd.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--apply" => {
                options.apply = true;
                i += 1;
            }
            "--record-owed" => {
                options.record_owed = true;
                i += 1;
            }
            "--version" => {
                let Some(val) = next_flag_value(args, i, "upgrade", "--version", stderr) else {
                    return ExitCode::Usage;
                };
                options.version = Some(val.to_owned());
                i += 2;
            }
            "--ref" => {
                let Some(val) = next_flag_value(args, i, "upgrade", "--ref", stderr) else {
                    return ExitCode::Usage;
                };
                options.git_ref = Some(val.to_owned());
                i += 2;
            }
            "--root" => {
                let Some(val) = next_flag_value(args, i, "upgrade", "--root", stderr) else {
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet upgrade: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match run_upgrade(&root, &options) {
        Err(err) => {
            let _ = writeln!(stderr, "ratchet upgrade: {err}");
            ExitCode::Error
        }
        Ok(report) => {
            let code = if json_mode {
                write_out(stdout, &report.to_json(), true)
            } else {
                write_out(stdout, &report.format_text(), false)
            };
            if code != ExitCode::Ok {
                return code;
            }
            if report.red_remaining.is_empty() {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use ratchet_core::ExitCode;
    use ratchet_core::json::parse_json;
    use ratchet_core::owed::{OwedEntry, write_ledger};

    use super::{
        run_conformance_command, run_owed_command, run_triggers_command, run_upgrade_command,
    };

    struct FailWriter;
    impl Write for FailWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("broken pipe"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-cli-conf-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn cli_triggers_and_owed_commands_work() {
        let dir = temp_dir("trig-owed");
        let dir_str = dir.to_string_lossy().into_owned();
        let _ = fs::write(dir.join("AGENTS.md"), "load `ratchet:method`\n");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"demo\"\nratchet_version = \"0.28.0\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
        );

        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run_triggers_command(&["--count", "--root", &dir_str], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        out.clear();
        assert_eq!(
            run_triggers_command(&["--json"], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        assert!(parse_json(&String::from_utf8_lossy(&out)).is_ok());
        out.clear();
        assert_eq!(
            run_triggers_command(
                &["--reviews", "--base", "main", "--root", &dir_str],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert_eq!(String::from_utf8_lossy(&out).trim(), "[]");
        assert_eq!(
            run_triggers_command(&["--base"], &dir, &mut out, &mut err),
            ExitCode::Usage
        );

        out.clear();
        assert_eq!(
            run_owed_command(&["--root", &dir_str], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        assert!(
            write_ledger(
                &dir,
                &[
                    OwedEntry::new("signs", "docs/process/binding.md", "p", "0.29.0"),
                    OwedEntry::new("comments", "src/a.rs", "prose", "0.29.0"),
                ]
            )
            .is_ok()
        );
        out.clear();
        assert_eq!(
            run_owed_command(
                &["--comments", "--root", &dir_str],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert_eq!(String::from_utf8_lossy(&out), "src/a.rs\tprose\n");
        out.clear();
        assert_eq!(
            run_owed_command(
                &["--comments", "--json", "--root", &dir_str],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert!(parse_json(&String::from_utf8_lossy(&out)).is_ok());
        out.clear();
        assert_eq!(
            run_owed_command(&["--fill-first"], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        assert!(String::from_utf8_lossy(&out).contains("tier0\tsigns"));
        out.clear();
        assert_eq!(
            run_owed_command(&["--json"], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        assert!(parse_json(&String::from_utf8_lossy(&out)).is_ok());
        out.clear();
        assert_eq!(
            run_owed_command(&[], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        assert!(String::from_utf8_lossy(&out).contains("2 things this project owes"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_conformance_upgrade_and_dispatch_work() {
        let dir = temp_dir("conf-upg");
        let dir_str = dir.to_string_lossy().into_owned();
        let _ = fs::write(dir.join("AGENTS.md"), "load `ratchet:method`\n");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"demo\"\nratchet_version = \"0.28.0\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
        );
        let mut out = Vec::new();
        let mut err = Vec::new();

        // Dispatch through crate::run_in_dir to verify top-level CLI routing
        let exec = ratchet_core::runner::SystemExecutor;
        for cmd in ["triggers", "owed", "conformance", "upgrade"] {
            out.clear();
            let mut empty_in: &[u8] = &[];
            let code = crate::run_in_dir(
                &[String::from(cmd), String::from("--json")],
                &dir,
                &exec,
                &mut empty_in,
                &mut out,
                &mut err,
            );
            assert_eq!(code, ExitCode::Ok, "dispatch failed for {cmd}");
        }

        out.clear();
        assert_eq!(
            run_conformance_command(&["--root", &dir_str], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        out.clear();
        assert_eq!(
            run_conformance_command(&["--incidents"], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        out.clear();
        assert_eq!(
            run_conformance_command(&["--incidents", "--json"], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        assert!(parse_json(&String::from_utf8_lossy(&out)).is_ok());

        let _ = fs::create_dir_all(dir.join("docs/incidents"));
        let _ = fs::write(dir.join("docs/incidents/0001-bad.md"), "# No bite\n");
        assert_eq!(
            run_conformance_command(&["--incidents"], &dir, &mut out, &mut err),
            ExitCode::Error
        );
        assert_eq!(
            run_conformance_command(&[], &dir, &mut out, &mut err),
            ExitCode::Error
        );

        let sha = "3333333333333333333333333333333333333333";
        assert_eq!(
            run_upgrade_command(
                &["--version", "0.29.0", "--ref", sha, "--root", &dir_str],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Error
        );
        let _ = fs::remove_dir_all(dir.join("docs/incidents"));
        out.clear();
        assert_eq!(
            run_upgrade_command(
                &[
                    "--apply",
                    "--record-owed",
                    "--version",
                    "0.29.0",
                    "--ref",
                    sha,
                    "--json"
                ],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert!(parse_json(&String::from_utf8_lossy(&out)).is_ok());
        assert_eq!(
            run_upgrade_command(&["--ref", "bad"], &dir, &mut out, &mut err),
            ExitCode::Error
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_usage_and_write_error_paths() {
        let dir = temp_dir("usage");
        let _ = fs::write(dir.join("AGENTS.md"), "load `ratchet:method`\n");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"demo\"\nratchet_version = \"0.29.0\"\nschema_version = 1\napplication_types = [\"cli\"]\nlifecycle = \"draft\"\nmerge = \"agent\"\ndefault_branch = \"main\"\n",
        );
        let mut out = Vec::new();
        let mut err = Vec::new();

        for bad in [&["--root"][..], &["--bogus"][..]] {
            assert_eq!(
                run_triggers_command(bad, &dir, &mut out, &mut err),
                ExitCode::Usage
            );
            assert_eq!(
                run_owed_command(bad, &dir, &mut out, &mut err),
                ExitCode::Usage
            );
            assert_eq!(
                run_conformance_command(bad, &dir, &mut out, &mut err),
                ExitCode::Usage
            );
            assert_eq!(
                run_upgrade_command(bad, &dir, &mut out, &mut err),
                ExitCode::Usage
            );
        }
        for bad_u in [&["--version"][..], &["--ref"][..]] {
            assert_eq!(
                run_upgrade_command(bad_u, &dir, &mut out, &mut err),
                ExitCode::Usage
            );
        }

        let mut fail = FailWriter;
        assert!(fail.flush().is_ok());
        assert_eq!(
            run_triggers_command(&[], &dir, &mut fail, &mut err),
            ExitCode::Error
        );
        assert_eq!(
            run_triggers_command(
                &["--count", "--root", &dir.to_string_lossy()],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| wire compat | later: code:entry-point | 1 | `none` | `just wire` |\n\n",
                "## Triggers\n\n",
                "| Kind | Paths | Pattern |\n",
                "| --- | --- | --- |\n",
                "| entry-point | `routes/**` | |\n",
            ),
        );
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output();
            assert!(out.is_ok_and(|o| o.status.success()), "git {args:?}");
        };
        let _ = fs::create_dir_all(dir.join("routes"));
        let _ = fs::write(
            dir.join("routes/first.py"),
            "def first():\n    return 200\n",
        );
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "init"]);
        run_git(&["checkout", "-q", "-b", "feat/t"]);
        assert_eq!(
            run_triggers_command(
                &["--base", "main", "--root", &dir.to_string_lossy()],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        let _ = fs::write(
            dir.join("routes/second.py"),
            "def second():\n    return 200\n",
        );
        run_git(&["add", "routes/second.py"]);
        assert_eq!(
            run_triggers_command(&["--base"], &dir, &mut out, &mut err),
            ExitCode::Usage
        );
        out.clear();
        assert_eq!(
            run_triggers_command(
                &["--base", "main", "--root", &dir.to_string_lossy()],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Error
        );
        assert_eq!(
            run_conformance_command(&[], &dir, &mut fail, &mut err),
            ExitCode::Error
        );
        assert_eq!(
            run_conformance_command(&["--incidents"], &dir, &mut fail, &mut err),
            ExitCode::Error
        );
        assert_eq!(
            run_upgrade_command(&[], &dir, &mut fail, &mut err),
            ExitCode::Error
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
