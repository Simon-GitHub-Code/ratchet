use std::fs;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ratchet_core::{JsonValue, parse_json};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ratchet")
}

fn daemon_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ratchetd")
}

fn temp_repo(name: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "ratchet-cli-int-{name}-{}-{nanos}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(full, content);
}

#[test]
fn cli_binary_version_help_self_check_and_usage() -> Result<(), Box<dyn std::error::Error>> {
    let version = Command::new(bin()).arg("--version").output()?;
    assert!(version.status.success());
    let version_out = String::from_utf8(version.stdout)?;
    assert!(version_out.starts_with("ratchet "));
    assert!(version_out.contains(ratchet_core::VERSION));
    assert!(version_out.contains(ratchet_core::TARGET));

    let version_json = Command::new(bin()).args(["version", "--json"]).output()?;
    assert!(version_json.status.success());
    let json_out = String::from_utf8(version_json.stdout)?;
    assert_eq!(json_out.trim(), ratchet_cli::version_json());

    let help = Command::new(bin()).arg("--help").output()?;
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout)?.contains("Usage: ratchet <command>"));

    let check = Command::new(bin()).arg("self-check").output()?;
    assert!(check.status.success());
    assert!(String::from_utf8(check.stdout)?.contains("self-check ok"));

    let unknown = Command::new(bin()).arg("unknown-subcommand").output()?;
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8(unknown.stderr)?.contains("unknown command 'unknown-subcommand'"));

    let daemon_ver = Command::new(daemon_bin()).arg("--version").output()?;
    assert!(daemon_ver.status.success());
    assert!(String::from_utf8(daemon_ver.stdout)?.starts_with("ratchetd "));

    let daemon_help = Command::new(daemon_bin()).arg("--help").output()?;
    assert!(daemon_help.status.success());
    assert!(String::from_utf8(daemon_help.stdout)?.contains("Usage: ratchetd"));
    Ok(())
}

#[test]
fn ratchetd_binary_end_to_end_warm_check_and_tui() -> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_repo("daemon-e2e");
    write_file(
        &dir,
        "crates/a/Cargo.toml",
        "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\n",
    );
    write_file(&dir, "crates/a/src/lib.rs", "pub const A: u32 = 1;\n");
    write_file(
        &dir,
        "crates/b/Cargo.toml",
        "[package]\nname = \"pkg-b\"\nversion = \"0.1.0\"\n",
    );
    write_file(&dir, "crates/b/src/lib.rs", "pub const B: u32 = 1;\n");
    write_file(
        &dir,
        "ratchet.toml",
        r#"
[project]
name = "e2e-daemon"
schema_version = 1

[ceilings]
tier0_seconds = 10

[[gate]]
name = "gate-a"
tier = "0"
command = "echo live-a"
paths = ["crates/a/**"]

[[gate]]
name = "gate-b"
tier = "0"
command = "echo live-b"
paths = ["crates/b/**"]
"#,
    );
    write_file(
        &dir,
        "quality/owed.toml",
        "[[owed]]\nrule = \"comments\"\npath = \"a.py\"\nproblem = \"trim\"\nsince = \"0.28.0\"\n",
    );
    write_file(
        &dir,
        ".ratchet/events.tsv",
        "date\tevent\tsign\tanswer\n2026-12-10\tguard\tguards/manifest.toml\tdeny\n",
    );

    let sock = dir.join(".ratchet/ratchetd.sock");
    let pid = dir.join(".ratchet/ratchetd.pid");

    let start = Command::new(bin())
        .current_dir(&dir)
        .args(["daemon", "start", "--no-watch"])
        .output()?;
    assert!(
        start.status.success(),
        "daemon start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    assert!(sock.exists());
    assert!(pid.exists());

    let cold = Command::new(bin())
        .current_dir(&dir)
        .args(["check"])
        .output()?;
    assert!(cold.status.success());
    let cold_out = String::from_utf8(cold.stdout)?;
    assert!(cold_out.contains("[gate-a:stdout] live-a"));
    assert!(cold_out.contains("0 cached"));

    let warm_start = Instant::now();
    let warm = Command::new(bin())
        .current_dir(&dir)
        .args(["check", "--json"])
        .output()?;
    let warm_elapsed_ms = warm_start.elapsed().as_millis();
    assert!(warm.status.success());
    let warm_out = String::from_utf8(warm.stdout)?;
    assert!(warm_out.contains("\"cache_hits\":2"));
    assert!(warm_out.contains("\"cache_misses\":0"));
    assert!(
        warm_elapsed_ms < 100,
        "warm ratchet check took {warm_elapsed_ms}ms (>= 100ms)"
    );

    write_file(&dir, "crates/b/src/lib.rs", "pub const B: u32 = 2;\n");
    let inc = Command::new(bin())
        .current_dir(&dir)
        .args(["check", "--json"])
        .output()?;
    assert!(inc.status.success());
    let inc_out = String::from_utf8(inc.stdout)?;
    assert!(inc_out.contains("\"cache_hits\":1"));
    assert!(inc_out.contains("\"cache_misses\":1"));

    let tui = Command::new(bin())
        .current_dir(&dir)
        .args(["tui", "--once", "--no-ansi"])
        .output()?;
    assert!(tui.status.success());
    let tui_out = String::from_utf8(tui.stdout)?;
    assert!(tui_out.contains("1. Live Gate Gantt / Timings"));
    assert!(tui_out.contains("2. Ceiling Headroom"));
    assert!(tui_out.contains("3. Cache Hit Rates"));
    assert!(tui_out.contains("4. Active Owed Items"));
    assert!(tui_out.contains("5. Live Guard Decisions"));

    let tui_json = Command::new(bin())
        .current_dir(&dir)
        .args(["tui", "--once", "--json"])
        .output()?;
    assert!(tui_json.status.success());
    assert!(String::from_utf8(tui_json.stdout)?.contains("\"daemon_running\":true"));

    let stop = Command::new(bin())
        .current_dir(&dir)
        .args(["daemon", "stop"])
        .output()?;
    assert!(stop.status.success());
    assert!(!sock.exists());
    assert!(!pid.exists());

    let auto = Command::new(bin())
        .current_dir(&dir)
        .args(["check", "--daemon", "--json"])
        .output()?;
    assert!(auto.status.success());
    assert!(String::from_utf8(auto.stdout)?.contains("\"cache_hits\":2"));
    let stop2 = Command::new(bin())
        .current_dir(&dir)
        .args(["daemon", "stop"])
        .output()?;
    assert!(stop2.status.success());
    assert!(!sock.exists());
    assert!(!pid.exists());

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

fn git_ok(dir: &Path, args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Ratchet Test")
        .env("GIT_AUTHOR_EMAIL", "test@ratchet.local")
        .env("GIT_COMMITTER_NAME", "Ratchet Test")
        .env("GIT_COMMITTER_EMAIL", "test@ratchet.local")
        .status()?;
    assert!(status.success(), "git {args:?} failed");
    Ok(())
}

fn fleet_app_entry(
    parent: &Path,
    versions_dir: &Path,
    fake_home: &Path,
) -> Result<JsonValue, Box<dyn std::error::Error>> {
    let out = Command::new(bin())
        .args(["fleet", "--root"])
        .arg(parent)
        .arg("--versions-dir")
        .arg(versions_dir)
        .arg("--json")
        .env("HOME", fake_home)
        .env_remove("RATCHET_VERSIONS_DIR")
        .env_remove("RATCHET_BIN_CACHE_DIR")
        .output()?;
    assert!(
        out.status.success(),
        "fleet failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed = parse_json(&String::from_utf8(out.stdout)?)?;
    let local_repos = parsed
        .get("local_repos")
        .and_then(JsonValue::as_array)
        .ok_or("missing local_repos array")?;
    local_repos
        .iter()
        .find(|r| r.get("name").and_then(JsonValue::as_str) == Some("app"))
        .cloned()
        .ok_or_else(|| "app repo missing from fleet report".into())
}

#[test]
fn upgrade_lock_recovery_and_fleet_health() -> Result<(), Box<dyn std::error::Error>> {
    let parent = temp_repo("fleet-lock");
    let fake_home = parent.join("home");
    let versions_dir = fake_home.join(".ratchet/versions");
    let repo = parent.join("app");
    fs::create_dir_all(&versions_dir)?;
    fs::create_dir_all(repo.join(".ratchet/reports"))?;

    write_file(
        &repo,
        "ratchet.toml",
        &format!(
            "[project]\nname = \"app\"\nschema_version = 1\nratchet_version = \"{}\"\n\n[[gate]]\nname = \"ok\"\ntier = \"0\"\ncommand = \"echo ok\"\n",
            ratchet_core::VERSION
        ),
    );
    let lock_path = repo.join(".ratchet/reports/tier0-1of1.lock");
    fs::write(&lock_path, "")?;
    let stale_time = SystemTime::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or(UNIX_EPOCH);
    fs::File::options()
        .write(true)
        .open(&lock_path)?
        .set_modified(stale_time)?;

    let app_before = fleet_app_entry(&parent, &versions_dir, &fake_home)?;
    assert_eq!(
        app_before
            .get("broken_pin_cache")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let locks_before: Vec<&str> = app_before
        .get("active_locks")
        .and_then(JsonValue::as_array)
        .map(|items| items.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    assert!(
        locks_before.contains(&"reports/tier0-1of1.lock (stale)"),
        "expected stale lock in {locks_before:?}"
    );

    let start = Instant::now();
    let report_out = Command::new(bin())
        .args(["ci", "report", "tier0", "--root"])
        .arg(&repo)
        .args([
            "--produce",
            "sh -c 'echo ok > out.txt'",
            "--path",
            "out.txt",
        ])
        .env("SHARD", "1")
        .env("SHARDS", "1")
        .output()?;
    let elapsed = start.elapsed();
    assert!(
        report_out.status.success(),
        "ci report failed: {}",
        String::from_utf8_lossy(&report_out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "ci report took {elapsed:?} reclaiming stale lock"
    );
    assert!(repo.join("out.txt").is_file());
    assert!(!lock_path.exists());

    let app_after = fleet_app_entry(&parent, &versions_dir, &fake_home)?;
    let locks_after = app_after
        .get("active_locks")
        .and_then(JsonValue::as_array)
        .map_or(1, <[_]>::len);
    assert_eq!(locks_after, 0);

    let _ = fs::remove_dir_all(&parent);
    Ok(())
}

#[test]
fn migrate_audit_and_guard_bin_cache() -> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_repo("migrate-audit-guard");
    let fake_home = dir.join("home");
    fs::create_dir_all(&fake_home)?;

    write_file(
        &dir,
        "docs/process/binding.md",
        "# Binding\n\n## Gates\n\n| Gate | Kind | Tier | Scope | Command |\n| --- | --- | --- | --- | --- |\n| check-shebang | bash | 0 | config | `just check-shebang` |\n",
    );
    write_file(
        &dir,
        "justfile",
        "check-shebang:\n    #!/usr/bin/env bash\n    set -euo pipefail\n    echo ok\n",
    );

    let migrate = Command::new(bin())
        .current_dir(&dir)
        .args(["migrate", "--apply"])
        .output()?;
    assert!(
        migrate.status.success(),
        "migrate failed: {}",
        String::from_utf8_lossy(&migrate.stderr)
    );
    let toml_text = fs::read_to_string(dir.join("ratchet.toml"))?;
    assert!(toml_text.contains("command = \"just check-shebang\""));

    let audit_ok = Command::new(bin())
        .current_dir(&dir)
        .args(["audit", "--json"])
        .output()?;
    assert!(
        audit_ok.status.success(),
        "audit failed: {}",
        String::from_utf8_lossy(&audit_ok.stdout)
    );
    let audit_ok_json = parse_json(&String::from_utf8(audit_ok.stdout)?)?;
    assert_eq!(
        audit_ok_json.get("ok").and_then(JsonValue::as_bool),
        Some(true)
    );

    write_file(
        &dir,
        "ratchet.toml",
        "[project]\nname = \"bad-cmd\"\nschema_version = 1\n\n[[gate]]\nname = \"noop\"\ntier = \"0\"\ncommand = \"#!/usr/bin/env bash\"\n",
    );
    let audit_bad = Command::new(bin())
        .current_dir(&dir)
        .args(["audit", "--json"])
        .output()?;
    assert!(!audit_bad.status.success());
    let audit_bad_out = String::from_utf8(audit_bad.stdout)?;
    let audit_bad_json = parse_json(&audit_bad_out)?;
    assert_eq!(
        audit_bad_json.get("ok").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(audit_bad_out.contains("starts with '#'"));

    let target_bin = fake_home.join(".ratchet/bin/1.0.3/linux-x86_64/ratchet");
    let payload = JsonValue::Object(vec![
        (
            String::from("tool_name"),
            JsonValue::Str(String::from("Write")),
        ),
        (
            String::from("tool_input"),
            JsonValue::Object(vec![
                (
                    String::from("file_path"),
                    JsonValue::Str(target_bin.to_string_lossy().into_owned()),
                ),
                (String::from("content"), JsonValue::Str(String::from("bad"))),
            ]),
        ),
        (
            String::from("cwd"),
            JsonValue::Str(dir.to_string_lossy().into_owned()),
        ),
    ])
    .to_json();

    let mut child = Command::new(bin())
        .current_dir(&dir)
        .args(["hook", "pre-tool", "--format", "claude"])
        .env("HOME", &fake_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload.as_bytes())?;
    }
    let hook_out = child.wait_with_output()?;
    assert!(hook_out.status.success());
    let hook_stdout = String::from_utf8(hook_out.stdout)?;
    assert!(
        hook_stdout.contains("\"permissionDecision\":\"deny\""),
        "expected deny for bin cache write, got: {hook_stdout}"
    );

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn check_report_flows_into_stats_since_days_and_tui() -> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_repo("report-stats-tui");
    let empty_telemetry = dir.join("global-telemetry");
    fs::create_dir_all(&empty_telemetry)?;
    write_file(
        &dir,
        "ratchet.toml",
        "[project]\nname = \"e2e-stats-tui\"\nschema_version = 1\n\n[[gate]]\nname = \"direct-gate\"\ntier = \"0\"\ncommand = \"echo direct-ok\"\n",
    );

    let direct = Command::new(bin())
        .current_dir(&dir)
        .args(["check", "--report", ".ratchet/timing.jsonl"])
        .output()?;
    assert!(
        direct.status.success(),
        "direct check failed: {}",
        String::from_utf8_lossy(&direct.stderr)
    );

    let parallel = Command::new(bin())
        .current_dir(&dir)
        .args([
            "check",
            "--runner",
            "echo",
            "--report",
            ".ratchet/timing.jsonl",
            "--",
            "parallel-gate",
        ])
        .output()?;
    assert!(
        parallel.status.success(),
        "parallel check failed: {}",
        String::from_utf8_lossy(&parallel.stderr)
    );

    let timing_raw = fs::read_to_string(dir.join(".ratchet/timing.jsonl"))?;
    let mut keys = Vec::new();
    for line in timing_raw.lines() {
        let row = parse_json(line)?;
        let at = row
            .get("at")
            .and_then(JsonValue::as_str)
            .ok_or("missing \"at\" stamp in timing row")?;
        assert_ne!(at, "");
        if let Some(key) = row.get("key").and_then(JsonValue::as_str) {
            keys.push(key.to_owned());
        }
    }
    assert!(keys.iter().any(|k| k == "direct-gate"), "keys: {keys:?}");
    assert!(keys.iter().any(|k| k == "parallel-gate"), "keys: {keys:?}");

    let stats = Command::new(bin())
        .current_dir(&dir)
        .args(["stats", "--dir"])
        .arg(&empty_telemetry)
        .args(["--since-days", "1", "--json"])
        .output()?;
    assert!(stats.status.success());
    let stats_out = String::from_utf8(stats.stdout)?;
    let stats_json = parse_json(&stats_out)?;
    let runs = stats_json
        .get("gate_runs_total")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    assert!(runs >= 2, "expected >= 2 gate runs in stats: {stats_out}");
    assert!(stats_out.contains("\"direct-gate\""));
    assert!(stats_out.contains("\"parallel-gate\""));

    let tui = Command::new(bin())
        .current_dir(&dir)
        .args(["tui", "--once", "--json"])
        .output()?;
    assert!(tui.status.success());
    let tui_out = String::from_utf8(tui.stdout)?;
    let tui_json = parse_json(&tui_out)?;
    let timing_names: Vec<&str> = tui_json
        .get("timings")
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|r| r.get("name").and_then(JsonValue::as_str))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        timing_names.contains(&"direct-gate"),
        "missing direct-gate in tui timings: {timing_names:?}"
    );
    assert!(
        timing_names.contains(&"parallel-gate"),
        "missing parallel-gate in tui timings: {timing_names:?}"
    );

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn doctor_cross_repo_safe_repair_and_prune_pins() -> Result<(), Box<dyn std::error::Error>> {
    let parent = temp_repo("doctor-cross-repo");
    let fake_home = parent.join("home");
    let versions_dir = fake_home.join(".ratchet/versions");
    let current_pin_dir = versions_dir.join(ratchet_core::VERSION);
    let sibling_pin_dir = versions_dir.join("0.99.0");
    let stale_pin_dir = versions_dir.join("0.1.0");
    fs::create_dir_all(&current_pin_dir)?;
    fs::create_dir_all(&sibling_pin_dir)?;
    fs::create_dir_all(&stale_pin_dir)?;

    let repo_a = parent.join("repo-a");
    let repo_b = parent.join("repo-b");
    fs::create_dir_all(&repo_a)?;
    fs::create_dir_all(&repo_b)?;
    git_ok(&repo_a, &["init", "-q", "-b", "main"])?;
    write_file(
        &repo_a,
        "ratchet.toml",
        &format!(
            "[project]\nname = \"repo-a\"\nschema_version = 1\nratchet_version = \"{}\"\n\n[[guard]]\nname = \"g\"\npaths = [\"ratchet.toml\"]\n\n[[gate]]\nname = \"ok\"\ntier = \"0\"\ncommand = \"echo ok\"\n",
            ratchet_core::VERSION
        ),
    );
    write_file(&repo_a, ".git/ratchet-plugin", "/nonexistent/plugin\n");
    write_file(
        &repo_b,
        "ratchet.toml",
        "[project]\nname = \"repo-b\"\nschema_version = 1\nratchet_version = \"0.99.0\"\n",
    );

    let doc = Command::new(bin())
        .args(["doctor", "--root"])
        .arg(&repo_a)
        .args(["--repair-pins", "--prune-pins", "--json"])
        .env("HOME", &fake_home)
        .env_remove("RATCHET_VERSIONS_DIR")
        .env_remove("RATCHET_BIN_CACHE_DIR")
        .output()?;
    let doc_stdout = String::from_utf8(doc.stdout)?;
    assert!(
        doc.status.success(),
        "doctor failed: {doc_stdout} / {}",
        String::from_utf8_lossy(&doc.stderr)
    );
    let parsed = parse_json(&doc_stdout)?;
    assert_eq!(parsed.get("ok").and_then(JsonValue::as_bool), Some(true));
    let checks = parsed
        .get("checks")
        .and_then(JsonValue::as_array)
        .ok_or("missing checks array")?;
    for required in ["pin-cache", "repair-pins", "prune-pins"] {
        let ok = checks
            .iter()
            .find(|c| c.get("name").and_then(JsonValue::as_str) == Some(required))
            .and_then(|c| c.get("ok"))
            .and_then(JsonValue::as_bool);
        assert_eq!(ok, Some(true), "check {required} not ok in {doc_stdout}");
    }

    let repaired_ptr = fs::read_to_string(repo_a.join(".git/ratchet-plugin"))?;
    assert_eq!(
        repaired_ptr.trim(),
        current_pin_dir.to_string_lossy().as_ref()
    );
    assert!(!stale_pin_dir.exists(), "stale pin 0.1.0 was not pruned");
    assert!(
        sibling_pin_dir.is_dir(),
        "sibling pin 0.99.0 must be preserved"
    );
    assert!(
        current_pin_dir.is_dir(),
        "active pin {} must be preserved",
        ratchet_core::VERSION
    );

    let _ = fs::remove_dir_all(&parent);
    Ok(())
}

#[test]
fn bite_changed_args_env_and_live_unix_socket() -> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_repo("bite-e2e");
    git_ok(&dir, &["init", "-q", "-b", "main"])?;
    write_file(&dir, "src/app.txt", "clean\n");
    write_file(&dir, "docs/notes.md", "initial\n");
    write_file(
        &dir,
        "scripts/check-diff.sh",
        "#!/bin/sh\nset -eu\nif [ \"${RATCHET_BITING:-}\" != \"1\" ]; then\n  echo \"MISSING_BITING_ENV\"\n  exit 0\nfi\ndiff_out=$(git diff -- \"$@\" || true)\nif printf '%s' \"$diff_out\" | grep -q \"FAULT_MARKER\"; then\n  echo \"CAUGHT:$1:BITING=$RATCHET_BITING\"\n  exit 1\nfi\nexit 0\n",
    );
    write_file(
        &dir,
        "ratchet.toml",
        "[project]\nname = \"bite-e2e\"\nschema_version = 1\n\n[[gate]]\nname = \"diff-guard\"\ntier = \"0\"\ncommand = \"sh scripts/check-diff.sh\"\npaths = [\"src/**\"]\n",
    );
    write_file(
        &dir,
        "quality/bites.toml",
        "[[bite]]\ngate = \"diff-guard\"\nname = \"planted-diff\"\nargs = [\"src/app.txt\"]\nexpect = \"CAUGHT:src/app.txt:BITING=1\"\n\n[bite.write]\npath = \"src/app.txt\"\ncontent = \"FAULT_MARKER\\n\"\n",
    );
    git_ok(&dir, &["add", "-A"])?;
    git_ok(&dir, &["commit", "-q", "-m", "init"])?;

    fs::create_dir_all(dir.join(".ratchet"))?;
    #[cfg(unix)]
    let live_sock = UnixListener::bind(dir.join(".ratchet/ratchetd.sock"))?;

    write_file(&dir, "docs/notes.md", "unrelated edit\n");
    let changed_list = Command::new(bin())
        .current_dir(&dir)
        .args(["bite", "--changed", "--list"])
        .output()?;
    assert!(
        changed_list.status.success(),
        "bite --changed --list failed: {}",
        String::from_utf8_lossy(&changed_list.stderr)
    );
    let list_out = String::from_utf8(changed_list.stdout)?;
    assert!(
        list_out.contains("the gates the change affects have no bite; nothing to prove"),
        "expected 0 bites for unrelated edit, got: {list_out}"
    );

    let bite_run = Command::new(bin())
        .current_dir(&dir)
        .args(["bite", "--gate", "diff-guard"])
        .output()?;
    let bite_out = String::from_utf8(bite_run.stdout)?;
    let bite_err = String::from_utf8(bite_run.stderr)?;
    assert!(
        bite_run.status.success(),
        "bite --gate diff-guard failed: stdout={bite_out} stderr={bite_err}"
    );
    assert!(
        bite_out.contains("[BIT] diff-guard :: planted-diff"),
        "stdout: {bite_out}"
    );
    assert!(
        bite_out.contains("ratchet bite: ok (1 bites)"),
        "stdout: {bite_out}"
    );
    assert!(!bite_err.contains("os error 6"), "stderr: {bite_err}");

    #[cfg(unix)]
    drop(live_sock);
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn bite_changed_parallel_polyglot_sandbox_isolation_and_remove_root()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_repo("bite-polyglot-v107");
    git_ok(&dir, &["init", "-q", "-b", "main"])?;

    write_file(&dir, "src/app.py", "CLEAN = True\n");
    write_file(&dir, "tests/suite/test_a.py", "def test_a(): pass\n");
    write_file(&dir, "tests/suite/sub/test_b.py", "def test_b(): pass\n");

    write_file(
        &dir,
        "node_modules/.bin/knip",
        "#!/bin/sh\necho host-knip\n",
    );
    write_file(&dir, "node_modules/pkg/tsc.js", "host-tsc\n");
    write_file(&dir, "node_modules/.modules.yaml", "host-modules\n");
    write_file(
        &dir,
        "node_modules/.pnpm-workspace-state-v1.json",
        "{\"host\":true}\n",
    );
    write_file(&dir, "node_modules/.pnpm/lock.yaml", "host-lock\n");
    write_file(
        &dir,
        "node_modules/.pnpm/vite@6.0.0/index.js",
        "host-vite\n",
    );
    write_file(
        &dir,
        "node_modules/.pnpm/node_modules/hoisted/index.js",
        "host-hoisted\n",
    );

    let abs_dir = fs::canonicalize(&dir)?;
    let abs_venv = abs_dir.join(".venv");
    write_file(&dir, ".venv/pyvenv.cfg", "home = /usr/bin\n");
    write_file(&dir, ".venv/.lock", "");
    write_file(
        &dir,
        ".venv/bin/pytest",
        &format!("#!{}/bin/python\nimport sys\n", abs_venv.to_string_lossy()),
    );
    write_file(
        &dir,
        ".venv/lib/python3.12/site-packages/_pkg.pth",
        &format!("{}/src\n", abs_dir.to_string_lossy()),
    );
    write_file(
        &dir,
        ".venv/lib/python3.12/site-packages/pkg-0.1.0.dist-info/direct_url.json",
        "{\"url\":\"file:///host\"}\n",
    );
    write_file(
        &dir,
        ".venv/lib/python3.12/site-packages/vendor/mod.py",
        "V = 1\n",
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../pkg/tsc.js", dir.join("node_modules/.bin/tsc"))?;
        std::os::unix::fs::symlink("/usr/bin/env", dir.join(".venv/bin/python"))?;
        std::os::unix::fs::symlink("lib", dir.join(".venv/lib64"))?;
    }

    write_file(
        &dir,
        "scripts/gate-node.sh",
        concat!(
            "#!/bin/sh\nset -eu\n",
            "[ \"${npm_config_verify_deps_before_run:-}\" = \"false\" ] || exit 0\n",
            "[ -d node_modules/.bin ] && [ ! -L node_modules/.bin ] || exit 0\n",
            "printf 'sandbox-knip\\n' > node_modules/.bin/knip\n",
            "printf 'sandbox-modules\\n' > node_modules/.modules.yaml\n",
            "printf 'sandbox-lock\\n' > node_modules/.pnpm/lock.yaml\n",
            "if grep -q 'NODE_FAULT' src/app.py; then echo 'NODE_BIT'; exit 1; fi\n",
            "exit 0\n",
        ),
    );
    write_file(
        &dir,
        "scripts/gate-py.sh",
        concat!(
            "#!/bin/sh\nset -eu\n",
            "sb_abs=\"$(pwd -P)\"\n",
            "shebang=\"$(head -n 1 .venv/bin/pytest)\"\n",
            "[ \"$shebang\" = \"#!${sb_abs}/.venv/bin/python\" ] || exit 0\n",
            "printf 'sandbox-pth\\n' > .venv/lib/python3.12/site-packages/_pkg.pth\n",
            "printf '{\"url\":\"sandbox\"}\\n' > .venv/lib/python3.12/site-packages/pkg-0.1.0.dist-info/direct_url.json\n",
            "if grep -q 'PY_FAULT' src/app.py; then echo 'PY_BIT'; exit 1; fi\n",
            "exit 0\n",
        ),
    );
    write_file(
        &dir,
        "scripts/gate-suite.sh",
        concat!(
            "#!/bin/sh\nset -eu\n",
            "if [ -d tests/suite ] && [ ! -e tests/suite/test_a.py ] && [ ! -e tests/suite/sub ] && [ -z \"$(ls -A tests/suite)\" ]; then\n",
            "  echo 'SUITE_EMPTY'\n",
            "  exit 1\n",
            "fi\n",
            "exit 0\n",
        ),
    );
    write_file(&dir, ".gitignore", "node_modules/\n.venv/\n");
    write_file(
        &dir,
        "ratchet.toml",
        concat!(
            "[project]\nname = \"polyglot-canary\"\nschema_version = 1\n\n",
            "[[gate]]\nname = \"node-gate\"\ntier = \"0\"\ncommand = \"sh scripts/gate-node.sh\"\npaths = [\"src/**\"]\n\n",
            "[[gate]]\nname = \"py-gate\"\ntier = \"0\"\ncommand = \"sh scripts/gate-py.sh\"\npaths = [\"src/**\"]\n\n",
            "[[gate]]\nname = \"suite-gate\"\ntier = \"1\"\ncommand = \"sh scripts/gate-suite.sh\"\npaths = [\"src/**\", \"tests/**\"]\n",
        ),
    );
    write_file(
        &dir,
        "quality/bites.toml",
        concat!(
            "[[bite]]\ngate = \"node-gate\"\nname = \"node-1\"\nexpect = \"NODE_BIT\"\nwrite = { path = \"src/app.py\", content = \"NODE_FAULT=1\\n\" }\n\n",
            "[[bite]]\ngate = \"node-gate\"\nname = \"node-2\"\nexpect = \"NODE_BIT\"\nwrite = { path = \"src/app.py\", content = \"NODE_FAULT=2\\n\" }\n\n",
            "[[bite]]\ngate = \"py-gate\"\nname = \"py-1\"\nexpect = \"PY_BIT\"\nwrite = { path = \"src/app.py\", content = \"PY_FAULT=1\\n\" }\n\n",
            "[[bite]]\ngate = \"suite-gate\"\nname = \"suite-remove\"\nexpect = \"SUITE_EMPTY\"\nremove = [\"tests/suite/**\"]\n",
        ),
    );

    git_ok(&dir, &["add", "-A"])?;
    git_ok(&dir, &["commit", "-q", "-m", "init polyglot"])?;
    write_file(&dir, "src/app.py", "CLEAN = True\nCHANGED = 1\n");

    let run = Command::new(bin())
        .current_dir(&dir)
        .args(["bite", "--changed", "--jobs", "4"])
        .output()?;
    let stdout = String::from_utf8(run.stdout)?;
    let stderr = String::from_utf8(run.stderr)?;
    assert!(
        run.status.success(),
        "polyglot bite failed: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("ratchet bite: ok (4 bites)"),
        "expected 4 bites ok, got: {stdout}"
    );

    assert_eq!(
        fs::read_to_string(dir.join("node_modules/.bin/knip"))?,
        "#!/bin/sh\necho host-knip\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("node_modules/.modules.yaml"))?,
        "host-modules\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("node_modules/.pnpm/lock.yaml"))?,
        "host-lock\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join(".venv/lib/python3.12/site-packages/_pkg.pth"))?,
        format!("{}/src\n", abs_dir.to_string_lossy())
    );
    assert_eq!(
        fs::read_to_string(
            dir.join(".venv/lib/python3.12/site-packages/pkg-0.1.0.dist-info/direct_url.json")
        )?,
        "{\"url\":\"file:///host\"}\n"
    );

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
