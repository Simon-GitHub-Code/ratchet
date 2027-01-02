use super::SeededRng;

#[must_use]
pub fn edge_cut_sweep_points(total_bytes: usize) -> Vec<usize> {
    if total_bytes <= 16 {
        return (0..=total_bytes).collect();
    }
    let step = (total_bytes / 16).max(1);
    let mut pts: Vec<usize> = (0..total_bytes).step_by(step).collect();
    if pts.last().copied() != Some(total_bytes) {
        pts.push(total_bytes);
    }
    pts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockJump {
    pub label: &'static str,
    pub delta_secs: i64,
}

#[must_use]
pub fn standard_clock_jumps() -> Vec<ClockJump> {
    vec![
        ClockJump {
            label: "+1d",
            delta_secs: 86_400,
        },
        ClockJump {
            label: "+365d",
            delta_secs: 365 * 86_400,
        },
        ClockJump {
            label: "leap-day",
            delta_secs: 424 * 86_400,
        },
        ClockJump {
            label: "year-boundary",
            delta_secs: 31_535_999,
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockSweepReport {
    pub passed: bool,
    pub failed_jump: Option<String>,
    pub detail: String,
}

fn run_clock_travel_sweep_dyn(
    base_epoch_secs: i64,
    check: &mut dyn FnMut(i64) -> Result<(), String>,
) -> ClockSweepReport {
    for jump in standard_clock_jumps() {
        let target = base_epoch_secs.saturating_add(jump.delta_secs);
        if let Err(msg) = check(target) {
            return ClockSweepReport {
                passed: false,
                failed_jump: Some(String::from(jump.label)),
                detail: format!("clock jump {} failed: {msg}", jump.label),
            };
        }
    }
    ClockSweepReport {
        passed: true,
        failed_jump: None,
        detail: String::from("all clock-travel jumps passed"),
    }
}

pub fn run_clock_travel_sweep(
    base_epoch_secs: i64,
    mut check: impl FnMut(i64) -> Result<(), String>,
) -> ClockSweepReport {
    run_clock_travel_sweep_dyn(base_epoch_secs, &mut check)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcurrencySchedule {
    pub seed: u64,
    pub steps: Vec<(usize, usize)>,
}

#[must_use]
pub fn generate_interleaving_schedules(
    seed: u64,
    connections: usize,
    ops_per_conn: usize,
    count: usize,
) -> Vec<ConcurrencySchedule> {
    let mut schedules = Vec::with_capacity(count);
    for idx in 0..count {
        let run_seed = seed.wrapping_add(idx as u64);
        let mut rng = SeededRng::new(run_seed);
        let mut next_op = vec![0_usize; connections];
        let total = connections.saturating_mul(ops_per_conn);
        let mut steps = Vec::with_capacity(total);
        while steps.len() < total {
            let mut active = Vec::new();
            for (conn, &cur) in next_op.iter().enumerate() {
                if cur < ops_per_conn {
                    active.push(conn);
                }
            }
            let pick = usize::try_from(rng.next_range(active.len() as u64)).unwrap_or(0);
            let conn = active[pick];
            let op = next_op[conn];
            next_op[conn] = op + 1;
            steps.push((conn, op));
        }
        schedules.push(ConcurrencySchedule {
            seed: run_seed,
            steps,
        });
    }
    schedules
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dst::{ReachSiteSpec, TargetDstOptions, run_target_dst_campaign};
    use crate::formal::ProofVerdict;
    use crate::runner::{CommandExecutor, CommandOutput};
    use std::path::Path;

    struct SilentOkExec;
    impl CommandExecutor for SilentOkExec {
        fn run_shell(&self, _cmd: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: 0,
                stdout: String::from("ok\n"),
                stderr: String::new(),
                duration_ms: 1,
            }
        }
        fn run_program(&self, _p: &str, _a: &[&str], _c: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }
    }

    #[test]
    fn edge_cuts_clock_travel_interleavings_and_sometimes_reach_enforced() {
        assert_eq!(edge_cut_sweep_points(4), vec![0, 1, 2, 3, 4]);
        let wide = edge_cut_sweep_points(50);
        assert_eq!(wide.first().copied(), Some(0));
        assert_eq!(wide.last().copied(), Some(50));
        let exact = edge_cut_sweep_points(48);
        assert_eq!(exact.last().copied(), Some(48));

        let base = 1_798_761_600_i64;
        let check = |fail_rollover: bool, ts: i64| {
            if fail_rollover && ts - base >= 365 * 86_400 {
                Err(String::from("year rollover bug"))
            } else {
                Ok(())
            }
        };
        let red_clock = run_clock_travel_sweep(base, |ts| check(true, ts));
        assert!(!red_clock.passed);
        assert_eq!(red_clock.failed_jump.as_deref(), Some("+365d"));
        assert!(run_clock_travel_sweep(base, |ts| check(false, ts)).passed);

        let a = generate_interleaving_schedules(42, 3, 2, 4);
        let b = generate_interleaving_schedules(42, 3, 2, 4);
        assert_eq!(a, b);
        assert_eq!(a[0].steps.len(), 6);
        let mut seen = [0_usize; 3];
        for &(conn, op) in &a[0].steps {
            assert_eq!(op, seen[conn]);
            seen[conn] += 1;
        }
        assert!(a.windows(2).any(|w| w[0].steps != w[1].steps));

        let site = ReachSiteSpec::parse("sometimes:post_commit_retry");
        assert!(site.is_ok());
        let rep = run_target_dst_campaign(
            Path::new("."),
            &TargetDstOptions {
                command: Some(String::from("sim")),
                seeds_spec: Some(String::from("3")),
                reach_sites: site.into_iter().collect(),
                ..TargetDstOptions::default()
            },
            &SilentOkExec,
        );
        assert!(rep.is_ok_and(|r| !r.passed && matches!(r.verdict, ProofVerdict::Violated { .. })));
        assert_eq!(
            SilentOkExec.run_program("x", &[], Path::new(".")).exit_code,
            0
        );
    }
}
