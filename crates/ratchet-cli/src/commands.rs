use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ratchet_core::adopt::{
    AdoptOptions, SafeguardOptions, adopt_instant_floor, materialize_safeguards,
};
use ratchet_core::dst::{
    DstOptions, ReachSiteSpec, ReplayToken, TargetDstOptions, parse_seed_spec, run_dst_suite,
    run_target_dst_campaign, write_failing_trace,
};
use ratchet_core::fleet::{
    FleetScanOptions, SshHostConfig, default_fleet_config_path, default_versions_dir,
    load_fleet_config, scan_fleet,
};
use ratchet_core::formal::{
    AuditOptions, CheckOptions, MANIFEST_PATH, init_formal, parse_trace_input,
    render_mermaid_statechart, render_regression_stub, run_formal_audit, run_formal_check,
    write_first_trace,
};
use ratchet_core::migrate::migrate_directory;
use ratchet_core::packs::{
    DEFAULT_KEY_ID, PACK_FILENAME, REGISTRY_PUBKEY_FILENAME, detect_packs, format_detect_json,
    format_list_json, load_verified_registry, parse_pubkey_file, parse_seed_input, sign_pack,
    update_registry, verify_pack,
};
use ratchet_core::runner::CommandExecutor;
use ratchet_core::shadow::{
    EnforceOptions, ShadowAdoptOptions, ShadowReportOptions, adopt_shadow, enforce_shadow,
    shadow_report,
};
use ratchet_core::telemetry::{
    append_event, compute_stats, default_telemetry_dir, infer_repo_name, ingest_repo_local,
    now_epoch_secs, parse_event_json, read_events,
};
use ratchet_core::{ExitCode, JsonValue, VERSION};

#[derive(PartialEq, Eq)]
enum AdoptMode {
    Floor,
    Shadow,
}

struct AdoptCliArgs {
    repo: PathBuf,
    registry: PathBuf,
    pack_id: Option<String>,
    mode: AdoptMode,
    coverage: Option<f64>,
    max_cyclomatic: Option<u64>,
    test_count: Option<u64>,
    apply: bool,
    force: bool,
    json_mode: bool,
}

fn parse_adopt_numeric<T: std::str::FromStr>(
    args: &[&str],
    index: usize,
    flag: &str,
    expected: &str,
    stderr: &mut dyn Write,
) -> Option<T> {
    let Some(val) = args.get(index + 1) else {
        let _ = writeln!(stderr, "ratchet adopt: {flag} requires {expected}");
        return None;
    };
    let Ok(parsed) = val.parse::<T>() else {
        let _ = writeln!(stderr, "ratchet adopt: invalid {flag} '{val}'");
        return None;
    };
    Some(parsed)
}

fn parse_adopt_args(args: &[&str], cwd: &Path, stderr: &mut dyn Write) -> Option<AdoptCliArgs> {
    let mut parsed = AdoptCliArgs {
        repo: cwd.to_path_buf(),
        registry: cwd.join("packs"),
        pack_id: None,
        mode: AdoptMode::Floor,
        coverage: None,
        max_cyclomatic: None,
        test_count: None,
        apply: false,
        force: false,
        json_mode: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet adopt: --repo requires a directory");
                    return None;
                };
                parsed.repo = PathBuf::from(val);
                i += 2;
            }
            "--registry" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet adopt: --registry requires a directory");
                    return None;
                };
                parsed.registry = PathBuf::from(val);
                i += 2;
            }
            "--pack" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet adopt: --pack requires a pack id");
                    return None;
                };
                parsed.pack_id = Some((*val).to_owned());
                i += 2;
            }
            "--shadow" => {
                parsed.mode = AdoptMode::Shadow;
                i += 1;
            }
            "--coverage" => {
                parsed.coverage = Some(parse_adopt_numeric(
                    args,
                    i,
                    "--coverage",
                    "a percentage",
                    stderr,
                )?);
                i += 2;
            }
            "--max-cyclomatic" => {
                parsed.max_cyclomatic = Some(parse_adopt_numeric(
                    args,
                    i,
                    "--max-cyclomatic",
                    "an integer",
                    stderr,
                )?);
                i += 2;
            }
            "--test-count" => {
                parsed.test_count = Some(parse_adopt_numeric(
                    args,
                    i,
                    "--test-count",
                    "an integer",
                    stderr,
                )?);
                i += 2;
            }
            "--apply" => {
                parsed.apply = true;
                i += 1;
            }
            "--force" => {
                parsed.force = true;
                i += 1;
            }
            "--json" => {
                parsed.json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet adopt: unexpected argument '{other}'");
                return None;
            }
        }
    }
    Some(parsed)
}

fn run_adopt_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(cli) = parse_adopt_args(args, cwd, stderr) else {
        return ExitCode::Usage;
    };
    if cli.mode == AdoptMode::Shadow {
        let opts = ShadowAdoptOptions {
            pack_id: cli.pack_id,
            apply: cli.apply,
            force: cli.force,
            coverage: cli.coverage,
            max_cyclomatic: cli.max_cyclomatic,
            test_count: cli.test_count,
        };
        return match adopt_shadow(&cli.repo, &cli.registry, &opts) {
            Ok(report) => {
                if cli.json_mode {
                    crate::write_line(stdout, &report.to_json())
                } else {
                    crate::write_text(stdout, &report.format_text())
                }
            }
            Err(err) => {
                let _ = writeln!(stderr, "ratchet adopt: {err}");
                ExitCode::Error
            }
        };
    }
    let opts = AdoptOptions {
        pack_id: cli.pack_id,
        apply: cli.apply,
        force: cli.force,
    };
    match adopt_instant_floor(&cli.repo, &cli.registry, &opts) {
        Ok(report) => {
            if cli.json_mode {
                crate::write_line(stdout, &report.to_json())
            } else {
                crate::write_text(stdout, &report.format_text())
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet adopt: {err}");
            ExitCode::Error
        }
    }
}

fn run_shadow_report_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo = cwd.to_path_buf();
    let mut since_commits: usize = 0;
    let mut eval = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet shadow-report: --repo requires a directory");
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            "--since-commits" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet shadow-report: --since-commits requires an integer"
                    );
                    return ExitCode::Usage;
                };
                let Ok(parsed) = val.parse::<usize>() else {
                    let _ = writeln!(
                        stderr,
                        "ratchet shadow-report: invalid --since-commits '{val}'"
                    );
                    return ExitCode::Usage;
                };
                since_commits = parsed;
                i += 2;
            }
            "--eval" => {
                eval = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet shadow-report: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let opts = ShadowReportOptions {
        since_commits,
        eval,
    };
    match shadow_report(&repo, &opts, executor) {
        Ok(report) => {
            if json_mode {
                crate::write_line(stdout, &report.to_json())
            } else {
                crate::write_text(stdout, &report.format_text())
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet shadow-report: {err}");
            ExitCode::Error
        }
    }
}

fn run_enforce_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo = cwd.to_path_buf();
    let mut branch: Option<String> = None;
    let mut apply = false;
    let mut dry_run = false;
    let mut open_pr = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet enforce: --repo requires a directory");
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            "--branch" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet enforce: --branch requires a branch name");
                    return ExitCode::Usage;
                };
                branch = Some((*val).to_owned());
                i += 2;
            }
            "--apply" => {
                apply = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--open-pr" => {
                open_pr = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet enforce: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let opts = EnforceOptions {
        branch,
        apply,
        dry_run,
        open_pr,
    };
    match enforce_shadow(&repo, &opts, executor) {
        Ok(report) => {
            if json_mode {
                crate::write_line(stdout, &report.to_json())
            } else {
                crate::write_text(stdout, &report.format_text())
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet enforce: {err}");
            ExitCode::Error
        }
    }
}

fn run_safeguard_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo = cwd.to_path_buf();
    let mut registry = cwd.join("packs");
    let mut pack_id: Option<String> = None;
    let mut triggers: Vec<String> = Vec::new();
    let mut apply = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet safeguard: --repo requires a directory");
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            "--registry" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet safeguard: --registry requires a directory");
                    return ExitCode::Usage;
                };
                registry = PathBuf::from(val);
                i += 2;
            }
            "--pack" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet safeguard: --pack requires a pack id");
                    return ExitCode::Usage;
                };
                pack_id = Some((*val).to_owned());
                i += 2;
            }
            "--trigger" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet safeguard: --trigger requires an application type"
                    );
                    return ExitCode::Usage;
                };
                triggers.push((*val).to_owned());
                i += 2;
            }
            "--apply" => {
                apply = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet safeguard: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let opts = SafeguardOptions {
        pack_id,
        triggers,
        apply,
    };
    match materialize_safeguards(&repo, &registry, &opts) {
        Ok(report) => {
            if json_mode {
                crate::write_line(stdout, &report.to_json())
            } else {
                crate::write_text(stdout, &report.format_text())
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet safeguard: {err}");
            ExitCode::Error
        }
    }
}

fn run_migrate_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut apply = false;
    let mut from_dir = cwd.to_path_buf();
    let mut output: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--apply" => {
                apply = true;
                i += 1;
            }
            "--from" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet migrate: --from requires a directory");
                    return ExitCode::Usage;
                };
                from_dir = PathBuf::from(val);
                i += 2;
            }
            "--output" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet migrate: --output requires a path");
                    return ExitCode::Usage;
                };
                output = Some(PathBuf::from(val));
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet migrate: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match migrate_directory(&from_dir, apply, output.as_deref()) {
        Ok(report) => {
            if let Some(path) = report.written_path {
                crate::write_line(
                    stdout,
                    &format!(
                        "migrated {} (gates={}, guards={}, thresholds={}, bites={})",
                        path.display(),
                        report.gates_count,
                        report.guards_count,
                        report.thresholds_count,
                        report.bites_count
                    ),
                )
            } else {
                crate::write_text(stdout, &report.toml)
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet migrate: {err}");
            ExitCode::Error
        }
    }
}

fn run_pack_list(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut registry = cwd.join("packs");
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--registry" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet pack list: --registry requires a directory");
                    return ExitCode::Usage;
                };
                registry = PathBuf::from(val);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet pack list: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match load_verified_registry(&registry, None) {
        Ok((_, packs)) => {
            if json_mode {
                crate::write_line(stdout, &format_list_json(&packs))
            } else {
                for vp in packs {
                    let _ = writeln!(
                        stdout,
                        "{} {} [verified] - {}",
                        vp.manifest.pack.id, vp.manifest.pack.version, vp.manifest.pack.description
                    );
                }
                ExitCode::Ok
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet pack list: {err}");
            ExitCode::Error
        }
    }
}

fn run_pack_verify(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut target: Option<&str> = None;
    let mut registry: Option<PathBuf> = None;
    let mut pubkey_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--registry" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet pack verify: --registry requires a directory"
                    );
                    return ExitCode::Usage;
                };
                registry = Some(PathBuf::from(val));
                i += 2;
            }
            "--pubkey" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet pack verify: --pubkey requires a path");
                    return ExitCode::Usage;
                };
                pubkey_path = Some(PathBuf::from(val));
                i += 2;
            }
            other if !other.starts_with('-') && target.is_none() => {
                target = Some(other);
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet pack verify: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let Some(target_arg) = target else {
        let _ = writeln!(
            stderr,
            "ratchet pack verify: missing pack directory or pack id"
        );
        return ExitCode::Usage;
    };
    let direct_path = PathBuf::from(target_arg);
    let default_registry = registry.clone().unwrap_or_else(|| cwd.join("packs"));
    let pack_dir = if direct_path.join(PACK_FILENAME).is_file() {
        direct_path
    } else {
        default_registry.join(target_arg)
    };
    let resolved_pubkey = pubkey_path.unwrap_or_else(|| {
        if registry.is_none()
            && let Some(parent) = pack_dir.parent()
            && parent.join(REGISTRY_PUBKEY_FILENAME).is_file()
        {
            return parent.join(REGISTRY_PUBKEY_FILENAME);
        }
        default_registry.join(REGISTRY_PUBKEY_FILENAME)
    });
    let pubkey = match parse_pubkey_file(&resolved_pubkey) {
        Ok(pk) => pk,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet pack verify: {err}");
            return ExitCode::Error;
        }
    };
    match verify_pack(&pack_dir, &pubkey) {
        Ok(vp) => crate::write_line(
            stdout,
            &format!(
                "verified {}@{} ({})",
                vp.manifest.pack.id, vp.manifest.pack.version, vp.signature.canonical_digest
            ),
        ),
        Err(err) => {
            let _ = writeln!(stderr, "ratchet pack verify: {err}");
            ExitCode::Error
        }
    }
}

fn run_pack_detect(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo = cwd.to_path_buf();
    let mut registry = cwd.join("packs");
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet pack detect: --repo requires a directory");
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            "--registry" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet pack detect: --registry requires a directory"
                    );
                    return ExitCode::Usage;
                };
                registry = PathBuf::from(val);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet pack detect: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match detect_packs(&repo, &registry, None) {
        Ok(matches) => {
            if json_mode {
                crate::write_line(stdout, &format_detect_json(&matches))
            } else if matches.is_empty() {
                crate::write_line(stdout, "no matching stack pack (fallback: llm-research)")
            } else {
                for m in matches {
                    let _ = writeln!(
                        stdout,
                        "{} {} (files={}, lockfiles={})",
                        m.pack.manifest.pack.id,
                        m.pack.manifest.pack.version,
                        m.matched_files.join(","),
                        m.matched_lockfiles.join(",")
                    );
                }
                ExitCode::Ok
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet pack detect: {err}");
            ExitCode::Error
        }
    }
}

fn run_pack_sign(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut pack_dir: Option<PathBuf> = None;
    let mut key_arg: Option<&str> = None;
    let mut registry: Option<PathBuf> = None;
    let mut key_id = DEFAULT_KEY_ID;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--key" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet pack sign: --key requires hex or file path");
                    return ExitCode::Usage;
                };
                key_arg = Some(*val);
                i += 2;
            }
            "--registry" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet pack sign: --registry requires a directory");
                    return ExitCode::Usage;
                };
                registry = Some(PathBuf::from(val));
                i += 2;
            }
            "--key-id" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet pack sign: --key-id requires a value");
                    return ExitCode::Usage;
                };
                key_id = *val;
                i += 2;
            }
            other if !other.starts_with('-') && pack_dir.is_none() => {
                pack_dir = Some(PathBuf::from(other));
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet pack sign: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let (Some(dir), Some(key_input)) = (pack_dir, key_arg) else {
        let _ = writeln!(stderr, "ratchet pack sign: requires <pack-dir> and --key");
        return ExitCode::Usage;
    };
    let seed = match parse_seed_input(key_input) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet pack sign: {err}");
            return ExitCode::Error;
        }
    };
    let sig = match sign_pack(&dir, &seed, key_id) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet pack sign: {err}");
            return ExitCode::Error;
        }
    };
    let reg_dir = registry.unwrap_or_else(|| dir.parent().unwrap_or(cwd).to_path_buf());
    if let Err(err) = update_registry(&reg_dir, &seed, key_id) {
        let _ = writeln!(stderr, "ratchet pack sign: {err}");
        return ExitCode::Error;
    }
    crate::write_line(
        stdout,
        &format!(
            "signed {}@{} ({})",
            sig.pack_id, sig.pack_version, sig.canonical_digest
        ),
    )
}

fn run_stats_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo_filter: Option<&str> = None;
    let mut telemetry_dir: Option<PathBuf> = None;
    let mut since_days: Option<u64> = None;
    let mut record_json: Option<&str> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet stats: --repo requires a name");
                    return ExitCode::Usage;
                };
                repo_filter = Some(*val);
                i += 2;
            }
            "--dir" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet stats: --dir requires a directory");
                    return ExitCode::Usage;
                };
                telemetry_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--since-days" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet stats: --since-days requires a number");
                    return ExitCode::Usage;
                };
                let Ok(days) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet stats: invalid --since-days '{val}'");
                    return ExitCode::Usage;
                };
                since_days = Some(days);
                i += 2;
            }
            "--record-json" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet stats: --record-json requires a JSON payload"
                    );
                    return ExitCode::Usage;
                };
                record_json = Some(*val);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet stats: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let dir = telemetry_dir.unwrap_or_else(default_telemetry_dir);
    let now = now_epoch_secs();
    if let Some(raw) = record_json {
        let event = match parse_event_json(raw, now) {
            Ok(ev) => ev,
            Err(err) => {
                let _ = writeln!(stderr, "ratchet stats: {err}");
                return ExitCode::Error;
            }
        };
        let dest = match append_event(&dir, &event) {
            Ok(path) => path,
            Err(err) => {
                let _ = writeln!(stderr, "ratchet stats: {err}");
                return ExitCode::Error;
            }
        };
        return if json_mode {
            crate::write_line(stdout, &event.to_json())
        } else {
            crate::write_line(
                stdout,
                &format!("recorded {} event to {}", event.kind(), dest.display()),
            )
        };
    }
    let mut events = read_events(&dir);
    let local_name = infer_repo_name(cwd);
    events.extend(ingest_repo_local(cwd, &local_name));
    let summary = compute_stats(&events, repo_filter, since_days, now);
    if json_mode {
        crate::write_line(stdout, &summary.to_json())
    } else {
        crate::write_text(stdout, &summary.format_text())
    }
}

fn run_fleet_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut cli_roots: Vec<PathBuf> = Vec::new();
    let mut cli_hosts: Vec<String> = Vec::new();
    let mut versions_dir: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet fleet: --root requires a directory");
                    return ExitCode::Usage;
                };
                cli_roots.push(PathBuf::from(val));
                i += 2;
            }
            "--host" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet fleet: --host requires an SSH alias");
                    return ExitCode::Usage;
                };
                cli_hosts.push((*val).to_owned());
                i += 2;
            }
            "--versions-dir" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet fleet: --versions-dir requires a directory");
                    return ExitCode::Usage;
                };
                versions_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--config" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet fleet: --config requires a file path");
                    return ExitCode::Usage;
                };
                config_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet fleet: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let cfg_path = config_path.unwrap_or_else(default_fleet_config_path);
    let file_cfg = match load_fleet_config(&cfg_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet fleet: {err}");
            return ExitCode::Error;
        }
    };
    let local_roots = if !cli_roots.is_empty() {
        cli_roots
    } else if !file_cfg.local_roots.is_empty() {
        file_cfg.local_roots
    } else {
        vec![cwd.to_path_buf()]
    };
    let mut hosts = file_cfg.hosts;
    for alias in cli_hosts {
        if !hosts.iter().any(|h| h.alias == alias) {
            hosts.push(SshHostConfig {
                alias,
                roots: Vec::new(),
                ratchet_bin: None,
            });
        }
    }
    let report = scan_fleet(
        &FleetScanOptions {
            local_roots,
            hosts,
            versions_dir: versions_dir.unwrap_or_else(default_versions_dir),
            installed_version: String::from(VERSION),
        },
        cwd,
        executor,
    );
    if json_mode {
        crate::write_line(stdout, &report.to_json())
    } else {
        crate::write_text(stdout, &report.format_text())
    }
}

fn run_formal_init(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut backend = "tla";
    let mut name = "model";
    let mut force = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--backend" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet formal init: --backend requires a value");
                    return ExitCode::Usage;
                };
                backend = *val;
                i += 2;
            }
            "--name" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet formal init: --name requires a value");
                    return ExitCode::Usage;
                };
                name = *val;
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet formal init: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match init_formal(cwd, backend, name, force) {
        Ok(report) => {
            if json_mode {
                crate::write_line(stdout, &report.to_json())
            } else {
                crate::write_text(stdout, &report.format_text())
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal init: {err}");
            ExitCode::Error
        }
    }
}

fn resolve_cli_path(cwd: &Path, raw: &str) -> PathBuf {
    let candidate = PathBuf::from(raw);
    let abs = if candidate.is_absolute() {
        candidate
    } else {
        cwd.join(candidate)
    };
    fs::canonicalize(&abs).unwrap_or(abs)
}

fn run_formal_audit_cmd(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut manifest: Option<PathBuf> = None;
    let mut paths = Vec::new();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet formal audit: --root requires a directory");
                    return ExitCode::Usage;
                };
                root = resolve_cli_path(cwd, val);
                i += 2;
            }
            "--manifest" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet formal audit: --manifest requires a path");
                    return ExitCode::Usage;
                };
                manifest = Some(resolve_cli_path(cwd, val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                let _ = writeln!(
                    stderr,
                    "ratchet formal audit: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
            pos => {
                paths.push(PathBuf::from(pos));
                i += 1;
            }
        }
    }
    let report = run_formal_audit(&root, &AuditOptions { manifest, paths }, executor);
    if json_mode {
        let _ = crate::write_line(stdout, &report.to_json());
    } else {
        let _ = crate::write_text(stdout, &report.format_text());
    }
    if report.passed {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

struct FormalCheckCliArgs {
    root: PathBuf,
    opts: CheckOptions,
    trace_out: Option<PathBuf>,
    json_mode: bool,
}

fn next_formal_val<'a>(
    args: &[&'a str],
    idx: usize,
    subcmd: &str,
    flag: &str,
    stderr: &mut dyn Write,
) -> Option<&'a str> {
    let val = args.get(idx + 1).copied();
    if val.is_none() {
        let _ = writeln!(stderr, "ratchet formal {subcmd}: {flag} requires a value");
    }
    val
}

fn parse_formal_check_cli_args(
    args: &[&str],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> Option<FormalCheckCliArgs> {
    let mut root = cwd.to_path_buf();
    let mut manifest: Option<PathBuf> = None;
    let mut opts = CheckOptions::new(PathBuf::new());
    let mut trace_out: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                root = resolve_cli_path(cwd, next_formal_val(args, i, "check", "--root", stderr)?);
                i += 2;
            }
            "--manifest" => {
                manifest = Some(resolve_cli_path(
                    cwd,
                    next_formal_val(args, i, "check", "--manifest", stderr)?,
                ));
                i += 2;
            }
            "--model" | "--only" => {
                let v = next_formal_val(args, i, "check", args[i], stderr)?;
                opts.model_filter = Some(v.to_owned());
                i += 2;
            }
            "--prover-cmd" => {
                let v = next_formal_val(args, i, "check", "--prover-cmd", stderr)?;
                opts.prover_cmd_override = Some(v.to_owned());
                i += 2;
            }
            "--seed" => {
                next_formal_val(args, i, "check", "--seed", stderr)?.clone_into(&mut opts.seed);
                i += 2;
            }
            "--trace-out" => {
                trace_out = Some(PathBuf::from(next_formal_val(
                    args,
                    i,
                    "check",
                    "--trace-out",
                    stderr,
                )?));
                i += 2;
            }
            "--no-cache" => {
                opts.no_cache = true;
                i += 1;
            }
            "--prove-bite" => {
                opts.prove_bite = true;
                i += 1;
            }
            "--model-bites-only" => {
                opts.model_bites_only = true;
                i += 1;
            }
            "--allow-bounded" => {
                opts.allow_bounded = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet formal check: unexpected argument '{other}'"
                );
                return None;
            }
        }
    }
    opts.manifest = manifest.unwrap_or_else(|| root.join(MANIFEST_PATH));
    Some(FormalCheckCliArgs {
        root,
        opts,
        trace_out,
        json_mode,
    })
}

fn run_formal_check_cmd(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(cli) = parse_formal_check_cli_args(args, cwd, stderr) else {
        return ExitCode::Usage;
    };
    match run_formal_check(&cli.root, &cli.opts, executor) {
        Ok(report) => {
            if let Some(dest) = cli.trace_out
                && let Err(err) = write_first_trace(&report, &dest)
            {
                let _ = writeln!(stderr, "ratchet formal check: {err}");
                return ExitCode::Error;
            }
            if cli.json_mode {
                let _ = crate::write_line(stdout, &report.to_json());
            } else {
                let _ = crate::write_text(stdout, &report.format_text());
            }
            if report.passed {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal check: {err}");
            ExitCode::Error
        }
    }
}

fn run_formal_trace_cmd(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut input_path: Option<PathBuf> = None;
    let mut out_test: Option<PathBuf> = None;
    let mut lang = "python";
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--input" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet formal trace: --input requires a path");
                    return ExitCode::Usage;
                };
                input_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--out-test" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet formal trace: --out-test requires a path");
                    return ExitCode::Usage;
                };
                out_test = Some(PathBuf::from(val));
                i += 2;
            }
            "--lang" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet formal trace: --lang requires a language");
                    return ExitCode::Usage;
                };
                lang = *val;
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet formal trace: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(path) = input_path else {
        let _ = writeln!(stderr, "ratchet formal trace: missing --input <path>");
        return ExitCode::Usage;
    };
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal trace: {err}");
            return ExitCode::Error;
        }
    };
    let trace = match parse_trace_input(&raw) {
        Ok(t) => t,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal trace: {err}");
            return ExitCode::Error;
        }
    };
    let mermaid = render_mermaid_statechart(&trace);
    let stub = render_regression_stub(&trace, lang);
    if let Some(dest) = &out_test {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = fs::create_dir_all(parent)
        {
            let _ = writeln!(stderr, "ratchet formal trace: {err}");
            return ExitCode::Error;
        }
        if let Err(err) = fs::write(dest, &stub) {
            let _ = writeln!(stderr, "ratchet formal trace: {err}");
            return ExitCode::Error;
        }
    }
    if json_mode {
        let payload = JsonValue::Object(vec![
            (String::from("model"), JsonValue::Str(trace.model)),
            (
                String::from("invariant"),
                trace.invariant.map_or(JsonValue::Null, JsonValue::Str),
            ),
            (String::from("mermaid"), JsonValue::Str(mermaid)),
            (String::from("regression_test"), JsonValue::Str(stub)),
        ])
        .to_json();
        crate::write_line(stdout, &payload)
    } else {
        let _ = writeln!(stdout, "```mermaid\n{mermaid}```");
        crate::write_text(stdout, &stub)
    }
}

#[allow(clippy::struct_excessive_bools)]
struct DstCliParsed {
    root: PathBuf,
    scenario: Option<String>,
    builtin_demo: bool,
    inject_bug: bool,
    trace_out: Option<PathBuf>,
    json_mode: bool,
    target: TargetDstOptions,
}

fn apply_dst_valued_flag(
    out: &mut DstCliParsed,
    cwd: &Path,
    flag: &str,
    val: &str,
    stderr: &mut dyn Write,
) -> bool {
    match flag {
        "--root" => out.root = resolve_cli_path(cwd, val),
        "--cmd" => out.target.command = Some(val.to_owned()),
        "--scenario" => out.scenario = Some(val.to_owned()),
        "--seed-env" => out.target.seed_env = Some(val.to_owned()),
        "--swarm-mask-env" => out.target.swarm_mask_env = Some(val.to_owned()),
        "--seeds" => {
            if let Err(err) = parse_seed_spec(val) {
                let _ = writeln!(stderr, "ratchet formal dst: {err}");
                return false;
            }
            out.target.seeds_spec = Some(val.to_owned());
        }
        "--seed" => {
            let Ok(n) = val.parse::<u64>() else {
                let _ = writeln!(stderr, "ratchet formal dst: invalid --seed '{val}'");
                return false;
            };
            out.target.exact_seed = Some(n);
        }
        "--step-limit" => {
            let Ok(n) = val.parse::<u64>() else {
                let _ = writeln!(stderr, "ratchet formal dst: invalid --step-limit '{val}'");
                return false;
            };
            out.target.step_limit = Some(n);
        }
        "--reach-site" => {
            let Ok(spec) = ReachSiteSpec::parse(val) else {
                let _ = writeln!(stderr, "ratchet formal dst: invalid --reach-site '{val}'");
                return false;
            };
            out.target.reach_sites.push(spec);
        }
        "--replay" => {
            if let Err(err) = ReplayToken::decode(val) {
                let _ = writeln!(stderr, "ratchet formal dst: {err}");
                return false;
            }
            out.target.replay = Some(val.to_owned());
        }
        _ => out.trace_out = Some(PathBuf::from(val)),
    }
    true
}

fn parse_formal_dst_args(
    args: &[&str],
    cwd: &Path,
    stderr: &mut dyn Write,
) -> Option<DstCliParsed> {
    let mut out = DstCliParsed {
        root: cwd.to_path_buf(),
        scenario: None,
        builtin_demo: false,
        inject_bug: false,
        trace_out: None,
        json_mode: false,
        target: TargetDstOptions::default(),
    };
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" | "--cmd" | "--scenario" | "--seeds" | "--seed" | "--seed-env"
            | "--swarm-mask-env" | "--step-limit" | "--reach-site" | "--replay" | "--trace-out" => {
                let val = next_formal_val(args, i, "dst", args[i], stderr)?;
                if !apply_dst_valued_flag(&mut out, cwd, args[i], val, stderr) {
                    return None;
                }
                i += 2;
            }
            "--require-diversity" => {
                out.target.require_diversity = true;
                i += 1;
            }
            "--builtin-demo" => {
                out.builtin_demo = true;
                i += 1;
            }
            "--inject-bug" => {
                out.inject_bug = true;
                i += 1;
            }
            "--json" => {
                out.json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet formal dst: unexpected argument '{other}'");
                return None;
            }
        }
    }
    Some(out)
}

fn run_formal_dst_cmd(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(cli) = parse_formal_dst_args(args, cwd, stderr) else {
        return ExitCode::Usage;
    };
    let use_builtin = cli.builtin_demo
        || (cli.scenario.is_some()
            && cli.target.command.is_none()
            && cli.target.replay.is_none()
            && cli.target.reach_sites.is_empty());
    if use_builtin {
        let seeds = cli
            .target
            .seeds_spec
            .as_deref()
            .map_or(Ok(16_u64), str::parse::<u64>);
        let Ok(seeds_n) = seeds else {
            let _ = writeln!(
                stderr,
                "ratchet formal dst: --builtin-demo requires numeric --seeds"
            );
            return ExitCode::Usage;
        };
        let opts = DstOptions {
            scenario: cli.scenario.unwrap_or_else(|| String::from("all")),
            seeds: seeds_n,
            exact_seed: cli.target.exact_seed,
            inject_bug: cli.inject_bug,
        };
        return match run_dst_suite(&opts) {
            Ok(report) => {
                if let Some(dest) = cli.trace_out
                    && let Err(err) = write_failing_trace(&report, &dest)
                {
                    let _ = writeln!(stderr, "ratchet formal dst: {err}");
                    return ExitCode::Error;
                }
                if cli.json_mode {
                    let _ = crate::write_line(stdout, &report.to_json());
                } else {
                    let _ = crate::write_text(stdout, &report.format_text());
                }
                if report.passed {
                    ExitCode::Ok
                } else {
                    ExitCode::Error
                }
            }
            Err(err) => {
                let _ = writeln!(stderr, "ratchet formal dst: {err}");
                ExitCode::Error
            }
        };
    }
    match run_target_dst_campaign(&cli.root, &cli.target, executor) {
        Ok(report) => {
            if cli.json_mode {
                let _ = crate::write_line(stdout, &report.to_json());
            } else {
                let _ = crate::write_text(stdout, &report.format_text());
            }
            if report.passed {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet formal dst: {err}");
            ExitCode::Error
        }
    }
}

fn run_formal_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        ["init", rest @ ..] => run_formal_init(rest, cwd, stdout, stderr),
        ["audit", rest @ ..] => run_formal_audit_cmd(rest, cwd, executor, stdout, stderr),
        ["check", rest @ ..] => run_formal_check_cmd(rest, cwd, executor, stdout, stderr),
        ["trace", rest @ ..] => run_formal_trace_cmd(rest, stdout, stderr),
        ["dst", rest @ ..] => run_formal_dst_cmd(rest, cwd, executor, stdout, stderr),
        ["trace-check", rest @ ..] => {
            crate::formal_deep_cli::run_trace_check_cmd(rest, stdout, stderr)
        }
        ["policy", rest @ ..] => {
            crate::formal_deep_cli::run_policy_cmd(rest, cwd, executor, stdout, stderr)
        }
        ["refine", rest @ ..] => {
            crate::formal_deep_cli::run_refine_cmd(rest, cwd, executor, stdout, stderr)
        }
        ["conservation", rest @ ..] => {
            crate::formal_deep_cli::run_conservation_cmd(rest, stdout, stderr)
        }
        [] => {
            let _ = writeln!(
                stderr,
                "ratchet formal: missing subcommand (init|audit|check|trace|dst|trace-check|policy|refine|conservation)"
            );
            ExitCode::Usage
        }
        [other, ..] => {
            let _ = writeln!(stderr, "ratchet formal: unknown subcommand '{other}'");
            ExitCode::Usage
        }
    }
}

fn run_pack_triggers(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut json_mode = false;
    let mut pack_id = None;
    for &arg in args {
        if arg == "--json" {
            json_mode = true;
        } else if !arg.starts_with("--") && pack_id.is_none() {
            pack_id = Some(arg);
        } else {
            let _ = writeln!(stderr, "ratchet pack triggers: unexpected argument '{arg}'");
            return ExitCode::Usage;
        }
    }
    let Some(id) = pack_id else {
        let _ = writeln!(stderr, "ratchet pack triggers: <pack-id> is required");
        return ExitCode::Usage;
    };
    let triggers = ratchet_core::packs::verification_class_triggers(id);
    if json_mode {
        let rows: Vec<JsonValue> = triggers
            .iter()
            .map(|t| {
                JsonValue::Object(vec![
                    (
                        String::from("application_type"),
                        JsonValue::Str(t.application_type.clone()),
                    ),
                    (
                        String::from("gates"),
                        JsonValue::Array(t.gates.iter().cloned().map(JsonValue::Str).collect()),
                    ),
                ])
            })
            .collect();
        let _ = writeln!(stdout, "{}", JsonValue::Array(rows).to_json());
    } else {
        for t in &triggers {
            let _ = writeln!(stdout, "{}: {}", t.application_type, t.gates.join(", "));
        }
    }
    ExitCode::Ok
}

fn run_pack_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        ["list", rest @ ..] => run_pack_list(rest, cwd, stdout, stderr),
        ["verify", rest @ ..] => run_pack_verify(rest, cwd, stdout, stderr),
        ["detect", rest @ ..] => run_pack_detect(rest, cwd, stdout, stderr),
        ["sign", rest @ ..] => run_pack_sign(rest, cwd, stdout, stderr),
        ["triggers", rest @ ..] => run_pack_triggers(rest, stdout, stderr),
        [] => {
            let _ = writeln!(
                stderr,
                "ratchet pack: missing subcommand (list|verify|detect|sign|triggers)"
            );
            ExitCode::Usage
        }
        [other, ..] => {
            let _ = writeln!(stderr, "ratchet pack: unknown subcommand '{other}'");
            ExitCode::Usage
        }
    }
}

fn run_restack_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut opts = ratchet_core::restack::RestackOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--onto" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet restack: --onto requires a ref");
                    return ExitCode::Usage;
                };
                opts.onto = Some((*val).to_owned());
                i += 2;
            }
            "--remote" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet restack: --remote requires a name");
                    return ExitCode::Usage;
                };
                (*val).clone_into(&mut opts.remote);
                i += 2;
            }
            "--push" => {
                opts.push = true;
                i += 1;
            }
            "--dry-run" => {
                opts.dry_run = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet restack: unknown option '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match ratchet_core::restack::run_restack(cwd, &opts) {
        Ok(report) => {
            let written = if json_mode {
                writeln!(stdout, "{}", report.to_json())
            } else {
                write!(stdout, "{}", report.format_text())
            };
            written.map_or(ExitCode::Error, |()| ExitCode::Ok)
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet restack: {err}");
            ExitCode::Error
        }
    }
}

fn run_explain_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut topic: Option<&str> = None;
    let mut list_mode = false;
    let mut json_mode = false;
    for &arg in args {
        match arg {
            "--list" => list_mode = true,
            "--json" => json_mode = true,
            other if other.starts_with('-') => {
                let _ = writeln!(stderr, "ratchet explain: unknown option '{other}'");
                return ExitCode::Usage;
            }
            pos => {
                if topic.is_some() {
                    let _ = writeln!(stderr, "ratchet explain: unexpected argument '{pos}'");
                    return ExitCode::Usage;
                }
                topic = Some(pos);
            }
        }
    }
    if list_mode {
        let mut items = ratchet_core::explain::list_core_topics();
        for rule in ratchet_guards::rules::RULE_NAMES {
            items.push((String::from(rule), String::from("rule")));
        }
        let written = if json_mode {
            let arr = items
                .iter()
                .map(|(id, kind)| {
                    JsonValue::Object(vec![
                        (String::from("id"), JsonValue::Str(id.clone())),
                        (String::from("kind"), JsonValue::Str(kind.clone())),
                    ])
                })
                .collect();
            writeln!(stdout, "{}", JsonValue::Array(arr).to_json())
        } else {
            let mut out = String::new();
            for (id, kind) in &items {
                out.push_str(kind);
                out.push('\t');
                out.push_str(id);
                out.push('\n');
            }
            write!(stdout, "{out}")
        };
        return written.map_or(ExitCode::Error, |()| ExitCode::Ok);
    }
    let Some(key) = topic else {
        let _ = writeln!(
            stderr,
            "ratchet explain: missing topic (pass <gate|rule|concept|dispute> or --list)"
        );
        return ExitCode::Usage;
    };
    let entry = ratchet_core::explain::explain_topic(key, cwd).or_else(|| {
        ratchet_guards::rules::explain_rule(key).map(|r| ratchet_core::explain::ExplainEntry {
            kind: String::from("rule"),
            id: String::from(r.rule),
            summary: format!("{} ({})", r.decision.as_str(), r.because),
            guidance: String::from(r.way_out),
            example: format!("ratchet explain {}", r.rule),
        })
    });
    let Some(found) = entry else {
        let _ = writeln!(
            stderr,
            "ratchet explain: unknown topic '{key}' (try `ratchet explain --list`)"
        );
        return ExitCode::Usage;
    };
    let written = if json_mode {
        writeln!(stdout, "{}", found.to_json())
    } else {
        write!(stdout, "{}", found.format_text())
    };
    written.map_or(ExitCode::Error, |()| ExitCode::Ok)
}

fn run_render_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut write_flag = false;
    let mut check_flag = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet render: --root requires a directory");
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--write" => {
                write_flag = true;
                i += 1;
            }
            "--check" => {
                check_flag = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet render: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    if write_flag && check_flag {
        let _ = writeln!(
            stderr,
            "ratchet render: pass at most one of --write or --check"
        );
        return ExitCode::Usage;
    }
    match ratchet_core::render::run_render(&root, write_flag) {
        Ok(report) => {
            let out_code = if json_mode {
                crate::write_line(stdout, &report.to_json())
            } else {
                crate::write_text(stdout, &report.format_text())
            };
            if out_code != ExitCode::Ok || !report.passed {
                ExitCode::Error
            } else {
                ExitCode::Ok
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet render: {err}");
            ExitCode::Error
        }
    }
}

pub(crate) fn dispatch_command(
    refs: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Option<ExitCode> {
    let code = match refs {
        ["adopt", rest @ ..] => run_adopt_command(rest, cwd, stdout, stderr),
        ["shadow-report", rest @ ..] => {
            run_shadow_report_command(rest, cwd, executor, stdout, stderr)
        }
        ["enforce", rest @ ..] => run_enforce_command(rest, cwd, executor, stdout, stderr),
        ["restack", rest @ ..] => run_restack_command(rest, cwd, stdout, stderr),
        ["render", rest @ ..] => run_render_command(rest, cwd, stdout, stderr),
        ["explain", rest @ ..] => run_explain_command(rest, cwd, stdout, stderr),
        ["safeguard", rest @ ..] => run_safeguard_command(rest, cwd, stdout, stderr),
        ["migrate", rest @ ..] => run_migrate_command(rest, cwd, stdout, stderr),
        ["pack", rest @ ..] => run_pack_command(rest, cwd, stdout, stderr),
        ["formal", rest @ ..] => run_formal_command(rest, cwd, executor, stdout, stderr),
        ["stats", rest @ ..] => run_stats_command(rest, cwd, stdout, stderr),
        ["fleet", rest @ ..] => run_fleet_command(rest, cwd, executor, stdout, stderr),
        _ => return None,
    };
    Some(code)
}
