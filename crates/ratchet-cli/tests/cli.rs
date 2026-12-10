use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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
