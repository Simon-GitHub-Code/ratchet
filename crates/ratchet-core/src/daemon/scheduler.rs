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
}
