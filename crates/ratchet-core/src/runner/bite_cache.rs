use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::GateConfig;
use crate::crypto::sha256_hex;
use crate::telemetry::measure_child_cpu;
use crate::verdict_cache::{
    ToolDigest, VERDICT_SCHEMA_VERSION, VerdictKeyInput, VerdictRecord, VerdictStore,
    check_shadow_contradiction, compute_verdict_key, now_epoch_secs,
};

use super::CommandExecutor;
use super::bite::{
    BiteMode, BiteOutcome, BiteSpec, bite_target_paths, evaluate_bite_output, io_err,
    posix_shell_quote,
};

static FIXTURE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn collect_tree_digests(base: &Path, dir: &Path, prefix: &str, out: &mut Vec<(String, String)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, ".git" | "target") {
            continue;
        }
        if path.is_dir() {
            collect_tree_digests(base, &path, prefix, out);
        } else {
            out.extend(fs::read(&path).ok().map(|bytes| {
                let rel = path
                    .strip_prefix(base)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                (format!("{prefix}:{rel}"), sha256_hex(&bytes))
            }));
        }
    }
}

fn hash_path_or_tree(root: &Path, rel: &str, prefix: &str, out: &mut Vec<(String, String)>) {
    let norm = rel.trim_start_matches("./").replace('\\', "/");
    let full = root.join(&norm);
    if full.is_file() {
        out.extend(
            fs::read(&full)
                .ok()
                .map(|bytes| (format!("{prefix}:{norm}"), sha256_hex(&bytes))),
        );
    } else if full.is_dir() {
        collect_tree_digests(&full, &full, &format!("{prefix}:{norm}"), out);
    }
}

fn resolve_command_token(token: &str, root: &Path) -> Option<PathBuf> {
    let candidate = Path::new(token);
    if candidate.is_absolute() {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let rel = root.join(token);
    if rel.is_file() {
        return Some(rel);
    }
    let path_env = std::env::var_os("PATH")?;
    std::env::split_paths(&path_env)
        .map(|dir| dir.join(token))
        .find(|p| p.is_file())
}

pub(super) fn gate_impl_paths(gate: &GateConfig, root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for raw in gate.command.split_whitespace() {
        let tok = raw
            .trim_matches(|c| matches!(c, '\'' | '"' | ';' | ','))
            .trim_start_matches("./");
        if tok.is_empty() || tok.starts_with('-') {
            continue;
        }
        if root.join(tok).is_file() {
            out.push(tok.replace('\\', "/"));
        }
    }
    out.sort();
    out.dedup();
    out
}

fn tool_digest_for_command(gate: &GateConfig, root: &Path) -> Vec<(String, ToolDigest)> {
    let Some(first) = gate.command.split_whitespace().next() else {
        return Vec::new();
    };
    let tool_path = resolve_command_token(first, root);
    let digest = tool_path
        .and_then(|p| fs::read(p).ok())
        .map_or(ToolDigest::Missing, |bytes| {
            ToolDigest::Hash(sha256_hex(&bytes))
        });
    vec![(first.to_owned(), digest)]
}

fn gate_config_digest(gate: &GateConfig) -> String {
    let payload = format!(
        "{}\0{}\0{}\0{}\0{}\0{}",
        gate.name,
        gate.command,
        gate.tier,
        gate.paths.join("\x1f"),
        gate.timeout_seconds
            .map_or(String::new(), |s| s.to_string()),
        gate.question,
    );
    sha256_hex(payload.as_bytes())
}

fn bite_spec_digest(bite: &BiteSpec) -> String {
    let payload = format!(
        "{}\0{}\0{:?}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{:?}",
        bite.gate,
        bite.name,
        bite.mode,
        bite.fixture.as_deref().unwrap_or(""),
        bite.expect.join("\x1f"),
        bite.forbid.join("\x1f"),
        bite.args.join("\x1f"),
        bite.reads.join("\x1f"),
        bite.allow_crash,
        bite.stage,
        bite.commit,
        bite.alone,
        bite.fault,
    );
    sha256_hex(payload.as_bytes())
}

#[must_use]
pub fn compute_bite_verdict_key(root: &Path, gate: &GateConfig, bite: &BiteSpec) -> String {
    let mut input_cone = vec![
        (String::from("gate_config"), gate_config_digest(gate)),
        (String::from("bite_spec"), bite_spec_digest(bite)),
    ];
    for rel in gate_impl_paths(gate, root) {
        hash_path_or_tree(root, &rel, "gate_impl", &mut input_cone);
    }
    if let Some(fixture_rel) = bite.fixture.as_deref() {
        hash_path_or_tree(root, fixture_rel, "fixture", &mut input_cone);
    } else {
        for target in bite_target_paths(&bite.fault) {
            hash_path_or_tree(root, target, "target", &mut input_cone);
        }
    }
    let mut command = vec![gate.command.clone()];
    command.extend(bite.args.iter().cloned());
    let mode_label = match bite.mode {
        BiteMode::Live => "live",
        BiteMode::Fixture => "fixture",
    };
    let tool_digests = tool_digest_for_command(gate, root);
    let env_vars = vec![(
        String::from("RATCHET_BITE_MODE"),
        Some(String::from(mode_label)),
    )];
    compute_verdict_key(&VerdictKeyInput {
        gate_id: &format!("bite:{}/{}", bite.gate, bite.name),
        command: &command,
        tool_digests: &tool_digests,
        env_vars: &env_vars,
        input_cone: &input_cone,
    })
}

pub(super) fn open_bite_verdict_store(cache_dir: Option<&Path>) -> VerdictStore {
    cache_dir.map_or_else(VerdictStore::default_store, |dir| {
        VerdictStore::new(dir.to_path_buf())
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record_or_verify_bite_verdict(
    store: &VerdictStore,
    verdict_key: &str,
    gate: &GateConfig,
    bite: &BiteSpec,
    cached: Option<&VerdictRecord>,
    outcome: &mut BiteOutcome,
    dur_ms: u64,
    no_cache: bool,
) -> Option<String> {
    if no_cache {
        return None;
    }
    if let Some(cached_rec) = cached {
        let live_code = i32::from(!outcome.passed);
        let shadow = check_shadow_contradiction(store, cached_rec, live_code);
        if shadow.contradiction {
            let msg = shadow.report.unwrap_or_default();
            outcome.passed = false;
            outcome.detail.clone_from(&msg);
            return Some(msg);
        }
        return None;
    }
    if outcome.passed {
        let rec = VerdictRecord {
            schema_version: VERDICT_SCHEMA_VERSION,
            key: verdict_key.to_owned(),
            gate_id: format!("bite:{}/{}", bite.gate, bite.name),
            command: gate.command.clone(),
            passed: true,
            exit_code: 0,
            duration_ms: dur_ms,
            stdout: String::new(),
            stderr: outcome.detail.clone(),
            recorded_at_secs: now_epoch_secs(),
        };
        let _ = store.record_pass(&rec);
    } else {
        let _ = store.revoke(verdict_key);
    }
    None
}

fn rewrite_fixture_command(gate_command: &str, root: &Path, fixture_abs: &Path) -> String {
    let quoted_fix = posix_shell_quote(&fixture_abs.to_string_lossy());
    let replaced = gate_command.replace("{fixture}", &quoted_fix);
    let mut tokens = replaced.split_whitespace();
    let Some(first) = tokens.next() else {
        return replaced;
    };
    let clean = first.trim_start_matches("./");
    let root_script = root.join(clean);
    if !Path::new(first).is_absolute() && root_script.is_file() {
        let abs = fs::canonicalize(&root_script).unwrap_or(root_script);
        let rest: Vec<&str> = tokens.collect();
        let mut cmd = posix_shell_quote(&abs.to_string_lossy());
        for part in rest {
            cmd.push(' ');
            cmd.push_str(part);
        }
        return cmd;
    }
    replaced
}

fn build_fixture_shell_command(
    gate_command: &str,
    args: &[String],
    root: &Path,
    fixture_abs: &Path,
) -> String {
    let mut cmd = String::from(
        "export RATCHET_BITING=1; export npm_config_verify_deps_before_run=false; unset SHARD SHARDS VIRTUAL_ENV RATCHET_RUN; ",
    );
    let quoted_fix = posix_shell_quote(&fixture_abs.to_string_lossy());
    cmd.push_str("export RATCHET_BITE_FIXTURE=");
    cmd.push_str(&quoted_fix);
    cmd.push_str("; ");
    cmd.push_str(&rewrite_fixture_command(gate_command, root, fixture_abs));
    for arg in args {
        let expanded = arg.replace("{fixture}", &fixture_abs.to_string_lossy());
        cmd.push(' ');
        cmd.push_str(&posix_shell_quote(&expanded));
    }
    cmd
}

fn prepare_fixture_workdir(
    fixture_path: &Path,
    fixture_rel: &str,
) -> Result<(PathBuf, PathBuf, Option<PathBuf>), String> {
    if !fixture_path.exists() {
        return Err(format!("missing fixture path '{fixture_rel}'"));
    }
    if fixture_path.is_dir() {
        let fallback = fixture_path.to_path_buf();
        let abs = fs::canonicalize(fixture_path).unwrap_or(fallback);
        return Ok((abs.clone(), abs, None));
    }
    let seq = FIXTURE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("ratchet-bite-fix-{}-{seq}", std::process::id()));
    fs::create_dir_all(&tmp).map_err(io_err)?;
    let name = fixture_path
        .file_name()
        .unwrap_or(std::ffi::OsStr::new("fixture"));
    let dest = tmp.join(name);
    fs::copy(fixture_path, &dest).map_err(io_err)?;
    Ok((tmp.clone(), dest, Some(tmp)))
}

pub(super) fn run_fixture_bite(
    bite: &BiteSpec,
    gate: &GateConfig,
    root: &Path,
    executor: &dyn CommandExecutor,
) -> (BiteOutcome, u64, f64, i32) {
    let fixture_rel = bite.fixture.as_deref().unwrap_or("");
    let fixture_path = root.join(fixture_rel);
    let (workdir, fixture_abs, cleanup_dir) =
        match prepare_fixture_workdir(&fixture_path, fixture_rel) {
            Ok(tuple) => tuple,
            Err(err) => {
                return (
                    BiteOutcome {
                        gate: bite.gate.clone(),
                        name: bite.name.clone(),
                        fault_kind: String::from(bite.fault.kind()),
                        passed: false,
                        detail: err,
                    },
                    0,
                    0.0,
                    1,
                );
            }
        };
    let shell_cmd = build_fixture_shell_command(&gate.command, &bite.args, root, &fixture_abs);
    let (res, cpu_secs) = measure_child_cpu(|| executor.run_shell(&shell_cmd, &workdir));
    if let Some(dir) = cleanup_dir {
        let _ = fs::remove_dir_all(dir);
    }
    let combined = format!("{}\n{}", res.stdout, res.stderr);
    let (passed, detail) = evaluate_bite_output(bite, res.exit_code, &combined);
    (
        BiteOutcome {
            gate: bite.gate.clone(),
            name: bite.name.clone(),
            fault_kind: String::from(bite.fault.kind()),
            passed,
            detail,
        },
        res.duration_ms,
        cpu_secs,
        res.exit_code,
    )
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Instant;

    use super::*;
    use crate::config::RatchetConfig;
    use crate::runner::{BiteOptions, SystemExecutor, run_bites_with_options};

    static TC_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TC_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-bite-cache-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_file(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        let _ = fs::create_dir_all(path.parent().unwrap_or(root));
        let _ = fs::write(path, body);
    }

    fn git_run(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output();
        assert!(out.is_ok_and(|o| o.status.success()), "git {args:?} failed");
    }

    #[test]
    fn fixture_bites_run_hermetically_fast_and_cover_errors() {
        let root = temp_dir("fix");
        let cache = temp_dir("fix-cache");
        write_file(&root, "live.txt", "clean-live-content\n");
        write_file(
            &root,
            "scripts/check.sh",
            "#!/bin/sh\nif grep -q BAD_TOKEN \"$1\"; then echo FOUND_BAD_TOKEN; exit 1; fi\nexit 0\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(
                root.join("scripts/check.sh"),
                fs::Permissions::from_mode(0o755),
            );
        }
        write_file(&root, "quality/bites.d/fx/bad.txt", "BAD_TOKEN\n");
        write_file(&root, "quality/bites.d/single.txt", "BAD_TOKEN\n");
        write_file(
            &root,
            "quality/bites.d/01-fix.toml",
            r#"
[[bite]]
gate = "lint"
name = "dir-fix"
mode = "fixture"
fixture = "quality/bites.d/fx"
args = ["{fixture}/bad.txt"]
expect = ["FOUND_BAD_TOKEN"]

[[bite]]
gate = "lint"
name = "file-fix"
mode = "fixture"
fixture = "quality/bites.d/single.txt"
args = ["{fixture}"]
expect = ["FOUND_BAD_TOKEN"]
"#,
        );
        let cfg = RatchetConfig::parse(
            "[project]\nname = \"fx\"\nschema_version = 1\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"./scripts/check.sh\"\n",
        )
        .unwrap_or_default();
        assert_eq!(cfg.gates.len(), 1);
        let start = Instant::now();
        let rep = run_bites_with_options(
            &cfg,
            &root,
            &BiteOptions {
                cache_dir: Some(cache.clone()),
                jobs: Some(1),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        let elapsed = start.elapsed();
        assert!(rep.passed, "{}", rep.format_text());
        assert_eq!(rep.contradictions.len(), 0);
        assert_eq!(rep.outcomes.len(), 2);
        assert!(elapsed.as_millis() < 500, "fixture bites took {elapsed:?}");
        assert_eq!(
            fs::read_to_string(root.join("live.txt")).unwrap_or_default(),
            "clean-live-content\n"
        );
        assert!(rep.outcomes.iter().all(|o| o.fault_kind == "fixture"));

        let cached_rep = run_bites_with_options(
            &cfg,
            &root,
            &BiteOptions {
                cache_dir: Some(cache.clone()),
                jobs: Some(1),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert!(cached_rep.passed);
        assert!(cached_rep.outcomes.iter().all(|o| o.detail == "cached bit"));

        let plant_rep = run_bites_with_options(
            &cfg,
            &root,
            &BiteOptions {
                check_plantable: true,
                cache_dir: Some(cache.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert!(plant_rep.passed);
        assert!(plant_rep.outcomes.iter().all(|o| o.detail == "plantable"));

        let _ = fs::remove_file(root.join("quality/bites.d/single.txt"));
        let miss_rep = run_bites_with_options(
            &cfg,
            &root,
            &BiteOptions {
                no_cache: true,
                cache_dir: Some(cache.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert!(!miss_rep.passed);
        assert!(
            miss_rep
                .outcomes
                .iter()
                .any(|o| o.detail.contains("missing fixture path"))
        );

        let _ = fs::remove_dir_all(root.join("quality/bites.d/fx"));
        let miss_plant = run_bites_with_options(
            &cfg,
            &root,
            &BiteOptions {
                check_plantable: true,
                cache_dir: Some(cache.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert!(!miss_plant.passed);

        assert_eq!(rewrite_fixture_command("", &root, &root), "");
        assert_eq!(
            rewrite_fixture_command("echo {fixture}", &root, Path::new("/tmp/f")),
            "echo '/tmp/f'"
        );
        let with_arg =
            rewrite_fixture_command("./scripts/check.sh --strict", &root, Path::new("/tmp/f"));
        assert!(with_arg.ends_with(" --strict"));
        let fx_fault = crate::runner::BiteFault::Fixture(String::from("quality/bites.d/fx"));
        assert_eq!(
            super::super::bite::fault_scrub_scope(&fx_fault),
            (Vec::new(), false)
        );
        assert!(super::super::bite_sandbox::apply_fault(&root, &fx_fault).is_ok());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&cache);
    }

    #[test]
    fn verdict_key_invalidation_shadow_contradiction_and_only_changed() {
        let root = temp_dir("vc");
        let cache = temp_dir("vc-cache");
        write_file(&root, "scripts/g1.sh", "#!/bin/sh\necho BAD_DIAG\nexit 1\n");
        write_file(&root, "scripts/g2.sh", "#!/bin/sh\necho G2_DIAG\nexit 1\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in ["scripts/g1.sh", "scripts/g2.sh"] {
                let _ = fs::set_permissions(root.join(p), fs::Permissions::from_mode(0o755));
            }
        }
        write_file(&root, "quality/bites.d/f1/a.txt", "x\n");
        write_file(&root, "quality/bites.d/f2/b.txt", "y\n");
        write_file(
            &root,
            "quality/bites.d/01.toml",
            r#"
[[bite]]
gate = "g1"
name = "b1"
mode = "fixture"
fixture = "quality/bites.d/f1"
expect = ["BAD_DIAG"]

[[bite]]
gate = "g2"
name = "b2"
mode = "fixture"
fixture = "quality/bites.d/f2"
expect = ["G2_DIAG"]
"#,
        );
        write_file(
            &root,
            "ratchet.toml",
            "[project]\nname = \"vc\"\nschema_version = 1\n[[gate]]\nname = \"g1\"\ntier = \"0\"\ncommand = \"./scripts/g1.sh\"\n[[gate]]\nname = \"g2\"\ntier = \"0\"\ncommand = \"./scripts/g2.sh\"\n",
        );
        let cfg = RatchetConfig::parse(
            &fs::read_to_string(root.join("ratchet.toml")).unwrap_or_default(),
        )
        .unwrap_or_default();
        let bites = crate::runner::load_bites(&root).unwrap_or_default();
        assert_eq!(bites.len(), 2);

        let key_initial = compute_bite_verdict_key(&root, &cfg.gates[0], &bites[0]);
        let mut altered_cfg = cfg.gates[0].clone();
        altered_cfg.timeout_seconds = Some(99);
        assert_ne!(
            key_initial,
            compute_bite_verdict_key(&root, &altered_cfg, &bites[0])
        );

        let mut empty_cmd_gate = cfg.gates[0].clone();
        empty_cmd_gate.command = String::new();
        assert_eq!(tool_digest_for_command(&empty_cmd_gate, &root).len(), 0);

        let rep_pass = run_bites_with_options(
            &cfg,
            &root,
            &BiteOptions {
                gates: vec![String::from("g1")],
                cache_dir: Some(cache.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert!(rep_pass.passed);

        let store = open_bite_verdict_store(Some(&cache));
        assert!(store.get(&key_initial).is_some());

        let mut weakened_cfg = cfg.clone();
        weakened_cfg.gates[0].command = String::from("exit 0");
        let live_key = compute_bite_verdict_key(&root, &weakened_cfg.gates[0], &bites[0]);
        assert_ne!(key_initial, live_key);

        let poisoned = VerdictRecord {
            schema_version: VERDICT_SCHEMA_VERSION,
            key: live_key.clone(),
            gate_id: String::from("bite:g1/b1"),
            command: String::from("exit 0"),
            passed: true,
            exit_code: 0,
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            recorded_at_secs: now_epoch_secs(),
        };
        assert!(store.record_pass(&poisoned));
        let shadow_rep = run_bites_with_options(
            &weakened_cfg,
            &root,
            &BiteOptions {
                gates: vec![String::from("g1")],
                verdict_shadow: true,
                cache_dir: Some(cache.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert!(!shadow_rep.passed);
        assert_eq!(shadow_rep.contradictions.len(), 1);
        assert!(shadow_rep.format_text().contains("CONTRADICTION:"));
        assert!(store.get(&live_key).is_none());

        let no_shadow_fail = run_bites_with_options(
            &weakened_cfg,
            &root,
            &BiteOptions {
                gates: vec![String::from("g1")],
                cache_dir: Some(cache.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert!(!no_shadow_fail.passed);
        assert_eq!(no_shadow_fail.contradictions.len(), 0);

        let mut bad_fix_bite = bites[0].clone();
        let abs_script = root.join("scripts/g1.sh");
        let mut abs_gate = cfg.gates[0].clone();
        abs_gate.command = abs_script.to_string_lossy().into_owned();
        let _ = compute_bite_verdict_key(&root, &abs_gate, &bad_fix_bite);
        bad_fix_bite.fixture = None;
        bad_fix_bite.fault = crate::runner::BiteFault::Replace(vec![(
            String::from("quality/bites.d/f1/a.txt"),
            String::from("x"),
            String::from("z"),
        )]);
        let live_key_target = compute_bite_verdict_key(&root, &cfg.gates[0], &bad_fix_bite);
        assert_ne!(live_key_target, key_initial);

        write_file(
            &root,
            "scripts/g1.sh",
            "#!/bin/sh\necho BAD_DIAG_V2\nexit 1\n",
        );
        assert_ne!(
            key_initial,
            compute_bite_verdict_key(&root, &cfg.gates[0], &bites[0])
        );

        git_run(&root, &["init", "-q", "-b", "main"]);
        git_run(&root, &["add", "-A"]);
        git_run(&root, &["commit", "-q", "-m", "base"]);
        write_file(&root, "quality/bites.d/f1/a.txt", "changed\n");
        git_run(&root, &["add", "-A"]);
        git_run(&root, &["commit", "-q", "-m", "edit f1"]);
        let only_rep = run_bites_with_options(
            &cfg,
            &root,
            &BiteOptions {
                only_changed: true,
                base: Some(String::from("HEAD~1")),
                cache_dir: Some(cache.clone()),
                ..BiteOptions::default()
            },
            &SystemExecutor,
        )
        .unwrap_or(crate::runner::BiteReport {
            passed: false,
            outcomes: Vec::new(),
            contradictions: Vec::new(),
        });
        assert_eq!(only_rep.outcomes.len(), 1);
        assert_eq!(only_rep.outcomes[0].gate, "g1");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&cache);
    }

    #[test]
    fn manifest_rejects_invalid_mode_and_missing_fixture() {
        let root = temp_dir("bad-manifest");
        write_file(
            &root,
            "quality/bites.toml",
            "[[bite]]\ngate = \"lint\"\nname = \"bad-mode\"\nmode = \"bogus\"\nexpect = [\"x\"]\n",
        );
        let err = crate::runner::load_bites(&root).err().unwrap_or_default();
        assert!(err.contains("invalid mode"));

        write_file(
            &root,
            "quality/bites.toml",
            "[[bite]]\ngate = \"lint\"\nname = \"no-fix\"\nmode = \"fixture\"\nexpect = [\"x\"]\n",
        );
        let err2 = crate::runner::load_bites(&root).err().unwrap_or_default();
        assert!(err2.contains("requires a non-empty 'fixture' path"));

        let missing_dir = root.join("nope");
        let mut cone = Vec::new();
        collect_tree_digests(&missing_dir, &missing_dir, "p", &mut cone);
        assert_eq!(cone.len(), 0);

        let with_ignored = temp_dir("ignored");
        write_file(&with_ignored, ".git/HEAD", "ref\n");
        write_file(&with_ignored, "target/a.bin", "bin\n");
        write_file(&with_ignored, "sub/ok.txt", "ok\n");
        collect_tree_digests(&with_ignored, &with_ignored, "p", &mut cone);
        assert_eq!(cone.len(), 1);
        assert_eq!(cone[0].0, "p:sub/ok.txt");

        let mut outcome = BiteOutcome {
            gate: String::from("g"),
            name: String::from("n"),
            fault_kind: String::from("fixture"),
            passed: true,
            detail: String::new(),
        };
        let cache = temp_dir("rec-cache");
        let store = VerdictStore::with_max_bytes(cache.clone(), None);
        let g = crate::config::GateConfig {
            name: String::from("g"),
            command: String::from("true"),
            tier: String::from("0"),
            paths: Vec::new(),
            depends_on: Vec::new(),
            timeout_seconds: None,
            shards: None,
            tool: String::new(),
            resource_lock: None,
            question: String::new(),
        };
        let b = BiteSpec {
            gate: String::from("g"),
            name: String::from("n"),
            mode: BiteMode::Fixture,
            fixture: Some(String::from("f")),
            expect: vec![String::from("diag-text")],
            forbid: Vec::new(),
            args: Vec::new(),
            reads: Vec::new(),
            allow_crash: false,
            stage: false,
            commit: false,
            alone: false,
            fault: crate::runner::BiteFault::Fixture(String::from("f")),
        };
        let agree_rec = VerdictRecord {
            schema_version: VERDICT_SCHEMA_VERSION,
            key: String::from("k1"),
            gate_id: String::from("bite:g/n"),
            command: String::from("true"),
            passed: true,
            exit_code: 0,
            duration_ms: 1,
            stdout: String::new(),
            stderr: String::new(),
            recorded_at_secs: 0,
        };
        assert!(
            record_or_verify_bite_verdict(
                &store,
                "k1",
                &g,
                &b,
                Some(&agree_rec),
                &mut outcome,
                1,
                false
            )
            .is_none()
        );
        assert!(
            record_or_verify_bite_verdict(&store, "k1", &g, &b, None, &mut outcome, 1, true)
                .is_none()
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&with_ignored);
        let _ = fs::remove_dir_all(&cache);
    }
}
