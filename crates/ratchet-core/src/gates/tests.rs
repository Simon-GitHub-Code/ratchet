use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::common::{
    GateOutcome, SimpleDate, default_branches, format_json_pretty, glob_match, read_text_file,
};
use super::{
    BUILTIN_GATES, ChangeSizeOptions, CommentsRecordsOptions, CommitsOptions, DiffGateOptions,
    FlagsOptions, GuardDiffOptions, LoweredOptions, SetCeilingsOptions, SettingsMode, SnapshotMode,
    SnapshotsOptions, comments_listed_files, extract_subject, run_change_size, run_change_size_set,
    run_comments, run_comments_files, run_comments_records, run_commits, run_flags, run_guard_diff,
    run_hooks_install, run_hooks_installed, run_markers, run_pins, run_prose, run_ratchet_lowered,
    run_settings, run_snapshots, run_suppressions, subject_faults,
};
use crate::JsonValue;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_repo(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("ratchet-gates-{label}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    dir
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output();
    assert!(
        out.as_ref().is_ok_and(|o| o.status.success()),
        "git {args:?} failed: {:?}",
        out.map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
    );
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    let _ = fs::write(dir.join("README.md"), "# Demo\n");
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-q", "-m", "chore(init): initial commit"]);
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let dest = root.join(rel);
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(dest, body);
}

fn commit_all(dir: &Path, msg: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
}

#[test]
fn common_helpers_cover_dates_globs_json_and_branches() {
    assert_eq!(BUILTIN_GATES.len(), 16);
    let d = SimpleDate::parse_iso("2024-02-29");
    assert_eq!(
        d,
        Some(SimpleDate {
            year: 2024,
            month: 2,
            day: 29
        })
    );
    assert_eq!(d.map(|x| x.to_string()).as_deref(), Some("2024-02-29"));
    assert_eq!(SimpleDate::parse_iso("2023-02-29"), None);
    assert_eq!(SimpleDate::parse_iso("2024-13-01"), None);
    assert_eq!(SimpleDate::parse_iso("2024-00-01"), None);
    assert_eq!(SimpleDate::parse_iso("2024-04-31"), None);
    assert_eq!(SimpleDate::parse_iso("2024-01-32"), None);
    assert_eq!(SimpleDate::parse_iso("2024/01/01"), None);
    assert_eq!(SimpleDate::parse_iso("abcd-01-01"), None);
    assert_eq!(SimpleDate::parse_iso("2024-01-0"), None);
    assert_eq!(
        SimpleDate::from_epoch_days(0),
        SimpleDate {
            year: 1970,
            month: 1,
            day: 1
        }
    );
    assert_eq!(
        SimpleDate::from_epoch_days(19782),
        SimpleDate {
            year: 2024,
            month: 2,
            day: 29
        }
    );
    assert!(SimpleDate::today_utc().year >= 2024);

    assert!(glob_match("", ""));
    assert!(!glob_match("a", ""));
    assert!(glob_match("a/b/c.rs", "**/*.rs"));
    assert!(glob_match("a/b/c.rs", "a/**"));
    assert!(!glob_match("a/b", "a/b/c"));
    assert!(glob_match("f1.txt", "f?.txt"));
    assert!(glob_match("f3.txt", "f[0-9].txt"));
    assert!(!glob_match("fa.txt", "f[0-9].txt"));
    assert!(glob_match("fa.txt", "f[!0-9].txt"));
    assert!(glob_match("ab1c", "*[0-9]c"));
    assert!(!glob_match("abxc", "*[0-9]c"));
    assert!(glob_match("abc", "a*c"));
    assert!(!glob_match("abd", "a*c"));
    assert!(glob_match("x", "x*"));
    assert!(glob_match("a[b", "a[b"));
    assert!(glob_match("a1", "a[12]"));
    assert!(!glob_match("a3", "a[12]"));

    let val = JsonValue::Object(vec![
        (String::from("null"), JsonValue::Null),
        (String::from("b_true"), JsonValue::Bool(true)),
        (String::from("b_false"), JsonValue::Bool(false)),
        (String::from("u"), JsonValue::U64(7)),
        (String::from("i"), JsonValue::I64(-3)),
        (String::from("f"), JsonValue::Float(String::from("1.5"))),
        (String::from("s"), JsonValue::Str(String::from("hi"))),
        (String::from("empty_arr"), JsonValue::Array(Vec::new())),
        (String::from("empty_obj"), JsonValue::Object(Vec::new())),
        (
            String::from("arr"),
            JsonValue::Array(vec![JsonValue::U64(1), JsonValue::U64(2)]),
        ),
    ]);
    let pretty = format_json_pretty(&val, 0);
    assert!(pretty.contains("\"empty_arr\": []"));
    assert!(pretty.contains("\"empty_obj\": {}"));
    assert!(pretty.contains("\"b_false\": false"));

    let outcome = GateOutcome::report("demo", vec![String::from("bad")], Some("abcdef1234567890"));
    assert!(!outcome.passed);
    assert!(
        outcome
            .format_text()
            .contains("demo: red against abcdef123456")
    );
    assert!(outcome.to_json().contains("\"gate\":\"demo\""));

    let dir = temp_repo("common-branches");
    init_repo(&dir);
    write_file(
        &dir,
        "docs/process/binding.md",
        "# Binding\n- Default branch: `trunk`\n",
    );
    write_file(
        &dir,
        "ratchet.toml",
        "[project]\ndefault_branch = \"release\"\n",
    );
    let _ = fs::write(dir.join("bin.dat"), [0_u8, 1, 2, 3]);
    assert_eq!(read_text_file(&dir.join("bin.dat")), None);
    let branches = default_branches(&dir);
    assert!(branches.contains(&String::from("trunk")));
    assert!(branches.contains(&String::from("release")));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn commits_gate_validates_messages_ranges_and_merge_head() {
    let empty: Vec<String> = Vec::new();
    assert_eq!(subject_faults("feat(core): add native gate"), empty);
    assert_eq!(subject_faults("fix!: break cleanly (#42)"), empty);
    assert_eq!(
        subject_faults(&format!("feat(x): {} (#9999)", "a".repeat(60))),
        empty
    );
    assert_ne!(subject_faults("bad message"), empty);
    assert_ne!(subject_faults("feat(Bad): uppercase scope"), empty);
    assert_ne!(subject_faults("feat(): empty scope"), empty);
    assert_ne!(subject_faults("feat(a: unclosed scope"), empty);
    assert_ne!(subject_faults("feat:  leading space"), empty);
    assert_ne!(subject_faults("feat: trailing period."), empty);
    assert_ne!(
        subject_faults(&format!("feat(core): {}", "x".repeat(70))),
        empty
    );
    assert_ne!(
        subject_faults(&format!("feat(core): {} (#12)", "x".repeat(70))),
        empty
    );
    assert_eq!(
        extract_subject("# comment\n\nfeat(a): ok  \nbody\n"),
        Some(String::from("feat(a): ok"))
    );
    assert_eq!(extract_subject("# only comments\n\n"), None);

    let dir = temp_repo("commits");
    init_repo(&dir);
    let single = run_commits(&dir, &CommitsOptions::default());
    assert!(single.passed);

    let msg_ok = dir.join("ok.msg");
    let _ = fs::write(&msg_ok, "# comment\nfeat(cli): add gate command\n");
    assert!(
        run_commits(
            &dir,
            &CommitsOptions {
                base: None,
                message_file: Some(msg_ok),
            }
        )
        .passed
    );

    let msg_bad = dir.join("bad.msg");
    let _ = fs::write(&msg_bad, "WIP stuff.\n");
    let bad_res = run_commits(
        &dir,
        &CommitsOptions {
            base: None,
            message_file: Some(msg_bad.clone()),
        },
    );
    assert!(!bad_res.passed);
    assert_eq!(bad_res.lines.len(), 2);

    let missing_res = run_commits(
        &dir,
        &CommitsOptions {
            base: None,
            message_file: Some(dir.join("missing.msg")),
        },
    );
    assert!(!missing_res.passed);

    let head_oid = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_or_else(
            |_| String::new(),
            |o| String::from_utf8_lossy(&o.stdout).into_owned(),
        );
    let _ = fs::write(dir.join(".git/MERGE_HEAD"), head_oid);
    assert!(
        run_commits(
            &dir,
            &CommitsOptions {
                base: None,
                message_file: Some(msg_bad),
            }
        )
        .passed
    );
    let _ = fs::remove_file(dir.join(".git/MERGE_HEAD"));

    git(&dir, &["checkout", "-q", "-b", "feat/demo"]);
    write_file(&dir, "a.txt", "1\n");
    commit_all(&dir, "feat(demo): valid branch commit");
    assert!(run_commits(&dir, &CommitsOptions::default()).passed);

    write_file(&dir, "b.txt", "2\n");
    commit_all(&dir, "not conventional.");
    let range_bad = run_commits(&dir, &CommitsOptions::default());
    assert!(!range_bad.passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flags_gate_checks_shape_born_on_expired_unused_and_listings() {
    let dir = temp_repo("flags");
    init_repo(&dir);
    assert!(!run_flags(&dir, &FlagsOptions::default()).passed);

    write_file(&dir, "flags.toml", "not = [valid\n");
    assert!(!run_flags(&dir, &FlagsOptions::default()).passed);

    write_file(&dir, "flags.toml", "flag = 42\n");
    assert!(!run_flags(&dir, &FlagsOptions::default()).passed);

    write_file(
        &dir,
        "flags.toml",
        r#"
[[flag]]
key = "alpha_mode"
owner = "simon"
default = false
reason = "Roll out alpha mode safely behind a flag"
remove-by = 2026-06-01 # inline note

[[flag]]
key = "keep-a.b"
owner = "simon"
default = false
reason = """
Permanent operational kill switch for service
"""
permanent = true
"#,
    );
    write_file(
        &dir,
        "src/app.rs",
        "let _ = \"alpha_mode\"; let _ = \"keep-a.b\";\n",
    );
    commit_all(&dir, "chore(flags): add initial flags");
    git(&dir, &["checkout", "-q", "-b", "feat/flags"]);

    assert!(
        run_flags(
            &dir,
            &FlagsOptions {
                used_in: vec![String::from("src")],
                ..FlagsOptions::default()
            }
        )
        .passed
    );

    let temp_list = run_flags(
        &dir,
        &FlagsOptions {
            temporary: true,
            ..FlagsOptions::default()
        },
    );
    assert!(temp_list.passed);
    assert_eq!(temp_list.lines, vec![String::from("alpha_mode")]);

    let not_expired = run_flags(
        &dir,
        &FlagsOptions {
            expired: true,
            today: SimpleDate::parse_iso("2026-06-01"),
            ..FlagsOptions::default()
        },
    );
    assert!(not_expired.passed);

    let expired = run_flags(
        &dir,
        &FlagsOptions {
            expired: true,
            today: SimpleDate::parse_iso("2026-06-02"),
            ..FlagsOptions::default()
        },
    );
    assert!(!expired.passed);
    assert!(expired.format_text().contains("flags-expired: red"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flags_gate_detects_born_on_unused_and_changed() {
    let dir = temp_repo("flags-born-on");
    init_repo(&dir);
    write_file(
        &dir,
        "flags.toml",
        "[[flag]]\nkey = \"alpha_mode\"\nowner = \"simon\"\ndefault = false\nreason = \"Roll out alpha mode safely behind a flag\"\nremove-by = 2026-06-01\n",
    );
    write_file(&dir, "src/app.rs", "let _ = \"alpha_mode\";\n");
    commit_all(&dir, "chore(flags): seed flag");
    git(&dir, &["checkout", "-q", "-b", "feat/flags2"]);

    write_file(
        &dir,
        "flags.toml",
        r#"
[[flag]]
key = "alpha_mode"
owner = "simon"
default = true
reason = "Roll out alpha mode safely behind a flag"
remove-by = 2026-06-01

[[flag]]
key = "new_born_on"
owner = "simon"
default = true
reason = "Brand new flag wrongly born enabled by default"
remove-by = 2027-01-01
"#,
    );
    let changed_list = run_flags(
        &dir,
        &FlagsOptions {
            changed: true,
            ..FlagsOptions::default()
        },
    );
    assert!(changed_list.passed);
    assert_eq!(
        changed_list.lines,
        vec![String::from("alpha_mode"), String::from("new_born_on")]
    );

    let born_on_res = run_flags(
        &dir,
        &FlagsOptions {
            used_in: vec![String::from("src")],
            ..FlagsOptions::default()
        },
    );
    assert!(!born_on_res.passed);
    assert!(
        born_on_res
            .format_text()
            .contains("a new flag defaults to false")
    );
    assert!(
        born_on_res
            .format_text()
            .contains("no file under src names it")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flags_gate_rejects_bad_shapes_and_duplicates() {
    let dir = temp_repo("flags-shapes");
    init_repo(&dir);
    write_file(
        &dir,
        "flags.toml",
        r#"
[[flag]]
key = "Bad--Key"
owner = "  "
default = "yes"
reason = "too short"
remove-by = 2026-06-01
permanent = true

[[flag]]
key = "dup_key"
owner = "a"
default = false
reason = "Valid long enough reason here for testing"
permanent = true

[[flag]]
key = "dup_key"
owner = "a"
default = false
reason = '''
Single quote multiline reason long enough
'''
permanent = true

[[flag]]
owner = "a"
default = false
reason = "Missing key with neither remove-by nor permanent"
"#,
    );
    let shape_bad = run_flags(&dir, &FlagsOptions::default());
    assert!(!shape_bad.passed);
    let text = shape_bad.format_text();
    assert!(text.contains("key is missing"));
    assert!(text.contains("owner is missing"));
    assert!(text.contains("default is missing"));
    assert!(text.contains("reason is missing"));
    assert!(text.contains("needs exactly one"));
    assert!(text.contains("declared 2 times"));
    assert!(text.contains("<no key>"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pins_gate_checks_workflows_and_container_images() {
    let dir = temp_repo("pins");
    init_repo(&dir);
    let sha = "a".repeat(40);
    write_file(
        &dir,
        ".github/workflows/ci.yml",
        &format!(
            "permissions:\n  contents: read\njobs:\n  test:\n    container:\n      image: alpine@sha256:deadbeef\n    steps:\n      - uses: ./local/action\n      - uses: actions/checkout@{sha} # v5\n      - uses: docker://alpine@sha256:1234abcd\n"
        ),
    );
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| `Dockerfile` | `^FROM\\s+(?:--\\S+\\s+)*(\\S+)(?:\\s+AS\\s+(\\S+))?` |\n| `compose.yml` | `image:\\s*(\\S+)` |\n| `custom.cfg` | `base_image=(\\S+)` |\n| `none: no helm charts in repo` | — |\n",
    );
    write_file(
        &dir,
        "Dockerfile",
        "FROM --platform=linux/amd64 rust@sha256:abcd1234 AS builder\nFROM builder\nFROM $BASE_IMG\nFROM scratch\n",
    );
    write_file(
        &dir,
        "compose.yml",
        "services:\n  db:\n    image: postgres@sha256:01234567\n",
    );
    write_file(&dir, "custom.cfg", "base_image=ubuntu@sha256:abcdef01\n");
    commit_all(&dir, "chore(ci): add pinned workflow and images");
    assert!(run_pins(&dir).passed);

    write_file(
        &dir,
        ".github/workflows/bad.yaml",
        &format!(
            "jobs:\n  test:\n    container:\n      image: alpine:latest\n    steps:\n      - uses: actions/checkout@v5\n      - uses: actions/setup-node@{sha}\n      - uses: docker://alpine:3.19\n"
        ),
    );
    write_file(&dir, "Dockerfile", "FROM rust:1.85\n");
    write_file(
        &dir,
        "compose.yml",
        "services:\n  db:\n    image: postgres:16\n",
    );
    write_file(&dir, "custom.cfg", "base_image=ubuntu:24.04\n");
    let bad = run_pins(&dir);
    assert!(!bad.passed);
    let out = bad.format_text();
    assert!(out.contains("no top-level permissions block"));
    assert!(out.contains("not pinned to a commit"));
    assert!(out.contains("lacks a version comment"));
    assert!(out.contains("docker://alpine:3.19 is not pinned by digest"));
    assert!(out.contains("alpine:latest is not pinned by digest"));
    assert!(out.contains("rust:1.85 is not pinned by digest"));
    assert!(out.contains("postgres:16 is not pinned by digest"));
    assert!(out.contains("ubuntu:24.04 is not pinned by digest"));

    write_file(
        &dir,
        "docs/process/binding.md",
        "## Container images\n\n| Files | Reference |\n| --- | --- |\n| `<placeholder>` | `<regex>` |\n",
    );
    let _ = run_pins(&dir);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn markers_and_suppressions_gates_detect_rises_staged_and_never_rules() {
    let dir = temp_repo("markers-supp");
    init_repo(&dir);
    assert!(run_markers(&dir, &DiffGateOptions::default()).passed);
    assert!(
        run_markers(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );
    assert!(run_suppressions(&dir, &DiffGateOptions::default()).passed);
    assert!(
        run_suppressions(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );

    write_file(&dir, "src/lib.rs", "pub fn ok() { let myTODOitem = 1; }\n");
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| rust-allow | `#\\[allow\\(` | rises |\n| py-noqa | `# noqa` | rises |\n",
    );
    write_file(&dir, "scripts/plain.py", "y = 0\nx = 1 # noqa\n");
    commit_all(&dir, "feat(core): add clean lib");
    git(&dir, &["checkout", "-q", "-b", "feat/work"]);

    assert!(run_markers(&dir, &DiffGateOptions::default()).passed);
    assert!(run_suppressions(&dir, &DiffGateOptions::default()).passed);

    write_file(
        &dir,
        "src/lib.rs",
        "#[allow(dead_code)]\npub fn ok() { let myTODOitem = 1; /* TODO: fix NOTE */ }\n",
    );
    let m_bad = run_markers(&dir, &DiffGateOptions::default());
    assert!(!m_bad.passed);
    assert!(m_bad.format_text().contains("TODO: rose from 0 to 1"));
    assert!(!m_bad.format_text().contains("NOTE:"));

    let s_bad = run_suppressions(&dir, &DiffGateOptions::default());
    assert!(!s_bad.passed);
    assert!(s_bad.format_text().contains("rust-allow: rose from 0 to 1"));

    assert!(
        run_markers(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );
    assert!(
        run_suppressions(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );

    git(&dir, &["add", "src/lib.rs"]);
    assert!(
        !run_markers(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );
    assert!(
        !run_suppressions(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );

    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\n- Exclude: `tests/**`\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| `skip-test` | `SKIP_ME` | `never` |\n| `allow-lint` | `#\\[allow\\(` | `rises` |\n| `kept-ok` | `KEPT_OK` | `kept` |\n",
    );
    git(&dir, &["add", "docs/process/binding.md"]);
    git(
        &dir,
        &["commit", "-q", "-m", "chore: bind never and exclude"],
    );
    write_file(&dir, "tests/ignored.rs", "SKIP_ME\n");
    write_file(&dir, "src/bad.rs", "SKIP_ME\n");
    let custom_bad = run_suppressions(
        &dir,
        &DiffGateOptions {
            base: Some(String::from("HEAD")),
            staged: false,
            today: None,
        },
    );
    assert!(!custom_bad.passed);
    assert!(custom_bad.format_text().contains("skip-test at src/bad.rs"));
    assert!(!custom_bad.format_text().contains("tests/ignored.rs"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn suppressions_allows_unchanged_counts_and_skips_untracked_binding() {
    let dir = temp_repo("supp-unchanged-untracked-binding");
    init_repo(&dir);
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| rust-allow | `#\\[allow\\(` | rises |\n| py-noqa | `# noqa` | rises |\n",
    );
    write_file(&dir, "scripts/plain.py", "y = 0\nx = 1 # noqa\n");
    write_file(
        &dir,
        "src/existing.rs",
        "#[allow(dead_code)]\npub fn existing() {}\n",
    );
    commit_all(&dir, "feat(core): add binding and existing suppression");
    git(&dir, &["checkout", "-q", "-b", "feat/unchanged"]);

    write_file(
        &dir,
        "src/existing.rs",
        "#[allow(dead_code)]\npub fn existing() { let _ = 1; }\n",
    );
    git(&dir, &["rm", "-q", "--cached", "docs/process/binding.md"]);
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n#[allow(dead_code)]\n",
    );
    assert!(run_suppressions(&dir, &DiffGateOptions::default()).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prose_and_comments_gates_cover_pass_fail_exemptions_and_renames() {
    let dir = temp_repo("prose-comments");
    init_repo(&dir);
    assert!(!run_prose(&dir, None).passed);

    write_file(&dir, "GLOSSARY.md", "# Glossary\n");
    assert!(run_prose(&dir, None).passed);

    write_file(
        &dir,
        "GLOSSARY.md",
        "# Glossary\n\n**Gate**:\n_Avoid_: `check-thing`, legacy-word, <placeholder>\n",
    );
    write_file(&dir, "docs/old.md", "Existing legacy-word stays allowed.\n");
    commit_all(&dir, "docs(glossary): add glossary");
    git(&dir, &["checkout", "-q", "-b", "feat/prose"]);

    write_file(
        &dir,
        "docs/guide.md",
        "# Guide\n\n```\nlegacy-word inside backtick fence\n```\n\n~~~\nlegacy-word inside tilde fence\n~~~\n\nInline `legacy-word` is fine.\nAllow line legacy-word <!-- glossary: allow -->\nClean prose here.\n",
    );
    write_file(
        &dir,
        "src/clean.py",
        "#!/usr/bin/env python3\nx = 'legacy-word'\n# noqa: E501\n# pragma: no cover\n# type: ignore\n# glossary: allow legacy-word\n",
    );
    write_file(
        &dir,
        "src/clean.rs",
        "#[allow(unused)]\npub fn f() -> &'static str {\n    // eslint-disable\n    \"https://example.com/#not-comment\"\n}\n",
    );
    let sha = "b".repeat(40);
    write_file(
        &dir,
        ".github/workflows/ci.yml",
        &format!("permissions:\n  contents: read\nsteps:\n  - uses: actions/checkout@{sha} # v5\n"),
    );
    git(&dir, &["mv", "docs/old.md", "docs/renamed.md"]);
    assert!(run_prose(&dir, None).passed);
    assert!(run_comments(&dir, &DiffGateOptions::default()).passed);

    write_file(&dir, "docs/bad.md", "Do not use Legacy-Word in docs.\n");
    write_file(
        &dir,
        "src/bad.py",
        "x = 1 # this is a check-thing comment\n",
    );
    write_file(&dir, "src/bad.rs", "fn a() {} // prose comment in rust\n");
    let prose_bad = run_prose(&dir, None);
    assert!(!prose_bad.passed);
    assert!(prose_bad.format_text().contains("docs/bad.md:1"));
    assert!(prose_bad.format_text().contains("src/bad.py:1"));

    let comments_bad = run_comments(&dir, &DiffGateOptions::default());
    assert!(!comments_bad.passed);
    assert!(comments_bad.format_text().contains("src/bad.py:1"));
    assert!(comments_bad.format_text().contains("src/bad.rs:1"));

    git(&dir, &["add", "src/bad.py", "src/bad.rs"]);
    assert!(
        !run_comments(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );

    let solo = temp_repo("comments-no-base");
    git(&solo, &["init", "-q", "-b", "main"]);
    write_file(&solo, "a.py", "x = 1 # bad comment\n");
    let _ = fs::write(solo.join("bin.dat"), [0_u8, 1, 2]);
    git(&solo, &["add", "a.py"]);
    assert!(!run_comments(&solo, &DiffGateOptions::default()).passed);
    assert!(
        !run_comments(
            &solo,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );
    let _ = fs::remove_dir_all(&solo);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ratchet_lowered_gate_checks_floors_ceilings_history_and_adr_relaxation() {
    let dir = temp_repo("lowered");
    init_repo(&dir);
    assert!(!run_ratchet_lowered(&dir, &LoweredOptions::default()).passed);

    write_file(&dir, "quality/thresholds.toml", "coverage = 80.0\n");
    assert!(run_ratchet_lowered(&dir, &LoweredOptions::default()).passed);

    commit_all(&dir, "chore(quality): add thresholds");
    write_file(
        &dir,
        "quality/thresholds.toml",
        "coverage = 80.5\nstrict = true\nhistorical = 50\n[ceilings.change]\nfiles = 10\n",
    );
    commit_all(&dir, "chore(quality): set baseline metrics");

    write_file(
        &dir,
        "quality/thresholds.toml",
        "coverage = 80.5\nstrict = true\n[ceilings.change]\nfiles = 10\n",
    );
    commit_all(&dir, "chore(quality): drop historical key on main");

    git(&dir, &["checkout", "-q", "-b", "feat/tighten"]);
    write_file(
        &dir,
        "quality/thresholds.toml",
        "coverage = 85.0\nstrict = true\n[ceilings.change]\nproduct_files = 8\n",
    );
    assert!(run_ratchet_lowered(&dir, &LoweredOptions::default()).passed);

    write_file(
        &dir,
        "quality/thresholds.toml",
        "coverage = 75.0\nstrict = false\nhistorical = 40\n[ceilings.change]\nproduct_files = 15\n",
    );
    let lowered = run_ratchet_lowered(&dir, &LoweredOptions::default());
    assert!(!lowered.passed);
    let text = lowered.format_text();
    assert!(text.contains("coverage: lowered from 80.5 to 75.0"));
    assert!(text.contains("strict: turned off"));
    assert!(text.contains("historical: lowered from 50.0 to 40.0"));
    assert!(text.contains("ceilings.change.product_files: ceiling raised from 10.0 to 15.0"));

    write_file(
        &dir,
        "docs/adr/0001-relax.md",
        "# Relax\n- Relaxes: coverage from 80.5 to 75.0\n- Relaxes: strict from true to false\n- Relaxes: historical from 50 to 40\n- Relaxes: ceilings.change.product_files from 10 to 15\n",
    );
    let relaxed = run_ratchet_lowered(&dir, &LoweredOptions::default());
    assert!(relaxed.passed);
    assert!(
        relaxed
            .format_text()
            .contains("relaxed by docs/adr/0001-relax.md")
    );

    write_file(
        &dir,
        "quality/thresholds.toml",
        "coverage = true\nstrict = 1\n",
    );
    let swapped = run_ratchet_lowered(&dir, &LoweredOptions::default());
    assert!(!swapped.passed);
    assert!(
        swapped
            .format_text()
            .contains("changed from a number to a boolean")
    );
    assert!(
        swapped
            .format_text()
            .contains("changed from a boolean to a number")
    );
    assert!(swapped.format_text().contains("removed (was 10.0)"));

    write_file(&dir, "quality/thresholds.toml", "invalid = [[\n");
    assert!(!run_ratchet_lowered(&dir, &LoweredOptions::default()).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn guard_diff_and_change_size_gates_cover_manifest_config_and_ceilings() {
    let dir = temp_repo("guard-size");
    init_repo(&dir);
    assert!(run_change_size(&dir, &ChangeSizeOptions::default()).passed);

    write_file(
        &dir,
        "guards/manifest.toml",
        "[[group]]\nname = \"quality\"\npaths = [\"quality/**\"]\nexclude = [\"quality/allowed.txt\"]\n\n[[door]]\nname = \"schema\"\npaths = [\"migrations/**\"]\n",
    );
    write_file(
        &dir,
        "ratchet.toml",
        "[project]\nname = \"demo\"\nlifecycle = \"deployed\"\n\n[[guard]]\nname = \"ci\"\npaths = [\".github/**\"]\n\n[[architecture.part]]\nname = \"core\"\npaths = [\"src/**\"]\n\n[ceilings]\ndecision_points = 2\narchitecture_parts = 1\n",
    );
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Application type\n- Life events: deployed\n\n## Test paths\n- Tests: `tests/**`\n- Generated: `gen/**`\n\n## Architecture\n\n| Part | Paths |\n| --- | --- |\n| core | `src/**` |\n",
    );
    write_file(
        &dir,
        "src/main.rs",
        "fn main() {\n    if true { if false { let x = 1; } }\n}\n",
    );
    commit_all(&dir, "chore(setup): add manifest and config");

    git(&dir, &["checkout", "-q", "-b", "feat/guarded"]);
    let clean_gd = run_guard_diff(&dir, &GuardDiffOptions::default());
    assert!(clean_gd.passed);
    assert!(clean_gd.format_text().contains("no guard path changed"));

    write_file(&dir, "quality/allowed.txt", "ok\n");
    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\nproduct_files = 1\nproduct_files_hard = 2\nproduct_lines = 3\nproduct_lines_hard = 5\ntest_lines = 4\ndecision_points = 2\ncognitive_delta = 3\nhalstead_bugs_delta = 0.005\narchitecture_parts = 0\n",
    );
    write_file(&dir, "migrations/001.sql", "CREATE TABLE x (id INT);\n");
    write_file(&dir, ".github/ci.yml", "name: ci\n");
    let summary_path = dir.join("summary.md");
    let gd = run_guard_diff(
        &dir,
        &GuardDiffOptions {
            base: None,
            annotate: true,
            fail_if_present: true,
            fail_unless_additive: false,
            summary: Some(summary_path.clone()),
        },
    );
    assert!(!gd.passed);
    let gd_out = gd.format_text();
    assert!(gd_out.contains("quality\tquality/thresholds.toml"));
    assert!(!gd_out.contains("quality/allowed.txt"));
    assert!(gd_out.contains("schema\tmigrations/001.sql"));
    assert!(gd_out.contains("ci\t.github/ci.yml"));
    assert!(gd_out.contains("::error title=Guard path changed"));
    assert!(fs::read_to_string(&summary_path).is_ok_and(|s| s.contains("guard path(s) changed")));

    write_file(&dir, "gen/auto.rs", "if a && b || c ? d : e\n");
    write_file(&dir, "tests/t.rs", "1\n2\n3\n4\n5\n");
    write_file(
        &dir,
        "src/extra.rs",
        "fn f() {\n if a && b || c { for i in 0..1 { while x { let y = z?; } } }\n /* ignored if */ // ignored if\n let s = \"if else\";\n}\n",
    );
    let (cs_report, cs_hard) =
        super::guard_diff::evaluate_change_size(&dir, &ChangeSizeOptions::default());
    assert!(cs_hard.passed);
    assert_eq!(cs_report.decision_points_added, 5);
    assert!(cs_report.cognitive_delta() > 5);
    assert!(cs_report.halstead_bugs_delta() > 0.0);
    assert!(!cs_hard.format_text().contains("product files:"));
    assert!(!cs_hard.format_text().contains("product lines:"));
    assert!(
        cs_hard
            .format_text()
            .contains("decision points: 5 added, over autonomous ceiling 2")
    );
    assert!(cs_hard.format_text().contains("cognitive delta:"));
    assert!(cs_hard.format_text().contains("halstead bugs delta:"));
    assert!(
        cs_hard
            .format_text()
            .contains("architecture parts: 1 touched, over autonomous ceiling 0")
    );

    let cs_strict = run_change_size(
        &dir,
        &ChangeSizeOptions {
            strict: true,
            ..ChangeSizeOptions::default()
        },
    );
    assert!(!cs_strict.passed);

    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\nproduct_files = 1\nproduct_lines = 1\ntest_lines = 1\n",
    );
    let cs_legacy_ignored = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(cs_legacy_ignored.passed);
    assert!(
        cs_legacy_ignored
            .format_text()
            .contains("no ceiling recorded")
    );

    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\ndecision_points = -1\nhalstead_bugs_delta = -0.5\n",
    );
    let cs_malformed = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(!cs_malformed.passed);
    assert!(
        cs_malformed
            .format_text()
            .contains("not a non-negative integer")
    );
    assert!(
        cs_malformed
            .format_text()
            .contains("not a non-negative number")
    );

    let _ = fs::remove_dir_all(&dir);

    let refactor_dir = temp_repo("change-size-refactor");
    init_repo(&refactor_dir);
    write_file(
        &refactor_dir,
        "quality/thresholds.toml",
        "[ceilings.change]\ndecision_points = 1\n",
    );
    write_file(
        &refactor_dir,
        "src/a.rs",
        "if a {\n if b {\n let x = 1;\n }\n}\n",
    );
    commit_all(&refactor_dir, "chore(init): baseline");
    git(&refactor_dir, &["checkout", "-q", "-b", "refactor/shrink"]);
    write_file(&refactor_dir, "src/a.rs", "let x = 1;\n");
    let ref_res = run_change_size(&refactor_dir, &ChangeSizeOptions::default());
    assert!(ref_res.passed);
    assert!(ref_res.format_text().contains("net-negative refactor"));
    let _ = fs::remove_dir_all(&refactor_dir);
}

#[test]
fn snapshots_settings_and_hooks_gates_cover_write_check_and_failures() {
    let dir = temp_repo("ops");
    assert!(!run_hooks_installed(&dir).passed);
    assert!(!run_hooks_install(&dir, false).passed);

    init_repo(&dir);
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Check,
                digest: false,
            }
        )
        .passed
    );
    assert!(!run_settings(&dir, SettingsMode::Check).passed);

    write_file(
        &dir,
        "guards/manifest.toml",
        "[[group]]\nname = \"tool-config\"\npaths = [\"pyproject.toml\", \"~/.ignored\"]\n",
    );
    write_file(&dir, "pyproject.toml", "[project]\nname = \"demo\"\n");
    commit_all(&dir, "chore(config): add manifest and pyproject");

    assert!(
        run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: false,
            }
        )
        .passed
    );
    assert!(
        run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Check,
                digest: false,
            }
        )
        .passed
    );

    write_file(&dir, "quality/snapshots/stale.toml", "old\n");
    write_file(&dir, "pyproject.toml", "[project]\nname = \"changed\"\n");
    let snap_bad = run_snapshots(
        &dir,
        &SnapshotsOptions {
            group: String::from("tool-config"),
            mode: SnapshotMode::Check,
            digest: false,
        },
    );
    assert!(!snap_bad.passed);
    assert!(snap_bad.format_text().contains("differs from its config"));
    assert!(snap_bad.format_text().contains("stale; its config is gone"));

    assert!(
        run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: false,
            }
        )
        .passed
    );
    assert!(!dir.join("quality/snapshots/stale.toml").exists());

    write_file(
        &dir,
        ".claude/settings.json",
        "{\n  \"custom\": true,\n  \"permissions\": {\n    \"allow\": [\"Read(*)\"],\n    \"deny\": [\"Edit(/pyproject.toml)\", \"Bash(custom:*)\"],\n    \"ask\": [\"Bash(gh pr merge:*)\", \"Bash(own-ask:*)\"]\n  }\n}\n",
    );
    assert!(!run_settings(&dir, SettingsMode::Check).passed);
    assert!(run_settings(&dir, SettingsMode::Write).passed);
    let written = fs::read_to_string(dir.join(".claude/settings.json")).unwrap_or_default();
    assert!(written.contains("Edit(/pyproject.toml)"));
    assert!(written.contains("Bash(custom:*)"));
    assert!(written.contains("Bash(own-ask:*)"));
    assert!(!written.contains("Bash(gh pr merge:*)"));

    write_file(&dir, ".claude/settings.json", "not json");
    assert!(!run_settings(&dir, SettingsMode::Write).passed);

    let _ = fs::remove_file(dir.join(".claude/settings.json"));
    assert!(run_settings(&dir, SettingsMode::Write).passed);
    assert!(run_settings(&dir, SettingsMode::Check).passed);

    assert!(!run_hooks_installed(&dir).passed);
    write_file(&dir, ".git/hooks/pre-commit", "#!/bin/sh\necho custom\n");
    assert!(!run_hooks_install(&dir, false).passed);
    assert!(run_hooks_install(&dir, true).passed);
    assert!(run_hooks_installed(&dir).passed);

    write_file(
        &dir,
        ".git/hooks/pre-commit",
        "#!/bin/sh\n# File generated by ratchet hooks-install\nexit 2\n",
    );
    write_file(
        &dir,
        "justfile",
        "pre-commit:\n    @echo RATCHET_HOOK_PROBE\n",
    );
    assert!(!run_hooks_installed(&dir).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edge_cases_for_commits_common_flags_and_markers() {
    use super::commits::{pr_title_from_values, run_commits_with_pr_title};
    use super::common::{extract_backticks, markdown_tables, strip_heading_comment};

    assert!(!glob_match("", "a/b"));
    assert_eq!(strip_heading_comment("## Title <!-- note -->"), "## Title");
    assert_eq!(
        extract_backticks("`a` and `unclosed"),
        vec![String::from("a")]
    );
    let tables = markdown_tables("| A | B |\n| --- | --- |\n| x\\|y | z |\n\ntrailing\n");
    assert_eq!(tables.len(), 1);
    assert_eq!(tables[0].rows[0][0], "x\\|y");

    let dir = temp_repo("edges-1");
    init_repo(&dir);
    let _ = fs::create_dir_all(dir.join(".git/refs/remotes/origin"));
    let _ = fs::write(
        dir.join(".git/refs/remotes/origin/HEAD"),
        "ref: refs/remotes/origin/main\n",
    );
    assert!(default_branches(&dir).contains(&String::from("origin/main")));

    let ev_path = dir.join("event.json");
    let _ = fs::write(&ev_path, r#"{"pull_request":{"title":"bad pr title."}}"#);
    let ev_str = ev_path.to_string_lossy().into_owned();
    let dir_str = dir.to_string_lossy().into_owned();
    assert_eq!(
        pr_title_from_values(&dir, Some("push"), None, Some(&ev_str)),
        None
    );
    assert_eq!(
        pr_title_from_values(&dir, Some("pull_request"), Some("/other/ws"), Some(&ev_str)),
        None
    );
    assert_eq!(
        pr_title_from_values(&dir, Some("pull_request"), Some(&dir_str), Some("")),
        None
    );
    let title = pr_title_from_values(&dir, Some("pull_request"), Some(&dir_str), Some(&ev_str));
    assert_eq!(title.as_deref(), Some("bad pr title."));
    let bad_pr = run_commits_with_pr_title(&dir, &CommitsOptions::default(), title.as_deref());
    assert!(!bad_pr.passed);
    assert!(bad_pr.format_text().contains("PR title:"));

    write_file(
        &dir,
        "flags.toml",
        "[[flag]]\nkey = 123\nowner = \"a\"\ndefault = false\nreason = \"long enough reason text\"\npermanent = true\n[[flag]]\nkey = \"bad$char\"\nowner = \"a\"\ndefault = false\nreason = \"long enough reason text\"\npermanent = true\n[[flag]]\nkey = \"bad--sep\"\nowner = \"a\"\ndefault = false\nreason = \"long enough reason text\"\npermanent = true\n",
    );
    assert!(!run_flags(&dir, &FlagsOptions::default()).passed);

    write_file(&dir, "src/m.rs", "x\nNOTED NOTE\n");
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| `<placeholder>` | `<pat>` | `rises` |\n| `noback` | raw | `rises` |\n| `badrule` | `x` | `weird` |\n| `zero` | `NEVER_SEEN_TOKEN` | `rises` |\n",
    );
    commit_all(&dir, "chore(test): seed markers and suppressions");
    git(&dir, &["checkout", "-q", "-b", "feat/m"]);
    write_file(&dir, "src/m.rs", "x\nNOTED NOTE\nTODO\n");
    assert!(!run_markers(&dir, &DiffGateOptions::default()).passed);
    assert!(run_suppressions(&dir, &DiffGateOptions::default()).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edge_cases_for_pins_prose_comments_and_lowered() {
    let dir = temp_repo("edges-2");
    init_repo(&dir);
    let sha = "c".repeat(40);
    write_file(
        &dir,
        ".github/workflows/ci.yml",
        &format!(
            "permissions:\n  contents: read\nsteps:\n  - uses: actions/checkout@{sha}x # not-v # v5\n  - uses: actions/setup-node@{sha} # note # v4\n  - uses: docker://alpine@nodigest\n"
        ),
    );
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| `Dockerfile` | `FROM (\\S+)` |\n| `empty.cfg` | `(\\S+)` |\n",
    );
    write_file(&dir, "Dockerfile", "FROM --platform=linux/amd64\n");
    write_file(&dir, "empty.cfg", "x\n");
    let _ = fs::write(dir.join("bin.bin"), [0_u8, 1, 2]);
    write_file(&dir, "GLOSSARY.md", "**T**:\n_Avoid_: bar, foo bar\n");
    write_file(
        &dir,
        "docs/f.md",
        "```\n~~~\n```\n``unclosed\nfoo bar and bar\n",
    );
    write_file(&dir, "notes.sql", "SELECT 1; -- bar\n");
    write_file(&dir, "del.py", "x = 1\n");
    write_file(&dir, "quality/thresholds.toml", "bad = [[\n");
    write_file(
        &dir,
        "docs/adr/0001-a.md",
        "- Relaxes: cov from 90 to 80\n- Relaxes: bad line\n",
    );
    commit_all(&dir, "chore(seed): add base fixtures");

    git(&dir, &["checkout", "-q", "-b", "feat/edges"]);
    assert!(!run_pins(&dir).passed);
    for bad_binding in [
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| `none: short` | — |\n",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| no-ticks | no-ticks |\n",
    ] {
        write_file(&dir, "docs/process/binding.md", bad_binding);
        let _ = run_pins(&dir);
    }

    let _ = fs::remove_file(dir.join("del.py"));
    write_file(&dir, "src/s.py", "s = \"escaped \\\" # ok\"\n");
    write_file(&dir, "notes.sql", "SELECT 1; # bad comment\n");
    write_file(
        &dir,
        "docs/f.md",
        "```\n~~~\n```\n``unclosed\nfoo bar and bar and bar\n",
    );
    let _ = fs::write(dir.join("bin2.bin"), [0_u8, 1]);
    assert!(!run_prose(&dir, None).passed);
    assert!(!run_comments(&dir, &DiffGateOptions::default()).passed);

    assert!(!run_ratchet_lowered(&dir, &LoweredOptions::default()).passed);
    write_file(
        &dir,
        "quality/thresholds.toml",
        "cov = 90\nnote = \"str\"\narr = [1]\n",
    );
    commit_all(&dir, "chore(q): valid thresholds");
    git(&dir, &["checkout", "-q", "main"]);
    write_file(&dir, "quality/thresholds.toml", "cov = 90\n");
    commit_all(&dir, "chore(q): fix main thresholds");
    git(&dir, &["checkout", "-q", "-b", "feat/new-file"]);
    write_file(&dir, "quality/new.toml", "cov = 90\n");
    assert!(
        run_ratchet_lowered(
            &dir,
            &LoweredOptions {
                base: None,
                file: String::from("quality/new.toml"),
            }
        )
        .passed
    );
    write_file(&dir, "quality/thresholds.toml", "cov = 80\n");
    assert!(!run_ratchet_lowered(&dir, &LoweredOptions::default()).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edge_cases_for_guard_diff_and_change_size() {
    let empty_git = temp_repo("no-commits");
    git(&empty_git, &["init", "-q", "-b", "main"]);
    assert!(run_guard_diff(&empty_git, &GuardDiffOptions::default()).passed);
    let _ = fs::remove_dir_all(&empty_git);

    let dir = temp_repo("edges-3a");
    init_repo(&dir);
    write_file(&dir, "guards/manifest.toml", "not valid = [[\n");
    write_file(
        &dir,
        "ratchet.toml",
        "[project]\nname = \"x\"\nlifecycle = \"deployed\"\n\n[[guard]]\nname = \"tool-config\"\npaths = [\"Cargo.toml\"]\n\n[[architecture.part]]\nname = \"core\"\npaths = [\"src/**\"]\n\n[ceilings.change]\ndecision_points = -2\n",
    );
    write_file(&dir, "Cargo.toml", "[package]\nname = \"x\"\n");
    write_file(&dir, "src/old.rs", "let a = 1;\n");
    write_file(&dir, "tests/t1.rs", "fn t() {}\n");
    commit_all(&dir, "chore(init): seed ratchet.toml");

    git(&dir, &["checkout", "-q", "-b", "feat/fallback"]);
    assert!(run_guard_diff(&dir, &GuardDiffOptions::default()).passed);
    let bad_cs = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(!bad_cs.passed);
    assert!(bad_cs.format_text().contains("decision_points"));

    write_file(
        &dir,
        "ratchet.toml",
        "[project]\nname = \"x\"\nlifecycle = \"draft\"\n\n[[guard]]\nname = \"tool-config\"\npaths = [\"Cargo.toml\"]\n\n[[architecture.part]]\nname = \"core\"\npaths = [\"src/**\"]\n\n[ceilings]\ndecision_points = 10\narchitecture_parts = 2\n",
    );
    git(&dir, &["mv", "src/old.rs", "src/new.rs"]);
    write_file(
        &dir,
        "src/new.rs",
        "let s = \"a\\\"b\"; let x = a ?? b; let y = c ? d : e;\n",
    );
    write_file(&dir, "tests/t1.rs", "fn t() { let z = 1; }\n");
    write_file(&dir, "README.md", "doc change skipped\n");
    let pre = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(pre.passed);
    assert!(pre.format_text().contains("pre-deployed"));

    write_file(&dir, "ratchet.toml", "[project]\nname = \"x\"\n");
    let no_cap = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(no_cap.passed);
    assert!(no_cap.format_text().contains("no ceiling recorded"));

    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\ndecision_points = 1\n",
    );
    commit_all(&dir, "chore(method): adopt ratchet");
    let adopt = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(adopt.passed);
    assert!(adopt.format_text().contains("adoption commit is exempt"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edge_cases_for_snapshots_settings_and_hooks() {
    let dir = temp_repo("edges-3b");
    init_repo(&dir);
    write_file(&dir, "Cargo.toml", "[package]\nname = \"x\"\n");
    write_file(
        &dir,
        "ratchet.toml",
        "[[guard]]\nname = \"tool-config\"\npaths = [\"Cargo.toml\"]\n",
    );
    commit_all(&dir, "chore(init): seed ratchet.toml");

    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("missing"),
                mode: SnapshotMode::Write,
                digest: false,
            }
        )
        .passed
    );
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Check,
                digest: false,
            }
        )
        .passed
    );
    assert!(
        run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: false,
            }
        )
        .passed
    );
    assert!(run_settings(&dir, SettingsMode::Write).passed);
    assert!(run_settings(&dir, SettingsMode::Check).passed);

    let _ = fs::remove_dir_all(dir.join("quality/snapshots"));
    write_file(&dir, "quality/snapshots", "blocking file");
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: false,
            }
        )
        .passed
    );
    let _ = fs::remove_file(dir.join("quality/snapshots"));
    let _ = fs::create_dir_all(dir.join("quality/snapshots/Cargo.toml"));
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: false,
            }
        )
        .passed
    );
    let _ = fs::remove_dir_all(dir.join(".claude"));
    write_file(&dir, ".claude", "blocking file");
    assert!(!run_settings(&dir, SettingsMode::Write).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_digests_replace_snapshots_and_detect_single_option_drift() {
    let dir = temp_repo("cfg-digests");
    init_repo(&dir);
    write_file(
        &dir,
        "ratchet.toml",
        "[project]\nname = \"dg\"\nschema_version = 1\n[[guard]]\nname = \"tool-config\"\nmode = \"deny\"\npaths = [\"tool.toml\", \"sub.json\"]\n",
    );
    write_file(&dir, "tool.toml", "strict = true\nmax = 10\n");
    write_file(&dir, "sub.json", "{\"a\":1,\"b\":2}\n");
    commit_all(&dir, "chore: add configs");

    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("missing"),
                mode: SnapshotMode::Write,
                digest: true,
            }
        )
        .passed
    );
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Check,
                digest: true,
            }
        )
        .passed
    );
    assert!(
        run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: true,
            }
        )
        .passed
    );
    assert!(dir.join(super::CONFIG_DIGESTS_PATH).is_file());
    assert!(
        run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Check,
                digest: false,
            }
        )
        .passed
    );
    write_file(&dir, "tool.toml", "strict = true\nmax = 11\n");
    let bad = run_snapshots(
        &dir,
        &SnapshotsOptions {
            group: String::from("tool-config"),
            mode: SnapshotMode::Check,
            digest: false,
        },
    );
    assert!(!bad.passed);
    assert!(bad.format_text().contains("digest mismatch"));

    write_file(&dir, "quality/config-digests.toml", "broken = [\n");
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Check,
                digest: true,
            }
        )
        .passed
    );
    write_file(
        &dir,
        "quality/config-digests.toml",
        "version = 1\n\n[digests]\n\"stale.toml\" = \"sha256:abc\"\n",
    );
    let stale = run_snapshots(
        &dir,
        &SnapshotsOptions {
            group: String::from("tool-config"),
            mode: SnapshotMode::Check,
            digest: true,
        },
    );
    assert!(!stale.passed);
    assert!(stale.format_text().contains("missing digest"));
    assert!(stale.format_text().contains("stale digest"));

    let _ = fs::remove_file(dir.join("quality/config-digests.toml"));
    write_file(&dir, "quality/config-digests.toml", "blocking\n");
    let _ = fs::remove_file(dir.join("quality/config-digests.toml"));
    let _ = fs::create_dir_all(dir.join("quality/config-digests.toml"));
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: true,
            }
        )
        .passed
    );
    let _ = fs::remove_dir_all(dir.join("quality/config-digests.toml"));
    let _ = fs::remove_dir_all(dir.join("quality"));
    write_file(&dir, "quality", "blocking");
    assert!(
        !run_snapshots(
            &dir,
            &SnapshotsOptions {
                group: String::from("tool-config"),
                mode: SnapshotMode::Write,
                digest: true,
            }
        )
        .passed
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn edge_cases_for_hooks_install_and_paths() {
    let dir = temp_repo("edges-3c");
    init_repo(&dir);
    write_file(
        &dir,
        "custom_hooks/pre-commit",
        "#!/bin/sh\njust pre-commit\n",
    );
    write_file(
        &dir,
        "custom_hooks/commit-msg",
        "#!/bin/sh\njust commit-msg \"$1\"\n",
    );
    git(&dir, &["config", "core.hooksPath", "custom_hooks"]);
    assert!(!run_hooks_installed(&dir).passed);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(
            dir.join("custom_hooks/pre-commit"),
            fs::Permissions::from_mode(0o755),
        );
        let _ = fs::set_permissions(
            dir.join("custom_hooks/commit-msg"),
            fs::Permissions::from_mode(0o755),
        );
    }
    assert!(run_hooks_installed(&dir).passed);

    let _ = fs::write(dir.join("custom_hooks/pre-commit"), [0_u8, 1, 2]);
    assert!(!run_hooks_installed(&dir).passed);

    write_file(
        &dir,
        "justfile",
        "pre-commit:\n    @echo RATCHET_HOOK_PROBE\n",
    );
    write_file(&dir, "custom_hooks/pre-commit", "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(
            dir.join("custom_hooks/pre-commit"),
            fs::Permissions::from_mode(0o755),
        );
    }
    assert!(!run_hooks_installed(&dir).passed);

    let _ = fs::remove_dir_all(dir.join(".git/hooks"));
    let _ = fs::create_dir_all(dir.join(".git/hooks/pre-commit"));
    assert!(!run_hooks_install(&dir, true).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn remaining_branch_coverage_for_all_gates() {
    use super::commits::pr_title_from_values;
    use super::ops::active_hooks_dir;

    let dir = temp_repo("final-cov");
    init_repo(&dir);
    assert_eq!(
        active_hooks_dir(&dir, Path::new("/default/hooks"), &[]),
        PathBuf::from("/default/hooks")
    );
    let ev = dir.join("ev.json");
    let _ = fs::write(&ev, r#"{"pull_request":{"title":"feat(a): ok"}}"#);
    assert_eq!(
        pr_title_from_values(&dir, Some("pull_request"), None, ev.to_str()),
        Some(String::from("feat(a): ok"))
    );

    write_file(&dir, "src/keep.py", "x = 1 # noqa: E501\n");
    write_file(&dir, "docs/del.md", "bar\n");
    write_file(
        &dir,
        "src/move_me.rs",
        "fn a() {\n  let x = 1;\n  let y = 2;\n  let z = x + y;\n}\n",
    );
    write_file(&dir, "tests/unit.rs", "fn t() {}\n");
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Architecture\n\n| Part | Paths |\n| --- | --- |\n| empty | none |\n",
    );
    write_file(&dir, "quality/thresholds.toml", "cov = 90\nold_k = 50\n");
    commit_all(&dir, "chore(s): seed1");

    write_file(&dir, "quality/thresholds.toml", "broken = [[\n");
    commit_all(&dir, "chore(s): broken history");

    let _ = fs::remove_file(dir.join("quality/thresholds.toml"));
    commit_all(&dir, "chore(s): removed history");

    write_file(&dir, "quality/thresholds.toml", "cov = 90\n");
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Test paths\n- Tests: `tests/**`\n",
    );
    commit_all(&dir, "chore(s): restore base");

    git(&dir, &["checkout", "-q", "-b", "feat/cov"]);
    write_file(&dir, "src/keep.py", "x = 2 # noqa: E501\n");
    assert!(run_suppressions(&dir, &DiffGateOptions::default()).passed);

    write_file(&dir, "GLOSSARY.md", "**T**:\n_Avoid_: bar\n");
    write_file(&dir, "docs/p.md", "``a`b``\n```x`y\nbar\n");
    let _ = fs::remove_file(dir.join("docs/del.md"));
    assert!(!run_prose(&dir, None).passed);

    write_file(&dir, "notes.cfg", "url = http://example.com\n#[attr]\n");
    assert!(run_comments(&dir, &DiffGateOptions::default()).passed);

    write_file(
        &dir,
        "quality/thresholds.toml",
        "cov = 90\nold_k = 40\nstr_v = \"hi\"\narr_v = [1]\n",
    );
    write_file(
        &dir,
        "docs/adr/0001-bad.md",
        "- Relaxes: cov from bad to 80\n- Relaxes: too short\n",
    );
    assert!(!run_ratchet_lowered(&dir, &LoweredOptions::default()).passed);

    git(&dir, &["mv", "src/move_me.rs", "src/moved.rs"]);
    git(&dir, &["mv", "README.md", "GUIDE.md"]);
    write_file(&dir, "tests/unit.rs", "fn t() { let a = 1; }\n");
    assert!(run_change_size(&dir, &ChangeSizeOptions::default()).passed);

    write_file(
        &dir,
        "flags.toml",
        "[[flag]]\nkey = \"quoted_date\"\nowner = \"a\"\ndefault = false\nreason = \"long enough reason text here\"\nremove-by = \"2026-06-01\"\n[[flag]]\nkey = \"num_date\"\nowner = \"a\"\ndefault = false\nreason = \"long enough reason text here\"\nremove-by = 123\n",
    );
    assert!(!run_flags(&dir, &FlagsOptions::default()).passed);

    assert!(run_guard_diff(&dir, &GuardDiffOptions::default()).passed);

    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| `ban` | `FORBIDDEN_X` | `never` |\n",
    );
    write_file(&dir, "src/ban.rs", "FORBIDDEN_X\n");
    git(&dir, &["add", "docs/process/binding.md", "src/ban.rs"]);
    assert!(
        !run_suppressions(
            &dir,
            &DiffGateOptions {
                base: None,
                staged: true,
                today: None,
            }
        )
        .passed
    );

    write_file(
        &dir,
        "guards/manifest.toml",
        "[[group]]\nname = \"g\"\npaths = [\"x\"]\n",
    );
    write_file(&dir, ".claude/settings.json", "not-json");
    assert!(!run_settings(&dir, SettingsMode::Check).passed);

    let pins_dir = temp_repo("pins-nobase");
    init_repo(&pins_dir);
    write_file(&pins_dir, "GLOSSARY.md", "**T**:\n_Avoid_: bar\n");
    write_file(&pins_dir, "src/x.py", "x = 1 # foo // bar\n");
    assert!(!run_prose(&pins_dir, None).passed);
    for doc in [
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| <p> | <r> |\n",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| `none: short` | — |\n",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| no-ticks | no-ticks |\n",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| `Dockerfile` | `FROM (\\S+)` |\n",
    ] {
        write_file(&pins_dir, "docs/process/binding.md", doc);
        write_file(&pins_dir, "Dockerfile", "RUN echo hi\n");
        let _ = run_pins(&pins_dir);
    }
    write_file(
        &pins_dir,
        "docs/process/binding.md",
        "## Architecture\n\n| Part | Paths |\n| --- | --- |\n| empty | none |\n",
    );
    write_file(&pins_dir, "src/a.rs", "fn a() {}\n");
    commit_all(&pins_dir, "chore(p): add binding without test paths");
    git(&pins_dir, &["checkout", "-q", "-b", "feat/cs"]);
    write_file(&pins_dir, "src/a.rs", "fn a() { let x = 1; }\n");
    assert!(run_change_size(&pins_dir, &ChangeSizeOptions::default()).passed);

    assert!(run_hooks_install(&dir, false).passed);
    assert!(run_hooks_install(&dir, false).passed);
    let no_summary = GateOutcome {
        gate: String::from("demo"),
        passed: true,
        lines: Vec::new(),
        summary: None,
    };
    assert!(!no_summary.to_json().contains("summary"));
    assert_eq!(
        super::common::extract_backticks("`` `x`"),
        vec![String::from("x")]
    );
    write_file(&pins_dir, "src/y.py", "x = 1 // foo # bar\n");
    let _ = fs::write(pins_dir.join("bin.dat"), [0_u8, 1, 2]);
    assert!(!run_prose(&pins_dir, None).passed);
    assert!(!run_comments(&pins_dir, &DiffGateOptions::default()).passed);
    write_file(
        &pins_dir,
        "docs/process/binding.md",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| `custom.cfg` | `base_image=(\\S+)` |\n",
    );
    write_file(&pins_dir, "custom.cfg", "base_image=   \n");
    assert!(run_pins(&pins_dir).passed);
    let _ = fs::remove_dir_all(&pins_dir);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn final_edge_cases_for_flags_guard_diff_and_suppressions() {
    let dir = temp_repo("final-5");
    init_repo(&dir);
    write_file(&dir, "flags.toml", "");
    assert!(run_flags(&dir, &FlagsOptions::default()).passed);

    write_file(
        &dir,
        "guards/manifest.toml",
        "[[group]]\npaths = [\"x\"]\n[[group]]\nname = \"no-paths\"\n[[group]]\nname = \"only-group\"\npaths = [\"secret/**\"]\n",
    );
    commit_all(&dir, "chore(g): group without door");
    git(&dir, &["checkout", "-q", "-b", "feat/g"]);
    let empty_summary = dir.join("empty-summary.md");
    assert!(
        run_guard_diff(
            &dir,
            &GuardDiffOptions {
                base: Some(String::from("main")),
                annotate: false,
                fail_if_present: false,
                fail_unless_additive: false,
                summary: Some(empty_summary),
            }
        )
        .passed
    );

    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\nNo table here.\n",
    );
    assert!(run_suppressions(&dir, &DiffGateOptions::default()).passed);
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| `dup` | `FOO_X` | `rises` |\n| `dup` | `FOO_Y` | `rises` |\n",
    );
    assert!(run_suppressions(&dir, &DiffGateOptions::default()).passed);

    write_file(
        &dir,
        "docs/process/binding.md",
        "## Image pins\n\nNo table here.\n",
    );
    let sha = "d".repeat(40);
    write_file(
        &dir,
        ".github/workflows/edge.yml",
        &format!(
            "permissions:\n  contents: read\nsteps:\n  - uses: actions/checkout@{sha}_ # v1\n  - uses: docker://img@sha-256:abcd\n"
        ),
    );
    assert!(!run_pins(&dir).passed);
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Image pins\n\n| Files | Reference |\n| --- | --- |\n| `Dockerfile` | `FROM (\\S+)` |\n",
    );
    write_file(&dir, "Dockerfile", "\nFROM alpine@sha256:abcd\n");
    assert!(!run_pins(&dir).passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn comments_files_table_and_lister_records_evaluation() {
    let dir = temp_repo("comments-lister");
    init_repo(&dir);
    let sha = "e".repeat(40);
    write_file(
        &dir,
        "docs/process/binding.md",
        "\
## Gates
- Application types: `library`

## Architecture
- Published interface: `src/pub/**`

## Suppressions
| Kind | Pattern |
| --- | --- |
| custom | `MY_CUSTOM_SUPP` |

## Comments
| Files | Comments |
| --- | --- |
| plain-no-backticks | listed |
| `uv.lock` | none: generated lockfile |
| `**/*.json` | none: JSON |
| `src/**/*.py` | listed |
| `.github/workflows/*.yml` | listed |
",
    );
    write_file(&dir, "uv.lock", "lock = 1\n");
    write_file(&dir, "data.json", "{}\n");
    write_file(&dir, "README.md", "# hi\n");
    write_file(&dir, "docs/features/x/verdict.json", "{}\n");
    let _ = fs::write(dir.join("src/bin.py"), [0_u8, 1, 2]);
    write_file(&dir, "src/keep.py", "#!/usr/bin/env python3\nx = 1\n");
    write_file(&dir, "src/pub/api.py", "\"\"\"public api\"\"\"\n");
    write_file(
        &dir,
        "src/internal.py",
        "x = 1 # MY_CUSTOM_SUPP\ny = 2 # noqa: E501\nz = 3 # prose comment\n",
    );
    write_file(
        &dir,
        ".github/workflows/ci.yml",
        &format!("steps:\n  - uses: actions/checkout@{sha} # v5\n"),
    );
    write_file(
        &dir,
        "quality/owed.toml",
        "[[owed]]\nrule = \"comments\"\npath = \"src/internal.py\"\nproblem = \"owed prose\"\nsince = \"1.0.0\"\n",
    );
    commit_all(&dir, "feat(core): seed comments");

    // --files honors ## Comments table: includes listed .py and workflow, excludes uv.lock/json/md/binary
    let listed = comments_listed_files(&dir);
    assert!(listed.contains(&String::from("src/keep.py")));
    assert!(listed.contains(&String::from("src/internal.py")));
    assert!(!listed.contains(&String::from("uv.lock")));
    assert!(!listed.contains(&String::from("data.json")));
    assert!(!listed.contains(&String::from("README.md")));
    assert!(!listed.contains(&String::from("src/bin.py")));

    // Positional files scan directly (including non-existent file skipped cleanly)
    assert!(
        !run_comments_files(
            &dir,
            &[String::from("src/internal.py"), String::from("missing.py")],
            None
        )
        .passed
    );
    assert_eq!(
        super::prose::parse_grep_matched_lines("a.py\x0012\0x\nmalformed\n").len(),
        1
    );

    // Malformed / line-0 / unexpected path refusals
    assert!(!run_comments_records(&dir, "bad_line\n", &CommentsRecordsOptions::default()).passed);
    assert!(
        !run_comments_records(
            &dir,
            "src/keep.py\t0\tcomment\tx\n",
            &CommentsRecordsOptions::default()
        )
        .passed
    );
    assert!(
        !run_comments_records(
            &dir,
            "src/other.py\t1\tcomment\tx\n",
            &CommentsRecordsOptions {
                base: None,
                changed: false,
                record: false,
                paths: vec![String::from("src/keep.py")],
            }
        )
        .passed
    );

    // Allowed records: published doc, shebang, pinned uses, suppression pattern, directive, owed comment
    let ok_input = "\n\
src/pub/api.py\t1\tdoc\tpublic api\n\
src/keep.py\t1\tcomment\t#!/usr/bin/env python3\n\
.github/workflows/ci.yml\t2\tcomment\tv5\n\
src/internal.py\t1\tcomment\tMY_CUSTOM_SUPP\n\
src/internal.py\t2\tcomment\tnoqa: E501\n\
src/internal.py\t3\tcomment\towed prose\n\
";
    assert!(run_comments_records(&dir, ok_input, &CommentsRecordsOptions::default()).passed);

    // Violations: doc outside published interface + prose comment
    let bad_input = "\
src/internal.py\t1\tdoc\tinternal docstring\n\
src/internal.py\t3\tcomment\tprose comment\n\
";
    let bad = run_comments_records(&dir, bad_input, &CommentsRecordsOptions::default());
    assert!(!bad.passed);
    let bad_txt = bad.format_text();
    assert!(bad_txt.contains("doc comment outside the published interface"));
    assert!(bad_txt.contains("a comment no tool reads"));
    assert!(bad_txt.contains("comments: red"));

    // --changed filters out unchanged files
    write_file(&dir, "src/untracked_new.py", "a = 1\n");
    let changed_skip = run_comments_records(
        &dir,
        "src/internal.py\t3\tcomment\tprose comment\n",
        &CommentsRecordsOptions {
            base: Some(String::from("HEAD")),
            changed: true,
            record: false,
            paths: Vec::new(),
        },
    );
    assert!(changed_skip.passed);

    // Non-library binding rejects all doc comments + missing published interface
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Gates\n- Application types: `cli`\n\n## Architecture\n- Published interface: none: not a library\n",
    );
    assert!(
        !run_comments_records(
            &dir,
            "src/pub/api.py\t1\tdoc\tpublic api\n",
            &CommentsRecordsOptions::default()
        )
        .passed
    );
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Gates\n- Application types: `library`\n\n## Architecture\n- Published interface: none: not a library\n",
    );
    assert!(
        !run_comments_records(
            &dir,
            "src/pub/api.py\t1\tdoc\tpublic api\n",
            &CommentsRecordsOptions::default()
        )
        .passed
    );
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Gates\n- Application types: `library`\n\n## Architecture\n\n## Comments\nNo table here.\n\n## Suppressions\nNo table here.\n",
    );
    assert_ne!(comments_listed_files(&dir).len(), 0);
    assert!(
        !run_comments_records(
            &dir,
            "src/pub/api.py\t1\tdoc\tpublic api\n",
            &CommentsRecordsOptions::default()
        )
        .passed
    );
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n| Kind | Pattern |\n| --- | --- |\n| none | `NEVER_MATCHES_ANYTHING_XYZ` |\n",
    );
    assert!(
        !run_comments_records(
            &dir,
            "src/internal.py\t3\tcomment\tprose comment\n",
            &CommentsRecordsOptions::default()
        )
        .passed
    );
    let nogit = temp_repo("comments-nogit");
    write_file(&nogit, "plain.py", "x = 1\n");
    assert_eq!(
        comments_listed_files(&nogit),
        vec![String::from("plain.py")]
    );
    let _ = fs::remove_dir_all(&nogit);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parity_guard_diff_additive_change_size_set_and_comments_record() {
    let dir = temp_repo("parity-gd-cs-cm");
    init_repo(&dir);
    write_file(
        &dir,
        "guards/manifest.toml",
        concat!(
            "[[group]]\nname = \"records\"\nedit = \"append\"\npaths = [\"docs/adr/**\", \"GLOSSARY.md\", \"tests/ground-truth/**\", \"tests/contracts/**\", \"custom/**\"]\n",
            "[[group]]\nname = \"locked\"\npaths = [\"guards/**\"]\n",
        ),
    );
    write_file(
        &dir,
        "docs/adr/0001-first.md",
        "# ADR 0001: First\n\nBody.\n",
    );
    write_file(&dir, "GLOSSARY.md", "# Glossary\n\n## Alpha\n\nDef.\n");
    write_file(&dir, "tests/ground-truth/sample.json", "{}\n");
    write_file(
        &dir,
        "tests/contracts/test_c.py",
        "def test_one():\n    assert True\n",
    );
    write_file(
        &dir,
        "docs/process/binding.md",
        concat!(
            "# Binding\n\n- Ratchet plugin: 0.29.0 at 0000000000000000000000000000000000000000\n",
            "- Application types: `library`\n",
            "- Life events: none (not yet deployed)\n\n",
            "## Comments\n\n- Scope: whole\n",
        ),
    );
    write_file(&dir, "quality/thresholds.toml", "[floors]\nline = 80\n");
    write_file(
        &dir,
        "src/app.py",
        "def add(a, b):\n    # prose\n    return a + b\n",
    );
    commit_all(&dir, "chore: seed parity repo");

    // 1. guard-diff --fail-unless-additive: additive ADR, glossary append, new ground-truth, contract append
    git(&dir, &["checkout", "-q", "-b", "feat/add"]);
    write_file(
        &dir,
        "docs/adr/0002-second.md",
        "# ADR 0002: Second\n\nDecision.\n",
    );
    write_file(
        &dir,
        "GLOSSARY.md",
        "# Glossary\n\n## Alpha\n\nDef.\n\n## Beta\n\nNew term.\n",
    );
    write_file(&dir, "tests/ground-truth/new.json", "{\"ok\":true}\n");
    write_file(
        &dir,
        "tests/contracts/test_c.py",
        "def test_one():\n    assert True\n\ndef test_two():\n    assert 2 == 2\n",
    );
    let add_ok = run_guard_diff(
        &dir,
        &GuardDiffOptions {
            base: Some(String::from("main")),
            annotate: false,
            fail_if_present: false,
            fail_unless_additive: true,
            summary: None,
        },
    );
    assert!(add_ok.passed, "{}", add_ok.format_text());
    let add_txt = add_ok.format_text();
    assert!(add_txt.contains("additions: ADR 0002"), "{add_txt}");
    assert!(add_txt.contains("additions: glossary"), "{add_txt}");
    assert!(
        add_txt.contains("additions: ground-truth fixture"),
        "{add_txt}"
    );
    assert!(add_txt.contains("additions: 2 line(s) added"), "{add_txt}");

    // Non-additive cases: bad ADR filename, short digits, bad slug, deleted file, edited existing ADR, duplicate ADR number, ADR relaxes/supersedes, deleted glossary line, edited ground-truth, deleted contract line, new contract file, whitespace-only contract edit, non-record append file, non-append group
    write_file(&dir, "docs/adr/badname.md", "# Bad\n");
    write_file(&dir, "docs/adr/12-short.md", "# Short\n");
    write_file(&dir, "docs/adr/0009-Bad_Slug.md", "# Bad slug\n");
    let _ = fs::remove_file(dir.join("docs/adr/0001-first.md"));
    write_file(&dir, "docs/adr/0001-dup.md", "# ADR 0001: Dup\n");
    write_file(
        &dir,
        "docs/adr/0003-relax.md",
        "# ADR 0003: Relax\n\nRelaxes: coverage\n",
    );
    write_file(
        &dir,
        "docs/adr/0004-super.md",
        "# ADR 0004: Super\n\nSupersedes: 0001\n",
    );
    write_file(&dir, "docs/adr/0005-notitle.md", "No heading here.\n");
    write_file(&dir, "GLOSSARY.md", "# Glossary\n");
    write_file(&dir, "tests/ground-truth/sample.json", "{\"edited\":1}\n");
    write_file(
        &dir,
        "tests/contracts/test_c.py",
        "def test_one():\n    assert True\n\n",
    );
    write_file(
        &dir,
        "tests/contracts/test_new.py",
        "def test_new():\n    assert True\n",
    );
    write_file(&dir, "custom/other.txt", "hi\n");
    write_file(&dir, "guards/extra.toml", "x = 1\n");
    let non_add = run_guard_diff(
        &dir,
        &GuardDiffOptions {
            base: Some(String::from("main")),
            annotate: false,
            fail_if_present: false,
            fail_unless_additive: true,
            summary: None,
        },
    );
    assert!(!non_add.passed);
    let na_txt = non_add.format_text();
    assert!(na_txt.contains("not additive:"));
    assert!(na_txt.contains("additions: none"));
    assert!(na_txt.contains("additions: contract test"));

    // Modified existing ADR + deleted contract line + newly created GLOSSARY.md
    write_file(&dir, "docs/adr/0001-first.md", "# ADR 0001: Edited\n");
    write_file(
        &dir,
        "tests/contracts/test_c.py",
        "def test_one():\n    pass\n",
    );
    let non_add2 = run_guard_diff(
        &dir,
        &GuardDiffOptions {
            base: Some(String::from("main")),
            annotate: false,
            fail_if_present: false,
            fail_unless_additive: true,
            summary: None,
        },
    );
    assert!(!non_add2.passed);
    let new_gloss_dir = temp_repo("new-gloss");
    init_repo(&new_gloss_dir);
    write_file(
        &new_gloss_dir,
        "guards/manifest.toml",
        "[[group]]\nname = \"g\"\nedit = \"append\"\npaths = [\"GLOSSARY.md\"]\n",
    );
    commit_all(&new_gloss_dir, "init");
    git(&new_gloss_dir, &["checkout", "-q", "-b", "feat/g"]);
    write_file(&new_gloss_dir, "GLOSSARY.md", "# Glossary\n");
    let ng_gd = run_guard_diff(
        &new_gloss_dir,
        &GuardDiffOptions {
            base: Some(String::from("main")),
            annotate: false,
            fail_if_present: false,
            fail_unless_additive: true,
            summary: None,
        },
    );
    assert!(!ng_gd.passed);
    let _ = fs::remove_dir_all(&new_gloss_dir);

    assert!(run_change_size_set(&dir, &SetCeilingsOptions::default()).is_err());
    assert!(
        run_change_size_set(
            &dir,
            &SetCeilingsOptions {
                halstead_bugs_delta: Some(-0.5),
                ..SetCeilingsOptions::default()
            }
        )
        .is_err()
    );
    let set_ok = run_change_size_set(
        &dir,
        &SetCeilingsOptions {
            decision_points: Some(12),
            cognitive_delta: Some(20),
            halstead_bugs_delta: Some(2.0),
            architecture_parts: Some(2),
        },
    );
    assert!(set_ok.is_ok());
    // Replace existing [ceilings.change] section followed by another section and trailing newlines
    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\ndecision_points = 5\n\n[other]\nx = 1\n\n\n",
    );
    let set_again = run_change_size_set(
        &dir,
        &SetCeilingsOptions {
            halstead_bugs_delta: Some(1.25),
            ..SetCeilingsOptions::default()
        },
    );
    assert!(set_again.is_ok());
    let set_dp_only = run_change_size_set(
        &dir,
        &SetCeilingsOptions {
            decision_points: Some(8),
            ..SetCeilingsOptions::default()
        },
    );
    assert!(set_dp_only.is_ok());
    let thr = fs::read_to_string(dir.join("quality/thresholds.toml")).unwrap_or_default();
    assert!(thr.contains("decision_points = 8"));
    assert!(thr.contains("[other]"));

    // Error paths for run_change_size_set: quality is a file (create_dir_all err) and thresholds.toml is a dir (write err)
    let bad_dir = temp_repo("cs-set-err");
    write_file(&bad_dir, "quality", "not-a-dir\n");
    assert!(
        run_change_size_set(
            &bad_dir,
            &SetCeilingsOptions {
                decision_points: Some(1),
                ..SetCeilingsOptions::default()
            }
        )
        .is_err()
    );
    let _ = fs::remove_file(bad_dir.join("quality"));
    let _ = fs::create_dir_all(bad_dir.join("quality/thresholds.toml"));
    assert!(
        run_change_size_set(
            &bad_dir,
            &SetCeilingsOptions {
                decision_points: Some(1),
                ..SetCeilingsOptions::default()
            }
        )
        .is_err()
    );
    let _ = fs::remove_dir_all(&bad_dir);

    // Suppressions with no commits (base = None) and Exclude in worktree (covers now_spec.excludes fallback)
    let supp_now = temp_repo("supp-now-excl");
    init_repo(&supp_now);
    write_file(
        &supp_now,
        "docs/process/binding.md",
        "## Suppressions\n\n- Exclude: `tests/**`, `docs/**`\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| `skip` | `SKIP_ME` | `never` |\n",
    );
    write_file(&supp_now, "tests/t.rs", "SKIP_ME\n");
    assert!(run_suppressions(&supp_now, &DiffGateOptions::default()).passed);
    let _ = fs::remove_dir_all(&supp_now);

    // Pre-deployed exemption when binding says "none (not yet deployed)"
    let pre_dep = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(pre_dep.passed);
    assert!(pre_dep.format_text().contains("pre-deployed"));

    // 3. comments --record: refused on non-whole scope, refused without binding plugin pin, records owed on whole scope
    let refused_scope = run_comments_records(
        &dir,
        "src/app.py\t2\tline\t# bad\n",
        &CommentsRecordsOptions {
            base: Some(String::from("main")),
            changed: false,
            record: true,
            paths: Vec::new(),
        },
    );
    assert!(!refused_scope.passed);
    assert!(refused_scope.format_text().contains("comments: refused:"));

    write_file(
        &dir,
        "docs/process/binding.md",
        concat!(
            "# Binding\n\n- Ratchet plugin: 0.29.0 at 0000000000000000000000000000000000000000\n",
            "## Comments\n\n| Files | Comments |\n| --- | --- |\n| `src/**/*.py` | listed |\n",
        ),
    );
    let rec_ok = run_comments_records(
        &dir,
        "src/app.py\t2\tcomment\t# prose\n",
        &CommentsRecordsOptions {
            base: Some(String::from("main")),
            changed: true,
            record: true,
            paths: Vec::new(),
        },
    );
    assert!(rec_ok.passed, "{}", rec_ok.format_text());
    assert!(dir.join("quality/owed.toml").is_file());
    // Re-running with already-excused entry exercises !excused == false branch
    let rec_dup = run_comments_records(
        &dir,
        "src/app.py\t2\tcomment\t# prose\n",
        &CommentsRecordsOptions {
            base: Some(String::from("main")),
            changed: true,
            record: true,
            paths: Vec::new(),
        },
    );
    assert!(rec_dup.passed);

    let rec_none = run_comments_records(
        &dir,
        "",
        &CommentsRecordsOptions {
            base: Some(String::from("main")),
            changed: true,
            record: true,
            paths: Vec::new(),
        },
    );
    assert!(rec_none.passed);

    // Placeholder plugin pin refuses --record
    write_file(
        &dir,
        "docs/process/binding.md",
        "# Binding\n\n- Ratchet plugin: <version>\n\n## Comments\n\n| Files | Comments |\n| --- | --- |\n| `src/**/*.py` | listed |\n",
    );
    let no_pin = run_comments_records(
        &dir,
        "src/app.py\t2\tcomment\t# prose\n",
        &CommentsRecordsOptions {
            base: Some(String::from("main")),
            changed: true,
            record: true,
            paths: Vec::new(),
        },
    );
    assert!(!no_pin.passed);
    assert!(no_pin.format_text().contains("plugin version"));

    // Ledger write error when quality/owed.toml is a directory
    let _ = fs::remove_file(dir.join("quality/owed.toml"));
    let _ = fs::create_dir_all(dir.join("quality/owed.toml"));
    write_file(
        &dir,
        "docs/process/binding.md",
        "# Binding\n\n- Ratchet plugin: 0.29.0 at 0000000000000000000000000000000000000000\n\n## Comments\n\n| Files | Comments |\n| --- | --- |\n| `src/**/*.py` | listed |\n",
    );
    let write_err = run_comments_records(
        &dir,
        "src/app.py\t2\tcomment\t# prose\n",
        &CommentsRecordsOptions {
            base: Some(String::from("main")),
            changed: true,
            record: true,
            paths: Vec::new(),
        },
    );
    assert!(!write_err.passed);
    let _ = fs::remove_dir_all(dir.join("quality/owed.toml"));

    write_file(
        &dir,
        "docs/process/binding.md",
        "# Binding\n\n- Ratchet plugin: 0.29.0 at 0000000000000000000000000000000000000000\n",
    );
    let no_sec = run_comments_records(
        &dir,
        "src/app.py\t2\tcomment\t# prose\n",
        &CommentsRecordsOptions {
            base: Some(String::from("main")),
            changed: true,
            record: true,
            paths: Vec::new(),
        },
    );
    assert!(!no_sec.passed);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multiset_ratchet_diff_unit_renames_splits_and_isolation() {
    use super::ops::{
        FileLineage, MultisetDebtItem, MultisetDebtKey, evaluate_multiset_ratchet_diff,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let item = |rule: &str, file: &str, sym: &str, mag: f64| MultisetDebtItem {
        key: MultisetDebtKey {
            rule: String::from(rule),
            canonical_file: String::from(file),
            symbol_or_def: String::from(sym),
        },
        magnitude: mag,
    };

    let v_cross = evaluate_multiset_ratchet_diff(
        &[
            item("allow", "src/a.rs", "old_fn", 1.0),
            item("allow", "src/z.rs", "zero", 0.0),
        ],
        &[
            item("allow", "src/b.rs", "new_fn", 1.0),
            item("allow", "src/z.rs", "zero", 0.0),
        ],
        &FileLineage::default(),
    );
    assert_eq!(v_cross.len(), 1);
    assert_eq!(v_cross[0].display_file, "src/b.rs");

    let mut renames = BTreeMap::new();
    renames.insert(String::from("src/mid.rs"), String::from("src/orig.rs"));
    renames.insert(String::from("src/final.rs"), String::from("src/mid.rs"));
    let lineage_rename = FileLineage {
        renames,
        shrunk_parents: BTreeSet::new(),
    };
    let v_renamed = evaluate_multiset_ratchet_diff(
        &[item("allow", "src/orig.rs", "helper", 2.0)],
        &[item("allow", "src/final.rs", "helper", 2.0)],
        &lineage_rename,
    );
    assert_eq!(v_renamed.len(), 0);

    let mut shrunk = BTreeSet::new();
    for path in [
        "src/foo.rs",
        "src/bar/mod.rs",
        "mod.rs",
        "justfile",
        ".gitignore",
        "root.rs",
    ] {
        shrunk.insert(String::from(path));
    }
    let lineage_split = FileLineage {
        renames: BTreeMap::new(),
        shrunk_parents: shrunk,
    };
    let v_split_ok = evaluate_multiset_ratchet_diff(
        &[
            item("allow", "src/foo.rs", "alpha", 1.0),
            item("allow", "src/foo.rs", "legacy_a", 1.0),
            item("allow", "src/foo.rs", "legacy_b", 1.0),
            item("allow", "src/bar/mod.rs", "beta", 1.0),
            item("allow", "root.rs", "gamma", 1.0),
        ],
        &[
            item("allow", "src/foo/alpha.rs", "alpha", 1.0),
            item("allow", "src/foo/part_b.rs", "split_piece", 1.0),
            item("allow", "src/bar/beta.rs", "beta", 1.0),
            item("allow", "root/gamma.rs", "gamma", 1.0),
        ],
        &lineage_split,
    );
    assert_eq!(v_split_ok.len(), 0, "{v_split_ok:?}");

    let v_split_excess = evaluate_multiset_ratchet_diff(
        &[item("allow", "src/foo.rs", "alpha", 1.0)],
        &[
            item("allow", "src/foo/alpha.rs", "alpha", 1.0),
            item("allow", "src/foo/extra.rs", "extra", 1.0),
        ],
        &lineage_split,
    );
    assert_eq!(v_split_excess.len(), 1);
    assert_eq!(v_split_excess[0].display_file, "src/foo/extra.rs");
}

#[test]
fn multiset_ratchet_diff_git_suppressions_and_lowered_e2e() {
    let dir = temp_repo("multiset-e2e");
    init_repo(&dir);
    write_file(
        &dir,
        "docs/process/binding.md",
        "## Suppressions\n\n| Kind | Pattern | Rule |\n| --- | --- | --- |\n| rust-allow | `#\\[allow\\(` | rises |\n| py-noqa | `# noqa` | rises |\n",
    );
    write_file(&dir, "scripts/plain.py", "y = 0\nx = 1 # noqa\n");
    write_file(
        &dir,
        "src/foo.rs",
        "#[allow(dead_code)]\npub fn alpha() {}\n#[allow(dead_code)]\npub fn beta() {}\npub fn stay() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n",
    );
    write_file(
        &dir,
        "src/other.rs",
        concat!(
            "#![allow(dead_code)]\n",
            "pub struct Widget<T>(pub T);\n",
            "#[allow(dead_code)]\n",
            "// stacked comment\n",
            "#[inline]\n",
            "impl<T> Widget<T> { pub fn make(v: T) -> Self { Self(v) } }\n",
            "#[allow(dead_code)]\n",
            "impl Widget<u8> { pub fn byte(&self) -> u8 { self.0 } }\n",
            "pub fn inline_allow() { #[allow(dead_code)] let _x = 1; }\n",
            "pub fn enclosing() {\n",
            "    #[allow(dead_code)]\n",
            "    let _local = 2;\n",
            "}\n",
        ),
    );
    write_file(
        &dir,
        "src/renameme.rs",
        "#[allow(dead_code)]\npub fn moved_fn() -> i32 { 7 }\n",
    );
    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\nproduct_lines = 500\nproduct_files = 10\n\n[rust.coverage.core]\nline = 95.0\n",
    );
    commit_all(&dir, "feat(core): seed suppressions and thresholds");
    git(&dir, &["checkout", "-q", "-b", "feat/split"]);
    git(&dir, &["mv", "src/renameme.rs", "src/renamed.rs"]);

    write_file(&dir, "src/foo.rs", "pub fn stay() {}\n");
    write_file(
        &dir,
        "src/foo/alpha.rs",
        "#[allow(dead_code)]\npub fn alpha() {}\n",
    );
    write_file(
        &dir,
        "src/foo/beta.rs",
        "#[allow(dead_code)]\npub fn beta() {}\n",
    );
    write_file(&dir, "src/other.rs", "pub fn drop_me() {}\n");
    write_file(&dir, "scripts/plain.py", "y = 2\nx = 1 # noqa\n");
    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\ndecision_points = 40\narchitecture_parts = 4\n\n[rust.coverage.core]\nline = 95.0\n",
    );
    assert!(
        run_suppressions(&dir, &DiffGateOptions::default()).passed,
        "{}",
        run_suppressions(&dir, &DiffGateOptions::default()).format_text()
    );
    assert!(
        run_ratchet_lowered(&dir, &LoweredOptions::default()).passed,
        "{}",
        run_ratchet_lowered(&dir, &LoweredOptions::default()).format_text()
    );

    write_file(
        &dir,
        "src/unrelated.rs",
        "#[allow(dead_code)]\npub fn sneak<T>() {}\n",
    );
    let sneaked = run_suppressions(&dir, &DiffGateOptions::default());
    assert!(!sneaked.passed);
    assert!(sneaked.format_text().contains("src/unrelated.rs (sneak)"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn expires_markers_accept_valid_and_reject_unborn_expired() {
    let dir = temp_repo("expires-valid");
    init_repo(&dir);
    let today = SimpleDate::parse_iso("2026-05-01");
    assert_eq!(
        today.map(SimpleDate::to_epoch_days),
        Some(
            SimpleDate {
                year: 2026,
                month: 5,
                day: 1
            }
            .to_epoch_days()
        )
    );

    write_file(
        &dir,
        "src/init.rs",
        "// TODO expires: 2026-04-01 (#9)\npub fn f() {}\n",
    );
    let unborn_fail = run_markers(
        &dir,
        &DiffGateOptions {
            base: None,
            staged: false,
            today,
        },
    );
    assert!(!unborn_fail.passed);
    assert!(
        unborn_fail
            .format_text()
            .contains("expired before 2026-05-01")
    );

    write_file(
        &dir,
        "src/init.rs",
        concat!(
            "// workaround expires: 2026-08-01 (#10)\n",
            "// second baseline expires: 2026-08-15 (#11)\n",
            "// unexpires: 2020-01-01\n",
            "pub fn parser() -> &'static str { \"esc \\\"q\\\"\" } // ok expires: 2026-05-15 (#12)\n",
        ),
    );
    write_file(
        &dir,
        "scripts/helper.py",
        "x = 1 # py expires: 2026-05-20 (#13)\n",
    );
    write_file(&dir, ".ratchet/skip.txt", "expires: 2020-01-01\n");
    write_file(
        &dir,
        "docs/guide.md",
        "Syntax: `expires: YYYY-MM-DD (#123)`\n",
    );
    commit_all(&dir, "feat(core): baseline with pre-existing marker");
    git(&dir, &["checkout", "-q", "-b", "feat/exp"]);

    let base_ok = run_markers(
        &dir,
        &DiffGateOptions {
            base: Some(String::from("main")),
            staged: false,
            today,
        },
    );
    assert!(base_ok.passed, "{}", base_ok.format_text());

    write_file(
        &dir,
        "src/valid.rs",
        "/* temporary shim expires: 2026-05-25 (#42) */\npub fn ok() {}\n",
    );
    let valid_ok = run_markers(
        &dir,
        &DiffGateOptions {
            base: Some(String::from("main")),
            staged: false,
            today,
        },
    );
    assert!(valid_ok.passed, "{}", valid_ok.format_text());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn expires_markers_handle_non_git_directory() {
    let today = SimpleDate::parse_iso("2026-05-01");
    let nogit = temp_repo("expires-nogit");
    write_file(&nogit, ".ratchet/ignored.txt", "expires: 2020-01-01\n");
    write_file(
        &nogit,
        "src/ok.rs",
        "// future expires: 2026-05-10 (#5)\npub fn ok() {}\n",
    );
    assert!(
        run_markers(
            &nogit,
            &DiffGateOptions {
                base: None,
                staged: false,
                today,
            }
        )
        .passed
    );
    let _ = fs::remove_dir_all(&nogit);
}

#[test]
fn expires_markers_reject_over_30_days_past_missing_issue_and_bad_date() {
    let dir = temp_repo("expires-invalid");
    init_repo(&dir);
    let today = SimpleDate::parse_iso("2026-05-01");
    write_file(&dir, "src/init.rs", "pub fn init() {}\n");
    commit_all(&dir, "feat(core): baseline");
    git(&dir, &["checkout", "-q", "-b", "feat/exp"]);

    write_file(
        &dir,
        "src/bad.rs",
        concat!(
            "// shim expires: 2026-06-15 (#43)\n",
            "// shim expires: 2026-04-30 (#44)\n",
            "// shim expires: 2026-05-10\n",
            "// shim expires: 2026-05-10 (#0)\n",
            "// shim expires: tomorrow (#45)\n",
        ),
    );
    write_file(&dir, "config.toml", "# waiver expires: 2026-05-12 (#abc)\n");
    git(&dir, &["add", "src/bad.rs", "config.toml"]);

    for staged in [false, true] {
        let res = run_markers(
            &dir,
            &DiffGateOptions {
                base: Some(String::from("main")),
                staged,
                today,
            },
        );
        assert!(!res.passed);
        let txt = res.format_text();
        assert!(
            txt.contains("exceeds 30-day limit from 2026-05-01"),
            "{txt}"
        );
        assert!(txt.contains("expired before 2026-05-01"), "{txt}");
        assert!(
            txt.contains("lacks required `(#<issue>)` reference"),
            "{txt}"
        );
        assert!(txt.contains("invalid `expires:` date"), "{txt}");
    }

    write_file(
        &dir,
        "src/bad.rs",
        "// future shim expires: 2099-12-31 (#88)\n",
    );
    write_file(&dir, "config.toml", "clean = true\n");
    commit_all(&dir, "chore: add far-future expires");
    let committed_over_30 = run_markers(
        &dir,
        &DiffGateOptions {
            base: Some(String::from("main")),
            staged: false,
            today: None,
        },
    );
    assert!(!committed_over_30.passed);
    assert!(
        committed_over_30
            .format_text()
            .contains("exceeds 30-day limit")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn expires_markers_accept_unclosed_utf8_raw_strings_and_config_keys() {
    let dir = temp_repo("expires-edge-ok");
    init_repo(&dir);
    let today = SimpleDate::parse_iso("2026-05-01");
    write_file(&dir, "src/init.rs", "pub fn init() {}\n");
    commit_all(&dir, "feat(core): baseline");
    git(&dir, &["checkout", "-q", "-b", "feat/edge"]);

    write_file(
        &dir,
        "src/unclosed.rs",
        concat!(
            "/* shim expires: 2026-05-15 (#12) —\n",
            " */\n",
            "/* temporary shim expires: 2026-05-15 (#42)\n",
            " */\n",
            "pub const HDR: &str = r#\"Expires: 0\"#;\n",
            "pub const RAW2: &str = r#\"line1 \" // expires: 2020-01-01 (#1)\"#;\n",
            "pub const UNCLOSED_RAW: &str = r#\"\n",
            "expires: 2020-01-01\n",
            "\"#;\n",
        ),
    );
    write_file(
        &dir,
        "src/client.ts",
        "export const msg = 'expires: 2020-01-01'; // ok expires: 2026-05-10 (#7)\n",
    );
    write_file(
        &dir,
        "openapi.yaml",
        "schema:\n  expires: 3600\n  note: it's fine\n",
    );
    write_file(&dir, "settings.yml", "expires: true\n");
    write_file(&dir, "app.toml", "expires = \"string\"\n");
    write_file(&dir, "payload.json", "{\"expires\": 3600}\n");
    write_file(&dir, "schema.sql", "SELECT 'expires: 3600';\n");
    write_file(&dir, "index.html", "<meta content=\"expires: true\">\n");
    write_file(&dir, "feed.xml", "<item>expires: string</item>\n");
    write_file(
        &dir,
        "Dockerfile",
        "FROM scratch\n# ok expires: 2026-05-15 (#8)\n",
    );
    write_file(
        &dir,
        "Makefile",
        "all:\n\t@true\n# ok expires: 2026-05-15 (#9)\n",
    );
    write_file(&dir, "plain", "expires: 3600\n");

    let clean = run_markers(
        &dir,
        &DiffGateOptions {
            base: Some(String::from("main")),
            staged: false,
            today,
        },
    );
    assert!(clean.passed, "{}", clean.format_text());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn expires_markers_reject_multiline_continuations_lifetimes_and_hash_comments() {
    let dir = temp_repo("expires-edge-bad");
    init_repo(&dir);
    let today = SimpleDate::parse_iso("2026-05-01");
    write_file(&dir, "src/init.rs", "pub fn init() {}\n");
    commit_all(&dir, "feat(core): baseline");
    git(&dir, &["checkout", "-q", "-b", "feat/edge"]);

    write_file(
        &dir,
        "src/multiline_bad.rs",
        concat!(
            "/*\n",
            " * expired continuation expires: 2020-01-01 (#21)\n",
            " */\n",
            "pub fn borrow<'a>(s: &'a str) -> &'a str { s } // don't forget expires: 2020-01-02 (#22)\n",
        ),
    );
    write_file(
        &dir,
        "openapi.yaml",
        "schema:\n  expires: 3600\n  # expires: 2020-01-03 (#23)\n",
    );
    write_file(
        &dir,
        "app.toml",
        "expires = 3600\n# expires: 2020-01-04 (#24)\n",
    );
    write_file(&dir, "payload.json", "{\"expires\": 3600}\n");
    git(
        &dir,
        &[
            "add",
            "src/multiline_bad.rs",
            "openapi.yaml",
            "app.toml",
            "payload.json",
        ],
    );

    for staged in [false, true] {
        let bad = run_markers(
            &dir,
            &DiffGateOptions {
                base: Some(String::from("main")),
                staged,
                today,
            },
        );
        assert!(!bad.passed);
        let txt = bad.format_text();
        assert!(txt.contains("src/multiline_bad.rs:2:"), "{txt}");
        assert!(txt.contains("src/multiline_bad.rs:4:"), "{txt}");
        assert!(txt.contains("openapi.yaml:3:"), "{txt}");
        assert!(txt.contains("app.toml:2:"), "{txt}");
        assert!(!txt.contains("openapi.yaml:2:"), "{txt}");
        assert!(!txt.contains("payload.json"), "{txt}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn decision_points_exclude_rust_try_operator_and_count_ternary_and_coalesce() {
    use super::guard_diff::{ChangeSizeOptions, count_decision_points, run_change_size};

    assert_eq!(count_decision_points("let x = foo()?;"), 0);
    assert_eq!(count_decision_points("let x = foo()? + bar::baz();"), 0);
    assert_eq!(count_decision_points("let x = cond ? a::b : c::d;"), 1);
    assert_eq!(
        count_decision_points("let x: Result<i32, E> = a?.b()?.c()?;"),
        0
    );
    assert_eq!(
        count_decision_points("Foo { a: bar()?, b: std::path::Path::new(s) }"),
        0
    );
    assert_eq!(count_decision_points("let x = a ?? b;"), 1);
    assert_eq!(count_decision_points("let x = cond ? left : right;"), 1);
    assert_eq!(
        count_decision_points("if a && b || c { match x? { _ => 1 } }"),
        4
    );

    let dir = temp_repo("change-size-tabs-else");
    init_repo(&dir);
    write_file(&dir, "src/lib.rs", "pub fn f(x: i32) -> i32 {\n\tx\n}\n");
    commit_all(&dir, "feat(core): seed");
    git(&dir, &["checkout", "-q", "-b", "feat/tabs"]);
    write_file(
        &dir,
        "src/lib.rs",
        "pub fn f(x: i32) -> i32 {\n\t\tif x > 0 {\n\t\t\tx\n\t\t} else {\n\t\t\t0\n\t\t}\n}\n",
    );
    let out = run_change_size(&dir, &ChangeSizeOptions::default());
    assert!(out.passed, "{}", out.format_text());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn change_size_within_deployed_ceilings_and_repeated_boolean_operators() {
    let dir = temp_repo("change-size-within-ceilings");
    init_repo(&dir);
    write_file(
        &dir,
        "docs/process/binding.md",
        "# Binding\n\n- Life events: `deployed`\n",
    );
    write_file(
        &dir,
        "quality/thresholds.toml",
        "[ceilings.change]\ndecision_points = 100\ncognitive_delta = 100\nhalstead_bugs_delta = 10.0\narchitecture_parts = 10\n",
    );
    write_file(&dir, "src/lib.rs", "pub fn f() -> bool {\n    true\n}\n");
    commit_all(&dir, "feat(core): seed deployed repo");
    git(&dir, &["checkout", "-q", "-b", "feat/within"]);

    write_file(
        &dir,
        "src/lib.rs",
        "pub fn f(a: bool, b: bool, c: bool, d: bool, e: bool) -> bool {\n    if a && b && c || d || e {\n        return true;\n    }\n    false\n}\n",
    );
    let (report, outcome) = super::guard_diff::evaluate_change_size(
        &dir,
        &ChangeSizeOptions {
            strict: true,
            ..ChangeSizeOptions::default()
        },
    );
    assert!(outcome.passed, "{}", outcome.format_text());
    assert_eq!(report.cognitive_delta(), 3);
    assert!(!outcome.format_text().contains("over autonomous ceiling"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn base_expires_ignores_malformed_entries_and_parsers_handle_edge_lines() {
    let dir = temp_repo("expires-base-malformed");
    init_repo(&dir);
    let today = SimpleDate::parse_iso("2026-05-01");
    write_file(
        &dir,
        "src/init.rs",
        concat!(
            "// broken expires: not-a-date\n",
            "// grandfathered expires: 2026-08-01 (#10)\n",
            "pub fn f() {}\n",
        ),
    );
    commit_all(&dir, "feat(core): seed base expires");
    git(&dir, &["checkout", "-q", "-b", "feat/clean-malformed"]);
    write_file(
        &dir,
        "src/init.rs",
        concat!(
            "// grandfathered expires: 2026-08-01 (#10)\n",
            "pub fn f() {}\n",
        ),
    );
    let outcome = run_markers(
        &dir,
        &DiffGateOptions {
            base: Some(String::from("main")),
            staged: false,
            today,
        },
    );
    assert!(outcome.passed, "{}", outcome.format_text());
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(
        super::markers::parse_grep_hit_line("src/a.rs:12:code", None),
        Some(("src/a.rs", 12))
    );
    assert_eq!(
        super::markers::parse_grep_hit_line("HEAD:src/a.rs:12:code", Some("HEAD")),
        Some(("src/a.rs", 12))
    );
    assert_eq!(super::markers::parse_grep_hit_line("nocolon", None), None);
    assert_eq!(
        super::markers::parse_grep_hit_line("src/a.rs:nocolon", None),
        None
    );
    assert_eq!(
        super::markers::parse_grep_hit_line("src/a.rs:notnum:code", None),
        None
    );

    let (renames, shrunk) = super::ops::parse_name_status_z(
        "R100\0old.rs\0new.rs\0C100\0src.rs\0copy.rs\0D\0del.rs\0M\0mod.rs\0",
    );
    assert_eq!(renames.get("new.rs").map(String::as_str), Some("old.rs"));
    assert!(!renames.contains_key("copy.rs"));
    assert!(shrunk.contains("del.rs"));
}
