mod attest_cmd;
mod ci_cmd;
mod conformance_cmd;
mod daemon_cli;
mod formal_deep_cli;
mod gate_cmd;
mod help;
mod pipeline_cmd;
mod quality_cmd;

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub use daemon_cli::run_daemon_main;

use ratchet_core::adopt::{
    AdoptOptions, SafeguardOptions, adopt_instant_floor, materialize_safeguards,
};
use ratchet_core::ci_ops::{append_jsonl, run_stamp};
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
use ratchet_core::runner::{
    BiteOptions, CheckFilter, CheckReport, CommandExecutor, DoctorOptions, MergeReadyOptions,
    ParallelRecipeOptions, SystemExecutor, check_bite_shards, create_dispute,
    evaluate_merge_ready_with_options, list_disputes, load_bites, load_config_or_manifest,
    merge_bite_timings, parse_bite_shard, recommend_next, run_audit, run_bites_with_options,
    run_doctor_with_options, run_gates, run_parallel_recipes, run_self_bites, run_status,
    run_watch_ci,
};
use ratchet_core::shadow::{
    EnforceOptions, ShadowAdoptOptions, ShadowReportOptions, adopt_shadow, enforce_shadow,
    shadow_report,
};
use ratchet_core::telemetry::{
    append_event, compute_stats, default_telemetry_dir, infer_repo_name, ingest_repo_local,
    now_epoch_secs, parse_event_json, read_events,
};
use ratchet_core::{CONFIG_FILENAME, ExitCode, JsonValue, RatchetConfig, TARGET, VERSION};
use ratchet_guards::{HookEvent, PROTOCOL_VERSION, RuntimeFormat, run_hook};

const HELP_TEXT: &str = "\
Usage: ratchet <command>

Commands:
  hook <event> [--format <fmt>]            Run guard hook reading JSON from stdin
  check [--tier <0|1|2>] [--gate <n>] [--gates <csv>] [--first <csv>] [--serial <csv>] [--fail-fast] [--daemon|--no-daemon] [--socket <p>] [--json]  Run gates
  check-push [--json]                      Run Tier 0 and Tier 1 pre-push gates
  check-deep [--json]                      Run Tier 2 deep gates
  gate <name> [args...]                    Run a built-in zero-dependency Ratchet gate (--list, --help)
  daemon <start|stop|status|workspace|invalidate|install-service>  Manage local ratchetd gate daemon
  tui [--once] [--json] [--no-ansi]        Render live gate, ceiling, cache, owed, guard TUI
  bite [--self] [--changed] [--gate <n>...] [--shard <k/n>] [--shard-check [n]] [--timing <p>] [--merge-timing <d> --out <p>] [--list] [gates...]  Run or list quality/bites.toml proofs
  merge-ready [record] [--root <d>] [--base <r>] [--head <r>] [--target <b>] [--current] [--tier1 <s>] [--deep <p|s>] [--report <p>] [--attestation <p>] [--attestation-pubkey <p>] [--require-attestation] [--json]  Check merge policy, guards, and review attestation, or record a review verdict
  attest <keygen|review-sign|generate|verify|report> [...]  Manage out-of-band review attestations and assurance certificates
  watch-ci [--branch <b>] [--repo <r>]     Inspect or watch CI runs via gh
  ci <subcommand> [...]                    Run CI orchestration helpers (jobs, budget, forge-runs, already-proven, cache-restore, gate-cache, report, red-gates, changed, with-service)
  next                                     Recommend the single next repository action
  audit [--root <d>] [--json]              Validate ratchet.toml, guards, and bites
  conformance [--incidents] [--json]       Audit method conformance, bites, workflows, and incidents
  triggers [--count] [--reviews] [--json]  Scan repository code:* capability triggers or owed architecture reviews
  owed [--fill-first] [--comments] [--json]  Inspect and prioritize quality/owed.toml ledger
  upgrade [--apply] [--record-owed] [--version <v>] [--ref <sha>] [--json]  Upgrade Ratchet pins, workflows, and fail-closed checks
  doctor [--root <d>] [--repair-pins] [--prune-pins] [--repair-locks] [--json]  Check environment and configuration health
  status [--json]                          Show concise repository ratchet status
  dispute [--list | --new <s> --reason <t>]  List or create dispute records
  docs [--write]                           Render read-only binding.md from ratchet.toml
  adopt [--repo <d>] [--pack <id>] [--shadow] [--apply] [--force] [--json]  Adopt Instant Floor or Shadow Mode
  shadow-report [--repo <d>] [--since-commits <n>] [--eval] [--json]        Aggregate local shadow-mode report
  enforce [--repo <d>] [--branch <b>] [--apply] [--dry-run] [--json]        Flip shadow mode to enforced Ratchet
  safeguard [--repo <d>] [--trigger <t>] [--apply] [--json]      Materialize owed safeguards
  migrate [--apply] [--from <d>] [--output <p>]  Migrate legacy files to ratchet.toml
  pack <list|verify|detect|sign> [...]     Manage and verify Signed Stack Packs
  formal <init|audit|check|trace|dst|trace-check|policy|refine|conservation> [...]  Run executable formal verification and DST
  quality <subcommand> [args...]           Run metrics, reachability, encapsulation, hazards, purity, coverage, mutation, and eval engines
  merge [<branch>|--records|--deep]        Merge local branch, records, or run deep tip proof
  drain <action> [ref] [options]           Drain queued tickets across parallel worktrees
  feature-preflight <ref> [options]        Verify ticket, branch, and working-tree readiness
  lane [--touches <base> <p...>] [<base>]  Classify changed files into pages or full lane
  split <check|apply> <ref> --plan <f>     Validate or apply a ticket split plan
  route [--summary] [--fleet] [--json]     Recommend next method step or fleet summary
  companions [--check|--preamble|--roles|--config|--discover|--json]  Inspect companion plugins
  plugin-pin [--root <d>] [--plugin <d>]   Verify pinned Ratchet plugin version and tree
  documents <expire|cited|stale|passed|prunable> [pages...]  Manage method documents
  questions <record|report> [options]      Record or report standing-answer proposals
  timed <secs> [--grace <s>] -- <cmd...>   Run a command with a wall-clock process-group timeout
  expect-outputs [--base <r>] [--json]     List added or altered recorded outputs
  fault-proxy --upstream <h:p> -- <cmd...> Run TCP fault-injection proxy with HTTP control API
  quotes <findings.json> [--record k=p]    Verify review finding quotes against records
  adr-renumber <from> <to> [--file <p>]    Renumber an ADR and update its citations
  drift [--window <n>] [--json]            Measure structural drift (co-change, hotspots, crowding)
  release <bump|check|publish-check> [...] Manage release tags, verification, and publish checks
  publish-check <start.json> [--root <d>] [--before-resume]  Verify a pipeline run published nothing unauthorised
  telemetry-sink --service <n> [--require <csv>] [--wait <s>] [--port <p>] -- <cmd...>  Capture local OTLP exports and verify service signals
  application-types [<type>...]            List application types or narrowed method questions
  run-time <start|end|line> [--root <d>]   Stamp or report pipeline run time and check counts
  criteria-digest <heading> [<file>]       Compute the git blob digest of a criteria section
  stats [--repo <r>] [--dir <d>] [--since-days <n>] [--record-json <j>] [--json]  Show or record telemetry stats
  fleet [--root <d>...] [--host <h>...] [--versions-dir <d>] [--config <p>] [--json]  Scan local and configured remote repos
  version [--json]                         Print CLI version and target
  self-check                               Verify built-in guard protocol
  help                                     Show this help message

Events:
  pre-tool, post-tool, stop, session-start, subagent-start

Formats:
  auto, claude, antigravity, codex, grok, pi, opencode, v2

Options:
  -V, --version                            Print CLI version and target
  -h, --help                               Show this help message";

#[must_use]
pub fn version_json() -> String {
    JsonValue::Object(vec![
        (
            String::from("name"),
            JsonValue::Str(String::from("ratchet")),
        ),
        (
            String::from("version"),
            JsonValue::Str(String::from(VERSION)),
        ),
        (String::from("target"), JsonValue::Str(String::from(TARGET))),
        (
            String::from("protocol"),
            JsonValue::U64(u64::from(PROTOCOL_VERSION)),
        ),
    ])
    .to_json()
}

fn write_line(writer: &mut dyn Write, text: &str) -> ExitCode {
    if writeln!(writer, "{text}").is_ok() {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn write_text(writer: &mut dyn Write, text: &str) -> ExitCode {
    if write!(writer, "{text}").is_ok() {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn emit_self_check(ok: bool, stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    if ok {
        write_line(
            stdout,
            &format!("ratchet: self-check ok ({VERSION}, protocol v{PROTOCOL_VERSION})"),
        )
    } else {
        let _ = writeln!(stderr, "ratchet: self-check failed");
        ExitCode::Error
    }
}

fn load_config_or_err(cwd: &Path, stderr: &mut dyn Write) -> Option<RatchetConfig> {
    match RatchetConfig::load(&cwd.join(CONFIG_FILENAME)) {
        Ok(cfg) => Some(cfg),
        Err(err) => {
            let _ = writeln!(stderr, "ratchet: {err}");
            None
        }
    }
}

fn run_hook_command(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some((event_arg, rest)) = args.split_first() else {
        let _ = writeln!(stderr, "ratchet hook: missing event (try --help)");
        return ExitCode::Usage;
    };
    let Some(event) = HookEvent::from_cli_arg(event_arg) else {
        let _ = writeln!(stderr, "ratchet hook: unknown event '{event_arg}'");
        return ExitCode::Usage;
    };
    let mut format = RuntimeFormat::Auto;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i];
        if arg == "--format" {
            let Some(val) = rest.get(i + 1) else {
                let _ = writeln!(stderr, "ratchet hook: --format requires a value");
                return ExitCode::Usage;
            };
            let Some(parsed) = RuntimeFormat::parse(val) else {
                let _ = writeln!(stderr, "ratchet hook: unknown format '{val}'");
                return ExitCode::Usage;
            };
            format = parsed;
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--format=") {
            let Some(parsed) = RuntimeFormat::parse(val) else {
                let _ = writeln!(stderr, "ratchet hook: unknown format '{val}'");
                return ExitCode::Usage;
            };
            format = parsed;
            i += 1;
        } else {
            let _ = writeln!(stderr, "ratchet hook: unexpected argument '{arg}'");
            return ExitCode::Usage;
        }
    }
    let mut input = String::new();
    if stdin.read_to_string(&mut input).is_err() {
        let _ = writeln!(stderr, "ratchet hook: failed to read stdin");
        return ExitCode::Error;
    }
    let rendered = run_hook(event, &input, format, cwd);
    if rendered.is_empty() {
        ExitCode::Ok
    } else {
        write_line(stdout, &rendered)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonMode {
    Direct,
    Attach,
    AutoStart,
}

const fn default_daemon_mode(auto: bool) -> DaemonMode {
    if auto {
        DaemonMode::AutoStart
    } else {
        DaemonMode::Attach
    }
}

struct CheckCliArgs {
    tiers: Vec<String>,
    gate: Option<String>,
    gates: Vec<String>,
    first: Vec<String>,
    serial: Vec<String>,
    serial_groups: Vec<Vec<String>>,
    alone: Vec<String>,
    wide: Vec<String>,
    runner: Option<String>,
    report: Option<PathBuf>,
    jobs: Option<usize>,
    budget: Option<String>,
    partial: bool,
    root: Option<PathBuf>,
    recipes: Option<Vec<String>>,
    fail_fast: bool,
    json_mode: bool,
    daemon_mode: DaemonMode,
    socket_override: Option<PathBuf>,
}

fn parse_csv_flag(val: &str, flag: &str, stderr: &mut dyn Write) -> Option<Vec<String>> {
    let parsed: Vec<String> = val
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if parsed.is_empty() {
        let _ = writeln!(stderr, "ratchet check: {flag} requires at least one gate");
        None
    } else {
        Some(parsed)
    }
}

fn consume_gate_tokens(
    args: &[&str],
    i: &mut usize,
    flag: &str,
    stderr: &mut dyn Write,
) -> Option<Vec<String>> {
    *i += 1;
    let mut out = Vec::new();
    while *i < args.len() && !args[*i].starts_with('-') {
        for part in args[*i].split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
        *i += 1;
    }
    if out.is_empty() {
        let _ = writeln!(stderr, "ratchet check: {flag} requires at least one gate");
        None
    } else {
        Some(out)
    }
}

fn parse_check_args(
    args: &[&str],
    default_tiers: &[&str],
    stderr: &mut dyn Write,
) -> Option<CheckCliArgs> {
    let mut tier_override: Option<String> = None;
    let mut gate: Option<String> = None;
    let mut gates: Vec<String> = Vec::new();
    let mut first: Vec<String> = Vec::new();
    let mut serial: Vec<String> = Vec::new();
    let mut serial_groups: Vec<Vec<String>> = Vec::new();
    let mut alone: Vec<String> = Vec::new();
    let mut wide: Vec<String> = Vec::new();
    let mut runner: Option<String> = None;
    let mut report: Option<PathBuf> = None;
    let mut jobs: Option<usize> = None;
    let mut budget: Option<String> = None;
    let mut partial = false;
    let mut root: Option<PathBuf> = None;
    let mut recipes: Option<Vec<String>> = None;
    let mut fail_fast = false;
    let mut json_mode = false;
    let mut daemon_mode = default_daemon_mode(daemon_cli::daemon_auto_enabled());
    let mut socket_override: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--" => {
                recipes = Some(args[i + 1..].iter().map(|s| (*s).to_owned()).collect());
                break;
            }
            "--tier" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --tier requires a value");
                    return None;
                };
                if !matches!(*val, "0" | "1" | "2") {
                    let _ = writeln!(stderr, "ratchet check: invalid tier '{val}'");
                    return None;
                }
                tier_override = Some((*val).to_owned());
                i += 2;
            }
            "--gate" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --gate requires a value");
                    return None;
                };
                gate = Some((*val).to_owned());
                i += 2;
            }
            "--gates" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --gates requires a CSV list");
                    return None;
                };
                gates = parse_csv_flag(val, "--gates", stderr)?;
                i += 2;
            }
            "--first" => {
                first.extend(consume_gate_tokens(args, &mut i, "--first", stderr)?);
            }
            "--serial" => {
                let group = consume_gate_tokens(args, &mut i, "--serial", stderr)?;
                serial.extend(group.iter().cloned());
                serial_groups.push(group);
            }
            "--alone" => {
                alone.extend(consume_gate_tokens(args, &mut i, "--alone", stderr)?);
            }
            "--wide" => {
                wide.extend(consume_gate_tokens(args, &mut i, "--wide", stderr)?);
            }
            "--runner" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --runner requires a value");
                    return None;
                };
                runner = Some((*val).to_owned());
                i += 2;
            }
            "--report" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --report requires a path");
                    return None;
                };
                report = Some(PathBuf::from(val));
                i += 2;
            }
            "--jobs" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --jobs requires a positive integer");
                    return None;
                };
                let Ok(n) = val.parse::<usize>() else {
                    let _ = writeln!(stderr, "ratchet check: invalid --jobs '{val}'");
                    return None;
                };
                if n == 0 {
                    let _ = writeln!(stderr, "ratchet check: --jobs must be at least 1");
                    return None;
                }
                jobs = Some(n);
                i += 2;
            }
            "--budget" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --budget requires a value");
                    return None;
                };
                budget = Some((*val).to_owned());
                i += 2;
            }
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --root requires a directory");
                    return None;
                };
                root = Some(PathBuf::from(val));
                i += 2;
            }
            "--partial" => {
                partial = true;
                i += 1;
            }
            "--fail-fast" => {
                fail_fast = true;
                i += 1;
            }
            "--socket" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet check: --socket requires a path");
                    return None;
                };
                socket_override = Some(PathBuf::from(val));
                i += 2;
            }
            "--daemon" => {
                daemon_mode = DaemonMode::AutoStart;
                i += 1;
            }
            "--no-daemon" => {
                daemon_mode = DaemonMode::Direct;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet check: unexpected argument '{other}'");
                return None;
            }
        }
    }
    if !first.is_empty() || !serial.is_empty() || report.is_some() {
        daemon_mode = DaemonMode::Direct;
    }
    let tiers: Vec<String> = tier_override.map_or_else(
        || default_tiers.iter().map(|s| (*s).to_owned()).collect(),
        |t| vec![t],
    );
    Some(CheckCliArgs {
        tiers,
        gate,
        gates,
        first,
        serial,
        serial_groups,
        alone,
        wide,
        runner,
        report,
        jobs,
        budget,
        partial,
        root,
        recipes,
        fail_fast,
        json_mode,
        daemon_mode,
        socket_override,
    })
}

#[allow(clippy::cast_precision_loss)]
fn write_check_report(root: &Path, report_path: &Path, report: &CheckReport) {
    let target = root.join(report_path);
    for res in &report.results {
        let secs = (res.duration_ms as f64) / 1000.0;
        let status = if res.passed { "green" } else { "failed" };
        let mut fields = vec![
            (String::from("key"), JsonValue::Str(res.name.clone())),
            (
                String::from("seconds"),
                JsonValue::Float(format!("{secs:.3}")),
            ),
            (String::from("status"), JsonValue::Str(String::from(status))),
            (
                String::from("exit"),
                JsonValue::I64(i64::from(res.exit_code)),
            ),
        ];
        fields.extend(run_stamp(root, None));
        let _ = append_jsonl(&target, &JsonValue::Object(fields));
    }
}

fn run_check_command(
    args: &[&str],
    default_tiers: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let Some(cli) = parse_check_args(args, default_tiers, stderr) else {
        return ExitCode::Usage;
    };
    let work_root = cli.root.unwrap_or_else(|| cwd.to_path_buf());
    if cli.runner.is_some() || cli.recipes.is_some() {
        let jobs = cli.jobs.unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
        });
        let outcome = run_parallel_recipes(
            &work_root,
            &ParallelRecipeOptions {
                runner: cli.runner.unwrap_or_else(|| String::from("just")),
                recipes: cli.recipes.unwrap_or_default(),
                jobs,
                first: cli.first,
                serial_groups: cli.serial_groups,
                alone: cli.alone,
                wide: cli.wide,
                fail_fast: cli.fail_fast,
                partial: cli.partial,
                budget: cli.budget,
                report: cli.report,
            },
        );
        let out_status = write_text(stdout, &outcome.stdout);
        return if out_status != ExitCode::Ok || !outcome.passed {
            ExitCode::Error
        } else {
            ExitCode::Ok
        };
    }
    if cli.daemon_mode != DaemonMode::Direct
        && let Some(code) = daemon_cli::try_check_via_daemon(
            &work_root,
            &cli.tiers,
            cli.gate.as_deref(),
            &cli.gates,
            cli.fail_fast,
            cli.json_mode,
            cli.socket_override.as_deref(),
            cli.daemon_mode == DaemonMode::AutoStart,
            stdout,
        )
    {
        return code;
    }
    let Some(cfg) = load_config_or_err(&work_root, stderr) else {
        return ExitCode::Error;
    };
    let report = run_gates(
        &cfg,
        &work_root,
        &CheckFilter {
            tiers: cli.tiers,
            gate: cli.gate,
            gates: cli.gates,
            first: cli.first,
            serial: cli.serial,
            fail_fast: cli.fail_fast,
        },
        executor,
    );
    if let Some(ref rep) = cli.report {
        write_check_report(&work_root, rep, &report);
    }
    let out_status = if cli.json_mode {
        write_line(stdout, &report.to_json())
    } else {
        write_text(stdout, &report.format_text())
    };
    if out_status != ExitCode::Ok || !report.passed {
        ExitCode::Error
    } else {
        ExitCode::Ok
    }
}

fn run_bite_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut self_mode = false;
    let mut merge_timing: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut opts = BiteOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --root requires a directory");
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--self" => {
                self_mode = true;
                i += 1;
            }
            "--changed" => {
                opts.changed = true;
                i += 1;
            }
            "--pull-request-gates" => {
                opts.pull_request_gates = true;
                i += 1;
            }
            "--check-plantable" => {
                opts.check_plantable = true;
                i += 1;
            }
            "--list" => {
                opts.list_only = true;
                i += 1;
            }
            "--gate" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --gate requires a value");
                    return ExitCode::Usage;
                };
                opts.gates.push((*val).to_owned());
                i += 2;
            }
            "--shard" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --shard requires K/N");
                    return ExitCode::Usage;
                };
                match parse_bite_shard(val) {
                    Ok(s) => opts.shard = Some(s),
                    Err(e) => {
                        let _ = writeln!(stderr, "ratchet bite: {e}");
                        return ExitCode::Usage;
                    }
                }
                i += 2;
            }
            "--shard-check" => {
                if let Some(next) = args.get(i + 1)
                    && let Ok(n) = next.parse::<usize>()
                {
                    if n == 0 {
                        let _ = writeln!(stderr, "ratchet bite: --shard-check must be positive");
                        return ExitCode::Usage;
                    }
                    opts.shard_check = Some(n);
                    i += 2;
                } else {
                    opts.shard_check = Some(1);
                    i += 1;
                }
            }
            "--timing" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --timing requires a path");
                    return ExitCode::Usage;
                };
                opts.timing = Some(PathBuf::from(val));
                i += 2;
            }
            "--merge-timing" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --merge-timing requires a directory");
                    return ExitCode::Usage;
                };
                merge_timing = Some(PathBuf::from(val));
                i += 2;
            }
            "--out" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --out requires a path");
                    return ExitCode::Usage;
                };
                out_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--jobs" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --jobs requires a value");
                    return ExitCode::Usage;
                };
                let Ok(n) = val.parse::<usize>() else {
                    let _ = writeln!(stderr, "ratchet bite: invalid --jobs '{val}'");
                    return ExitCode::Usage;
                };
                if n == 0 {
                    let _ = writeln!(stderr, "ratchet bite: --jobs must be at least 1");
                    return ExitCode::Usage;
                }
                opts.jobs = Some(n);
                i += 2;
            }
            "--limit" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet bite: --limit requires a value");
                    return ExitCode::Usage;
                };
                let Ok(n) = val.parse::<usize>() else {
                    let _ = writeln!(stderr, "ratchet bite: invalid --limit '{val}'");
                    return ExitCode::Usage;
                };
                if n == 0 {
                    let _ = writeln!(stderr, "ratchet bite: --limit must be at least 1");
                    return ExitCode::Usage;
                }
                opts.limit = Some(n);
                i += 2;
            }
            other if other.starts_with('-') => {
                let _ = writeln!(stderr, "ratchet bite: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
            pos => {
                opts.gates.push((*pos).to_owned());
                i += 1;
            }
        }
    }
    if opts.changed && opts.pull_request_gates {
        let _ = writeln!(
            stderr,
            "ratchet bite: --changed and --pull-request-gates are mutually exclusive"
        );
        return ExitCode::Usage;
    }
    if opts.shard.is_some() && opts.shard_check.is_some() {
        let _ = writeln!(
            stderr,
            "ratchet bite: --shard and --shard-check cannot be used together"
        );
        return ExitCode::Usage;
    }
    if let Some(src_dir) = merge_timing {
        let dest = out_path.unwrap_or_else(|| root.join(".ratchet/bite-timing.jsonl"));
        return match merge_bite_timings(&src_dir, &dest) {
            Ok(msg) => write_line(stdout, &msg),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet bite: {err}");
                ExitCode::Error
            }
        };
    }
    if self_mode {
        let report = run_self_bites();
        let _ = write_text(stdout, &report.format_text());
        return bool_exit(report.passed);
    }
    if let Some(shards) = opts.shard_check {
        let bites = match load_bites(&root) {
            Ok(b) => b,
            Err(err) => {
                let _ = writeln!(stderr, "ratchet bite: {err}");
                return ExitCode::Error;
            }
        };
        let (ok, msg) = check_bite_shards(&bites, shards, opts.timing.as_deref());
        let _ = write_line(stdout, &msg);
        return if ok { ExitCode::Ok } else { ExitCode::Error };
    }
    let Some(cfg) = load_config_or_err(&root, stderr) else {
        return ExitCode::Error;
    };
    match run_bites_with_options(&cfg, &root, &opts, executor) {
        Ok(report) => {
            if report.outcomes.is_empty() && opts.changed {
                let _ = write_line(
                    stdout,
                    "bite: green: the gates the change affects have no bite; nothing to prove",
                );
            } else if report.outcomes.is_empty()
                && let Some((idx, total)) = opts.shard
            {
                let _ = write_line(
                    stdout,
                    &format!("bite: green: slice {idx}/{total} has no faults to prove"),
                );
            } else {
                let _ = write_text(stdout, &report.format_text());
            }
            if report.passed {
                ExitCode::Ok
            } else {
                ExitCode::Error
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet bite: {err}");
            ExitCode::Error
        }
    }
}

fn run_merge_ready_record_command(
    args: &[&str],
    cwd: &Path,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut head = "HEAD";
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet merge-ready record: --root requires a directory"
                    );
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                if args.get(i + 1).is_none() {
                    let _ = writeln!(
                        stderr,
                        "ratchet merge-ready record: --base requires a value"
                    );
                    return ExitCode::Usage;
                }
                i += 2;
            }
            "--head" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet merge-ready record: --head requires a value"
                    );
                    return ExitCode::Usage;
                };
                head = *val;
                i += 2;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet merge-ready record: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let mut raw = String::new();
    let _ = stdin.read_to_string(&mut raw);
    let (code, msg) = ratchet_core::pipeline::parity::record_merge_verdict(&root, head, &raw);
    let _ = writeln!(stdout, "{msg}");
    if code == 0 {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_merge_ready_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if let Some((&"record", rest)) = args.split_first() {
        return run_merge_ready_record_command(rest, cwd, stdin, stdout, stderr);
    }
    let mut root = cwd.to_path_buf();
    let mut base = "main";
    let mut head = "HEAD";
    let mut json_mode = false;
    let mut opts = MergeReadyOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --root requires a directory");
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            "--base" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --base requires a value");
                    return ExitCode::Usage;
                };
                base = *val;
                i += 2;
            }
            "--head" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --head requires a value");
                    return ExitCode::Usage;
                };
                head = *val;
                i += 2;
            }
            "--target" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --target requires a branch");
                    return ExitCode::Usage;
                };
                opts.target = Some((*val).to_owned());
                i += 2;
            }
            "--current" => {
                opts.current = true;
                i += 1;
            }
            "--tier1" | "--tier2" | "--pr-tier2" => {
                let flag = args[i];
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: {flag} requires a status");
                    return ExitCode::Usage;
                };
                if !matches!(*val, "green" | "red" | "none") {
                    let _ = writeln!(
                        stderr,
                        "ratchet merge-ready: {flag} must be green, red, or none"
                    );
                    return ExitCode::Usage;
                }
                match flag {
                    "--tier1" => opts.tier1 = Some((*val).to_owned()),
                    "--tier2" => opts.tier2 = Some((*val).to_owned()),
                    _ => opts.pr_tier2 = Some((*val).to_owned()),
                }
                i += 2;
            }
            "--deep" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet merge-ready: --deep requires a path or status"
                    );
                    return ExitCode::Usage;
                };
                opts.deep = Some((*val).to_owned());
                i += 2;
            }
            "--fixes-tier2" => {
                opts.fixes_tier2 = true;
                i += 1;
            }
            "--report" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --report requires a path");
                    return ExitCode::Usage;
                };
                opts.report_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--attestation" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet merge-ready: --attestation requires a path");
                    return ExitCode::Usage;
                };
                opts.attestation = Some(PathBuf::from(val));
                i += 2;
            }
            "--attestation-pubkey" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet merge-ready: --attestation-pubkey requires a path or hex key"
                    );
                    return ExitCode::Usage;
                };
                opts.attestation_pubkey = Some((*val).to_owned());
                i += 2;
            }
            "--attestation-dir" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(
                        stderr,
                        "ratchet merge-ready: --attestation-dir requires a directory"
                    );
                    return ExitCode::Usage;
                };
                opts.attestation_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--require-attestation" => {
                opts.require_attestation = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet merge-ready: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let workflow_mode = opts.report_path.is_some()
        || opts.current
        || opts.target.is_some()
        || opts.tier1.is_some()
        || opts.tier2.is_some()
        || opts.deep.is_some();
    let Some(cfg) = load_config_or_manifest(&root) else {
        let _ = load_config_or_err(&root, stderr);
        return ExitCode::Error;
    };
    let report = evaluate_merge_ready_with_options(&cfg, &root, base, head, &opts, executor);
    if let Some(report_path) = opts.report_path.as_deref() {
        let md = report.format_markdown_report(head);
        let _ = report_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(fs::create_dir_all);
        if let Err(err) = fs::write(report_path, md) {
            let _ = writeln!(stderr, "ratchet merge-ready: {err}");
            return ExitCode::Error;
        }
    }
    if json_mode {
        let _ = write_line(stdout, &report.to_json());
    } else if workflow_mode {
        let _ = write_text(stdout, &report.format_workflow_text());
    } else {
        let _ = write_text(stdout, &report.format_text());
    }
    bool_exit(report.ready)
}

const fn bool_exit(passed: bool) -> ExitCode {
    if passed {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_watch_ci_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut branch: Option<&str> = None;
    let mut repo: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--branch" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet watch-ci: --branch requires a value");
                    return ExitCode::Usage;
                };
                branch = Some(*val);
                i += 2;
            }
            "--repo" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet watch-ci: --repo requires a value");
                    return ExitCode::Usage;
                };
                repo = Some(*val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet watch-ci: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let report = run_watch_ci(branch, repo, cwd, executor);
    if report.ok {
        write_line(stdout, &report.message)
    } else {
        let _ = writeln!(stderr, "{}", report.message);
        ExitCode::Error
    }
}

fn run_audit_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut root = cwd.to_path_buf();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet audit: --root requires a directory");
                    return ExitCode::Usage;
                };
                root = PathBuf::from(val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet audit: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let report = run_audit(&root);
    if json_mode {
        let _ = write_line(stdout, &report.to_json());
    } else {
        let _ = write_text(stdout, &report.format_text());
    }
    if report.ok {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_doctor_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    run_doctor_command_with(
        args,
        cwd,
        executor,
        DoctorOptions::default(),
        stdout,
        stderr,
    )
}

fn run_doctor_command_with(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    mut opts: DoctorOptions,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut target_root = cwd.to_path_buf();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet doctor: --root requires a directory");
                    return ExitCode::Usage;
                };
                target_root = PathBuf::from(val);
                i += 2;
            }
            "--repair-pins" => {
                opts.repair_pins = true;
                i += 1;
            }
            "--prune-pins" => {
                opts.prune_pins = true;
                i += 1;
            }
            "--repair-locks" => {
                opts.repair_locks = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet doctor: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let report = run_doctor_with_options(&target_root, executor, &opts);
    if json_mode {
        let _ = write_line(stdout, &report.to_json());
    } else {
        let _ = write_text(stdout, &report.format_text());
    }
    if report.ok {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_status_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut target_root = cwd.to_path_buf();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet status: --root requires a directory");
                    return ExitCode::Usage;
                };
                target_root = PathBuf::from(val);
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--offline" => {
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet status: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    match run_status(&target_root) {
        Ok(report) => {
            if json_mode {
                write_line(stdout, &report.to_json())
            } else {
                write_text(stdout, &report.format_text())
            }
        }
        Err(err) => {
            let _ = writeln!(stderr, "ratchet status: {err}");
            ExitCode::Error
        }
    }
}

fn run_dispute_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    if args.is_empty() || args == ["--list"] {
        let items = list_disputes(cwd);
        if items.is_empty() {
            return write_line(stdout, "disputes: none");
        }
        for item in items {
            let _ = writeln!(stdout, "[{}] {} ({})", item.status, item.slug, item.path);
        }
        return ExitCode::Ok;
    }
    let mut slug: Option<&str> = None;
    let mut reason: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--new" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet dispute: --new requires a slug");
                    return ExitCode::Usage;
                };
                slug = Some(*val);
                i += 2;
            }
            "--reason" => {
                let Some(val) = args.get(i + 1) else {
                    let _ = writeln!(stderr, "ratchet dispute: --reason requires text");
                    return ExitCode::Usage;
                };
                reason = Some(*val);
                i += 2;
            }
            other => {
                let _ = writeln!(stderr, "ratchet dispute: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let (Some(s), Some(r)) = (slug, reason) else {
        let _ = writeln!(stderr, "ratchet dispute: --new requires --reason");
        return ExitCode::Usage;
    };
    match create_dispute(cwd, s, r) {
        Ok(path) => write_line(stdout, &format!("created {}", path.display())),
        Err(err) => {
            let _ = writeln!(stderr, "ratchet dispute: {err}");
            ExitCode::Error
        }
    }
}

fn run_docs_command(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let write_file = match args {
        [] => false,
        ["--write"] => true,
        other => {
            let _ = writeln!(
                stderr,
                "ratchet docs: unexpected argument '{}'",
                other.join(" ")
            );
            return ExitCode::Usage;
        }
    };
    let Some(cfg) = load_config_or_err(cwd, stderr) else {
        return ExitCode::Error;
    };
    let rendered = cfg.render_binding_md();
    if write_file {
        let dest = cwd.join("docs/process/binding.md");
        if let Some(parent) = dest.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            let _ = writeln!(stderr, "ratchet docs: {err}");
            return ExitCode::Error;
        }
        if let Err(err) = fs::write(&dest, &rendered) {
            let _ = writeln!(stderr, "ratchet docs: {err}");
            return ExitCode::Error;
        }
        write_line(stdout, &format!("wrote {}", dest.display()))
    } else {
        write_text(stdout, &rendered)
    }
}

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
                    write_line(stdout, &report.to_json())
                } else {
                    write_text(stdout, &report.format_text())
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
                write_line(stdout, &report.to_json())
            } else {
                write_text(stdout, &report.format_text())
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
                write_line(stdout, &report.to_json())
            } else {
                write_text(stdout, &report.format_text())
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
                write_line(stdout, &report.to_json())
            } else {
                write_text(stdout, &report.format_text())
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
                write_line(stdout, &report.to_json())
            } else {
                write_text(stdout, &report.format_text())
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
                write_line(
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
                write_text(stdout, &report.toml)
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
                write_line(stdout, &format_list_json(&packs))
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
        Ok(vp) => write_line(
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
                write_line(stdout, &format_detect_json(&matches))
            } else if matches.is_empty() {
                write_line(stdout, "no matching stack pack (fallback: llm-research)")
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
    write_line(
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
            write_line(stdout, &event.to_json())
        } else {
            write_line(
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
        write_line(stdout, &summary.to_json())
    } else {
        write_text(stdout, &summary.format_text())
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
        write_line(stdout, &report.to_json())
    } else {
        write_text(stdout, &report.format_text())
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
                write_line(stdout, &report.to_json())
            } else {
                write_text(stdout, &report.format_text())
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
        let _ = write_line(stdout, &report.to_json());
    } else {
        let _ = write_text(stdout, &report.format_text());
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
                let _ = write_line(stdout, &report.to_json());
            } else {
                let _ = write_text(stdout, &report.format_text());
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
        write_line(stdout, &payload)
    } else {
        let _ = writeln!(stdout, "```mermaid\n{mermaid}```");
        write_text(stdout, &stub)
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
                    let _ = write_line(stdout, &report.to_json());
                } else {
                    let _ = write_text(stdout, &report.format_text());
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
                let _ = write_line(stdout, &report.to_json());
            } else {
                let _ = write_text(stdout, &report.format_text());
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
        ["trace-check", rest @ ..] => formal_deep_cli::run_trace_check_cmd(rest, stdout, stderr),
        ["policy", rest @ ..] => {
            formal_deep_cli::run_policy_cmd(rest, cwd, executor, stdout, stderr)
        }
        ["refine", rest @ ..] => {
            formal_deep_cli::run_refine_cmd(rest, cwd, executor, stdout, stderr)
        }
        ["conservation", rest @ ..] => formal_deep_cli::run_conservation_cmd(rest, stdout, stderr),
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
        [] => {
            let _ = writeln!(
                stderr,
                "ratchet pack: missing subcommand (list|verify|detect|sign)"
            );
            ExitCode::Usage
        }
        [other, ..] => {
            let _ = writeln!(stderr, "ratchet pack: unknown subcommand '{other}'");
            ExitCode::Usage
        }
    }
}

#[must_use]
pub fn run_in_dir(
    args: &[String],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Some(usage) = help::requested(&refs) {
        return write_line(stdout, &usage);
    }
    match refs.as_slice() {
        [] | ["-h" | "--help" | "help"] => write_line(stdout, HELP_TEXT),
        ["-V" | "--version" | "version"] => {
            write_line(stdout, &format!("ratchet {VERSION} ({TARGET})"))
        }
        ["version", "--json"] => write_line(stdout, &version_json()),
        ["self-check"] => emit_self_check(ratchet_guards::self_check(), stdout, stderr),
        ["hook", rest @ ..] => run_hook_command(rest, cwd, stdin, stdout, stderr),
        ["check", rest @ ..] => run_check_command(rest, &["0", "1"], cwd, executor, stdout, stderr),
        ["check-push", rest @ ..] => {
            run_check_command(rest, &["0", "1"], cwd, executor, stdout, stderr)
        }
        ["check-deep", rest @ ..] => run_check_command(rest, &["2"], cwd, executor, stdout, stderr),
        ["gate", rest @ ..] => gate_cmd::run_gate_command(rest, cwd, stdin, stdout, stderr),
        ["bite", rest @ ..] => run_bite_command(rest, cwd, executor, stdout, stderr),
        ["merge-ready", rest @ ..] => {
            run_merge_ready_command(rest, cwd, executor, stdin, stdout, stderr)
        }
        ["watch-ci", rest @ ..] => run_watch_ci_command(rest, cwd, executor, stdout, stderr),
        ["ci", rest @ ..] => ci_cmd::run_ci_command(rest, cwd, stdin, stdout, stderr),
        ["next"] => write_text(stdout, &recommend_next(cwd).format_text()),
        ["audit", rest @ ..] => run_audit_command(rest, cwd, stdout, stderr),
        ["conformance", rest @ ..] => {
            conformance_cmd::run_conformance_command(rest, cwd, stdout, stderr)
        }
        ["triggers", rest @ ..] => conformance_cmd::run_triggers_command(rest, cwd, stdout, stderr),
        ["owed", rest @ ..] => conformance_cmd::run_owed_command(rest, cwd, stdout, stderr),
        ["upgrade", rest @ ..] => conformance_cmd::run_upgrade_command(rest, cwd, stdout, stderr),
        ["doctor", rest @ ..] => run_doctor_command(rest, cwd, executor, stdout, stderr),
        ["status", rest @ ..] => run_status_command(rest, cwd, stdout, stderr),
        ["dispute", rest @ ..] => run_dispute_command(rest, cwd, stdout, stderr),
        ["docs", rest @ ..] => run_docs_command(rest, cwd, stdout, stderr),
        ["adopt", rest @ ..] => run_adopt_command(rest, cwd, stdout, stderr),
        ["shadow-report", rest @ ..] => {
            run_shadow_report_command(rest, cwd, executor, stdout, stderr)
        }
        ["enforce", rest @ ..] => run_enforce_command(rest, cwd, executor, stdout, stderr),
        ["safeguard", rest @ ..] => run_safeguard_command(rest, cwd, stdout, stderr),
        ["migrate", rest @ ..] => run_migrate_command(rest, cwd, stdout, stderr),
        ["pack", rest @ ..] => run_pack_command(rest, cwd, stdout, stderr),
        ["attest", rest @ ..] => {
            attest_cmd::run_attest_command(rest, cwd, executor, stdout, stderr)
        }
        ["formal", rest @ ..] => run_formal_command(rest, cwd, executor, stdout, stderr),
        ["quality", rest @ ..] => {
            quality_cmd::run_quality_command(rest, cwd, stdin, stdout, stderr)
        }
        ["merge", rest @ ..] => pipeline_cmd::run_merge_command(rest, cwd, stdout, stderr),
        ["drain", rest @ ..] => pipeline_cmd::run_drain_command(rest, cwd, stdout, stderr),
        ["feature-preflight", rest @ ..] => {
            pipeline_cmd::run_feature_preflight_command(rest, cwd, stdout, stderr)
        }
        ["lane", rest @ ..] => pipeline_cmd::run_lane_command(rest, cwd, stdout),
        ["split", rest @ ..] => pipeline_cmd::run_split_command(rest, cwd, stdout, stderr),
        ["route", rest @ ..] => pipeline_cmd::run_route_command(rest, cwd, stdout, stderr),
        ["companions", rest @ ..] => pipeline_cmd::run_companions_command(rest, stdout, stderr),
        ["plugin-pin", rest @ ..] => {
            pipeline_cmd::run_plugin_pin_command(rest, cwd, stdout, stderr)
        }
        ["documents", rest @ ..] => pipeline_cmd::run_documents_command(rest, cwd, stdout, stderr),
        ["questions", rest @ ..] => pipeline_cmd::run_questions_command(rest, cwd, stdout, stderr),
        ["timed", rest @ ..] => pipeline_cmd::run_timed_command(rest, stderr),
        ["expect-outputs", rest @ ..] => {
            pipeline_cmd::run_expect_outputs_command(rest, cwd, stdout, stderr)
        }
        ["fault-proxy", rest @ ..] => pipeline_cmd::run_fault_proxy_command(rest, cwd, stderr),
        ["quotes", rest @ ..] => pipeline_cmd::run_quotes_command(rest, cwd, stdout, stderr),
        ["adr-renumber", rest @ ..] => {
            pipeline_cmd::run_adr_renumber_command(rest, cwd, stdout, stderr)
        }
        ["drift", rest @ ..] => pipeline_cmd::run_drift_command(rest, cwd, stdout, stderr),
        ["release", rest @ ..] => pipeline_cmd::run_release_command(rest, cwd, stdout, stderr),
        ["publish-check", rest @ ..] => {
            pipeline_cmd::run_publish_check_command(rest, cwd, stdout, stderr)
        }
        ["telemetry-sink", rest @ ..] => {
            pipeline_cmd::run_telemetry_sink_command(rest, cwd, stdout, stderr)
        }
        ["application-types", rest @ ..] => {
            pipeline_cmd::run_application_types_command(rest, stdout, stderr)
        }
        ["run-time", rest @ ..] => pipeline_cmd::run_run_time_command(rest, cwd, stdout, stderr),
        ["criteria-digest", rest @ ..] => {
            pipeline_cmd::run_criteria_digest_command(rest, cwd, stdin, stdout, stderr)
        }
        ["stats", rest @ ..] => run_stats_command(rest, cwd, stdout, stderr),
        ["fleet", rest @ ..] => run_fleet_command(rest, cwd, executor, stdout, stderr),
        ["daemon", rest @ ..] => daemon_cli::run_daemon_command(rest, cwd, stdout, stderr),
        ["tui", rest @ ..] => daemon_cli::run_tui_command(rest, cwd, stdout, stderr),
        other => {
            let joined = other.join(" ");
            let _ = writeln!(stderr, "ratchet: unknown command '{joined}' (try --help)");
            ExitCode::Usage
        }
    }
}

#[must_use]
pub fn run_with_stdin(
    args: &[String],
    stdin: &mut dyn Read,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let cwd = std::env::current_dir().unwrap_or_default();
    let executor = SystemExecutor;
    run_in_dir(args, &cwd, &executor, stdin, stdout, stderr)
}

#[must_use]
pub fn run(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut empty = io::empty();
    run_with_stdin(args, &mut empty, stdout, stderr)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Cursor, Read, Write};
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use ratchet_core::runner::{CommandExecutor, CommandOutput, SystemExecutor};
    use ratchet_core::{ExitCode, TARGET, VERSION};

    use super::{emit_self_check, run, run_in_dir, run_with_stdin, version_json};

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    struct StubExec {
        code: i32,
        out: String,
    }

    impl CommandExecutor for StubExec {
        fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.out.clone(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }

        fn run_program(&self, _program: &str, _args: &[&str], _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.out.clone(),
                stderr: String::from("err"),
                duration_ms: 1,
            }
        }
    }

    fn temp_workspace(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-cli-{name}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn invoke(args: &[&str]) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(&owned, &mut out, &mut err);
        let stdout = String::from_utf8(out).unwrap_or_default();
        let stderr = String::from_utf8(err).unwrap_or_default();
        (code, stdout, stderr)
    }

    fn invoke_dir(
        args: &[&str],
        dir: &Path,
        exec: &dyn CommandExecutor,
    ) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut empty = io::empty();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_in_dir(&owned, dir, exec, &mut empty, &mut out, &mut err);
        let stdout = String::from_utf8(out).unwrap_or_default();
        let stderr = String::from_utf8(err).unwrap_or_default();
        (code, stdout, stderr)
    }

    fn invoke_stdin(args: &[&str], input: &str) -> (ExitCode, String, String) {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut cursor = Cursor::new(input.as_bytes());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_stdin(&owned, &mut cursor, &mut out, &mut err);
        let stdout = String::from_utf8(out).unwrap_or_default();
        let stderr = String::from_utf8(err).unwrap_or_default();
        (code, stdout, stderr)
    }

    #[test]
    fn help_and_empty_args_print_usage() {
        for args in [&[][..], &["--help"][..], &["-h"][..], &["help"][..]] {
            let (code, out, err) = invoke(args);
            assert_eq!(code, ExitCode::Ok);
            assert!(out.contains("Usage: ratchet <command>"));
            assert_eq!(err, "");
        }
    }

    #[test]
    fn version_subcommands_and_flags() {
        let expected = format!("ratchet {VERSION} ({TARGET})\n");
        for args in [&["--version"][..], &["-V"][..], &["version"][..]] {
            let (code, out, err) = invoke(args);
            assert_eq!(code, ExitCode::Ok);
            assert_eq!(out, expected);
            assert_eq!(err, "");
        }

        let (code, out, err) = invoke(&["version", "--json"]);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, format!("{}\n", version_json()));
        assert!(out.contains("\"name\":\"ratchet\""));
        assert!(out.contains("\"protocol\":2"));
        assert_eq!(err, "");
    }

    #[test]
    fn self_check_reports_ok_and_handles_failure() {
        let (code, out, err) = invoke(&["self-check"]);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(
            out,
            format!("ratchet: self-check ok ({VERSION}, protocol v2)\n")
        );
        assert_eq!(err, "");

        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let failed = emit_self_check(false, &mut out_buf, &mut err_buf);
        assert_eq!(failed, ExitCode::Error);
        assert_eq!(out_buf, Vec::<u8>::new());
        assert_eq!(
            String::from_utf8(err_buf).unwrap_or_default(),
            "ratchet: self-check failed\n"
        );
    }

    #[test]
    fn hook_subcommand_parses_events_formats_and_errors() {
        let echo =
            "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"echo hi\"},\"cwd\":\"/tmp\"}";
        let (code, out, err) = invoke_stdin(&["hook", "pre-tool"], echo);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, "");
        assert_eq!(err, "");

        let (code, out, err) = invoke_stdin(&["hook", "pre-tool", "--format", "v2"], echo);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.contains("\"decision\":\"allow\""));
        assert_eq!(err, "");

        let (code, out, err) = invoke_stdin(&["hook", "pre-tool", "--format=antigravity"], echo);
        assert_eq!(code, ExitCode::Ok);
        assert_eq!(out, "{\"decision\":\"ask\"}\n");
        assert_eq!(err, "");

        for bad in [
            &["hook"][..],
            &["hook", "bad-event"][..],
            &["hook", "pre-tool", "--format"][..],
            &["hook", "pre-tool", "--format", "bad"][..],
            &["hook", "pre-tool", "--format=bad"][..],
            &["hook", "pre-tool", "--extra"][..],
        ] {
            let (c, _, e) = invoke_stdin(bad, echo);
            assert_eq!(c, ExitCode::Usage);
            assert_ne!(e, "");
        }

        let owned = vec![String::from("hook"), String::from("pre-tool")];
        let mut reader = FailingReader;
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let read_err = run_with_stdin(&owned, &mut reader, &mut out_buf, &mut err_buf);
        assert_eq!(read_err, ExitCode::Error);
    }

    #[test]
    fn migrate_check_docs_audit_doctor_status_dispute_and_other_commands() {
        let dir = temp_workspace("e2e");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("guards"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| lint | l | 0 | | `just lint` |\n| test | t | 1 | | `just test` |\n| deep | d | 2 | | `just deep` |\n",
        );
        let _ = fs::write(
            dir.join("justfile"),
            "lint:\n    echo lint-ok\ntest:\n    echo test-ok\ndeep:\n    echo deep-ok\n",
        );
        let _ = fs::write(
            dir.join("guards/manifest.toml"),
            "[[group]]\nname = \"harness\"\nedit = \"deny\"\npaths = [\".claude/**\"]\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"b1\"\nexpect = \"lint-failed\"\nwrite = { path = \"x.txt\", content = \"bad\" }\n",
        );

        let sys = SystemExecutor;
        let (c, out, _) = invoke_dir(&["migrate", "--from", &dir.to_string_lossy()], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("[project]"));

        let out_path = dir.join("ratchet.toml");
        let (c, out, _) = invoke_dir(
            &[
                "migrate",
                "--apply",
                "--from",
                &dir.to_string_lossy(),
                "--output",
                &out_path.to_string_lossy(),
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("migrated"));

        let (c, out, _) = invoke_dir(&["check"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet check: ok"));

        let (c, out, _) = invoke_dir(&["check", "--tier", "0", "--json"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"passed\":true"));

        let (c, _, _) = invoke_dir(&["check", "--gate", "lint"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);

        let (c, _, _) = invoke_dir(&["check-push"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);

        let (c, out, _) = invoke_dir(&["check-deep"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("deep"));

        let fail_exec = StubExec {
            code: 1,
            out: String::from("lint-failed"),
        };
        let (c, _, _) = invoke_dir(&["check"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(&["bite", "--list"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("lint :: b1"));

        let (c, _, _) = invoke_dir(&["bite", "--gate", "lint"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Ok);

        let pass_exec = StubExec {
            code: 0,
            out: String::from("ok"),
        };
        let (c, _, _) = invoke_dir(&["bite"], &dir, &pass_exec);
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(
            &["merge-ready", "--base", "main", "--head", "HEAD"],
            &dir,
            &pass_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("agent-merge-ready"));

        let guard_exec = StubExec {
            code: 0,
            out: String::from(".claude/settings.json\n"),
        };
        let (c, out, _) = invoke_dir(&["merge-ready", "--json"], &dir, &guard_exec);
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("\"ready\":false"));

        let (c, out, _) = invoke_dir(
            &["watch-ci", "--branch", "main", "--repo", "o/r"],
            &dir,
            &pass_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("watch-ci:"));

        let (c, _, _) = invoke_dir(&["watch-ci"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(&["next"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("next:"));

        let (c, out, _) = invoke_dir(&["audit"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet audit: ok"));

        let (c, out, _) = invoke_dir(&["audit", "--json"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"ok\":true"));

        let (c, out, _) = invoke_dir(&["doctor"], &dir, &pass_exec);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("[OK]"));

        let (c, out, _) = invoke_dir(&["doctor", "--json"], &dir, &fail_exec);
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("\"ok\":false"));

        let (c, out, _) = invoke_dir(&["status"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("tier0=1"));

        let ds = dir.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &["status", "--root", &ds, "--offline", "--json"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"schema_version\":1"));

        let (c, out, _) = invoke_dir(&["dispute", "--list"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("disputes: none"));

        let (c, out, _) = invoke_dir(
            &["dispute", "--new", "lint-rule", "--reason", "too noisy"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("created"));

        let (c, out, _) = invoke_dir(&["dispute"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("0001-lint-rule"));

        let (c, out, _) = invoke_dir(&["docs"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("# Binding"));

        let (c, out, _) = invoke_dir(&["docs", "--write"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("wrote"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn subcommand_usage_and_error_paths() {
        let dir = temp_workspace("errs");
        let sys = SystemExecutor;
        for bad in [
            &["check", "--tier"][..],
            &["check", "--tier", "9"][..],
            &["check", "--gate"][..],
            &["check", "--bad"][..],
            &["bite", "--gate"][..],
            &["bite", "--bad"][..],
            &["merge-ready", "--base"][..],
            &["merge-ready", "--head"][..],
            &["merge-ready", "--bad"][..],
            &["watch-ci", "--branch"][..],
            &["watch-ci", "--repo"][..],
            &["watch-ci", "--bad"][..],
            &["audit", "--bad"][..],
            &["doctor", "--bad"][..],
            &["status", "--root"][..],
            &["status", "--bad"][..],
            &["dispute", "--new"][..],
            &["dispute", "--reason"][..],
            &["dispute", "--new", "only"][..],
            &["dispute", "--bad"][..],
            &["docs", "--bad"][..],
            &["migrate", "--from"][..],
            &["migrate", "--output"][..],
            &["migrate", "--bad"][..],
        ] {
            let (c, _, e) = invoke_dir(bad, &dir, &sys);
            assert_eq!(c, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(e, "");
        }

        for missing in [
            &["check"][..],
            &["bite"][..],
            &["merge-ready"][..],
            &["audit"][..],
            &["status"][..],
            &["docs"][..],
            &["migrate"][..],
            &["dispute", "--new", "---", "--reason", "x"][..],
        ] {
            let (c, _, _) = invoke_dir(missing, &dir, &sys);
            assert_eq!(c, ExitCode::Error, "expected Error for {missing:?}");
        }

        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"x\"\nschema_version = 1\n",
        );
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(dir.join("quality/bites.toml"), "[[bite]]\nname = \"bad\"\n");
        let (c, _, _) = invoke_dir(&["bite"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);

        let _ = fs::write(dir.join("docs"), "blocker");
        let (c, _, _) = invoke_dir(&["docs", "--write"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);
        let _ = fs::remove_file(dir.join("docs"));
        let _ = fs::create_dir_all(dir.join("docs/process/binding.md"));
        let (c, _, _) = invoke_dir(&["docs", "--write"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);

        let _ = fs::remove_dir_all(&dir);
    }

    fn setup_demo_pack(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = temp_workspace(name);
        let reg = dir.join("packs");
        let pdir = reg.join("demo");
        let _ = fs::create_dir_all(&pdir);
        let pack_toml = "[pack]\nid = \"demo\"\nversion = \"1.0.0\"\nschema_version = 1\n\
            description = \"Demo stack pack\"\ndetect_files = [\"demo.toml\"]\n\
            detect_lockfiles = [\"demo.lock\"]\n\n[[gate]]\nname = \"lint\"\n\
            question = \"Does it lint?\"\ntier = \"0\"\ncommand = \"demo-lint\"\ntool = \"demo\"\n";
        let _ = fs::write(pdir.join("pack.toml"), pack_toml);
        (dir, reg, pdir)
    }

    #[test]
    fn pack_subcommands_cover_sign_list_verify_detect_and_errors() {
        let (dir, reg, pdir) = setup_demo_pack("packs-cli");
        let seed_hex = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
        let reg_s = reg.to_string_lossy().into_owned();
        let pdir_s = pdir.to_string_lossy().into_owned();
        let pub_s = reg.join("registry.pub").to_string_lossy().into_owned();
        let sys = SystemExecutor;

        let (c, out, _) = invoke_dir(
            &[
                "pack",
                "sign",
                &pdir_s,
                "--key",
                seed_hex,
                "--registry",
                &reg_s,
                "--key-id",
                "test-k1",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("signed demo@1.0.0"));

        let (c, out, _) = invoke_dir(&["pack", "sign", &pdir_s, "--key", seed_hex], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("signed demo@1.0.0"));

        let (c, out, _) = invoke_dir(&["pack", "list", "--registry", &reg_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("demo 1.0.0 [verified]"));

        let (c, out, _) = invoke_dir(
            &["pack", "list", "--registry", &reg_s, "--json"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"id\":\"demo\""));

        let (c, out, _) = invoke_dir(&["pack", "verify", &pdir_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("verified demo@1.0.0"));

        let (c, out, _) = invoke_dir(
            &[
                "pack",
                "verify",
                "demo",
                "--registry",
                &reg_s,
                "--pubkey",
                &pub_s,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("verified demo@1.0.0"));

        let repo = dir.join("repo");
        let _ = fs::create_dir_all(&repo);
        let repo_s = repo.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &["pack", "detect", "--repo", &repo_s, "--registry", &reg_s],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("fallback: llm-research"));

        let _ = fs::write(repo.join("demo.toml"), "x");
        let (c, out, _) = invoke_dir(
            &["pack", "detect", "--repo", &repo_s, "--registry", &reg_s],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("demo 1.0.0"));

        let (c, out, _) = invoke_dir(
            &[
                "pack",
                "detect",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"id\":\"demo\""));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_subcommands_report_usage_and_runtime_errors() {
        let dir = temp_workspace("packs-cli-err");
        let reg = dir.join("packs");
        let pdir = reg.join("demo");
        let _ = fs::create_dir_all(&pdir);
        let pack_toml = r#"[pack]
id = "demo"
version = "1.0.0"
schema_version = 1
description = "Demo stack pack"
detect_files = ["demo.toml"]

[[gate]]
name = "lint"
question = "Does it lint?"
tier = "0"
command = "demo-lint"
tool = "demo"
"#;
        let _ = fs::write(pdir.join("pack.toml"), pack_toml);
        let seed_hex = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
        let reg_s = reg.to_string_lossy().into_owned();
        let pdir_s = pdir.to_string_lossy().into_owned();
        let sys = SystemExecutor;
        let (c, _, _) = invoke_dir(&["pack", "sign", &pdir_s, "--key", seed_hex], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);

        for bad in [
            &["pack"][..],
            &["pack", "bogus"][..],
            &["pack", "list", "--registry"][..],
            &["pack", "list", "--bad"][..],
            &["pack", "verify"][..],
            &["pack", "verify", "--registry"][..],
            &["pack", "verify", "--pubkey"][..],
            &["pack", "verify", "a", "--bad"][..],
            &["pack", "detect", "--repo"][..],
            &["pack", "detect", "--registry"][..],
            &["pack", "detect", "--bad"][..],
            &["pack", "sign"][..],
            &["pack", "sign", &pdir_s, "--key"][..],
            &["pack", "sign", &pdir_s, "--registry"][..],
            &["pack", "sign", &pdir_s, "--key-id"][..],
            &["pack", "sign", &pdir_s, "--bad"][..],
        ] {
            let (code, _, err) = invoke_dir(bad, &dir, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(err, "");
        }

        let missing = dir.join("missing").to_string_lossy().into_owned();
        for fail in [
            &["pack", "list", "--registry", &missing][..],
            &["pack", "verify", "demo", "--registry", &missing][..],
            &["pack", "verify", "nope", "--registry", &reg_s][..],
            &["pack", "detect", "--registry", &missing][..],
            &["pack", "sign", &pdir_s, "--key", &missing][..],
            &["pack", "sign", &missing, "--key", seed_hex][..],
            &[
                "pack",
                "sign",
                &pdir_s,
                "--key",
                seed_hex,
                "--registry",
                &missing,
            ][..],
        ] {
            let (code, _, err) = invoke_dir(fail, &dir, &sys);
            assert_eq!(code, ExitCode::Error, "expected Error for {fail:?}");
            assert_ne!(err, "");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adopt_command_end_to_end() {
        let dir = temp_workspace("adopt-e2e");
        let repo = dir.join("sample-app");
        let _ = fs::create_dir_all(&repo);
        let _ = fs::write(repo.join("Cargo.toml"), "[package]\nname = \"sample\"\n");
        let registry = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
        let repo_s = repo.to_string_lossy().into_owned();
        let reg_s = registry.to_string_lossy().into_owned();
        let sys = SystemExecutor;

        let (c0, out0, err0) = invoke_dir(
            &["adopt", "--repo", &repo_s, "--registry", &reg_s],
            &dir,
            &sys,
        );
        assert_eq!(c0, ExitCode::Ok);
        assert_eq!(err0, "");
        assert!(out0.contains("[project]"));
        assert!(!out0.contains("later:"));

        let (c1, out1, _) = invoke_dir(
            &[
                "adopt",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--apply",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c1, ExitCode::Ok);
        assert!(out1.contains("\"applied\":true"));
        assert!(out1.contains("\"selected_pack\":\"rust-cargo\""));

        let (c_refuse, _, err_refuse) = invoke_dir(
            &["adopt", "--repo", &repo_s, "--registry", &reg_s, "--apply"],
            &dir,
            &sys,
        );
        assert_eq!(c_refuse, ExitCode::Error);
        assert!(err_refuse.contains("--force"));

        let (c_force, out_force, _) = invoke_dir(
            &[
                "adopt",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--pack",
                "rust-cargo",
                "--apply",
                "--force",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c_force, ExitCode::Ok);
        assert!(out_force.contains("adopted instant floor"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safeguard_command_end_to_end() {
        let dir = temp_workspace("safeguard-e2e");
        let repo = dir.join("sample-app");
        let _ = fs::create_dir_all(&repo);
        let _ = fs::write(repo.join("Cargo.toml"), "[package]\nname = \"sample\"\n");
        let registry = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
        let repo_s = repo.to_string_lossy().into_owned();
        let reg_s = registry.to_string_lossy().into_owned();
        let sys = SystemExecutor;

        let (c_adopt, _, _) = invoke_dir(
            &["adopt", "--repo", &repo_s, "--registry", &reg_s, "--apply"],
            &dir,
            &sys,
        );
        assert_eq!(c_adopt, ExitCode::Ok);

        let _ = fs::create_dir_all(repo.join("migrations"));
        let _ = fs::write(repo.join("migrations/001.sql"), "CREATE TABLE x(id INT);\n");

        let (s0, sout0, _) = invoke_dir(
            &["safeguard", "--repo", &repo_s, "--registry", &reg_s],
            &dir,
            &sys,
        );
        assert_eq!(s0, ExitCode::Ok);
        assert!(sout0.contains("code:stored-format"));

        let (s1, sout1, _) = invoke_dir(
            &[
                "safeguard",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--pack",
                "rust-cargo",
                "--apply",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(s1, ExitCode::Ok);
        assert!(sout1.contains("\"applied\":true"));
        assert!(sout1.contains("persistence"));

        let (s2, sout2, _) = invoke_dir(
            &[
                "safeguard",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--trigger",
                "code:entry-point",
                "--apply",
            ],
            &dir,
            &sys,
        );
        assert_eq!(s2, ExitCode::Ok);
        assert!(sout2.contains("wire-compat"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adopt_and_safeguard_usage_and_error_paths() {
        let dir = temp_workspace("adopt-errors");
        let repo = dir.join("app");
        let _ = fs::create_dir_all(&repo);
        let registry = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs");
        let repo_s = repo.to_string_lossy().into_owned();
        let reg_s = registry.to_string_lossy().into_owned();
        let sys = SystemExecutor;

        for bad in [
            &["adopt", "--repo"][..],
            &["adopt", "--registry"][..],
            &["adopt", "--pack"][..],
            &["adopt", "--bogus"][..],
            &["safeguard", "--repo"][..],
            &["safeguard", "--registry"][..],
            &["safeguard", "--pack"][..],
            &["safeguard", "--trigger"][..],
            &["safeguard", "--bogus"][..],
        ] {
            let (code, _, err) = invoke_dir(bad, &dir, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(err, "");
        }

        let (c_adopt, _, _) = invoke_dir(
            &["adopt", "--repo", &repo_s, "--registry", &reg_s, "--apply"],
            &dir,
            &sys,
        );
        assert_eq!(c_adopt, ExitCode::Ok);

        let (bad_sg, _, bad_sg_err) = invoke_dir(
            &[
                "safeguard",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--trigger",
                "code:does-not-exist",
            ],
            &dir,
            &sys,
        );
        assert_eq!(bad_sg, ExitCode::Error);
        assert!(bad_sg_err.contains("unknown trigger"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_subcommand_covers_record_query_and_errors() {
        let dir = temp_workspace("stats-cli");
        let tel_dir = dir.join("telemetry");
        let tel_s = tel_dir.to_string_lossy().into_owned();
        let sys = SystemExecutor;

        let ev = r#"{"kind":"merge_verdict","repo":"demo","pr":7,"merge_mode":"agent","cycle_time_s":60}"#;
        let (c, out, _) = invoke_dir(&["stats", "--dir", &tel_s, "--record-json", ev], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("recorded merge_verdict event"));

        let (c, out, _) = invoke_dir(
            &["stats", "--dir", &tel_s, "--record-json", ev, "--json"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"merge_mode\":\"agent\""));

        let (c, out, _) = invoke_dir(
            &[
                "stats",
                "--dir",
                &tel_s,
                "--repo",
                "demo",
                "--since-days",
                "7",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("autonomy_rate:             100.0%"));

        let (c, out, _) = invoke_dir(&["stats", "--dir", &tel_s, "--json"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"agent_merges\":2"));

        for bad in [
            &["stats", "--repo"][..],
            &["stats", "--dir"][..],
            &["stats", "--since-days"][..],
            &["stats", "--since-days", "abc"][..],
            &["stats", "--record-json"][..],
            &["stats", "--bad"][..],
        ] {
            let (code, _, err) = invoke_dir(bad, &dir, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(err, "");
        }

        let (c, _, _) = invoke_dir(
            &["stats", "--dir", &tel_s, "--record-json", "not-json"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        let blocker = dir.join("blocker-file");
        let _ = fs::write(&blocker, "x");
        let blocker_s = blocker.to_string_lossy().into_owned();
        let (c, _, _) = invoke_dir(
            &["stats", "--dir", &blocker_s, "--record-json", ev],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fleet_subcommand_usage_and_invalid_config_errors() {
        let dir = temp_workspace("fleet-cli-err");
        let sys = SystemExecutor;
        for bad in [
            &["fleet", "--root"][..],
            &["fleet", "--host"][..],
            &["fleet", "--versions-dir"][..],
            &["fleet", "--config"][..],
            &["fleet", "--bad"][..],
        ] {
            let (code, _, err) = invoke_dir(bad, &dir, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(err, "");
        }
        let bad_cfg = dir.join("bad-fleet.toml");
        let _ = fs::write(&bad_cfg, "broken = [\n");
        let bad_cfg_s = bad_cfg.to_string_lossy().into_owned();
        let (c, _, _) = invoke_dir(&["fleet", "--config", &bad_cfg_s], &dir, &sys);
        assert_eq!(c, ExitCode::Error);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fleet_subcommand_covers_local_remote_and_config() {
        let dir = temp_workspace("fleet-cli");
        let sys = SystemExecutor;
        let repo = dir.join("ws/app");
        let _ = fs::create_dir_all(&repo);
        let _ = fs::write(
            repo.join("ratchet.toml"),
            format!("[project]\nname = \"app\"\nschema_version = 1\npin = \"{VERSION}\"\n"),
        );
        let versions = dir.join("versions");
        let _ = fs::create_dir_all(versions.join(VERSION));
        let cfg_missing = dir.join("no-fleet.toml");
        let ws_s = dir.join("ws").to_string_lossy().into_owned();
        let ver_s = versions.to_string_lossy().into_owned();
        let cfg_missing_s = cfg_missing.to_string_lossy().into_owned();

        let (c, out, _) = invoke_dir(
            &[
                "fleet",
                "--root",
                &ws_s,
                "--versions-dir",
                &ver_s,
                "--config",
                &cfg_missing_s,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("repo=app"));

        let remote_exec = StubExec {
            code: 255,
            out: String::new(),
        };
        let (c, out, _) = invoke_dir(
            &[
                "fleet",
                "--root",
                &ws_s,
                "--host",
                "offline-box",
                "--versions-dir",
                &ver_s,
                "--config",
                &cfg_missing_s,
                "--json",
            ],
            &dir,
            &remote_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"unreachable_hosts\":1"));

        let cfg_file = dir.join("fleet.toml");
        let _ = fs::write(
            &cfg_file,
            format!("[local]\nroots = [\"{ws_s}\"]\n\n[[host]]\nalias = \"cfg-box\"\n"),
        );
        let cfg_s = cfg_file.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &[
                "fleet",
                "--host",
                "cfg-box",
                "--host",
                "extra-box",
                "--versions-dir",
                &ver_s,
                "--config",
                &cfg_s,
            ],
            &dir,
            &remote_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("repo=app"));

        let (c, out, _) = invoke_dir(
            &[
                "fleet",
                "--versions-dir",
                &ver_s,
                "--config",
                &cfg_missing_s,
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("repo=app"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shadow_cli_usage_errors() {
        let dir = temp_workspace("shadow-usage");
        let sys = SystemExecutor;
        for bad in [
            &["adopt", "--shadow", "--coverage"][..],
            &["adopt", "--shadow", "--coverage", "nope"][..],
            &["adopt", "--shadow", "--max-cyclomatic"][..],
            &["adopt", "--shadow", "--max-cyclomatic", "nope"][..],
            &["adopt", "--shadow", "--test-count"][..],
            &["adopt", "--shadow", "--test-count", "nope"][..],
            &["shadow-report", "--repo"][..],
            &["shadow-report", "--since-commits"][..],
            &["shadow-report", "--since-commits", "nope"][..],
            &["shadow-report", "--bogus"][..],
            &["enforce", "--repo"][..],
            &["enforce", "--branch"][..],
            &["enforce", "--bogus"][..],
        ] {
            let (code, _, err) = invoke_dir(bad, &dir, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(err, "");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shadow_adopt_report_and_enforce_commands_end_to_end() {
        let dir = temp_workspace("shadow-cli");
        let repo = dir.join("brownfield");
        let _ = fs::create_dir_all(repo.join("src"));
        let _ = fs::write(repo.join("src/app.py"), "# legacy\ndef f(x):\n  return x\n");
        let _ = fs::write(
            repo.join("coverage.xml"),
            "<coverage line-rate=\"0.62\"/>\n",
        );
        let registry = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs");
        let repo_s = repo.to_string_lossy().into_owned();
        let reg_s = registry.to_string_lossy().into_owned();
        let sys = SystemExecutor;

        let (bad_cov, _, bad_cov_err) = invoke_dir(
            &[
                "adopt",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--shadow",
                "--coverage",
                "150",
            ],
            &dir,
            &sys,
        );
        assert_eq!(bad_cov, ExitCode::Error);
        assert!(bad_cov_err.contains("coverage"));

        let (c0, out0, _) = invoke_dir(
            &[
                "adopt",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--shadow",
                "--coverage",
                "62",
                "--max-cyclomatic",
                "12",
                "--test-count",
                "3",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c0, ExitCode::Ok);
        assert!(out0.contains("\"mode\":\"shadow\""));

        let (c1, out1, _) = invoke_dir(
            &[
                "adopt",
                "--repo",
                &repo_s,
                "--registry",
                &reg_s,
                "--shadow",
                "--apply",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c1, ExitCode::Ok);
        assert!(out1.contains("adopted shadow mode"));

        let (r0, rout0, _) = invoke_dir(
            &[
                "shadow-report",
                "--repo",
                &repo_s,
                "--since-commits",
                "0",
                "--eval",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(r0, ExitCode::Ok);
        assert!(rout0.contains("\"would_auto_merge\""));

        let (r1, rout1, _) = invoke_dir(&["shadow-report", "--repo", &repo_s], &dir, &sys);
        assert_eq!(r1, ExitCode::Ok);
        assert!(rout1.contains("ratchet shadow-report"));

        let missing_s = dir.join("missing").to_string_lossy().into_owned();
        let (rmiss, _, rmiss_err) =
            invoke_dir(&["shadow-report", "--repo", &missing_s], &dir, &sys);
        assert_eq!(rmiss, ExitCode::Error);
        assert!(rmiss_err.contains("ratchet shadow-report:"));

        let (e0, eout0, _) = invoke_dir(
            &[
                "enforce",
                "--repo",
                &repo_s,
                "--branch",
                "ratchet/enforce",
                "--dry-run",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(e0, ExitCode::Ok);
        assert!(eout0.contains("\"applied\":false"));

        let ok_stub = StubExec {
            code: 0,
            out: String::from("ok\n"),
        };
        let (e1, eout1, _) = invoke_dir(
            &["enforce", "--repo", &repo_s, "--apply", "--open-pr"],
            &dir,
            &ok_stub,
        );
        assert_eq!(e1, ExitCode::Ok);
        assert!(eout1.contains("ratchet enforce: enforced"));

        let (e2, _, e2_err) = invoke_dir(&["enforce", "--repo", &repo_s], &dir, &sys);
        assert_eq!(e2, ExitCode::Error);
        assert!(e2_err.contains("not currently in shadow mode"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_and_dst_cli_subcommands_cover_happy_and_error_paths() {
        let dir = temp_workspace("formal-cli");
        let sys = SystemExecutor;
        let ok_exec = StubExec {
            code: 0,
            out: String::from("states=10 depth=2"),
        };

        for bad in [
            &["formal"][..],
            &["formal", "bogus"][..],
            &["formal", "init", "--backend"][..],
            &["formal", "init", "--name"][..],
            &["formal", "init", "--extra"][..],
            &["formal", "check", "--manifest"][..],
            &["formal", "check", "--model"][..],
            &["formal", "check", "--prover-cmd"][..],
            &["formal", "check", "--trace-out"][..],
            &["formal", "check", "--extra"][..],
            &["formal", "trace"][..],
            &["formal", "trace", "--input"][..],
            &["formal", "trace", "--out-test"][..],
            &["formal", "trace", "--lang"][..],
            &["formal", "trace", "--extra"][..],
            &["formal", "dst", "--scenario"][..],
            &["formal", "dst", "--seeds"][..],
            &["formal", "dst", "--seeds", "abc"][..],
            &["formal", "dst", "--seed"][..],
            &["formal", "dst", "--seed", "abc"][..],
            &["formal", "dst", "--trace-out"][..],
            &["formal", "dst", "--extra"][..],
        ] {
            let (c, _, e) = invoke_dir(bad, &dir, &sys);
            assert_eq!(c, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(e, "");
        }

        let (c, out, _) = invoke_dir(
            &["formal", "init", "--backend", "tla", "--name", "mutex"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("formal/manifest.toml"));

        let (c, _, _) = invoke_dir(
            &["formal", "init", "--backend", "tla", "--name", "mutex"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "init",
                "--backend",
                "tla",
                "--name",
                "mutex",
                "--force",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"backend\":\"tla\""));

        let manifest_s = dir
            .join("formal/manifest.toml")
            .to_string_lossy()
            .into_owned();
        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "check",
                "--manifest",
                &manifest_s,
                "--model",
                "mutex",
                "--prove-bite",
                "--json",
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"bite_verified\":true"));

        let (c, out, _) = invoke_dir(
            &["formal", "check", "--prover-cmd", "my-prover", "--no-cache"],
            &dir,
            &ok_exec,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("PASS"));

        let bad_spec = dir.join("formal/mutex.toml");
        let _ = fs::write(
            &bad_spec,
            "[init]\nx = 0\n[[action]]\nname = \"boom\"\nguard = \"true\"\nupdates = [\"x = x + 1\"]\n[[invariant]]\nname = \"stay_zero\"\nexpr = \"x == 0\"\n",
        );
        let trace_file = dir.join("trace/out.json");
        let trace_s = trace_file.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &["formal", "check", "--no-cache", "--trace-out", &trace_s],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("stateDiagram-v2"));

        let blocker = dir.join("blocker");
        let _ = fs::write(&blocker, "x");
        let blocker_trace = blocker.join("t.json").to_string_lossy().into_owned();
        let (c, _, _) = invoke_dir(
            &[
                "formal",
                "check",
                "--no-cache",
                "--trace-out",
                &blocker_trace,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        let (c, _, _) = invoke_dir(
            &["formal", "check", "--manifest", "/nonexistent/m.toml"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);

        let stub_out = dir.join("tests/test_stub.py");
        let stub_s = stub_out.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "trace",
                "--input",
                &trace_s,
                "--out-test",
                &stub_s,
                "--lang",
                "python",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("stateDiagram-v2"));
        assert!(stub_out.is_file());

        let (c, out, _) = invoke_dir(
            &[
                "formal", "trace", "--input", &trace_s, "--lang", "rust", "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"mermaid\""));

        let (c, _, _) = invoke_dir(
            &["formal", "trace", "--input", "/nonexistent/t.json"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        let bad_trace = dir.join("bad_trace.txt");
        let _ = fs::write(&bad_trace, "invalid");
        let bad_trace_s = bad_trace.to_string_lossy().into_owned();
        let (c, _, _) = invoke_dir(&["formal", "trace", "--input", &bad_trace_s], &dir, &sys);
        assert_eq!(c, ExitCode::Error);
        let (c, _, _) = invoke_dir(
            &[
                "formal",
                "trace",
                "--input",
                &trace_s,
                "--out-test",
                &blocker_trace,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        let dir_s = dir.to_string_lossy().into_owned();
        let (c, _, _) = invoke_dir(
            &["formal", "trace", "--input", &trace_s, "--out-test", &dir_s],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(
            &["formal", "dst", "--scenario", "all", "--seeds", "4"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet dst: pass"));

        let dst_trace = dir.join("dst/fail.json");
        let dst_trace_s = dst_trace.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "dst",
                "--scenario",
                "clock-skew-bug",
                "--seed",
                "1",
                "--inject-bug",
                "--trace-out",
                &dst_trace_s,
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("\"failing_seed\":1"));
        assert!(dst_trace.is_file());

        let (c, _, _) = invoke_dir(
            &[
                "formal",
                "dst",
                "--scenario",
                "clock-skew-bug",
                "--seed",
                "1",
                "--inject-bug",
                "--trace-out",
                &blocker_trace,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        let (c, _, _) = invoke_dir(&["formal", "dst", "--scenario", "unknown"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_command_exits_with_usage() {
        let (code, out, err) = invoke(&["nope", "--flag"]);
        assert_eq!(code, ExitCode::Usage);
        assert_eq!(out, "");
        assert_eq!(err, "ratchet: unknown command 'nope --flag' (try --help)\n");
    }

    #[test]
    fn write_failure_returns_error_exit_code() {
        let mut stdout = FailingWriter;
        let mut stderr = Vec::new();
        let code = run(&[String::from("--version")], &mut stdout, &mut stderr);
        assert_eq!(code, ExitCode::Error);
        assert!(stdout.flush().is_ok());

        let mut stdout2 = FailingWriter;
        let mut stderr2 = Vec::new();
        let mut empty = io::empty();
        let code2 = run_in_dir(
            &[String::from("next")],
            Path::new("/tmp"),
            &SystemExecutor,
            &mut empty,
            &mut stdout2,
            &mut stderr2,
        );
        assert_eq!(code2, ExitCode::Error);
    }

    #[test]
    fn daemon_tui_and_check_daemon_integration_paths() -> Result<(), Box<dyn std::error::Error>> {
        use ratchet_core::daemon::{DaemonConfig, ping, send_shutdown, start_daemon_background};
        use std::thread;
        use std::time::Duration;

        let dir = temp_workspace("daemon-tui-cli");
        let _ = fs::create_dir_all(dir.join("crates/a/src"));
        let _ = fs::create_dir_all(dir.join("crates/b/src"));
        let _ = fs::write(
            dir.join("crates/a/Cargo.toml"),
            "[package]\nname = \"cli-a\"\nversion = \"0.1.0\"\n",
        );
        let _ = fs::write(dir.join("crates/a/src/lib.rs"), "pub fn a() {}\n");
        let _ = fs::write(
            dir.join("crates/b/Cargo.toml"),
            "[package]\nname = \"cli-b\"\nversion = \"0.1.0\"\n[dependencies]\ncli-a = { path = \"../a\" }\n",
        );
        let _ = fs::write(dir.join("crates/b/src/lib.rs"), "pub fn b() {}\n");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            r#"
[project]
name = "cli-daemon"
schema_version = 1

[[gate]]
name = "g-a"
tier = "0"
command = "echo alpha"
paths = ["crates/a/**"]

[[gate]]
name = "g-b"
tier = "0"
command = "echo beta"
paths = ["crates/b/**"]
"#,
        );
        let sys = SystemExecutor;
        let sock = dir.join(".ratchet/cli.sock");
        let sock_s = sock.to_string_lossy().into_owned();
        let dir_s = dir.to_string_lossy().into_owned();

        assert!(super::daemon_cli::parse_bool_flag(Some("1")));
        assert!(super::daemon_cli::parse_bool_flag(Some("true")));
        assert!(!super::daemon_cli::parse_bool_flag(None));
        let (c, out, _) = invoke_dir(&["daemon", "status"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("stopped"));
        let (c, _, _) = invoke_dir(&["daemon", "invalidate"], &dir, &sys);
        assert_eq!(c, ExitCode::Error);
        let (c, out, _) = invoke_dir(&["daemon", "status", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("stopped"));

        let (c, out, _) = invoke_dir(
            &["daemon", "status", "--socket", &sock_s, "--json"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"running\":false"));

        let (c, out, _) = invoke_dir(&["daemon", "stop", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("not running"));

        let _ = fs::create_dir_all(dir.join(".ratchet"));
        let _ = fs::write(&sock, "stale");
        let (c, out, _) = invoke_dir(&["daemon", "stop", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("not running"));
        assert!(!sock.exists());

        let (c, _, _) = invoke_dir(&["daemon", "invalidate", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(&["daemon", "workspace", "--repo", &dir_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("cli-a"));

        let (c, out, _) = invoke_dir(
            &[
                "daemon",
                "workspace",
                "--repo",
                &dir_s,
                "--socket",
                &sock_s,
                "--changed",
                "crates/a/src/lib.rs",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("cli-a"));
        assert!(out.contains("affected_packages: cli-a,cli-b"));

        let (c, out, _) = invoke_dir(
            &[
                "daemon",
                "workspace",
                "--repo",
                &dir_s,
                "--socket",
                &sock_s,
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"cli-b\""));

        let blank_dir = dir.join("empty-ws");
        let _ = fs::create_dir_all(&blank_dir);
        let blank_path = blank_dir.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(&["daemon", "workspace", "--repo", &blank_path], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("no packages discovered"));

        let handle = start_daemon_background(DaemonConfig {
            repo_root: dir.clone(),
            socket_path: sock.clone(),
            poll_ms: 0,
            watch: false,
        })?;

        let (c, out, _) = invoke_dir(&["daemon", "start", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("already running"));

        let (c, _, _) = invoke_dir(
            &[
                "daemon",
                "start",
                "--foreground",
                "--repo",
                &dir_s,
                "--socket",
                &sock_s,
                "--poll-ms",
                "0",
                "--no-watch",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);

        let (c, out, _) = invoke_dir(&["check", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("[g-a:stdout] alpha"));
        assert!(out.contains("ratchet check: ok"));

        let (c, out, _) = invoke_dir(&["check", "--socket", &sock_s, "--json"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"cache_hits\":2"));

        let (c, out, _) = invoke_dir(&["check", "--no-daemon"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet check: ok"));

        let (c, out, _) = invoke_dir(&["daemon", "status", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("running"));

        let (c, out, _) = invoke_dir(
            &["daemon", "status", "--socket", &sock_s, "--json"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"running\":true"));

        let (c, out, _) = invoke_dir(
            &[
                "daemon",
                "workspace",
                "--repo",
                &dir_s,
                "--socket",
                &sock_s,
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"repo_fingerprint\""));

        let (c, out, _) = invoke_dir(
            &[
                "daemon",
                "invalidate",
                "--socket",
                &sock_s,
                "--paths",
                "crates/a/src/lib.rs",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("invalidated:"));

        let (c, out, _) = invoke_dir(
            &["daemon", "invalidate", "--socket", &sock_s, "--all"],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("invalidated:"));

        let (c, out, _) = invoke_dir(
            &[
                "tui",
                "--once",
                "--no-ansi",
                "--repo",
                &dir_s,
                "--socket",
                &sock_s,
                "--interval-ms",
                "5",
                "--max-frames",
                "1",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("1. Live Gate Gantt / Timings"));
        assert!(out.contains("5. Live Guard Decisions"));

        let (c, out, _) = invoke_dir(
            &[
                "tui", "--once", "--json", "--repo", &dir_s, "--socket", &sock_s,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"guard_decisions\""));

        let mut fail_out = FailingWriter;
        let mut fail_err = Vec::new();
        let mut empty_in = io::empty();
        let fail_tui = run_in_dir(
            &[String::from("tui"), String::from("--once")],
            &dir,
            &sys,
            &mut empty_in,
            &mut fail_out,
            &mut fail_err,
        );
        assert_eq!(fail_tui, ExitCode::Error);

        let mut fail_out2 = FailingWriter;
        let mut fail_err2 = Vec::new();
        let fail_chk = run_in_dir(
            &[
                String::from("check"),
                String::from("--socket"),
                sock_s.clone(),
            ],
            &dir,
            &sys,
            &mut empty_in,
            &mut fail_out2,
            &mut fail_err2,
        );
        assert_eq!(fail_chk, ExitCode::Error);

        let (c, out, _) = invoke_dir(&["daemon", "stop", "--socket", &sock_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("stopped"));
        handle.stop();

        let fg_sock = dir.join(".ratchet/fg-main.sock");
        let fg_sock_s = fg_sock.to_string_lossy().into_owned();
        let fg_sock_client = fg_sock.clone();
        let dir_fg = dir_s.clone();
        let t = thread::spawn(move || {
            let mut out_buf = Vec::new();
            let mut err_buf = Vec::new();
            let args = vec![
                String::from("--repo"),
                dir_fg,
                String::from("--socket"),
                fg_sock_s,
                String::from("--no-watch"),
            ];
            super::run_daemon_main(&args, &mut out_buf, &mut err_buf)
        });
        let mut ready = false;
        while !ready {
            thread::sleep(Duration::from_millis(10));
            ready = ping(&fg_sock_client).is_ok();
        }
        assert!(send_shutdown(&fg_sock).is_ok());
        assert_eq!(t.join().ok(), Some(ExitCode::Ok));

        let mut out_h = Vec::new();
        let mut err_h = Vec::new();
        assert_eq!(
            super::run_daemon_main(&[String::from("--help")], &mut out_h, &mut err_h),
            ExitCode::Ok
        );
        assert!(
            String::from_utf8(out_h)
                .unwrap_or_default()
                .contains("Usage: ratchetd")
        );
        let mut out_v = Vec::new();
        let mut err_v = Vec::new();
        for flag in ["-V", "--version", "version"] {
            out_v.clear();
            assert_eq!(
                super::run_daemon_main(&[String::from(flag)], &mut out_v, &mut err_v),
                ExitCode::Ok
            );
            assert!(
                String::from_utf8(out_v.clone())
                    .unwrap_or_default()
                    .contains("ratchetd ")
            );
        }

        let mut fail_w = FailingWriter;
        let mut fail_e = Vec::new();
        assert_eq!(
            super::run_daemon_main(&[String::from("--help")], &mut fail_w, &mut fail_e),
            ExitCode::Error
        );

        for bad in [
            &["check", "--socket"][..],
            &["daemon"][..],
            &["daemon", "bogus"][..],
            &["daemon", "start", "--repo"][..],
            &["daemon", "start", "--socket"][..],
            &["daemon", "start", "--poll-ms"][..],
            &["daemon", "start", "--poll-ms", "abc"][..],
            &["daemon", "start", "--bad"][..],
            &["daemon", "stop", "--socket"][..],
            &["daemon", "stop", "--bad"][..],
            &["daemon", "status", "--socket"][..],
            &["daemon", "status", "--bad"][..],
            &["daemon", "workspace", "--repo"][..],
            &["daemon", "workspace", "--socket"][..],
            &["daemon", "workspace", "--changed"][..],
            &["daemon", "workspace", "--bad"][..],
            &["daemon", "invalidate", "--socket"][..],
            &["daemon", "invalidate", "--paths"][..],
            &["daemon", "invalidate", "--bad"][..],
            &["tui", "--interval-ms"][..],
            &["tui", "--interval-ms", "x"][..],
            &["tui", "--max-frames"][..],
            &["tui", "--max-frames", "x"][..],
            &["tui", "--socket"][..],
            &["tui", "--repo"][..],
            &["tui", "--bad"][..],
        ] {
            let (code, _, err) = invoke_dir(bad, &dir, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {bad:?}");
            assert_ne!(err, "");
        }

        let blocker = dir.join("not-a-dir");
        let _ = fs::write(&blocker, "x");
        let impossible_sock = blocker.join("x.sock");
        let impossible_s = impossible_sock.to_string_lossy().into_owned();
        let fallback_cmd =
            super::daemon_cli::build_spawn_command(&blocker, &dir, &impossible_sock, 100, false);
        assert_eq!(fallback_cmd.get_program(), blocker.as_os_str());
        let fake_bin_dir = dir.join("fake-bin");
        let _ = fs::create_dir_all(&fake_bin_dir);
        let fake_ratchet = fake_bin_dir.join("ratchet");
        let fake_ratchetd = fake_bin_dir.join("ratchetd");
        let _ = fs::write(&fake_ratchetd, "");
        let sibling_cmd = super::daemon_cli::build_spawn_command(
            &fake_ratchet,
            &dir,
            &impossible_sock,
            100,
            true,
        );
        assert_eq!(sibling_cmd.get_program(), fake_ratchetd.as_os_str());

        let stale_sock = dir.join(".ratchet/stale-check.sock");
        let _ = fs::write(&stale_sock, "stale");
        let stale_s = stale_sock.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(&["check", "--socket", &stale_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet check: ok"));

        let (c, out, _) = invoke_dir(&["daemon", "stop"], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("not running"));

        let (c, _, err) = invoke_dir(
            &[
                "daemon",
                "start",
                "--repo",
                &dir_s,
                "--socket",
                &impossible_s,
                "--no-watch",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        assert!(err.contains("failed to bind"));
        let (c, out, _) = invoke_dir(
            &["check", "--daemon", "--socket", &impossible_s],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet check: ok"));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn attest_and_merge_ready_attestation_cli_subcommands() {
        let dir = temp_workspace("attest-cli");
        let repo = dir.join("repo");
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::create_dir_all(repo.join(".ratchet/holdout"));
        let sys = SystemExecutor;
        let _ = sys.run_program("git", &["init", "-q", "-b", "main"], &repo);
        let _ = sys.run_program("git", &["config", "user.name", "Test"], &repo);
        let _ = sys.run_program("git", &["config", "user.email", "t@example.com"], &repo);
        let _ = fs::write(
            repo.join("ratchet.toml"),
            "[project]\nname = \"repo\"\nschema_version = 1\n\n[[gate]]\nname = \"lint\"\ntier = \"0\"\ncommand = \"true\"\n",
        );
        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"g\"\n",
        );
        let _ = fs::write(repo.join(".ratchet/holdout/s.lock.json"), "{\"v\":1}\n");
        let _ = sys.run_program("git", &["add", "."], &repo);
        let _ = sys.run_program("git", &["commit", "-q", "-m", "init"], &repo);
        let _ = sys.run_program("git", &["checkout", "-q", "-b", "feat/att-cli"], &repo);
        let _ = fs::write(repo.join("app.txt"), "ok\n");
        let _ = sys.run_program("git", &["add", "."], &repo);
        let _ = sys.run_program("git", &["commit", "-q", "-m", "feat: app"], &repo);
        let tree_sha = sys
            .run_program("git", &["rev-parse", "HEAD^{tree}"], &repo)
            .stdout
            .trim()
            .to_owned();
        let _ = fs::create_dir_all(repo.join("docs/features/att-cli"));
        let _ = fs::write(
            repo.join("docs/features/att-cli/verdict.json"),
            format!(
                "{{\"schema\":1,\"slug\":\"att-cli\",\"tree\":\"{tree_sha}\",\"verdict\":\"approve\",\"unresolved\":[],\"openQuestions\":[]}}\n"
            ),
        );
        let _ = sys.run_program("git", &["add", "."], &repo);
        let _ = sys.run_program("git", &["commit", "-q", "-m", "docs: verdict"], &repo);

        let att_dir = dir.join("att");
        let att_dir_s = att_dir.to_string_lossy().into_owned();
        let key_p = att_dir.join("custom.key");
        let pub_p = att_dir.join("custom.pub");
        let key_s = key_p.to_string_lossy().into_owned();
        let pub_s = pub_p.to_string_lossy().into_owned();

        let (c, out, _) = invoke_dir(&["attest", "keygen", "--dir", &att_dir_s], &repo, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("generated keypair:"));

        let (c, out, _) = invoke_dir(
            &[
                "attest", "keygen", "--key", &key_s, "--pubkey", &pub_s, "--force", "--json",
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"public_key_hex\""));

        let (c, _, _) = invoke_dir(&["attest", "keygen", "--key", &key_s], &repo, &sys);
        assert_eq!(c, ExitCode::Error);

        let rev_out = dir.join("rev.sig.json");
        let rev_out_s = rev_out.to_string_lossy().into_owned();
        let repo_s = repo.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &[
                "attest",
                "review-sign",
                "--repo-dir",
                &repo_s,
                "--repo",
                "repo",
                "--head",
                "HEAD",
                "--pr",
                "7",
                "--verdict",
                "approve",
                "--identity",
                "local-isolated-reviewer",
                "--scheme",
                "ed25519",
                "--key",
                &key_s,
                "--key-id",
                "k1",
                "--issued-at",
                "2026-12-10T19:00:00Z",
                "--dir",
                &att_dir_s,
                "--output",
                &rev_out_s,
                "--json",
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"verdict\":\"approve\""));

        let (c, out, _) = invoke_dir(
            &[
                "attest",
                "review-sign",
                "--repo-dir",
                &repo_s,
                "--commit",
                "1111111111111111111111111111111111111111",
                "--tree",
                "2222222222222222222222222222222222222222",
                "--scheme",
                "sigstore-oidc",
                "--issuer",
                "https://token.actions.githubusercontent.com",
                "--subject",
                "repo:o/r:ref:refs/heads/main",
                "--workflow-ref",
                "o/r/.github/workflows/merge.yml@main",
                "--dir",
                &att_dir_s,
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("wrote review attestation"));

        let (c, _, _) = invoke_dir(
            &[
                "merge-ready",
                "--base",
                "main",
                "--head",
                "HEAD",
                "--attestation",
                &rev_out_s,
                "--attestation-pubkey",
                &pub_s,
                "--attestation-dir",
                &att_dir_s,
                "--require-attestation",
                "--json",
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);

        let artifact = dir.join("release.bin");
        let _ = fs::write(&artifact, b"release-bytes");
        let art_s = artifact.to_string_lossy().into_owned();
        let scan = dir.join("scan.json");
        let _ = fs::write(&scan, b"{}");
        let scan_arg = format!("sbom={}", scan.display());
        let metrics = dir.join("metrics.json");
        let _ = fs::write(&metrics, r#"{"coverage":{"statement":100}}"#);
        let metrics_s = metrics.to_string_lossy().into_owned();
        let bundle_p = dir.join("bundle.json");
        let bundle_s = bundle_p.to_string_lossy().into_owned();
        let report_p = dir.join("report.md");
        let report_s = report_p.to_string_lossy().into_owned();

        let (c, out, _) = invoke_dir(
            &[
                "attest",
                "generate",
                &art_s,
                "--repo",
                &repo_s,
                "--key",
                &key_s,
                "--key-id",
                "rel-k1",
                "--scheme",
                "ed25519",
                "--review-attestation",
                &rev_out_s,
                "--metrics",
                &metrics_s,
                "--security-scan",
                &scan_arg,
                "--output",
                &bundle_s,
                "--report",
                &report_s,
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("wrote assurance bundle"));
        assert!(report_p.is_file());

        let (c, out, _) = invoke_dir(
            &[
                "attest",
                "generate",
                &art_s,
                "--repo",
                &repo_s,
                "--key",
                &key_s,
                "--scheme",
                "sigstore-oidc",
                "--issuer",
                "https://token.actions.githubusercontent.com",
                "--subject",
                "repo:o/r:ref:refs/tags/v1",
                "--workflow-ref",
                "wf",
                "--commit",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "--tree",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "--issued-at",
                "2026-12-10T19:00:00Z",
                "--json",
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("ratchet-assurance-bundle/v1"));

        let (c, out, _) = invoke_dir(
            &[
                "attest",
                "verify",
                &art_s,
                &bundle_s,
                "--pubkey",
                &pub_s,
                "--review-pubkey",
                &pub_s,
                "--repo",
                &repo_s,
                "--json",
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"valid\":true"));

        let _ = fs::write(&artifact, b"tampered");
        let (c, out, _) = invoke_dir(
            &[
                "attest",
                "verify",
                &art_s,
                &bundle_s,
                "--pubkey",
                &pub_s,
                "--expected-issuer",
                "https://x",
                "--expected-subject",
                "sub",
            ],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("INVALID"));

        let (c, out, _) = invoke_dir(&["attest", "report", &bundle_s], &repo, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("# Software Assurance Certificate"));
        let markdown_out = dir.join("rep2.md");
        let markdown_out_s = markdown_out.to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &["attest", "report", &bundle_s, "--output", &markdown_out_s],
            &repo,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("wrote assurance report"));

        let usage_cases: &[&[&str]] = &[
            &["attest"],
            &["attest", "unknown"],
            &["attest", "keygen", "--dir"],
            &["attest", "keygen", "--key"],
            &["attest", "keygen", "--pubkey"],
            &["attest", "keygen", "--bogus"],
            &["attest", "review-sign", "--repo-dir"],
            &["attest", "review-sign", "--repo"],
            &["attest", "review-sign", "--commit"],
            &["attest", "review-sign", "--tree"],
            &["attest", "review-sign", "--head"],
            &["attest", "review-sign", "--pr"],
            &["attest", "review-sign", "--pr", "notnum"],
            &["attest", "review-sign", "--verdict"],
            &["attest", "review-sign", "--identity"],
            &["attest", "review-sign", "--scheme"],
            &["attest", "review-sign", "--key"],
            &["attest", "review-sign", "--key-id"],
            &["attest", "review-sign", "--issuer"],
            &["attest", "review-sign", "--subject"],
            &["attest", "review-sign", "--workflow-ref"],
            &["attest", "review-sign", "--issued-at"],
            &["attest", "review-sign", "--dir"],
            &["attest", "review-sign", "--output"],
            &["attest", "review-sign", "--bogus"],
            &["attest", "generate"],
            &["attest", "generate", "--repo"],
            &["attest", "generate", "--key"],
            &["attest", "generate", "--key-id"],
            &["attest", "generate", "--scheme"],
            &["attest", "generate", "--issuer"],
            &["attest", "generate", "--subject"],
            &["attest", "generate", "--workflow-ref"],
            &["attest", "generate", "--commit"],
            &["attest", "generate", "--tree"],
            &["attest", "generate", "--issued-at"],
            &["attest", "generate", "--review-attestation"],
            &["attest", "generate", "--metrics"],
            &["attest", "generate", "--security-scan"],
            &["attest", "generate", "--security-scan", "noequals"],
            &["attest", "generate", "--output"],
            &["attest", "generate", "--report"],
            &["attest", "generate", "--bogus"],
            &["attest", "verify"],
            &["attest", "verify", "--pubkey"],
            &["attest", "verify", "--review-pubkey"],
            &["attest", "verify", "--repo"],
            &["attest", "verify", "--expected-issuer"],
            &["attest", "verify", "--expected-subject"],
            &["attest", "verify", "--bogus"],
            &["attest", "report"],
            &["attest", "report", "--output"],
            &["attest", "report", "--bogus"],
            &["merge-ready", "--attestation"],
            &["merge-ready", "--attestation-pubkey"],
            &["merge-ready", "--attestation-dir"],
        ];
        for argv in usage_cases {
            let (code, _, _) = invoke_dir(argv, &repo, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {argv:?}");
        }

        let bad_file = dir.join("bad.json");
        let _ = fs::write(&bad_file, "not-json");
        let bad_s = bad_file.to_string_lossy().into_owned();
        let blocker = dir.join("blocker");
        let _ = fs::write(&blocker, "x");
        let unwritable = blocker.join("out.json").to_string_lossy().into_owned();
        let missing_s = dir.join("nope.json").to_string_lossy().into_owned();
        let non_git_s = dir.to_string_lossy().into_owned();

        let err_cases: &[&[&str]] = &[
            &["attest", "review-sign", "--repo-dir", &non_git_s],
            &[
                "attest",
                "review-sign",
                "--repo-dir",
                &non_git_s,
                "--commit",
                "abc",
            ],
            &[
                "attest",
                "review-sign",
                "--repo-dir",
                &repo_s,
                "--key",
                "badhex",
            ],
            &[
                "attest",
                "review-sign",
                "--repo-dir",
                &repo_s,
                "--key",
                &key_s,
                "--verdict",
                "bad",
            ],
            &[
                "attest",
                "review-sign",
                "--repo-dir",
                &repo_s,
                "--key",
                &key_s,
                "--output",
                &unwritable,
            ],
            &["attest", "generate", &art_s, "--key", "badhex"],
            &["attest", "generate", &art_s],
            &[
                "attest",
                "generate",
                &art_s,
                "--key",
                &key_s,
                "--review-attestation",
                &missing_s,
            ],
            &[
                "attest",
                "generate",
                &art_s,
                "--key",
                &key_s,
                "--review-attestation",
                &bad_s,
            ],
            &[
                "attest", "generate", &art_s, "--key", &key_s, "--scheme", "bad",
            ],
            &[
                "attest",
                "generate",
                &art_s,
                "--repo",
                &repo_s,
                "--key",
                &key_s,
                "--output",
                &unwritable,
            ],
            &[
                "attest",
                "generate",
                &art_s,
                "--repo",
                &repo_s,
                "--key",
                &key_s,
                "--report",
                &unwritable,
            ],
            &["attest", "verify", &art_s, &missing_s],
            &["attest", "verify", &art_s, &bad_s],
            &["attest", "verify", &art_s, &bundle_s, "--pubkey", "badhex"],
            &[
                "attest",
                "verify",
                &art_s,
                &bundle_s,
                "--review-pubkey",
                "badhex",
            ],
            &["attest", "report", &missing_s],
            &["attest", "report", &bad_s],
            &["attest", "report", &bundle_s, "--output", &unwritable],
        ];
        for argv in err_cases {
            let (code, _, _) = invoke_dir(argv, &repo, &sys);
            assert_eq!(code, ExitCode::Error, "expected Error for {argv:?}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_deep_cli_trace_check_subcommand() {
        let dir = temp_workspace("formal-deep-cli");
        let sys = SystemExecutor;

        let spec_path = dir.join("lock.toml");
        let _ = fs::write(
            &spec_path,
            "[init]\nlocked = false\ncount = 0\n\
             [[action]]\nname = \"acquire\"\nguard = \"locked == false && count < 2\"\n\
             updates = [\"locked = true\", \"count = count + 1\"]\n\
             [[action]]\nname = \"release\"\nguard = \"locked == true\"\n\
             updates = [\"locked = false\"]\n\
             [[invariant]]\nname = \"cap\"\nexpr = \"count <= 2\"\n",
        );
        let spec_s = spec_path.to_string_lossy().into_owned();

        let ok_trace = dir.join("ok.jsonl");
        let _ = fs::write(
            &ok_trace,
            "{\"action\":\"Init\",\"state\":{\"locked\":false,\"count\":0}}\n\
             {\"action\":\"acquire\",\"state\":{\"locked\":true,\"count\":1}}\n",
        );
        let ok_trace_s = ok_trace.to_string_lossy().into_owned();
        let bad_trace = dir.join("bad.jsonl");
        let _ = fs::write(
            &bad_trace,
            "{\"action\":\"Init\",\"state\":{\"locked\":false,\"count\":0}}\n\
             {\"action\":\"release\",\"state\":{\"locked\":false,\"count\":0}}\n",
        );
        let bad_trace_s = bad_trace.to_string_lossy().into_owned();
        let mmd_out = dir.join("out/drift.mmd");
        let mmd_s = mmd_out.to_string_lossy().into_owned();

        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "trace-check",
                "--spec",
                &spec_s,
                "--trace",
                &ok_trace_s,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("trace-check: pass"));

        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "trace-check",
                "--spec",
                &spec_s,
                "--trace",
                &bad_trace_s,
                "--out-mermaid",
                &mmd_s,
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("guard_violation"));
        assert!(mmd_out.is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_deep_cli_trace_check_io_and_parse_errors() {
        let dir = temp_workspace("formal-deep-trace-err");
        let sys = SystemExecutor;
        let spec_path = dir.join("lock.toml");
        let _ = fs::write(
            &spec_path,
            "[init]\nlocked = false\ncount = 0\n[[invariant]]\nname = \"cap\"\nexpr = \"count <= 2\"\n",
        );
        let spec_s = spec_path.to_string_lossy().into_owned();
        let ok_trace = dir.join("ok.jsonl");
        let _ = fs::write(
            &ok_trace,
            "{\"action\":\"Init\",\"state\":{\"locked\":false,\"count\":0}}\n",
        );
        let ok_trace_s = ok_trace.to_string_lossy().into_owned();
        let blocker = dir.join("not-dir");
        let _ = fs::write(&blocker, "x");
        let bad_dest = blocker.join("sub/file").to_string_lossy().into_owned();
        let dir_dest = dir.to_string_lossy().into_owned();
        let (c, _, _) = invoke_dir(
            &[
                "formal",
                "trace-check",
                "--spec",
                &spec_s,
                "--trace",
                &ok_trace_s,
                "--out-mermaid",
                &bad_dest,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        let (c, _, _) = invoke_dir(
            &[
                "formal",
                "trace-check",
                "--spec",
                &spec_s,
                "--trace",
                &ok_trace_s,
                "--out-mermaid",
                &dir_dest,
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);

        let missing_s = dir.join("missing.toml").to_string_lossy().into_owned();
        let empty_s = dir.join("empty.jsonl").to_string_lossy().into_owned();
        let _ = fs::write(&empty_s, "");
        assert_eq!(
            invoke_dir(
                &[
                    "formal",
                    "trace-check",
                    "--spec",
                    &missing_s,
                    "--trace",
                    &ok_trace_s
                ],
                &dir,
                &sys
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke_dir(
                &[
                    "formal",
                    "trace-check",
                    "--spec",
                    &spec_s,
                    "--trace",
                    &missing_s
                ],
                &dir,
                &sys
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke_dir(
                &[
                    "formal",
                    "trace-check",
                    "--spec",
                    &spec_s,
                    "--trace",
                    &empty_s
                ],
                &dir,
                &sys
            )
            .0,
            ExitCode::Error
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_deep_cli_policy_subcommand() {
        let dir = temp_workspace("formal-deep-pol-ref");
        let sys = SystemExecutor;
        let stub_unsat = StubExec {
            code: 0,
            out: String::from("unsat\n"),
        };
        let missing_s = dir.join("missing.toml").to_string_lossy().into_owned();

        let pol_path = dir.join("policy.toml");
        let _ = fs::write(
            &pol_path,
            "default = \"deny\"\n[domains]\nrole = [\"anon\", \"admin\"]\nsame_tenant = [false, true]\n\
             [[rule]]\nname = \"adm\"\neffect = \"allow\"\nwhen = 'role == \"admin\" and same_tenant'\n\
             [[property]]\nname = \"iso\"\nexpr = \"not same_tenant => not allow\"\n",
        );
        let pol_s = pol_path.to_string_lossy().into_owned();
        let smt_out = dir.join("out/p.smt2").to_string_lossy().into_owned();
        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "policy",
                "--spec",
                &pol_s,
                "--compare",
                &pol_s,
                "--smt-out",
                &smt_out,
                "--solver-cmd",
                "solver {smt}",
                "--json",
            ],
            &dir,
            &stub_unsat,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"passed\":true"));
        let (c, out, _) = invoke_dir(&["formal", "policy", "--spec", &pol_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("policy: pass"));

        let bad_pol = dir.join("bad_pol.toml");
        let _ = fs::write(&bad_pol, "not = [");
        let bad_pol_s = bad_pol.to_string_lossy().into_owned();
        let no_prop_pol = dir.join("no_prop.toml");
        let _ = fs::write(&no_prop_pol, "[domains]\nx = [true]\n");
        let no_prop_s = no_prop_pol.to_string_lossy().into_owned();
        let leak_pol = dir.join("leak_pol.toml");
        let _ = fs::write(
            &leak_pol,
            "default = \"allow\"\n[domains]\nsame_tenant = [false, true]\n\
             [[property]]\nname = \"iso\"\nexpr = \"not same_tenant => not allow\"\n",
        );
        let leak_pol_s = leak_pol.to_string_lossy().into_owned();
        for cmd in [
            &["formal", "policy", "--spec", &missing_s][..],
            &["formal", "policy", "--spec", &bad_pol_s][..],
            &[
                "formal",
                "policy",
                "--spec",
                &pol_s,
                "--compare",
                &missing_s,
            ][..],
            &[
                "formal",
                "policy",
                "--spec",
                &pol_s,
                "--compare",
                &bad_pol_s,
            ][..],
            &["formal", "policy", "--spec", &no_prop_s][..],
            &["formal", "policy", "--spec", &leak_pol_s][..],
        ] {
            assert_eq!(invoke_dir(cmd, &dir, &sys).0, ExitCode::Error);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_deep_cli_refine_subcommand() {
        let dir = temp_workspace("formal-deep-refine");
        let sys = SystemExecutor;
        let spec_path = dir.join("lock.toml");
        let _ = fs::write(
            &spec_path,
            "[init]\nlocked = false\ncount = 0\n\
             [[action]]\nname = \"acquire\"\nguard = \"locked == false && count < 2\"\n\
             updates = [\"locked = true\", \"count = count + 1\"]\n\
             [[action]]\nname = \"release\"\nguard = \"locked == true\"\n\
             updates = [\"locked = false\"]\n\
             [[invariant]]\nname = \"cap\"\nexpr = \"count <= 2\"\n",
        );
        let spec_s = spec_path.to_string_lossy().into_owned();
        let stub_test = dir.join("out/test_refine.py");
        let stub_test_s = stub_test.to_string_lossy().into_owned();
        let (c_unv, out_unv, _) = invoke_dir(
            &[
                "formal", "refine", "--spec", &spec_s, "--seeds", "2", "--steps", "4",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c_unv, ExitCode::Error);
        assert!(out_unv.contains("refusing tautological model self-comparison"));

        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "refine",
                "--spec",
                &spec_s,
                "--allow-self-model",
                "--seeds",
                "2",
                "--steps",
                "4",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("refine: pass"));
        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "refine",
                "--spec",
                &spec_s,
                "--allow-self-model",
                "--seed",
                "3",
                "--steps",
                "8",
                "--inject-drift",
                "release",
                "--out-test",
                &stub_test_s,
                "--lang",
                "python",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Error);
        assert!(out.contains("\"failing_seed\":3"));
        assert!(stub_test.is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_deep_cli_refine_errors_and_audit_dst_cli() {
        let dir = temp_workspace("formal-refine-audit-dst");
        let sys = SystemExecutor;
        let spec_path = dir.join("lock.toml");
        let _ = fs::write(
            &spec_path,
            "[init]\nlocked = false\ncount = 0\n[[invariant]]\nname = \"cap\"\nexpr = \"count <= 2\"\n",
        );
        let spec_s = spec_path.to_string_lossy().into_owned();
        let missing_s = dir.join("missing.toml").to_string_lossy().into_owned();
        let blocker = dir.join("not-dir");
        let _ = fs::write(&blocker, "x");
        let bad_dest = blocker.join("sub/file").to_string_lossy().into_owned();
        let dir_dest = dir.to_string_lossy().into_owned();

        let drift_spec = dir.join("drift.toml");
        let _ = fs::write(
            &drift_spec,
            "[init]\nx = 0\n[[action]]\nname = \"inc\"\nguard = \"x < 2\"\nupdates = [\"x = x + 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x <= 2\"\n",
        );
        let drift_s = drift_spec.to_string_lossy().into_owned();
        for cmd in [
            &["formal", "refine", "--spec", &missing_s][..],
            &[
                "formal",
                "refine",
                "--spec",
                &spec_s,
                "--allow-self-model",
                "--seeds",
                "0",
            ][..],
            &[
                "formal",
                "refine",
                "--spec",
                &spec_s,
                "--impl-cmd",
                "false",
                "--seeds",
                "1",
            ][..],
            &[
                "formal",
                "refine",
                "--spec",
                &drift_s,
                "--allow-self-model",
                "--seed",
                "1",
                "--inject-drift",
                "any",
                "--out-test",
                &bad_dest,
            ][..],
            &[
                "formal",
                "refine",
                "--spec",
                &drift_s,
                "--allow-self-model",
                "--seed",
                "1",
                "--inject-drift",
                "any",
                "--out-test",
                &dir_dest,
            ][..],
        ] {
            assert_eq!(invoke_dir(cmd, &dir, &sys).0, ExitCode::Error);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_audit_and_target_dst_cli_paths() {
        let dir = temp_workspace("formal-audit-dst-cli");
        let sys = SystemExecutor;
        for bad_cli in [
            &["formal", "audit", "--root"][..],
            &["formal", "audit", "--manifest"][..],
            &["formal", "audit", "--bogus"][..],
            &["formal", "check", "--root"][..],
            &["formal", "check", "--only"][..],
            &["formal", "check", "--seed"][..],
            &["formal", "dst", "--root"][..],
            &["formal", "dst", "--cmd"][..],
            &["formal", "dst", "--seed-env"][..],
            &["formal", "dst", "--swarm-mask-env"][..],
            &["formal", "dst", "--step-limit"][..],
            &["formal", "dst", "--step-limit", "bad"][..],
            &["formal", "dst", "--reach-site"][..],
            &["formal", "dst", "--reach-site", "bad"][..],
            &["formal", "dst", "--replay"][..],
            &["formal", "dst", "--replay", "bad"][..],
            &["formal", "dst", "--builtin-demo", "--seeds", "1..3"][..],
        ] {
            assert_eq!(invoke_dir(bad_cli, &dir, &sys).0, ExitCode::Usage);
        }

        let dir_s = dir.to_string_lossy().into_owned();
        let missing_m = dir.join("no_manifest.toml").to_string_lossy().into_owned();
        assert_eq!(
            invoke_dir(&["formal", "audit", "--root", &dir_s, "--json"], &dir, &sys).0,
            ExitCode::Error
        );
        assert_eq!(
            invoke_dir(&["formal", "audit", "--manifest", &missing_m], &dir, &sys).0,
            ExitCode::Error
        );
        assert_eq!(
            invoke_dir(&["formal", "audit", "symbolic/src/none.rs"], &dir, &sys).0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke_dir(
                &[
                    "formal",
                    "check",
                    "--root",
                    &dir_s,
                    "--only",
                    "m",
                    "--seed",
                    "7",
                    "--model-bites-only",
                    "--allow-bounded",
                ],
                &dir,
                &sys,
            )
            .0,
            ExitCode::Error
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_check_relative_root_avoids_double_prefix() {
        let dir = temp_workspace("formal-rel-root");
        let sys = SystemExecutor;
        let nested = dir.join("rel-repo");
        let _ = fs::create_dir_all(nested.join("formal"));
        let _ = fs::write(
            nested.join("formal/M.tla"),
            "---- MODULE M ----\nInit == x = 0\nNext == x' = 0\nInv == x = 0\n====\n",
        );
        let _ = fs::write(nested.join("formal/M.cfg"), "INIT Init\nNEXT Next\n");
        let _ = fs::write(
            nested.join("formal/manifest.toml"),
            "[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nconfig = \"formal/M.cfg\"\n",
        );
        let stub = StubExec {
            code: 0,
            out: String::from("Reachable states: 1\nMax depth: 0\n"),
        };
        let (stub_code, _, stub_stderr) = invoke_dir(
            &["formal", "check", "--root", "./rel-repo", "--no-cache"],
            &dir,
            &stub,
        );
        assert_eq!(stub_code, ExitCode::Ok, "stderr={stub_stderr}");

        let real_script = nested.join("fake_tla.sh");
        let _ = fs::write(
            &real_script,
            "#!/bin/sh\ntest -f \"$1\" || exit 2\nprintf 'Reachable states: 2\\nMax depth: 1\\n'\n",
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&real_script, fs::Permissions::from_mode(0o755));
        }
        let prover_arg = real_script.to_string_lossy().into_owned();
        let (shell_code, _, shell_stderr) = invoke_dir(
            &[
                "formal",
                "check",
                "--root",
                "./rel-repo",
                "--prover-cmd",
                &prover_arg,
                "--no-cache",
            ],
            &dir,
            &sys,
        );
        assert_eq!(
            shell_code,
            ExitCode::Ok,
            "real shell rel --root failed: {shell_stderr}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_target_dst_cli_execution_paths() {
        let dir = temp_workspace("formal-target-dst-exec");
        let sys = SystemExecutor;
        let dir_s = dir.to_string_lossy().into_owned();

        let tok = ratchet_core::dst::ReplayToken {
            seed: 3,
            swarm_mask: ratchet_core::dst::SwarmMask(7),
            step_limit: 50,
        }
        .encode();
        let dst_exec = StubExec {
            code: 0,
            out: String::from("RATCHET_REACH:boot:true\n"),
        };
        let (dc, dout, _) = invoke_dir(
            &[
                "formal",
                "dst",
                "--root",
                &dir_s,
                "--cmd",
                "sim",
                "--seeds",
                "1..3",
                "--seed-env",
                "S_ENV",
                "--swarm-mask-env",
                "M_ENV",
                "--step-limit",
                "50",
                "--reach-site",
                "always:boot",
                "--json",
            ],
            &dir,
            &dst_exec,
        );
        assert_eq!(dc, ExitCode::Ok);
        assert!(dout.contains("\"passed\":true"));
        assert_eq!(
            invoke_dir(
                &["formal", "dst", "--cmd", "sim", "--replay", &tok],
                &dir,
                &dst_exec
            )
            .0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke_dir(
                &[
                    "formal",
                    "dst",
                    "--cmd",
                    "sim",
                    "--seeds",
                    "2",
                    "--require-diversity"
                ],
                &dir,
                &dst_exec
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke_dir(
                &["formal", "dst", "--cmd", "sim", "--seed-env", "1BAD"],
                &dir,
                &dst_exec
            )
            .0,
            ExitCode::Error
        );
        assert_eq!(
            invoke_dir(
                &["formal", "dst", "--builtin-demo", "--seeds", "2"],
                &dir,
                &sys
            )
            .0,
            ExitCode::Ok
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_deep_cli_conservation_and_usage_errors() {
        let dir = temp_workspace("formal-deep-cons");
        let sys = SystemExecutor;
        let missing_s = dir.join("missing.toml").to_string_lossy().into_owned();
        let bad_pol = dir.join("bad_pol.toml");
        let _ = fs::write(&bad_pol, "not = [");
        let bad_pol_s = bad_pol.to_string_lossy().into_owned();

        let ledger_path = dir.join("ledger.toml");
        let _ = fs::write(
            &ledger_path,
            "[accounts]\nalice = 500\nbob = 0\n\
             [[tx]]\nid = \"t1\"\nentries = [{account = \"alice\", delta = -100}, {account = \"bob\", delta = 100}]\n",
        );
        let ledger_s = ledger_path.to_string_lossy().into_owned();
        let tx_jsonl = dir.join("more.jsonl");
        let _ = fs::write(
            &tx_jsonl,
            "{\"id\":\"t2\",\"entries\":[{\"account\":\"alice\",\"delta\":-50},{\"account\":\"bob\",\"delta\":50}]}\n",
        );
        let tx_s = tx_jsonl.to_string_lossy().into_owned();
        let bad_ledger = dir.join("bad_ledger.toml");
        let _ = fs::write(
            &bad_ledger,
            "[accounts]\nalice = 500\n[[tx]]\nid = \"t1\"\nentries = [{account = \"alice\", delta = -100}, {account = \"bob\", delta = 90}]\n",
        );
        let bad_ledger_s = bad_ledger.to_string_lossy().into_owned();

        let (c, out, _) = invoke_dir(
            &[
                "formal",
                "conservation",
                "--spec",
                &ledger_s,
                "--tx",
                &tx_s,
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("\"transactions_checked\":2"));
        let (c, out, _) = invoke_dir(&["formal", "conservation", "--spec", &ledger_s], &dir, &sys);
        assert_eq!(c, ExitCode::Ok);
        assert!(out.contains("conservation: pass"));

        for cmd in [
            &["formal", "conservation", "--spec", &missing_s][..],
            &[
                "formal",
                "conservation",
                "--spec",
                &ledger_s,
                "--tx",
                &missing_s,
            ][..],
            &["formal", "conservation", "--spec", &bad_pol_s][..],
            &["formal", "conservation", "--spec", &bad_ledger_s][..],
        ] {
            assert_eq!(invoke_dir(cmd, &dir, &sys).0, ExitCode::Error);
        }

        let mut fail_w = FailingWriter;
        let mut err_buf = Vec::new();
        assert_eq!(
            super::formal_deep_cli::run_conservation_cmd(
                &["--spec", &ledger_s],
                &mut fail_w,
                &mut err_buf
            ),
            ExitCode::Error
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_deep_cli_usage_errors() {
        let dir = temp_workspace("formal-deep-usage");
        let sys = SystemExecutor;
        for bad_usage in [
            &["formal", "trace-check"][..],
            &["formal", "trace-check", "--spec"][..],
            &["formal", "trace-check", "--trace"][..],
            &["formal", "trace-check", "--out-mermaid"][..],
            &["formal", "trace-check", "--bogus"][..],
            &["formal", "policy"][..],
            &["formal", "policy", "--spec"][..],
            &["formal", "policy", "--compare"][..],
            &["formal", "policy", "--smt-out"][..],
            &["formal", "policy", "--solver-cmd"][..],
            &["formal", "policy", "--bogus"][..],
            &["formal", "refine"][..],
            &["formal", "refine", "--spec"][..],
            &["formal", "refine", "--impl-cmd"][..],
            &["formal", "refine", "--inject-drift"][..],
            &["formal", "refine", "--seeds"][..],
            &["formal", "refine", "--seeds", "x"][..],
            &["formal", "refine", "--seed"][..],
            &["formal", "refine", "--seed", "x"][..],
            &["formal", "refine", "--steps"][..],
            &["formal", "refine", "--steps", "x"][..],
            &["formal", "refine", "--out-test"][..],
            &["formal", "refine", "--lang"][..],
            &["formal", "refine", "--bogus"][..],
            &["formal", "conservation"][..],
            &["formal", "conservation", "--spec"][..],
            &["formal", "conservation", "--tx"][..],
            &["formal", "conservation", "--bogus"][..],
        ] {
            let (code, _, err) = invoke_dir(bad_usage, &dir, &sys);
            assert_eq!(code, ExitCode::Usage, "expected Usage for {bad_usage:?}");
            assert_ne!(err, "");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_subcommand_dispatches_via_run_in_dir() {
        let (code, out, _) = invoke(&["gate", "--list"]);
        assert_eq!(code, ExitCode::Ok);
        assert!(out.contains("commits"));
        assert!(out.contains("comments"));

        let (help_code, help_out, _) = invoke(&["--help"]);
        assert_eq!(help_code, ExitCode::Ok);
        assert!(help_out.contains("gate <name> [args...]"));
    }

    #[test]
    fn check_cli_supports_gates_csv_fail_fast_and_daemon_fallback() {
        let dir = temp_workspace("check-flags");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            r#"
[project]
name = "check-flags"
schema_version = 1

[[gate]]
name = "g1"
tier = "0"
command = "echo g1 && exit 1"

[[gate]]
name = "g2"
tier = "0"
command = "echo g2"

[[gate]]
name = "g3"
tier = "1"
command = "echo g3"
"#,
        );
        let sys = SystemExecutor;

        let (c_usage1, _, _) = invoke_dir(&["check", "--gates"], &dir, &sys);
        assert_eq!(c_usage1, ExitCode::Usage);
        let (c_usage2, _, _) = invoke_dir(&["check", "--gates", " , "], &dir, &sys);
        assert_eq!(c_usage2, ExitCode::Usage);

        let (c_subset, out_subset, _) = invoke_dir(
            &["check", "--gates", "g2,g3", "--no-daemon", "--json"],
            &dir,
            &sys,
        );
        assert_eq!(c_subset, ExitCode::Ok);
        assert!(out_subset.contains("\"name\":\"g2\""));
        assert!(out_subset.contains("\"name\":\"g3\""));
        assert!(!out_subset.contains("\"name\":\"g1\""));

        let (c_ff, out_ff, _) = invoke_dir(
            &[
                "check",
                "--tier",
                "0",
                "--fail-fast",
                "--no-daemon",
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c_ff, ExitCode::Error);
        assert!(out_ff.contains("\"name\":\"g1\""));
        assert!(!out_ff.contains("\"name\":\"g2\""));

        let blocker = dir.join("not-a-dir");
        let _ = fs::write(&blocker, "x");
        let bad_sock = blocker.join("ratchetd.sock");
        let bad_sock_s = bad_sock.to_string_lossy().into_owned();
        let (c_fallback, out_fallback, _) = invoke_dir(
            &[
                "check",
                "--gates",
                "g2",
                "--daemon",
                "--socket",
                &bad_sock_s,
                "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(c_fallback, ExitCode::Ok);
        assert!(out_fallback.contains("\"name\":\"g2\""));

        assert_eq!(
            super::default_daemon_mode(true),
            super::DaemonMode::AutoStart
        );
        assert_eq!(super::default_daemon_mode(false), super::DaemonMode::Attach);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::similar_names)]
    fn check_first_serial_bite_and_merge_ready_workflow_parity() {
        let dir = temp_workspace("parity-flags");
        let ds = dir.to_string_lossy().into_owned();
        let _ = fs::write(
            dir.join("ratchet.toml"),
            r#"
[project]
name = "parity"
schema_version = 1
merge = "agent"

[[gate]]
name = "g0"
tier = "0"
command = "echo g0"

[[gate]]
name = "g0-fail"
tier = "0"
command = "exit 1"

[[gate]]
name = "g1"
tier = "1"
command = "echo g1"

[[gate]]
name = "g2"
tier = "2"
command = "echo g2"
"#,
        );
        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            r#"
[[bite]]
gate = "g0"
name = "b0"
write = { path = "x.txt", content = "bad\n" }
expect = "lint-error"

[[bite]]
gate = "g1"
name = "b1"
write = { path = "y.txt", content = "bad\n" }
expect = "lint-error"
"#,
        );
        let sys = SystemExecutor;

        assert_eq!(
            invoke_dir(&["check", "--first"], &dir, &sys).0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke_dir(&["check", "--first", " , "], &dir, &sys).0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke_dir(&["check", "--serial"], &dir, &sys).0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke_dir(&["check", "--serial", " , "], &dir, &sys).0,
            ExitCode::Usage
        );

        let (cf_c, cf_o, _) = invoke_dir(
            &["check", "--first", "g0-fail", "--serial", "g1,g0", "--json"],
            &dir,
            &sys,
        );
        assert_eq!(cf_c, ExitCode::Error);
        assert!(cf_o.contains("g0-fail"));
        assert!(!cf_o.contains("\"name\":\"g1\""));

        let (cs_c, cs_o, _) = invoke_dir(
            &[
                "check", "--gates", "g0,g1", "--first", "g0", "--serial", "g0,g1", "--json",
            ],
            &dir,
            &sys,
        );
        assert_eq!(cs_c, ExitCode::Ok);
        assert!(cs_o.contains("g1"));

        // Parallel-recipe runner mode via --runner / --
        for bad in [
            &["check", "--runner"][..],
            &["check", "--report"],
            &["check", "--jobs"],
            &["check", "--jobs", "abc"],
            &["check", "--jobs", "0"],
            &["check", "--budget"],
            &["check", "--root"],
            &["check", "--alone"],
            &["check", "--wide"],
        ] {
            assert_eq!(invoke_dir(bad, &dir, &sys).0, ExitCode::Usage);
        }
        let dir_str = dir.display().to_string();
        let rep_file = dir.join("parallel-cli-timing.jsonl");
        let rep_str = rep_file.display().to_string();
        let (pr_c, pr_o, _) = invoke_dir(
            &[
                "check",
                "--root",
                &dir_str,
                "--runner",
                "echo",
                "--report",
                &rep_str,
                "--jobs",
                "2",
                "--budget",
                "loop",
                "--partial",
                "--first",
                "a",
                "--serial",
                "b",
                "c",
                "--alone",
                "d",
                "--wide",
                "b",
                "--",
                "a",
                "b",
                "c",
                "d",
            ],
            &dir,
            &sys,
        );
        assert_eq!(pr_c, ExitCode::Ok);
        assert!(pr_o.contains("parallel: green (4 ran)"));
        assert!(rep_file.is_file());

        let (pr_fail, _, _) = invoke_dir(&["check", "--runner", "false", "--", "a"], &dir, &sys);
        assert_eq!(pr_fail, ExitCode::Error);
        let (pr_default, _, _) = invoke_dir(&["check", "--"], &dir, &sys);
        assert_eq!(pr_default, ExitCode::Ok);

        for bad in [
            &["bite", "--root"][..],
            &["bite", "--shard"],
            &["bite", "--shard", "bad"],
            &["bite", "--shard", "a/2"],
            &["bite", "--shard", "1/b"],
            &["bite", "--shard", "0/2"],
            &["bite", "--shard", "3/2"],
            &["bite", "--shard-check", "0"],
            &["bite", "--timing"],
            &["bite", "--merge-timing"],
            &["bite", "--out"],
            &["bite", "--jobs"],
            &["bite", "--jobs", "bad"],
            &["bite", "--jobs", "0"],
            &["bite", "--limit"],
            &["bite", "--limit", "bad"],
            &["bite", "--limit", "0"],
            &["bite", "--limit", "1.5"],
            &["bite", "--changed", "--pull-request-gates"],
            &["bite", "--shard", "1/2", "--shard-check", "2"],
            &["bite", "--unknown"],
        ] {
            let (bad_c, _, bad_e) = invoke_dir(bad, &dir, &sys);
            assert_eq!(bad_c, ExitCode::Usage, "{bad:?}");
            if *bad == ["bite", "--limit", "0"] {
                assert!(bad_e.contains("--limit must be at least 1"), "{bad_e}");
            }
        }

        let (self_c, self_o, _) = invoke_dir(&["bite", "--self"], &dir, &sys);
        assert_eq!(self_c, ExitCode::Ok, "{self_o}");
        assert!(self_o.contains("ratchet bite: ok"));

        let (sc_c, sc_o, _) =
            invoke_dir(&["bite", "--root", &ds, "--shard-check", "2"], &dir, &sys);
        assert_eq!(sc_c, ExitCode::Ok);
        assert!(sc_o.contains("shard-check: green"));
        assert_eq!(
            invoke_dir(&["bite", "--root", &ds, "--shard-check"], &dir, &sys).0,
            ExitCode::Ok
        );

        let timing_p = dir.join("bite-timing.jsonl");
        let timing_s = timing_p.to_string_lossy().into_owned();
        let _ = fs::write(
            &timing_p,
            "{\"gate\":\"g0\",\"bite\":\"b0\",\"seconds\":1.5}\n",
        );
        let (pl_c, _, _) = invoke_dir(
            &[
                "bite",
                "--root",
                &ds,
                "--check-plantable",
                "--pull-request-gates",
                "--shard",
                "1/2",
                "--timing",
                &timing_s,
                "--jobs",
                "2",
                "--limit",
                "30",
            ],
            &dir,
            &sys,
        );
        assert_eq!(pl_c, ExitCode::Ok);
        let (empty_sh, empty_o, _) =
            invoke_dir(&["bite", "--root", &ds, "--shard", "3/3", "g0"], &dir, &sys);
        assert_eq!(empty_sh, ExitCode::Ok);
        assert!(empty_o.contains("slice 3/3 has no faults"));

        let (chg_c, chg_o, _) = invoke_dir(
            &["bite", "--root", &ds, "--changed"],
            &dir,
            &StubExec {
                code: 0,
                out: String::new(),
            },
        );
        assert_eq!(chg_c, ExitCode::Ok);
        assert!(chg_o.contains("nothing to prove"));

        let merge_dir = dir.join("timings");
        let _ = fs::create_dir_all(&merge_dir);
        let merged_out = dir.join("merged/out.jsonl");
        assert_eq!(
            invoke_dir(
                &[
                    "bite",
                    "--merge-timing",
                    &merge_dir.to_string_lossy(),
                    "--out",
                    &merged_out.to_string_lossy()
                ],
                &dir,
                &sys,
            )
            .0,
            ExitCode::Ok
        );
        let _ = fs::write(
            merge_dir.join("a.jsonl"),
            "{\"key\":\"a\"}\n{\"key\":\"a\"}\n",
        );
        let (mt_c, mt_o, _) = invoke_dir(
            &[
                "bite",
                "--merge-timing",
                &merge_dir.to_string_lossy(),
                "--out",
                &merged_out.to_string_lossy(),
            ],
            &dir,
            &sys,
        );
        assert_eq!(mt_c, ExitCode::Ok);
        assert!(mt_o.contains("merged 1 timing records"));

        for bad in [
            &["merge-ready", "--root"][..],
            &["merge-ready", "--target"],
            &["merge-ready", "--tier1"],
            &["merge-ready", "--tier1", "bad"],
            &["merge-ready", "--tier2", "bad"],
            &["merge-ready", "--pr-tier2", "bad"],
            &["merge-ready", "--deep"],
            &["merge-ready", "--report"],
        ] {
            assert_eq!(invoke_dir(bad, &dir, &sys).0, ExitCode::Usage, "{bad:?}");
        }

        let rep_file = dir.join("sub/merge-report.md");
        let rep_s = rep_file.to_string_lossy().into_owned();
        let ok_exec = StubExec {
            code: 0,
            out: String::new(),
        };
        let (mr_ok, mr_out, _) = invoke_dir(
            &[
                "merge-ready",
                "--root",
                &ds,
                "--base",
                "origin/main",
                "--head",
                "abcdef1234567890",
                "--target",
                "main",
                "--current",
                "--tier1",
                "green",
                "--tier2",
                "none",
                "--deep",
                "green",
                "--report",
                &rep_s,
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(mr_ok, ExitCode::Ok);
        assert!(mr_out.starts_with("merge: agent\n"));
        assert!(
            fs::read_to_string(&rep_file)
                .unwrap_or_default()
                .contains("<!-- ratchet:merge -->")
        );

        let deep_wait = dir.join("deep-wait.json");
        let _ = fs::write(&deep_wait, r#"{"runs":[],"start":"dispatched"}"#);
        let (mr_w, mr_w_out, _) = invoke_dir(
            &[
                "merge-ready",
                "--root",
                &ds,
                "--deep",
                &deep_wait.to_string_lossy(),
                "--report",
                &rep_s,
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(mr_w, ExitCode::Error);
        assert!(mr_w_out.starts_with("merge: wait\n"));

        let deep_red = dir.join("deep-red.json");
        let _ = fs::write(&deep_red, r#"{"runs":[{"state":"red"}],"start":""}"#);
        let (mr_r, mr_r_out, _) = invoke_dir(
            &[
                "merge-ready",
                "--root",
                &ds,
                "--target",
                "other",
                "--tier1",
                "red",
                "--tier2",
                "red",
                "--deep",
                &deep_red.to_string_lossy(),
                "--report",
                &rep_s,
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(mr_r, ExitCode::Error);
        assert!(mr_r_out.starts_with("merge: owner\n"));

        let (mr_fix, _, _) = invoke_dir(
            &[
                "merge-ready",
                "--root",
                &ds,
                "--tier2",
                "red",
                "--pr-tier2",
                "green",
                "--fixes-tier2",
                "--deep",
                "red",
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(mr_fix, ExitCode::Ok);

        for cmd in [
            &["merge", "--deep", "--root", &ds][..],
            &["drain", "plan", "--root", &ds],
            &["feature-preflight", "missing", "--root", &ds],
            &["lane"],
            &["split"],
            &["route", "--root", &ds, "--fast"],
            &["companions", "--check", "--home", &ds],
            &["plugin-pin", "--root", &ds, "--plugin", &ds],
            &["documents", "prunable", "--root", &ds],
            &["questions", "report", "--root", &ds],
            &["timed", "2", "--", "true"],
            &["expect-outputs", "--root", &ds],
            &["fault-proxy", "--upstream", "127.0.0.1:1", "--", "true"],
            &["quotes"],
            &["adr-renumber"],
            &["drift", "--root", &ds],
            &["release"],
        ] {
            let _ = invoke_dir(cmd, &dir, &sys);
        }

        let bad_merge_in = dir.join("in_for_err");
        let _ = fs::create_dir_all(&bad_merge_in);
        let _ = fs::write(bad_merge_in.join("a.jsonl"), "{\"gate\":\"lint\"}\n");
        let bad_merge_out = dir.join("out_is_dir");
        let _ = fs::create_dir_all(&bad_merge_out);
        let (bm_default, _, _) = invoke_dir(
            &[
                "bite",
                "--root",
                &ds,
                "--merge-timing",
                &bad_merge_in.to_string_lossy(),
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(bm_default, ExitCode::Ok);
        let (bm_code, _, _) = invoke_dir(
            &[
                "bite",
                "--root",
                &ds,
                "--merge-timing",
                &bad_merge_in.to_string_lossy(),
                "--out",
                &bad_merge_out.to_string_lossy(),
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(bm_code, ExitCode::Error);

        let bad_bites_dir = dir.join("bad_bites");
        let _ = fs::create_dir_all(bad_bites_dir.join("quality"));
        let _ = fs::write(bad_bites_dir.join("quality/bites.toml"), "[[bite]\nbad");
        let (sc_err, _, _) = invoke_dir(
            &[
                "bite",
                "--root",
                &bad_bites_dir.to_string_lossy(),
                "--shard-check",
                "2",
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(sc_err, ExitCode::Error);

        let (mr_w_err, _, _) = invoke_dir(
            &[
                "merge-ready",
                "--root",
                &ds,
                "--report",
                &bad_merge_out.to_string_lossy(),
            ],
            &dir,
            &ok_exec,
        );
        assert_eq!(mr_w_err, ExitCode::Error);

        // Top-level dispatch for new parity commands + audit --root + merge-ready record
        assert_eq!(
            invoke_dir(&["audit", "--root"], &dir, &ok_exec).0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke_dir(&["audit", "--root", &ds, "--json"], &dir, &ok_exec).0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke_dir(&["application-types", "cli"], &dir, &ok_exec).0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke_dir(&["run-time", "line", "--root", &ds], &dir, &ok_exec).0,
            ExitCode::Ok
        );
        assert_eq!(
            invoke_dir(&["publish-check"], &dir, &ok_exec).0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke_dir(&["telemetry-sink"], &dir, &ok_exec).0,
            ExitCode::Usage
        );
        assert_eq!(
            invoke_dir(&["criteria-digest"], &dir, &ok_exec).0,
            ExitCode::Usage
        );
        for bad_rec in [
            &["merge-ready", "record", "--root"][..],
            &["merge-ready", "record", "--base"][..],
            &["merge-ready", "record", "--head"][..],
            &["merge-ready", "record", "--bad"][..],
        ] {
            assert_eq!(invoke_dir(bad_rec, &dir, &ok_exec).0, ExitCode::Usage);
        }
        let rec_repo = temp_workspace("mr-rec");
        let rec_ds = rec_repo.to_string_lossy().into_owned();
        let _ = std::process::Command::new("git")
            .args(["-C", &rec_ds, "init", "-q", "-b", "main"])
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status();
        let _ = fs::write(rec_repo.join("a.txt"), "hi\n");
        let _ = std::process::Command::new("git")
            .args(["-C", &rec_ds, "add", "-A"])
            .status();
        let _ = std::process::Command::new("git")
            .args(["-C", &rec_ds, "commit", "-q", "-m", "init"])
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status();
        let (rec_bad, _, _) = invoke_stdin(
            &[
                "merge-ready",
                "record",
                "--root",
                &rec_ds,
                "--base",
                "main",
                "--head",
                "HEAD",
            ],
            "not-json",
        );
        assert_eq!(rec_bad, ExitCode::Error);
        let (rec_ok, rec_out, _) = invoke_stdin(
            &["merge-ready", "record", "--root", &rec_ds],
            r#"{"slug":"prune-comments","verdict":"approve","unresolved":[],"openQuestions":[]}"#,
        );
        assert_eq!(rec_ok, ExitCode::Ok, "{rec_out}");
        assert!(
            rec_repo
                .join("docs/features/prune-comments/verdict.json")
                .is_file()
        );
        let _ = fs::remove_dir_all(&rec_repo);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_flags_root_repair_and_prune_pins() {
        let parent = temp_workspace("doc-flags");
        let repo = parent.join("repo");
        let versions = parent.join("versions");
        let bin_cache = parent.join("bin");
        let _ = fs::create_dir_all(versions.join(VERSION));
        let _ = fs::create_dir_all(versions.join("0.1.0"));
        let _ = fs::create_dir_all(&bin_cache);
        let _ = fs::create_dir_all(&repo);
        let repo_str = repo.to_string_lossy().into_owned();
        let _ = std::process::Command::new("git")
            .args(["-C", &repo_str, "init", "-q", "-b", "main"])
            .status();
        let _ = fs::write(
            repo.join("ratchet.toml"),
            format!(
                "[project]\nname = \"doc-flags\"\nschema_version = 1\nratchet_version = \"{VERSION}\"\n\n[[guard]]\nname = \"g\"\npaths = [\"ratchet.toml\"]\n\n[[gate]]\nname = \"pass-gate\"\ntier = \"0\"\ncommand = \"echo ok\"\n"
            ),
        );
        let _ = fs::write(repo.join(".git/ratchet-plugin"), "/nonexistent/plugin\n");

        let pass_exec = StubExec {
            code: 0,
            out: String::from("git version 2.40.0"),
        };
        let (bad_root_code, _, bad_root_err) =
            invoke_dir(&["doctor", "--root"], &parent, &pass_exec);
        assert_eq!(bad_root_code, ExitCode::Usage);
        assert!(bad_root_err.contains("--root requires a directory"));

        let (bad_flag_code, _, bad_flag_err) =
            invoke_dir(&["doctor", "--nope"], &parent, &pass_exec);
        assert_eq!(bad_flag_code, ExitCode::Usage);
        assert!(bad_flag_err.contains("unexpected argument '--nope'"));

        let (root_only_code, root_only_out, _) = invoke_dir(
            &["doctor", "--root", &repo_str, "--json"],
            &parent,
            &pass_exec,
        );
        assert_eq!(root_only_code, ExitCode::Ok, "{root_only_out}");
        assert!(root_only_out.contains("\"ok\":true"));

        let mut out = Vec::new();
        let mut err = Vec::new();
        let _ = fs::create_dir_all(repo.join(".ratchet/reports"));
        let _ = fs::write(repo.join(".ratchet/reports/stale.lock"), "");
        let code = super::run_doctor_command_with(
            &[
                "--root",
                &repo_str,
                "--repair-pins",
                "--prune-pins",
                "--repair-locks",
                "--json",
            ],
            &parent,
            &pass_exec,
            super::DoctorOptions {
                versions_dir: Some(versions.clone()),
                bin_cache_dir: Some(bin_cache),
                ..super::DoctorOptions::default()
            },
            &mut out,
            &mut err,
        );
        let doc_json = String::from_utf8_lossy(&out);
        assert_eq!(code, ExitCode::Ok, "{doc_json}");
        assert!(doc_json.contains("\"name\":\"repair-pins\",\"ok\":true"));
        assert!(doc_json.contains("\"name\":\"prune-pins\",\"ok\":true"));
        assert!(doc_json.contains("\"name\":\"stale-locks\",\"ok\":true"));
        assert!(!repo.join(".ratchet/reports/stale.lock").exists());
        assert!(!versions.join("0.1.0").exists());
        assert!(versions.join(VERSION).is_dir());

        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn direct_check_writes_stamped_report_jsonl() {
        let parent = temp_workspace("chk-rep");
        let repo = parent.join("repo");
        let _ = fs::create_dir_all(&repo);
        let repo_str = repo.to_string_lossy().into_owned();
        let _ = fs::write(
            repo.join("ratchet.toml"),
            "[project]\nname = \"chk-rep\"\nschema_version = 1\n\n[[gate]]\nname = \"pass-gate\"\ntier = \"0\"\ncommand = \"echo ok\"\n\n[[gate]]\nname = \"fail-gate\"\ntier = \"0\"\ncommand = \"false\"\n",
        );

        let rep_rel = ".ratchet/timing.jsonl";
        let (ok_c, _, _) = invoke_dir(
            &[
                "check",
                "--root",
                &repo_str,
                "--gate",
                "pass-gate",
                "--report",
                rep_rel,
            ],
            &parent,
            &SystemExecutor,
        );
        assert_eq!(ok_c, ExitCode::Ok);
        let (fail_c, _, _) = invoke_dir(
            &[
                "check",
                "--root",
                &repo_str,
                "--gate",
                "fail-gate",
                "--report",
                rep_rel,
            ],
            &parent,
            &SystemExecutor,
        );
        assert_eq!(fail_c, ExitCode::Error);

        let lines: Vec<String> = fs::read_to_string(repo.join(rep_rel))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"key\":\"pass-gate\""));
        assert!(lines[0].contains("\"status\":\"green\""));
        assert!(lines[0].contains("\"exit\":0"));
        assert!(lines[0].contains("\"at\":\""));
        assert!(lines[1].contains("\"key\":\"fail-gate\""));
        assert!(lines[1].contains("\"status\":\"failed\""));
        assert!(lines[1].contains("\"exit\":1"));
        assert!(lines[1].contains("\"at\":\""));

        let _ = fs::remove_dir_all(&parent);
    }
}
