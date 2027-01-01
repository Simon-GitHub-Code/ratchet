use std::collections::{BTreeSet, VecDeque};
use std::sync::{Condvar, Mutex};

use crate::config::GateConfig;

pub const SERIAL_LOCK: &str = "__serial__";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledSlot {
    pub idx: usize,
    pub phase: u8,
    pub lock: Option<String>,
}

#[must_use]
pub fn gate_phase(tier: &str, is_first: bool) -> u8 {
    if is_first {
        0
    } else {
        match tier {
            "0" => 1,
            "1" => 2,
            _ => 3,
        }
    }
}

#[must_use]
pub fn infer_resource_lock(gate: &GateConfig) -> Option<String> {
    if let Some(explicit) = gate
        .resource_lock
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(explicit.to_owned());
    }
    let haystack = format!("{} {}", gate.tool, gate.command).to_ascii_lowercase();
    for raw in haystack.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))) {
        if matches!(raw, "cargo" | "rustc" | "rustdoc" | "clippy" | "nextest") {
            return Some(String::from("cargo"));
        }
        if matches!(raw, "pnpm" | "npm" | "yarn" | "vitest" | "tsc" | "biome") {
            return Some(String::from("pnpm"));
        }
        if matches!(raw, "psql" | "postgres" | "sqlx" | "database_url") || raw.starts_with("pg_") {
            return Some(String::from("pg"));
        }
    }
    None
}

fn extract_ratchet_markers(command: &str) -> Vec<(String, bool)> {
    let mut found = Vec::new();
    let tokens: Vec<&str> = command.split_whitespace().collect();
    for (idx, &raw) in tokens.iter().enumerate() {
        let tok = raw.trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ',' | ')' | '('));
        let Some(pos) = tok.find(".ratchet/") else {
            continue;
        };
        let rest = &tok[pos..];
        let end = rest
            .find(['\'', '"', ';', ',', ')', '>', '<', '&', '|'])
            .unwrap_or(rest.len());
        let marker = &rest[..end];
        if marker.len() <= ".ratchet/".len() {
            continue;
        }
        let prev = idx.checked_sub(1).and_then(|p| tokens.get(p)).copied();
        let is_write = prev.is_some_and(|p| {
            matches!(
                p,
                ">" | ">>" | "touch" | "tee" | "--out" | "--report" | "-o"
            ) || p.ends_with('>')
        }) || raw.starts_with('>');
        found.push((marker.to_owned(), is_write));
    }
    found
}

#[must_use]
pub fn resolve_gate_dependencies(gates: &[&GateConfig]) -> Vec<Vec<usize>> {
    let mut producers: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut parsed_markers: Vec<Vec<(String, bool)>> = Vec::with_capacity(gates.len());
    for (idx, gate) in gates.iter().enumerate() {
        let markers = extract_ratchet_markers(&gate.command);
        for (marker, is_write) in &markers {
            if *is_write {
                producers.entry(marker.clone()).or_insert(idx);
            }
        }
        parsed_markers.push(markers);
    }
    let mut deps: Vec<Vec<usize>> = Vec::with_capacity(gates.len());
    for (idx, gate) in gates.iter().enumerate() {
        let mut set: BTreeSet<usize> = BTreeSet::new();
        for dep_name in &gate.depends_on {
            if let Some(dep_idx) = gates.iter().position(|g| &g.name == dep_name)
                && dep_idx != idx
            {
                set.insert(dep_idx);
            }
        }
        for (marker, is_write) in &parsed_markers[idx] {
            if !*is_write
                && let Some(&prod_idx) = producers.get(marker)
                && prod_idx != idx
            {
                set.insert(prod_idx);
            }
        }
        deps.push(set.into_iter().collect());
    }
    deps
}

#[must_use]
pub fn schedule_slot(
    idx: usize,
    gate: &GateConfig,
    is_first: bool,
    is_serial: bool,
) -> ScheduledSlot {
    let phase = gate_phase(&gate.tier, is_first);
    let lock = if is_serial {
        Some(String::from(SERIAL_LOCK))
    } else {
        infer_resource_lock(gate)
    };
    ScheduledSlot { idx, phase, lock }
}

struct PhaseQueue {
    pending: VecDeque<usize>,
    held_locks: BTreeSet<String>,
    any_failed: bool,
    stop: bool,
    results: Vec<(usize, bool)>,
}

fn acquire_next(queue: &mut PhaseQueue, phase_items: &[&ScheduledSlot]) -> Option<usize> {
    let pos = queue.pending.iter().position(|&item_pos| {
        phase_items[item_pos]
            .lock
            .as_ref()
            .is_none_or(|lock| !queue.held_locks.contains(lock))
    })?;
    let item_pos = queue.pending.remove(pos)?;
    if let Some(lock) = &phase_items[item_pos].lock {
        queue.held_locks.insert(lock.clone());
    }
    Some(item_pos)
}

fn run_single_phase(
    phase_items: &[&ScheduledSlot],
    workers: usize,
    fail_fast: bool,
    run: &(dyn Fn(usize) -> bool + Sync),
) -> (bool, Vec<(usize, bool)>) {
    let shared = (
        Mutex::new(PhaseQueue {
            pending: (0..phase_items.len()).collect(),
            held_locks: BTreeSet::new(),
            any_failed: false,
            stop: false,
            results: Vec::with_capacity(phase_items.len()),
        }),
        Condvar::new(),
    );
    let worker_count = workers.min(phase_items.len()).max(1);
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let shared_ref = &shared;
            scope.spawn(move || {
                loop {
                    let item_pos = {
                        let mut guard = shared_ref
                            .0
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            if guard.stop || guard.pending.is_empty() {
                                return;
                            }
                            if let Some(next_pos) = acquire_next(&mut guard, phase_items) {
                                break next_pos;
                            }
                            guard = shared_ref
                                .1
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };
                    let item = phase_items[item_pos];
                    let passed = run(item.idx);
                    let mut guard = shared_ref
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(lock) = &item.lock {
                        guard.held_locks.remove(lock);
                    }
                    guard.results.push((item.idx, passed));
                    if !passed {
                        guard.any_failed = true;
                        if fail_fast {
                            guard.stop = true;
                        }
                    }
                    shared_ref.1.notify_all();
                }
            });
        }
    });
    let queue = shared
        .0
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (queue.any_failed, queue.results)
}

#[must_use]
pub fn run_phased_dag(
    items: &[ScheduledSlot],
    workers: usize,
    fail_fast: bool,
    run: &(dyn Fn(usize) -> bool + Sync),
) -> Vec<(usize, bool)> {
    let phases: BTreeSet<u8> = items.iter().map(|i| i.phase).collect();
    let mut out = Vec::with_capacity(items.len());
    for phase in phases {
        let phase_items: Vec<&ScheduledSlot> = items.iter().filter(|i| i.phase == phase).collect();
        let (any_failed, results) = run_single_phase(&phase_items, workers, fail_fast, run);
        out.extend(results);
        if any_failed && (phase <= 1 || fail_fast) {
            break;
        }
    }
    out
}

fn resolve_slot_deps(
    slot: &ScheduledSlot,
    deps: &[Vec<usize>],
    names: &[String],
    status: &std::collections::BTreeMap<usize, (Option<bool>, Option<String>)>,
) -> (Option<String>, bool) {
    let slot_deps = deps.get(slot.idx).map_or(&[][..], Vec::as_slice);
    let mut waiting = false;
    for &dep_idx in slot_deps {
        match status.get(&dep_idx) {
            Some((Some(true), _)) => {}
            Some((_, reason)) => {
                let dep_name = reason
                    .clone()
                    .unwrap_or_else(|| names.get(dep_idx).cloned().unwrap_or_default());
                return (Some(dep_name), false);
            }
            None => waiting = true,
        }
    }
    (None, waiting)
}

fn propagate_blocked(
    pending: &[&ScheduledSlot],
    deps: &[Vec<usize>],
    names: &[String],
    status: &mut std::collections::BTreeMap<usize, (Option<bool>, Option<String>)>,
    out: &mut Vec<(usize, Option<bool>, Option<String>)>,
) {
    let mut rest: Vec<&ScheduledSlot> = pending.to_vec();
    loop {
        let mut next: Vec<&ScheduledSlot> = Vec::new();
        let mut progressed = false;
        for slot in rest {
            let (upstream, _) = resolve_slot_deps(slot, deps, names, status);
            if let Some(root) = upstream {
                status.insert(slot.idx, (None, Some(root.clone())));
                out.push((slot.idx, None, Some(root)));
                progressed = true;
            } else {
                next.push(slot);
            }
        }
        if !progressed {
            break;
        }
        rest = next;
    }
}

fn step_dep_wave<'a>(
    remaining: Vec<&'a ScheduledSlot>,
    deps: &[Vec<usize>],
    names: &[String],
    status: &mut std::collections::BTreeMap<usize, (Option<bool>, Option<String>)>,
    out: &mut Vec<(usize, Option<bool>, Option<String>)>,
) -> (u8, Vec<&'a ScheduledSlot>, Vec<&'a ScheduledSlot>) {
    let current_phase = remaining[0].phase;
    let mut ready: Vec<&ScheduledSlot> = Vec::new();
    let mut blocked_now: Vec<(usize, String)> = Vec::new();
    let mut deferred: Vec<&ScheduledSlot> = Vec::new();
    for slot in remaining {
        if slot.phase != current_phase {
            deferred.push(slot);
            continue;
        }
        let (failed_upstream, waiting) = resolve_slot_deps(slot, deps, names, status);
        if let Some(upstream) = failed_upstream {
            blocked_now.push((slot.idx, upstream));
        } else if waiting {
            deferred.push(slot);
        } else {
            ready.push(slot);
        }
    }
    let had_blocked = !blocked_now.is_empty();
    for (idx, upstream) in blocked_now {
        status.insert(idx, (None, Some(upstream.clone())));
        out.push((idx, None, Some(upstream)));
    }
    if ready.is_empty() && !had_blocked {
        let mut stuck = Vec::new();
        let mut later = Vec::new();
        for slot in deferred {
            if slot.phase == current_phase {
                stuck.push(slot);
            } else {
                later.push(slot);
            }
        }
        for slot in stuck {
            let dep_idx = deps
                .get(slot.idx)
                .and_then(|d| d.first())
                .copied()
                .unwrap_or(slot.idx);
            let upstream = names.get(dep_idx).cloned().unwrap_or_default();
            status.insert(slot.idx, (None, Some(upstream.clone())));
            out.push((slot.idx, None, Some(upstream)));
        }
        deferred = later;
    }
    (current_phase, ready, deferred)
}

#[must_use]
pub fn run_phased_dag_with_deps(
    items: &[ScheduledSlot],
    deps: &[Vec<usize>],
    names: &[String],
    workers: usize,
    fail_fast: bool,
    run: &(dyn Fn(usize) -> bool + Sync),
) -> Vec<(usize, Option<bool>, Option<String>)> {
    let mut status: std::collections::BTreeMap<usize, (Option<bool>, Option<String>)> =
        std::collections::BTreeMap::new();
    let mut remaining: Vec<&ScheduledSlot> = items.iter().collect();
    remaining.sort_by_key(|s| (s.phase, s.idx));
    let mut out: Vec<(usize, Option<bool>, Option<String>)> = Vec::with_capacity(items.len());
    let mut tripped_phase: Option<u8> = None;
    while !remaining.is_empty() {
        let peek_phase = remaining[0].phase;
        if tripped_phase.is_some_and(|p| peek_phase > p) {
            propagate_blocked(&remaining, deps, names, &mut status, &mut out);
            break;
        }
        let (current_phase, ready, deferred) =
            step_dep_wave(remaining, deps, names, &mut status, &mut out);
        if ready.is_empty() {
            remaining = deferred;
            continue;
        }
        let (any_failed, results) = run_single_phase(&ready, workers, fail_fast, run);
        for (idx, passed) in results {
            status.insert(idx, (Some(passed), None));
            out.push((idx, Some(passed), None));
        }
        if any_failed && fail_fast {
            propagate_blocked(&deferred, deps, names, &mut status, &mut out);
            break;
        }
        if any_failed && current_phase <= 1 {
            tripped_phase = Some(current_phase);
        }
        remaining = deferred;
    }
    out
}

pub fn run_phased_dag_serial_with_deps(
    items: &[ScheduledSlot],
    deps: &[Vec<usize>],
    names: &[String],
    fail_fast: bool,
    run: &mut dyn FnMut(usize) -> bool,
) -> Vec<(usize, Option<bool>, Option<String>)> {
    let mut status: std::collections::BTreeMap<usize, (Option<bool>, Option<String>)> =
        std::collections::BTreeMap::new();
    let mut remaining: Vec<&ScheduledSlot> = items.iter().collect();
    remaining.sort_by_key(|s| s.phase);
    let mut out: Vec<(usize, Option<bool>, Option<String>)> = Vec::with_capacity(items.len());
    let mut tripped_phase: Option<u8> = None;
    while !remaining.is_empty() {
        let peek_phase = remaining[0].phase;
        if tripped_phase.is_some_and(|p| peek_phase > p) {
            propagate_blocked(&remaining, deps, names, &mut status, &mut out);
            break;
        }
        let (current_phase, ready, deferred) =
            step_dep_wave(remaining, deps, names, &mut status, &mut out);
        if ready.is_empty() {
            remaining = deferred;
            continue;
        }
        let mut any_failed = false;
        let mut stopped = false;
        for slot in ready {
            let passed = run(slot.idx);
            status.insert(slot.idx, (Some(passed), None));
            out.push((slot.idx, Some(passed), None));
            if !passed {
                any_failed = true;
                if fail_fast {
                    stopped = true;
                    break;
                }
            }
        }
        if stopped {
            propagate_blocked(&deferred, deps, names, &mut status, &mut out);
            break;
        }
        if any_failed && current_phase <= 1 {
            tripped_phase = Some(current_phase);
        }
        remaining = deferred;
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    use super::*;

    fn mk_gate(name: &str, tier: &str, cmd: &str, lock: Option<&str>) -> GateConfig {
        GateConfig {
            name: name.to_owned(),
            question: String::new(),
            tier: tier.to_owned(),
            command: cmd.to_owned(),
            timeout_seconds: None,
            shards: None,
            paths: Vec::new(),
            tool: String::new(),
            resource_lock: lock.map(str::to_owned),
            depends_on: Vec::new(),
        }
    }

    #[test]
    fn infers_resource_locks_and_phases_correctly() {
        assert_eq!(
            infer_resource_lock(&mk_gate("a", "0", "echo ok", Some("custom"))),
            Some(String::from("custom"))
        );
        assert_eq!(
            infer_resource_lock(&mk_gate("a", "0", "cargo clippy --all", None)),
            Some(String::from("cargo"))
        );
        assert_eq!(
            infer_resource_lock(&mk_gate("a", "0", "pnpm exec vitest run", None)),
            Some(String::from("pnpm"))
        );
        assert_eq!(
            infer_resource_lock(&mk_gate("a", "0", "psql -c 'select 1'", None)),
            Some(String::from("pg"))
        );
        assert_eq!(
            infer_resource_lock(&mk_gate("a", "0", "pg_isready", None)),
            Some(String::from("pg"))
        );
        assert_eq!(
            infer_resource_lock(&mk_gate("a", "0", "echo ok", None)),
            None
        );

        let s_first = schedule_slot(0, &mk_gate("f", "1", "echo f", None), true, false);
        assert_eq!((s_first.phase, s_first.lock), (0, None));
        let s_serial = schedule_slot(1, &mk_gate("s", "0", "echo s", None), false, true);
        assert_eq!(
            (s_serial.phase, s_serial.lock.as_deref()),
            (1, Some(SERIAL_LOCK))
        );
        assert_eq!(gate_phase("1", false), 2);
        assert_eq!(gate_phase("2", false), 3);
    }

    #[test]
    fn cargo_lock_serializes_while_independent_gates_run_concurrently() {
        let items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 1,
                lock: Some(String::from("cargo")),
            },
            ScheduledSlot {
                idx: 1,
                phase: 1,
                lock: Some(String::from("cargo")),
            },
            ScheduledSlot {
                idx: 2,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 3,
                phase: 1,
                lock: None,
            },
        ];
        let active_cargo = AtomicUsize::new(0);
        let peak_cargo = AtomicUsize::new(0);
        let active_free = AtomicUsize::new(0);
        let peak_free = AtomicUsize::new(0);

        let results = run_phased_dag(&items, 4, false, &|idx| {
            if idx <= 1 {
                let cur = active_cargo.fetch_add(1, Ordering::SeqCst) + 1;
                peak_cargo.fetch_max(cur, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(60));
                active_cargo.fetch_sub(1, Ordering::SeqCst);
            } else {
                let cur = active_free.fetch_add(1, Ordering::SeqCst) + 1;
                peak_free.fetch_max(cur, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(60));
                active_free.fetch_sub(1, Ordering::SeqCst);
            }
            true
        });
        assert_eq!(results.len(), 4);
        assert_eq!(peak_cargo.load(Ordering::SeqCst), 1);
        assert!(peak_free.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn tier0_and_first_barriers_and_fail_fast_abort_downstream() {
        let tier_items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 1,
                phase: 2,
                lock: None,
            },
        ];
        let tier_res = run_phased_dag(&tier_items, 2, false, &|idx| idx != 0);
        assert_eq!(tier_res, vec![(0, false)]);

        let first_items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 0,
                lock: None,
            },
            ScheduledSlot {
                idx: 1,
                phase: 1,
                lock: None,
            },
        ];
        let first_res = run_phased_dag(&first_items, 2, false, &|idx| idx != 0);
        assert_eq!(first_res, vec![(0, false)]);

        let ff_items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 1,
                lock: Some(String::from("serial")),
            },
            ScheduledSlot {
                idx: 1,
                phase: 1,
                lock: Some(String::from("serial")),
            },
        ];
        let ff_res = run_phased_dag(&ff_items, 2, true, &|idx| idx != 0);
        assert_eq!(ff_res, vec![(0, false)]);
    }

    #[test]
    fn resolves_markers_and_collapses_blocked_dependents() {
        let mut g_clippy = mk_gate("clippy", "0", "cargo clippy > .ratchet/tier0-rust.ok", None);
        g_clippy.depends_on = Vec::new();
        let g_lint = mk_gate("lint", "0", "cat .ratchet/tier0-rust.ok", None);
        let g_types = mk_gate("types", "0", "cat .ratchet/tier0-rust.ok", None);
        let mut g_dead = mk_gate("deadcode", "0", "echo dead", None);
        g_dead.depends_on = vec![String::from("lint")];
        let g_tier1 = mk_gate("unit", "1", "echo unit", None);
        let mut g_empty = mk_gate("empty", "0", "echo .ratchet/", None);
        g_empty.depends_on = vec![String::from("empty")];
        let gates = [&g_clippy, &g_lint, &g_types, &g_dead, &g_tier1, &g_empty];
        let deps = resolve_gate_dependencies(&gates);
        assert_eq!(deps[0], Vec::<usize>::new());
        assert_eq!(deps[1], vec![0]);
        assert_eq!(deps[2], vec![0]);
        assert_eq!(deps[3], vec![1]);
        assert_eq!(deps[5], Vec::<usize>::new());

        let items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 1,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 2,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 3,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 4,
                phase: 2,
                lock: None,
            },
            ScheduledSlot {
                idx: 5,
                phase: 1,
                lock: None,
            },
        ];
        let names: Vec<String> = gates.iter().map(|g| g.name.clone()).collect();
        let par = run_phased_dag_with_deps(&items, &deps, &names, 2, false, &|idx| idx != 0);
        assert!(
            par.iter()
                .any(|(i, p, b)| *i == 0 && *p == Some(false) && b.is_none())
        );
        assert!(
            par.iter()
                .any(|(i, p, b)| *i == 1 && p.is_none() && b.as_deref() == Some("clippy"))
        );
        assert!(
            par.iter()
                .any(|(i, p, b)| *i == 2 && p.is_none() && b.as_deref() == Some("clippy"))
        );
        assert!(
            par.iter()
                .any(|(i, p, b)| *i == 3 && p.is_none() && b.as_deref() == Some("clippy"))
        );

        let ff_par =
            run_phased_dag_with_deps(&items[..4], &deps[..4], &names[..4], 1, true, &|_| false);
        assert!(
            ff_par
                .iter()
                .any(|(i, _, b)| *i == 1 && b.as_deref() == Some("clippy"))
        );

        let ser = run_phased_dag_serial_with_deps(
            &items[..5],
            &deps[..5],
            &names[..5],
            false,
            &mut |idx| idx != 0,
        );
        assert!(
            ser.iter()
                .any(|(i, p, b)| *i == 3 && p.is_none() && b.as_deref() == Some("clippy"))
        );
        let ser_ff = run_phased_dag_serial_with_deps(
            &items[..4],
            &deps[..4],
            &names[..4],
            true,
            &mut |_| false,
        );
        assert!(
            ser_ff
                .iter()
                .any(|(i, _, b)| *i == 1 && b.as_deref() == Some("clippy"))
        );

        let cyc_items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 1,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 2,
                phase: 2,
                lock: None,
            },
        ];
        let cyc_deps = vec![vec![1], vec![0], vec![]];
        let cyc_names = vec![String::from("a"), String::from("b"), String::from("c")];
        let cyc_res =
            run_phased_dag_with_deps(&cyc_items, &cyc_deps, &cyc_names, 1, false, &|_| true);
        assert!(
            cyc_res
                .iter()
                .any(|(i, _, b)| *i == 0 && b.as_deref() == Some("b"))
        );
        assert!(cyc_res.iter().any(|(i, _, b)| *i == 2 && b.is_none()));

        let cross_deps = vec![vec![], vec![0], vec![]];
        let cross_items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 1,
                lock: None,
            },
            ScheduledSlot {
                idx: 1,
                phase: 2,
                lock: None,
            },
            ScheduledSlot {
                idx: 2,
                phase: 2,
                lock: None,
            },
        ];
        let cross_names = vec![String::from("p0"), String::from("p1"), String::from("p2")];
        let cross_res =
            run_phased_dag_with_deps(&cross_items, &cross_deps, &cross_names, 1, false, &|_| {
                false
            });
        assert!(
            cross_res
                .iter()
                .any(|(i, _, b)| *i == 1 && b.as_deref() == Some("p0"))
        );
        let cross_ser = run_phased_dag_serial_with_deps(
            &cross_items,
            &cross_deps,
            &cross_names,
            false,
            &mut |_| false,
        );
        assert!(
            cross_ser
                .iter()
                .any(|(i, _, b)| *i == 1 && b.as_deref() == Some("p0"))
        );
        let tier2_items = vec![
            ScheduledSlot {
                idx: 0,
                phase: 2,
                lock: None,
            },
            ScheduledSlot {
                idx: 1,
                phase: 2,
                lock: None,
            },
        ];
        let tier2_deps = vec![vec![], vec![]];
        let tier2_names = vec![String::from("t2a"), String::from("t2b")];
        let tier2_ser = run_phased_dag_serial_with_deps(
            &tier2_items,
            &tier2_deps,
            &tier2_names,
            false,
            &mut |i| i != 0,
        );
        assert_eq!(tier2_ser.len(), 2);
        let pass_deps = vec![vec![], vec![0]];
        let pass_res =
            run_phased_dag_with_deps(&tier2_items, &pass_deps, &tier2_names, 1, false, &|_| true);
        assert_eq!(
            pass_res.iter().filter(|(_, p, _)| *p == Some(true)).count(),
            2
        );
        let _ = extract_ratchet_markers("echo ok | tee .ratchet/out.ok");
    }
}
