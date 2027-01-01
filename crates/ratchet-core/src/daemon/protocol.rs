use crate::config::{CONFIG_FILENAME, GateConfig, RatchetConfig};
use crate::json::{JsonValue, parse_json};
use crate::runner::CommandOutput;
use crate::telemetry::emit_gate_run_telemetry;
use crate::verdict_cache::{
    VERDICT_SCHEMA_VERSION, VerdictKeyInput, VerdictRecord, VerdictStore,
    check_shadow_contradiction, compute_verdict_key, now_epoch_secs,
};
use crate::workspace::{
    FileFingerprintCache, WorkspaceGraph, git_state_fingerprint, is_git_state_gate,
    list_workspace_files, list_workspace_files_with_meta,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::scheduler::{
    ScheduledSlot, resolve_gate_dependencies, run_phased_dag, run_phased_dag_with_deps,
    schedule_slot,
};
use super::watch::{DebounceState, spawn_watch_coordinator};
use super::{
    CacheDiskLock, CachedGateEntry, CachedGateSummary, DaemonCacheDisk, DaemonCheckReport,
    DaemonCheckRequest, DaemonConfig, DaemonError, DaemonGateResult, DaemonStatus,
    cache_path_for_repo, daemon_command_cache_key, default_socket_path,
    execute_planned_gate_streaming, pid_path_for_socket, plan_dirty_command,
};

pub(super) struct DaemonState {
    repo_root: PathBuf,
    socket_path: PathBuf,
    pub(super) cache_path: PathBuf,
    started_at: Instant,
    graph: WorkspaceGraph,
    file_cache: FileFingerprintCache,
    pub(super) disk_cache: DaemonCacheDisk,
    verdict_store: VerdictStore,
    verdict_keys: BTreeMap<String, String>,
    last_cache_sig: Option<FileSig>,
}

impl DaemonState {
    pub(super) fn new(repo_root: PathBuf, socket_path: PathBuf) -> Self {
        let cache_path = cache_path_for_repo(&repo_root);
        let last_cache_sig = file_mtime_size(&cache_path);
        let disk_cache = DaemonCacheDisk::load(&cache_path);
        let graph = WorkspaceGraph::discover(&repo_root);
        Self {
            repo_root,
            socket_path,
            cache_path,
            started_at: Instant::now(),
            graph,
            file_cache: FileFingerprintCache::new(),
            disk_cache,
            verdict_store: VerdictStore::default_store(),
            verdict_keys: BTreeMap::new(),
            last_cache_sig,
        }
    }

    fn sync_disk_cache(&mut self) {
        let curr_sig = file_mtime_size(&self.cache_path);
        if curr_sig.is_some() && curr_sig != self.last_cache_sig {
            let on_disk = DaemonCacheDisk::load(&self.cache_path);
            self.disk_cache.merge_from(on_disk);
            self.last_cache_sig = curr_sig;
        }
    }

    fn persist_disk_cache_inner(&mut self, merge_on_disk: bool) {
        let _lock = CacheDiskLock::acquire(&self.cache_path);
        if merge_on_disk {
            let on_disk = DaemonCacheDisk::load(&self.cache_path);
            self.disk_cache.merge_from(on_disk);
        }
        self.disk_cache.save(&self.cache_path);
        self.last_cache_sig = file_mtime_size(&self.cache_path);
    }

    pub(super) fn persist_disk_cache(&mut self) {
        self.persist_disk_cache_inner(true);
    }

    fn refresh_workspace(&mut self) -> (Vec<String>, String, BTreeMap<String, String>) {
        let files = list_workspace_files(&self.repo_root);
        let live: BTreeSet<String> = files.iter().cloned().collect();
        self.file_cache.prune(&live);
        self.graph = WorkspaceGraph::discover_from_files(&self.repo_root, &files);
        let repo_fp =
            WorkspaceGraph::repo_fingerprint(&self.repo_root, &files, &mut self.file_cache);
        let pkg_fps =
            self.graph
                .package_fingerprints(&self.repo_root, &files, &mut self.file_cache);
        (files, repo_fp, pkg_fps)
    }

    fn status(&self) -> DaemonStatus {
        let uptime_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let gates = self
            .disk_cache
            .entries
            .values()
            .map(|e| CachedGateSummary {
                name: e.gate_name.clone(),
                tier: e.tier.clone(),
                passed: e.passed,
                duration_ms: e.duration_ms,
            })
            .collect();
        let prewarm_failures = self
            .disk_cache
            .entries
            .values()
            .filter(|e| !e.passed)
            .count();
        DaemonStatus {
            running: true,
            pid: std::process::id(),
            uptime_ms,
            repo: self.repo_root.display().to_string(),
            socket: self.socket_path.display().to_string(),
            cache_entries: u64::try_from(self.disk_cache.entries.len()).unwrap_or(u64::MAX),
            cache_hits: self.disk_cache.cache_hits,
            cache_misses: self.disk_cache.cache_misses,
            hit_rate: self.disk_cache.hit_rate(),
            packages: u64::try_from(self.graph.packages.len()).unwrap_or(u64::MAX),
            prewarmed: self.disk_cache.prewarmed,
            prewarm_failures,
            gates,
        }
    }
}

struct DaemonFilesGuard {
    socket_path: PathBuf,
    pid_path: PathBuf,
}

impl Drop for DaemonFilesGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket_path);
        let _ = fs::remove_file(&self.pid_path);
    }
}

pub struct DaemonHandle {
    socket_path: PathBuf,
    pid_path: PathBuf,
    running: Arc<AtomicBool>,
    server_thread: Option<JoinHandle<()>>,
}

fn wake_listener(socket_path: &Path) {
    let _ = UnixStream::connect(socket_path);
}

impl DaemonHandle {
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[must_use]
    pub fn pid_path(&self) -> &Path {
        &self.pid_path
    }

    fn stop_inner(&mut self) {
        if let Some(handle) = self.server_thread.take() {
            self.running.store(false, Ordering::SeqCst);
            wake_listener(&self.socket_path);
            let _ = handle.join();
        }
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn lock_state(state: &Mutex<DaemonState>) -> std::sync::MutexGuard<'_, DaemonState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn tier_rank(tier: &str) -> u8 {
    match tier {
        "0" => 0,
        "1" => 1,
        "2" => 2,
        _ => 3,
    }
}

pub fn execute_program_streaming(
    program: &str,
    args: &[&str],
    cwd: &Path,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    execute_program_streaming_cancelable(program, args, cwd, None, on_chunk).0
}

pub(super) fn execute_program_streaming_cancelable(
    program: &str,
    args: &[&str],
    cwd: &Path,
    cancel_gen: Option<(&AtomicU64, u64)>,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> (CommandOutput, bool) {
    let start = Instant::now();
    let spawn = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = spawn else {
        return (
            CommandOutput {
                exit_code: 127,
                stdout: String::new(),
                stderr: format!("failed to spawn {program}"),
                duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            },
            false,
        );
    };
    let (tx, rx) = mpsc::channel::<(&'static str, String)>();
    let out_handle = child.stdout.take().map(|pipe| {
        let tx_out = tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = tx_out.send(("stdout", line));
            }
        })
    });
    let err_handle = child.stderr.take().map(|pipe| {
        let tx_err = tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = tx_err.send(("stderr", line));
            }
        })
    });
    drop(tx);
    let mut stdout_buf = String::new();
    let mut stderr_buf = String::new();
    let mut cancelled = false;
    loop {
        if let Some((gen_counter, expected_gen)) = cancel_gen
            && gen_counter.load(Ordering::SeqCst) != expected_gen
        {
            cancelled = true;
            let _ = child.kill();
            break;
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok((stream_name, line)) => {
                on_chunk(stream_name, &line);
                if stream_name == "stdout" {
                    stdout_buf.push_str(&line);
                    stdout_buf.push('\n');
                } else {
                    stderr_buf.push_str(&line);
                    stderr_buf.push('\n');
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if !cancelled {
        let _ = out_handle.map(JoinHandle::join);
        let _ = err_handle.map(JoinHandle::join);
    }
    let exit_code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    (
        CommandOutput {
            exit_code,
            stdout: stdout_buf,
            stderr: stderr_buf,
            duration_ms,
        },
        cancelled,
    )
}

pub(super) fn resolve_daemon_worker_count(
    ratchet_jobs: Option<&str>,
    cargo_jobs: Option<&str>,
) -> usize {
    for candidate in [ratchet_jobs, cargo_jobs].into_iter().flatten() {
        if let Ok(n) = candidate.trim().parse::<usize>()
            && n >= 1
        {
            return n;
        }
    }
    std::thread::available_parallelism()
        .map_or(2, |n| n.get().min(4))
        .max(1)
}

fn daemon_worker_count() -> usize {
    resolve_daemon_worker_count(
        std::env::var("RATCHET_JOBS").ok().as_deref(),
        std::env::var("CARGO_BUILD_JOBS").ok().as_deref(),
    )
}

fn write_json_line(stream: &mut UnixStream, line: &str) {
    let _ = writeln!(stream, "{line}");
    let _ = stream.flush();
}

fn error_json(msg: &str) -> String {
    JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(false)),
        (String::from("error"), JsonValue::Str(msg.to_owned())),
    ])
    .to_json()
}

fn extract_string_array(val: Option<&JsonValue>) -> Vec<String> {
    val.and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[allow(clippy::cast_precision_loss)]
fn compute_ceiling_warning(
    cfg: &RatchetConfig,
    gate: &GateConfig,
    duration_ms: u64,
) -> (bool, Option<String>) {
    let limit_secs = cfg
        .ceilings
        .per_gate
        .get(&gate.name)
        .copied()
        .or_else(|| gate.timeout_seconds.map(|s| s as f64));
    let over = limit_secs.is_some_and(|secs| (duration_ms as f64) > secs * 1000.0);
    let warn = if over && let Some(secs) = limit_secs {
        Some(format!(
            "gate '{}' took {}ms exceeding ceiling {}s",
            gate.name, duration_ms, secs
        ))
    } else {
        None
    };
    (over, warn)
}

fn daemon_verdict_key(gate: &GateConfig, input_fp: &str, cmd_hash: &str) -> String {
    compute_verdict_key(&VerdictKeyInput {
        gate_id: &gate.name,
        command: std::slice::from_ref(&gate.command),
        tool_digests: &[],
        env_vars: &[],
        input_cone: &[
            (String::from("workspace"), input_fp.to_owned()),
            (String::from("command"), cmd_hash.to_owned()),
        ],
    })
}

struct PlannedDaemonSlot {
    idx: usize,
    gate: GateConfig,
    input_fp: String,
    cmd_hash: String,
    verdict_key: String,
    cached: Option<VerdictRecord>,
}

fn persist_daemon_gate_outcome(
    state_arc: &Arc<Mutex<DaemonState>>,
    item: &PlannedDaemonSlot,
    out: &CommandOutput,
    passed: bool,
) {
    let mut s = lock_state(state_arc);
    s.verdict_keys
        .insert(item.gate.name.clone(), item.verdict_key.clone());
    if passed {
        let vrec = VerdictRecord {
            schema_version: VERDICT_SCHEMA_VERSION,
            key: item.verdict_key.clone(),
            gate_id: item.gate.name.clone(),
            command: item.gate.command.clone(),
            passed: true,
            exit_code: 0,
            duration_ms: out.duration_ms,
            stdout: out.stdout.clone(),
            stderr: out.stderr.clone(),
            recorded_at_secs: now_epoch_secs(),
        };
        let _ = s.verdict_store.record_pass(&vrec);
        let entry = CachedGateEntry {
            gate_name: item.gate.name.clone(),
            tier: item.gate.tier.clone(),
            command: item.gate.command.clone(),
            command_hash: item.cmd_hash.clone(),
            input_fingerprint: item.input_fp.clone(),
            passed: true,
            exit_code: 0,
            duration_ms: out.duration_ms,
            stdout: out.stdout.clone(),
            stderr: out.stderr.clone(),
        };
        s.disk_cache.record_entry(entry);
    } else {
        let _ = s.verdict_store.revoke(&item.verdict_key);
        s.disk_cache.remove_gate(&item.gate.name);
    }
    s.persist_disk_cache();
}

type DaemonSlotOutcome = (DaemonGateResult, Option<String>, Option<String>);

#[allow(clippy::too_many_arguments)]
fn run_single_daemon_slot(
    item: &PlannedDaemonSlot,
    repo_root: &Path,
    cfg: &RatchetConfig,
    changed: &[String],
    verdict_shadow: bool,
    stream_events: bool,
    stream_lock: &Mutex<&mut UnixStream>,
    state_arc: &Arc<Mutex<DaemonState>>,
) -> DaemonSlotOutcome {
    if let Some(ref cached) = item.cached {
        if verdict_shadow {
            return run_shadow_daemon_hit(item, cached, repo_root, cfg, changed, state_arc);
        }
        let (over_ceiling, warn) = compute_ceiling_warning(cfg, &item.gate, cached.duration_ms);
        let res = DaemonGateResult {
            name: item.gate.name.clone(),
            tier: item.gate.tier.clone(),
            command: item.gate.command.clone(),
            passed: cached.passed,
            exit_code: cached.exit_code,
            duration_ms: 0,
            over_ceiling,
            cache_hit: true,
            narrowed: false,
            blocked_by: None,
            stdout: cached.stdout.clone(),
            stderr: cached.stderr.clone(),
        };
        return (res, warn, None);
    }
    let gate_name = item.gate.name.clone();
    let plan = plan_dirty_command(&item.gate.command, repo_root, changed);
    let narrowed = plan.is_narrowed();
    let out =
        execute_planned_gate_streaming(plan, &item.gate.command, repo_root, &mut |kind, line| {
            if stream_events && let Ok(mut guard) = stream_lock.lock() {
                let chunk = JsonValue::Object(vec![
                    (String::from("event"), JsonValue::Str(String::from("chunk"))),
                    (String::from("gate"), JsonValue::Str(gate_name.clone())),
                    (String::from("stream"), JsonValue::Str(kind.to_owned())),
                    (String::from("line"), JsonValue::Str(line.to_owned())),
                ])
                .to_json();
                write_json_line(*guard, &chunk);
            }
        });
    let passed = out.exit_code == 0;
    let (over_ceiling, warn) = compute_ceiling_warning(cfg, &item.gate, out.duration_ms);
    if !narrowed {
        persist_daemon_gate_outcome(state_arc, item, &out, passed);
    }
    let res = DaemonGateResult {
        name: item.gate.name.clone(),
        tier: item.gate.tier.clone(),
        command: item.gate.command.clone(),
        passed,
        exit_code: out.exit_code,
        duration_ms: out.duration_ms,
        over_ceiling,
        cache_hit: false,
        narrowed,
        blocked_by: None,
        stdout: out.stdout,
        stderr: out.stderr,
    };
    (res, warn, None)
}

fn run_shadow_daemon_hit(
    slot: &PlannedDaemonSlot,
    cached: &VerdictRecord,
    repo_root: &Path,
    cfg: &RatchetConfig,
    changed: &[String],
    state_arc: &Arc<Mutex<DaemonState>>,
) -> (DaemonGateResult, Option<String>, Option<String>) {
    let plan = plan_dirty_command(&slot.gate.command, repo_root, changed);
    let narrowed = plan.is_narrowed();
    let out = execute_planned_gate_streaming(plan, &slot.gate.command, repo_root, &mut noop_stream);
    let outcome = {
        let mut s = lock_state(state_arc);
        let check = check_shadow_contradiction(&s.verdict_store, cached, out.exit_code);
        if check.contradiction {
            s.disk_cache.remove_gate(&slot.gate.name);
            s.persist_disk_cache();
        }
        check
    };
    let (over_ceiling, warn) = compute_ceiling_warning(cfg, &slot.gate, out.duration_ms);
    let res = DaemonGateResult {
        name: slot.gate.name.clone(),
        tier: slot.gate.tier.clone(),
        command: slot.gate.command.clone(),
        passed: !outcome.contradiction && out.exit_code == 0,
        exit_code: out.exit_code,
        duration_ms: out.duration_ms,
        over_ceiling,
        cache_hit: !outcome.contradiction,
        narrowed,
        blocked_by: None,
        stdout: out.stdout,
        stderr: out.stderr,
    };
    (res, warn, outcome.report)
}

fn blocked_daemon_outcome(slot: &PlannedDaemonSlot, upstream: String) -> DaemonSlotOutcome {
    let res = DaemonGateResult {
        name: slot.gate.name.clone(),
        tier: slot.gate.tier.clone(),
        command: slot.gate.command.clone(),
        passed: false,
        exit_code: 0,
        duration_ms: 0,
        over_ceiling: false,
        cache_hit: false,
        narrowed: false,
        blocked_by: Some(upstream),
        stdout: String::new(),
        stderr: String::new(),
    };
    (res, None, None)
}

fn collect_blocked_daemon_results(
    slots: &[PlannedDaemonSlot],
    outcomes: Vec<(usize, Option<bool>, Option<String>)>,
    ordered_results: &mut BTreeMap<usize, DaemonSlotOutcome>,
) {
    ordered_results.extend(outcomes.into_iter().filter_map(|(idx, _, reason)| {
        reason.map(|upstream| (idx, blocked_daemon_outcome(&slots[idx], upstream)))
    }));
}

#[allow(clippy::cast_precision_loss)]
fn apply_daemon_tier_ceilings_and_shadow(
    cfg: &RatchetConfig,
    tier_totals: &BTreeMap<String, u64>,
    results: &[DaemonGateResult],
    ceiling_warnings: &mut Vec<String>,
    all_passed: bool,
) -> bool {
    for (tier, ceiling) in [
        ("0", cfg.ceilings.tier0_seconds),
        ("1", cfg.ceilings.tier1_seconds),
        ("2", cfg.ceilings.tier2_seconds),
    ] {
        if let (Some(ms), Some(secs)) = (tier_totals.get(tier), ceiling)
            && (*ms as f64) > secs * 1000.0
        {
            ceiling_warnings.push(format!("tier {tier} took {ms}ms exceeding ceiling {secs}s"));
        }
    }
    let shadow_mode = cfg.opt_ins.get(crate::shadow::SHADOW_MODE_OPT_IN) == Some(&true);
    if shadow_mode && !all_passed {
        let failed_count = results
            .iter()
            .filter(|r| !r.passed && r.blocked_by.is_none())
            .count();
        ceiling_warnings.push(format!(
            "shadow_mode: {failed_count} failing gate(s) downgraded to warnings"
        ));
        true
    } else {
        all_passed
    }
}

#[allow(clippy::cast_precision_loss)]
fn handle_check_cmd(req: &JsonValue, state_arc: &Arc<Mutex<DaemonState>>, stream: &mut UnixStream) {
    let tiers_raw = extract_string_array(req.get("tiers"));
    let tiers = if tiers_raw.is_empty() {
        vec![String::from("0"), String::from("1")]
    } else {
        tiers_raw
    };
    let gate_filter = req
        .get("gate")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let selected_names = extract_string_array(req.get("gates"));
    let changed = extract_string_array(req.get("changed"));
    let first_list = extract_string_array(req.get("first"));
    let serial_list = extract_string_array(req.get("serial"));
    let fail_fast = req
        .get("fail_fast")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let stream_events = req
        .get("stream")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);
    let verdict_shadow = req
        .get("verdict_shadow")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);

    let (repo_root, cfg, slots): (PathBuf, RatchetConfig, Vec<PlannedDaemonSlot>) = {
        let mut state = lock_state(state_arc);
        state.sync_disk_cache();
        let repo_root = state.repo_root.clone();
        let cfg = match RatchetConfig::load(&repo_root.join(CONFIG_FILENAME)) {
            Ok(c) => c,
            Err(err) => {
                write_json_line(stream, &error_json(&err.to_string()));
                return;
            }
        };
        let (files, repo_fp, pkg_fps) = state.refresh_workspace();
        let mut selected: Vec<GateConfig> = cfg
            .gates
            .iter()
            .filter(|g| {
                if gate_filter.is_some() || !selected_names.is_empty() {
                    gate_filter.as_deref() == Some(g.name.as_str())
                        || selected_names.iter().any(|wanted| wanted == &g.name)
                } else {
                    tiers.iter().any(|t| t == &g.tier)
                }
            })
            .cloned()
            .collect();
        selected.sort_by_key(|g| tier_rank(&g.tier));
        let mut plan = Vec::with_capacity(selected.len());
        let graph = state.graph.clone();
        for (idx, gate) in selected.into_iter().enumerate() {
            let input_fp = graph.gate_fingerprint(
                &repo_root,
                &files,
                &gate,
                &pkg_fps,
                &repo_fp,
                &mut state.file_cache,
            );
            let cmd_hash =
                daemon_command_cache_key(&repo_root, &gate.command, &mut state.file_cache);
            let verdict_key = daemon_verdict_key(&gate, &input_fp, &cmd_hash);
            let cached = state.verdict_store.get(&verdict_key);
            state
                .verdict_keys
                .insert(gate.name.clone(), verdict_key.clone());
            plan.push(PlannedDaemonSlot {
                idx,
                gate,
                input_fp,
                cmd_hash,
                verdict_key,
                cached,
            });
        }
        (repo_root, cfg, plan)
    };

    let check_start = Instant::now();
    let first_set: BTreeSet<&str> = first_list.iter().map(String::as_str).collect();
    let serial_set: BTreeSet<&str> = serial_list.iter().map(String::as_str).collect();
    let schedule: Vec<ScheduledSlot> = slots
        .iter()
        .map(|slot| {
            schedule_slot(
                slot.idx,
                &slot.gate,
                first_set.contains(slot.gate.name.as_str()),
                serial_set.contains(slot.gate.name.as_str()),
            )
        })
        .collect();
    let mut ordered_results = BTreeMap::new();
    if !verdict_shadow && slots.iter().all(|s| s.cached.is_some()) {
        for (item, cached) in slots
            .iter()
            .filter_map(|s| s.cached.as_ref().map(|c| (s, c)))
        {
            let (over_ceiling, warn) =
                compute_ceiling_warning(&cfg, &item.gate, cached.duration_ms);
            let res = DaemonGateResult {
                name: item.gate.name.clone(),
                tier: item.gate.tier.clone(),
                command: item.gate.command.clone(),
                passed: cached.passed,
                exit_code: cached.exit_code,
                duration_ms: 0,
                over_ceiling,
                cache_hit: true,
                narrowed: false,
                blocked_by: None,
                stdout: cached.stdout.clone(),
                stderr: cached.stderr.clone(),
            };
            ordered_results.insert(item.idx, (res, warn, None));
        }
    } else {
        let workers = daemon_worker_count();
        let gate_refs: Vec<&GateConfig> = slots.iter().map(|s| &s.gate).collect();
        let deps = resolve_gate_dependencies(&gate_refs);
        let gate_names: Vec<String> = slots.iter().map(|s| s.gate.name.clone()).collect();
        let stream_lock = Mutex::new(&mut *stream);
        let out_map: Mutex<BTreeMap<usize, DaemonSlotOutcome>> = Mutex::new(BTreeMap::new());
        let outcomes =
            run_phased_dag_with_deps(&schedule, &deps, &gate_names, workers, fail_fast, &|idx| {
                let item = &slots[idx];
                let (res, warn, contradiction) = run_single_daemon_slot(
                    item,
                    &repo_root,
                    &cfg,
                    &changed,
                    verdict_shadow,
                    stream_events,
                    &stream_lock,
                    state_arc,
                );
                let passed = res.passed && contradiction.is_none();
                let mut guard = out_map
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.insert(idx, (res, warn, contradiction));
                passed
            });
        ordered_results = out_map
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        collect_blocked_daemon_results(&slots, outcomes, &mut ordered_results);
        let _ = stream_lock;
    }
    let mut contradictions = Vec::new();
    let mut results = Vec::with_capacity(ordered_results.len());
    let mut ceiling_warnings = Vec::new();
    let mut tier_totals: BTreeMap<String, u64> = BTreeMap::new();
    let mut hits = 0u64;
    let mut misses_count = 0u64;
    let mut all_passed = true;

    for (_idx, (gate_res, warn, contradiction)) in ordered_results {
        if let Some(msg) = contradiction {
            contradictions.push(msg);
        }
        if gate_res.cache_hit {
            hits = hits.saturating_add(1);
        } else if gate_res.blocked_by.is_none() {
            misses_count = misses_count.saturating_add(1);
        }
        if let Some(w) = warn {
            ceiling_warnings.push(w);
        }
        if !gate_res.passed {
            all_passed = false;
        }
        *tier_totals.entry(gate_res.tier.clone()).or_insert(0) += gate_res.duration_ms;
        if stream_events {
            let done_line = JsonValue::Object(vec![
                (
                    String::from("event"),
                    JsonValue::Str(String::from("gate_done")),
                ),
                (String::from("name"), JsonValue::Str(gate_res.name.clone())),
                (String::from("tier"), JsonValue::Str(gate_res.tier.clone())),
                (String::from("passed"), JsonValue::Bool(gate_res.passed)),
                (
                    String::from("cache_hit"),
                    JsonValue::Bool(gate_res.cache_hit),
                ),
                (
                    String::from("duration_ms"),
                    JsonValue::U64(gate_res.duration_ms),
                ),
            ])
            .to_json();
            write_json_line(stream, &done_line);
        }
        let stop_early = !gate_res.passed && fail_fast && gate_res.blocked_by.is_none();
        results.push(gate_res);
        if stop_early {
            break;
        }
    }

    let report_passed = apply_daemon_tier_ceilings_and_shadow(
        &cfg,
        &tier_totals,
        &results,
        &mut ceiling_warnings,
        all_passed,
    );

    let report = DaemonCheckReport {
        passed: report_passed && contradictions.is_empty(),
        total_ms: u64::try_from(check_start.elapsed().as_millis()).unwrap_or(u64::MAX),
        cache_hits: hits,
        cache_misses: misses_count,
        results,
        ceiling_warnings,
        contradictions,
    };
    write_json_line(stream, &report.to_json());
    for gate_res in &report.results {
        if gate_res.blocked_by.is_some() {
            continue;
        }
        emit_gate_run_telemetry(
            &repo_root,
            &cfg.project.name,
            &gate_res.name,
            &gate_res.tier,
            gate_res.passed,
            gate_res.duration_ms,
            gate_res.cache_hit,
        );
    }
    let mut s = lock_state(state_arc);
    s.disk_cache.cache_hits = s.disk_cache.cache_hits.saturating_add(hits);
    s.disk_cache.cache_misses = s.disk_cache.cache_misses.saturating_add(misses_count);
    s.persist_disk_cache();
}

fn handle_invalidate_cmd(
    req: &JsonValue,
    state_arc: &Arc<Mutex<DaemonState>>,
    stream: &mut UnixStream,
) {
    let all = req.get("all").and_then(JsonValue::as_bool).unwrap_or(false);
    let paths = extract_string_array(req.get("paths"));
    let mut state = lock_state(state_arc);
    state.sync_disk_cache();
    let mut removed = Vec::new();
    if all || paths.is_empty() {
        removed = state.disk_cache.clear_all();
        let keys: Vec<String> = state.verdict_keys.values().cloned().collect();
        state.verdict_keys.clear();
        for key in keys {
            let _ = state.verdict_store.revoke(&key);
        }
    } else {
        let _ = state.refresh_workspace();
        let affected = RatchetConfig::load(&state.repo_root.join(CONFIG_FILENAME))
            .map(|cfg| state.graph.affected_gates(&cfg, &paths))
            .unwrap_or_default();
        for gate_name in affected {
            let revoked_verdict = state
                .verdict_keys
                .remove(&gate_name)
                .is_some_and(|key| state.verdict_store.revoke(&key));
            if state.disk_cache.remove_gate(&gate_name) || revoked_verdict {
                removed.push(gate_name);
            }
        }
    }
    state.persist_disk_cache_inner(false);
    let remaining = u64::try_from(state.disk_cache.entries.len()).unwrap_or(u64::MAX);
    let resp = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (
            String::from("event"),
            JsonValue::Str(String::from("invalidated")),
        ),
        (
            String::from("gates"),
            JsonValue::Array(removed.into_iter().map(JsonValue::Str).collect()),
        ),
        (String::from("remaining"), JsonValue::U64(remaining)),
    ])
    .to_json();
    write_json_line(stream, &resp);
}

fn handle_workspace_cmd(
    req: &JsonValue,
    state_arc: &Arc<Mutex<DaemonState>>,
    stream: &mut UnixStream,
) {
    let changed = extract_string_array(req.get("changed"));
    let mut state = lock_state(state_arc);
    let (_files, repo_fp, _pkg_fps) = state.refresh_workspace();
    let affected_packages = state.graph.affected_packages(&changed);
    let affected_gates = RatchetConfig::load(&state.repo_root.join(CONFIG_FILENAME))
        .map(|cfg| state.graph.affected_gates(&cfg, &changed))
        .unwrap_or_default();
    let resp = JsonValue::Object(vec![
        (String::from("ok"), JsonValue::Bool(true)),
        (
            String::from("event"),
            JsonValue::Str(String::from("workspace")),
        ),
        (String::from("repo_fingerprint"), JsonValue::Str(repo_fp)),
        (String::from("graph"), state.graph.to_json_value()),
        (
            String::from("affected_packages"),
            JsonValue::Array(affected_packages.into_iter().map(JsonValue::Str).collect()),
        ),
        (
            String::from("affected_gates"),
            JsonValue::Array(affected_gates.into_iter().map(JsonValue::Str).collect()),
        ),
    ])
    .to_json();
    write_json_line(stream, &resp);
}

fn handle_client(
    mut stream: UnixStream,
    state_arc: &Arc<Mutex<DaemonState>>,
    started_at: &Instant,
    debounce: &DebounceState,
    running: &Arc<AtomicBool>,
    socket_path: &Path,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut line = String::new();
    let bytes = stream
        .try_clone()
        .ok()
        .and_then(|s| BufReader::new(s).read_line(&mut line).ok())
        .unwrap_or(0);
    if bytes == 0 {
        return;
    }
    let Ok(req) = parse_json(line.trim()) else {
        write_json_line(&mut stream, &error_json("invalid JSON request"));
        return;
    };
    let Some(cmd) = req.get("cmd").and_then(JsonValue::as_str) else {
        write_json_line(&mut stream, &error_json("missing 'cmd' field"));
        return;
    };
    match cmd {
        "ping" => {
            let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            let resp = JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(true)),
                (String::from("event"), JsonValue::Str(String::from("pong"))),
                (
                    String::from("pid"),
                    JsonValue::U64(u64::from(std::process::id())),
                ),
                (String::from("uptime_ms"), JsonValue::U64(uptime_ms)),
            ])
            .to_json();
            write_json_line(&mut stream, &resp);
        }
        "notify" => {
            let paths = extract_string_array(req.get("paths"));
            let generation = debounce.record_edits(&paths);
            let resp = JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(true)),
                (
                    String::from("event"),
                    JsonValue::Str(String::from("notified")),
                ),
                (String::from("generation"), JsonValue::U64(generation)),
            ])
            .to_json();
            write_json_line(&mut stream, &resp);
        }
        "status" => {
            let status_json = lock_state(state_arc).status().to_json();
            write_json_line(&mut stream, &status_json);
        }
        "workspace" => handle_workspace_cmd(&req, state_arc, &mut stream),
        "invalidate" => handle_invalidate_cmd(&req, state_arc, &mut stream),
        "check" => handle_check_cmd(&req, state_arc, &mut stream),
        "shutdown" => {
            running.store(false, Ordering::SeqCst);
            debounce.cancel_and_wake();
            let resp = JsonValue::Object(vec![
                (String::from("ok"), JsonValue::Bool(true)),
                (
                    String::from("event"),
                    JsonValue::Str(String::from("shutdown")),
                ),
            ])
            .to_json();
            write_json_line(&mut stream, &resp);
            wake_listener(socket_path);
        }
        other => {
            write_json_line(
                &mut stream,
                &error_json(&format!("unknown command '{other}'")),
            );
        }
    }
}

type FileSig = (u128, u64);
type TreeSnapshot = (BTreeMap<String, FileSig>, Option<String>);

fn file_mtime_size(path: &Path) -> Option<FileSig> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((mtime_ns, meta.len()))
}

pub(super) fn snapshot_tree(root: &Path) -> TreeSnapshot {
    let map = list_workspace_files_with_meta(root);
    let git_sig = git_state_fingerprint(root);
    (map, git_sig)
}

pub(super) fn diff_snapshots(
    prev: &BTreeMap<String, (u128, u64)>,
    curr: &BTreeMap<String, (u128, u64)>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (k, v) in curr {
        if prev.get(k) != Some(v) {
            changed.push(k.clone());
        }
    }
    for k in prev.keys() {
        if !curr.contains_key(k) {
            changed.push(k.clone());
        }
    }
    changed.sort();
    changed
}

#[cfg(test)]
pub(super) fn prewarm_affected_gates(
    state_arc: &Arc<Mutex<DaemonState>>,
    changed_paths: &[String],
) {
    let generation = AtomicU64::new(0);
    prewarm_affected_gates_for_gen(state_arc, changed_paths, &generation, 0);
}

pub(super) fn prewarm_affected_gates_for_gen(
    state_arc: &Arc<Mutex<DaemonState>>,
    changed_paths: &[String],
    gen_counter: &AtomicU64,
    expected_gen: u64,
) {
    if gen_counter.load(Ordering::SeqCst) != expected_gen {
        return;
    }
    let (project_name, plan): (String, Vec<(PathBuf, GateConfig, String, String)>) = {
        let mut state = lock_state(state_arc);
        state.sync_disk_cache();
        let repo_root = state.repo_root.clone();
        let Ok(cfg) = RatchetConfig::load(&repo_root.join(CONFIG_FILENAME)) else {
            return;
        };
        let (files, repo_fp, pkg_fps) = state.refresh_workspace();
        let affected: BTreeSet<String> = state
            .graph
            .affected_gates(&cfg, changed_paths)
            .into_iter()
            .collect();
        let graph = state.graph.clone();
        let mut to_run = Vec::new();
        for gate in &cfg.gates {
            let is_scoped_t1 = gate.tier == "1"
                && !changed_paths.is_empty()
                && !gate.paths.is_empty()
                && affected.contains(&gate.name);
            if gate.tier != "0" && !is_scoped_t1 {
                if affected.contains(&gate.name)
                    || (changed_paths.is_empty() && is_git_state_gate(gate))
                {
                    state.disk_cache.remove_gate(&gate.name);
                }
                continue;
            }
            let input_fp = graph.gate_fingerprint(
                &repo_root,
                &files,
                gate,
                &pkg_fps,
                &repo_fp,
                &mut state.file_cache,
            );
            let cmd_hash =
                daemon_command_cache_key(&repo_root, &gate.command, &mut state.file_cache);
            let already_valid = state
                .disk_cache
                .lookup(&gate.name, &input_fp, &cmd_hash)
                .is_some();
            if !already_valid {
                to_run.push((repo_root.clone(), gate.clone(), input_fp, cmd_hash));
            }
        }
        (cfg.project.name, to_run)
    };

    if plan.is_empty() {
        return;
    }
    let schedule: Vec<ScheduledSlot> = plan
        .iter()
        .enumerate()
        .map(|(idx, (_, gate, _, _))| schedule_slot(idx, gate, false, false))
        .collect();
    let workers = daemon_worker_count();
    let _ = run_phased_dag(&schedule, workers, false, &|idx| {
        let (repo_root, gate, input_fp, cmd_hash) = &plan[idx];
        let (out, cancelled) = execute_program_streaming_cancelable(
            "bash",
            &["-euo", "pipefail", "-c", &gate.command],
            repo_root,
            Some((gen_counter, expected_gen)),
            &mut noop_stream,
        );
        if cancelled || gen_counter.load(Ordering::SeqCst) != expected_gen {
            return false;
        }
        let passed = out.exit_code == 0;
        emit_gate_run_telemetry(
            repo_root,
            &project_name,
            &gate.name,
            &gate.tier,
            passed,
            out.duration_ms,
            false,
        );
        let vkey = daemon_verdict_key(gate, input_fp, cmd_hash);
        let entry = CachedGateEntry {
            gate_name: gate.name.clone(),
            tier: gate.tier.clone(),
            command: gate.command.clone(),
            command_hash: cmd_hash.clone(),
            input_fingerprint: input_fp.clone(),
            passed,
            exit_code: out.exit_code,
            duration_ms: out.duration_ms,
            stdout: out.stdout.clone(),
            stderr: out.stderr.clone(),
        };
        let mut s = lock_state(state_arc);
        s.verdict_keys.insert(gate.name.clone(), vkey.clone());
        if passed {
            let vrec = VerdictRecord {
                schema_version: VERDICT_SCHEMA_VERSION,
                key: vkey,
                gate_id: gate.name.clone(),
                command: gate.command.clone(),
                passed: true,
                exit_code: 0,
                duration_ms: out.duration_ms,
                stdout: out.stdout,
                stderr: out.stderr,
                recorded_at_secs: now_epoch_secs(),
            };
            let _ = s.verdict_store.record_pass(&vrec);
        } else {
            let _ = s.verdict_store.revoke(&vkey);
        }
        s.disk_cache.record_entry(entry);
        s.disk_cache.prewarmed = s.disk_cache.prewarmed.saturating_add(1);
        s.persist_disk_cache();
        passed
    });
}

fn bind_listener(socket_path: &Path, pid_path: &Path) -> Result<UnixListener, DaemonError> {
    if socket_path.exists() {
        if ping(socket_path).is_ok() {
            return Err(DaemonError::AlreadyRunning(socket_path.to_path_buf()));
        }
        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_file(pid_path);
    }
    let _ = socket_path.parent().map(fs::create_dir_all);
    let listener = UnixListener::bind(socket_path)?;
    fs::write(pid_path, format!("{}\n", std::process::id()))?;
    Ok(listener)
}

fn run_accept_loop(
    listener: &UnixListener,
    config: &DaemonConfig,
    state_arc: &Arc<Mutex<DaemonState>>,
    running: &Arc<AtomicBool>,
) {
    let started_at = Arc::new(lock_state(state_arc).started_at);
    let debounce = DebounceState::new();
    let watchers = spawn_watch_coordinator(
        config.repo_root.clone(),
        config.poll_ms,
        config.debounce_ms,
        config.watch,
        Arc::clone(state_arc),
        Arc::clone(&debounce),
        Arc::clone(running),
    );
    let mut client_handles: Vec<JoinHandle<()>> = Vec::new();
    for stream in listener.incoming().flatten() {
        client_handles.retain(|h| !h.is_finished());
        if !running.load(Ordering::SeqCst) {
            break;
        }
        let st = Arc::clone(state_arc);
        let sa = Arc::clone(&started_at);
        let deb = Arc::clone(&debounce);
        let run = Arc::clone(running);
        let sock = config.socket_path.clone();
        client_handles.push(thread::spawn(move || {
            handle_client(stream, &st, &sa, &deb, &run, &sock);
        }));
    }

    running.store(false, Ordering::SeqCst);
    debounce.cancel_and_wake();
    for handle in client_handles {
        let _ = handle.join();
    }
    for handle in watchers {
        let _ = handle.join();
    }
    let mut state = lock_state(state_arc);
    state.persist_disk_cache();
}

#[allow(clippy::missing_errors_doc)]
pub fn start_daemon_background(config: DaemonConfig) -> Result<DaemonHandle, DaemonError> {
    let pid_path = pid_path_for_socket(&config.socket_path);
    let listener = bind_listener(&config.socket_path, &pid_path)?;
    let state_arc = Arc::new(Mutex::new(DaemonState::new(
        config.repo_root.clone(),
        config.socket_path.clone(),
    )));
    let running = Arc::new(AtomicBool::new(true));
    let running_thread = Arc::clone(&running);
    let sock_out = config.socket_path.clone();
    let pid_out = pid_path.clone();

    let server_thread = thread::spawn(move || {
        let _guard = DaemonFilesGuard {
            socket_path: config.socket_path.clone(),
            pid_path,
        };
        run_accept_loop(&listener, &config, &state_arc, &running_thread);
    });

    Ok(DaemonHandle {
        socket_path: sock_out,
        pid_path: pid_out,
        running,
        server_thread: Some(server_thread),
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn run_daemon_foreground(config: &DaemonConfig) -> Result<(), DaemonError> {
    let pid_path = pid_path_for_socket(&config.socket_path);
    let listener = bind_listener(&config.socket_path, &pid_path)?;
    let _guard = DaemonFilesGuard {
        socket_path: config.socket_path.clone(),
        pid_path,
    };
    let state_arc = Arc::new(Mutex::new(DaemonState::new(
        config.repo_root.clone(),
        config.socket_path.clone(),
    )));
    let running = Arc::new(AtomicBool::new(true));
    run_accept_loop(&listener, config, &state_arc, &running);
    Ok(())
}

fn noop_stream(_stream: &str, _line: &str) {}

fn protocol_err(msg: &str) -> DaemonError {
    DaemonError::Protocol(String::from(msg))
}

pub(super) fn send_single_request(
    socket_path: &Path,
    request_json: &str,
) -> Result<JsonValue, DaemonError> {
    let mut stream = UnixStream::connect(socket_path)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    writeln!(stream, "{request_json}")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(parse_json(line.trim())?)
}

#[allow(clippy::missing_errors_doc)]
pub fn ping(socket_path: &Path) -> Result<u32, DaemonError> {
    let resp = send_single_request(socket_path, "{\"cmd\":\"ping\"}")?;
    if resp.get("ok").and_then(JsonValue::as_bool) != Some(true) {
        return Err(protocol_err("ping failed"));
    }
    let Some(pid) = resp
        .get("pid")
        .and_then(JsonValue::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    else {
        return Err(protocol_err("missing pid"));
    };
    Ok(pid)
}

#[allow(clippy::missing_errors_doc)]
pub fn query_status(socket_path: &Path) -> Result<DaemonStatus, DaemonError> {
    let resp = send_single_request(socket_path, "{\"cmd\":\"status\"}")?;
    let Some(st) = DaemonStatus::from_json_value(&resp) else {
        return Err(protocol_err("invalid status payload"));
    };
    Ok(st)
}

#[allow(clippy::missing_errors_doc)]
pub fn send_shutdown(socket_path: &Path) -> Result<(), DaemonError> {
    let resp = send_single_request(socket_path, "{\"cmd\":\"shutdown\"}")?;
    if resp.get("ok").and_then(JsonValue::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(protocol_err("shutdown rejected"))
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn send_invalidate(
    socket_path: &Path,
    paths: &[String],
    all: bool,
) -> Result<Vec<String>, DaemonError> {
    let req = JsonValue::Object(vec![
        (
            String::from("cmd"),
            JsonValue::Str(String::from("invalidate")),
        ),
        (String::from("all"), JsonValue::Bool(all)),
        (
            String::from("paths"),
            JsonValue::Array(paths.iter().cloned().map(JsonValue::Str).collect()),
        ),
    ])
    .to_json();
    let resp = send_single_request(socket_path, &req)?;
    Ok(extract_string_array(resp.get("gates")))
}

#[allow(clippy::missing_errors_doc)]
pub fn query_workspace(socket_path: &Path, changed: &[String]) -> Result<JsonValue, DaemonError> {
    let req = JsonValue::Object(vec![
        (
            String::from("cmd"),
            JsonValue::Str(String::from("workspace")),
        ),
        (
            String::from("changed"),
            JsonValue::Array(changed.iter().cloned().map(JsonValue::Str).collect()),
        ),
    ])
    .to_json();
    send_single_request(socket_path, &req)
}

#[must_use]
pub fn send_edit_notify_to_socket(socket_path: &Path, paths: &[String]) -> Option<u64> {
    let mut stream = UnixStream::connect(socket_path).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let req = JsonValue::Object(vec![
        (String::from("cmd"), JsonValue::Str(String::from("notify"))),
        (
            String::from("paths"),
            JsonValue::Array(paths.iter().cloned().map(JsonValue::Str).collect()),
        ),
    ])
    .to_json();
    writeln!(stream, "{req}").ok()?;
    stream.flush().ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let resp = parse_json(line.trim()).ok()?;
    resp.get("generation").and_then(JsonValue::as_u64)
}

#[must_use]
pub fn send_edit_notify(repo_root: &Path, paths: &[String]) -> Option<u64> {
    let sock = default_socket_path(repo_root);
    if !sock.exists() {
        return None;
    }
    send_edit_notify_to_socket(&sock, paths)
}

#[allow(clippy::missing_errors_doc)]
pub fn check_via_daemon(
    socket_path: &Path,
    request: &DaemonCheckRequest,
    on_chunk: &mut dyn FnMut(&str, &str, &str),
) -> Result<DaemonCheckReport, DaemonError> {
    let mut fields = vec![
        (String::from("cmd"), JsonValue::Str(String::from("check"))),
        (
            String::from("tiers"),
            JsonValue::Array(request.tiers.iter().cloned().map(JsonValue::Str).collect()),
        ),
        (
            String::from("changed"),
            JsonValue::Array(
                request
                    .changed
                    .iter()
                    .cloned()
                    .map(JsonValue::Str)
                    .collect(),
            ),
        ),
        (
            String::from("first"),
            JsonValue::Array(request.first.iter().cloned().map(JsonValue::Str).collect()),
        ),
        (
            String::from("serial"),
            JsonValue::Array(request.serial.iter().cloned().map(JsonValue::Str).collect()),
        ),
        (String::from("stream"), JsonValue::Bool(request.stream)),
        (
            String::from("fail_fast"),
            JsonValue::Bool(request.fail_fast),
        ),
        (
            String::from("verdict_shadow"),
            JsonValue::Bool(request.verdict_shadow),
        ),
    ];
    if let Some(ref gate) = request.gate {
        fields.push((String::from("gate"), JsonValue::Str(gate.clone())));
    }
    if !request.gates.is_empty() {
        fields.push((
            String::from("gates"),
            JsonValue::Array(request.gates.iter().cloned().map(JsonValue::Str).collect()),
        ));
    }
    let req_json = JsonValue::Object(fields).to_json();
    let mut stream = UnixStream::connect(socket_path)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    writeln!(stream, "{req_json}")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            return Err(protocol_err("daemon closed stream before check_result"));
        }
        let msg = parse_json(line.trim())?;
        if msg.get("ok").and_then(JsonValue::as_bool) == Some(false) {
            let err = msg
                .get("error")
                .and_then(JsonValue::as_str)
                .unwrap_or("daemon check error");
            return Err(protocol_err(err));
        }
        match msg.get("event").and_then(JsonValue::as_str) {
            Some("chunk") => {
                let gate = msg.get("gate").and_then(JsonValue::as_str).unwrap_or("");
                let kind = msg
                    .get("stream")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("stdout");
                let text = msg.get("line").and_then(JsonValue::as_str).unwrap_or("");
                on_chunk(gate, kind, text);
            }
            Some("check_result") => {
                let Some(report) = DaemonCheckReport::from_json_value(&msg) else {
                    return Err(protocol_err("malformed check_result payload"));
                };
                return Ok(report);
            }
            _ => {}
        }
    }
}
