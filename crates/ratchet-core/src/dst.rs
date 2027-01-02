use crate::crypto::sha256_hex;
use std::fmt::{self, Write as _};

mod campaign;
mod reach;
mod sim;
mod sweeps;

pub use campaign::{
    RepoDstConfig, TargetDstOptions, TargetDstReport, load_repo_dst_config, parse_seed_spec,
    run_target_dst_campaign,
};
pub use reach::{ReachKind, ReachSiteSpec, ReachSiteStats, ReachTracker};
pub use sim::{
    DstOptions, DstReport, DstScenario, FaultConfig, FaultScheduler, NodeState, Packet,
    ScenarioOutcome, TraceStep, VirtualClock, VirtualTimer, run_dst_suite, run_scenario,
    write_failing_trace,
};
#[allow(clippy::wildcard_imports)]
pub use sweeps::*;

pub const DEFAULT_SEED_ENV: &str = "RATCHET_DST_SEED";
pub const DEFAULT_SWARM_MASK_ENV: &str = "RATCHET_DST_SWARM_MASK";
pub const DEFAULT_STEP_LIMIT: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DstError {
    UnknownScenario(String),
    InvalidOption(String),
    Io(String),
}

impl fmt::Display for DstError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownScenario(name) => write!(f, "unknown DST scenario '{name}'"),
            Self::InvalidOption(msg) => write!(f, "invalid DST option: {msg}"),
            Self::Io(msg) => write!(f, "DST I/O error: {msg}"),
        }
    }
}

impl std::error::Error for DstError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        let state = if z == 0 { 0x9e37_79b9_7f4a_7c15 } else { z };
        Self { state }
    }

    #[must_use]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    #[must_use]
    pub fn next_range(&mut self, upper: u64) -> u64 {
        if upper <= 1 {
            return 0;
        }
        self.next_u64() % upper
    }

    #[must_use]
    pub fn next_bool(&mut self, percent_true: u8) -> bool {
        if percent_true == 0 {
            return false;
        }
        if percent_true >= 100 {
            return true;
        }
        self.next_range(100) < u64::from(percent_true)
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        let mut i = items.len();
        while i > 1 {
            i -= 1;
            let idx = usize::try_from(self.next_range((i + 1) as u64)).unwrap_or(0);
            items.swap(i, idx);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwarmMask(pub u64);

impl SwarmMask {
    pub const ALL: Self = Self(u64::MAX);
    pub const NONE: Self = Self(0);

    #[must_use]
    pub fn for_seed(seed: u64) -> Self {
        let mut rng = SeededRng::new(seed ^ 0x5357_4152_4d5f_4d53);
        let density_pct = u8::try_from(15 + rng.next_range(71)).unwrap_or(50);
        let mut bits = 0_u64;
        for bit in 0..64_u32 {
            if rng.next_bool(density_pct) {
                bits |= 1_u64 << bit;
            }
        }
        let tie_bit = u32::try_from(rng.next_range(64)).unwrap_or(0);
        Self::normalize_subset(bits, tie_bit)
    }

    #[must_use]
    pub const fn normalize_subset(bits: u64, tie_bit: u32) -> Self {
        let idx = tie_bit % 64;
        if bits == 0 {
            Self(1_u64 << idx)
        } else if bits == u64::MAX {
            Self(!(1_u64 << idx))
        } else {
            Self(bits)
        }
    }

    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn is_enabled(self, bit: u8) -> bool {
        bit < 64 && ((self.0 >> bit) & 1 == 1)
    }

    #[must_use]
    pub const fn active_count(self) -> u32 {
        self.0.count_ones()
    }

    #[must_use]
    pub const fn masked_count(self) -> u64 {
        64_u64.saturating_sub(self.0.count_ones() as u64)
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        format!("0x{:016x}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayToken {
    pub seed: u64,
    pub swarm_mask: SwarmMask,
    pub step_limit: u64,
}

impl ReplayToken {
    #[must_use]
    pub fn encode(&self) -> String {
        let mut payload = [0_u8; 24];
        payload[..8].copy_from_slice(&self.seed.to_be_bytes());
        payload[8..16].copy_from_slice(&self.swarm_mask.0.to_be_bytes());
        payload[16..24].copy_from_slice(&self.step_limit.to_be_bytes());
        let checksum = &sha256_hex(&payload)[..8];
        let mut out = String::with_capacity(60);
        out.push_str("rt1_");
        for byte in payload {
            let _ = write!(out, "{byte:02x}");
        }
        out.push_str(checksum);
        out
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn decode(raw: &str) -> Result<Self, DstError> {
        let trimmed = raw.trim();
        let Some(hex_body) = trimmed.strip_prefix("rt1_") else {
            return Err(DstError::InvalidOption(format!(
                "replay token '{trimmed}' must start with 'rt1_'"
            )));
        };
        if hex_body.len() != 56 || !hex_body.is_ascii() {
            return Err(DstError::InvalidOption(format!(
                "replay token '{trimmed}' must have 56 ASCII hex digits after 'rt1_'"
            )));
        }
        let mut payload = [0_u8; 24];
        for (idx, slot) in payload.iter_mut().enumerate() {
            let slice = &hex_body[idx * 2..idx * 2 + 2];
            *slot = u8::from_str_radix(slice, 16).map_err(|_| {
                DstError::InvalidOption(format!("invalid hex in replay token '{trimmed}'"))
            })?;
        }
        let expected_sum = &sha256_hex(&payload)[..8];
        let given_sum = &hex_body[48..56];
        if !given_sum.eq_ignore_ascii_case(expected_sum) {
            return Err(DstError::InvalidOption(format!(
                "replay token '{trimmed}' failed checksum verification"
            )));
        }
        let mut s_bytes = [0_u8; 8];
        let mut m_bytes = [0_u8; 8];
        let mut l_bytes = [0_u8; 8];
        s_bytes.copy_from_slice(&payload[..8]);
        m_bytes.copy_from_slice(&payload[8..16]);
        l_bytes.copy_from_slice(&payload[16..24]);
        Ok(Self {
            seed: u64::from_be_bytes(s_bytes),
            swarm_mask: SwarmMask(u64::from_be_bytes(m_bytes)),
            step_limit: u64::from_be_bytes(l_bytes),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::formal::{ProofVerdict, UnknownReason};
    use crate::runner::{CommandExecutor, CommandOutput};

    use super::{
        DstError, DstOptions, DstScenario, FaultConfig, FaultScheduler, ReachKind, ReachSiteSpec,
        ReachTracker, ReplayToken, SeededRng, SwarmMask, TargetDstOptions, VirtualClock,
        load_repo_dst_config, parse_seed_spec, run_dst_suite, run_target_dst_campaign,
        write_failing_trace,
    };

    type FnHandler = Box<dyn Fn(&str) -> (i32, String)>;

    struct FnExec {
        handler: FnHandler,
        commands: RefCell<Vec<String>>,
    }

    impl FnExec {
        fn new(handler: impl Fn(&str) -> (i32, String) + 'static) -> Self {
            Self {
                handler: Box::new(handler),
                commands: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandExecutor for FnExec {
        fn run_shell(&self, command: &str, _cwd: &Path) -> CommandOutput {
            self.commands.borrow_mut().push(command.to_owned());
            let (exit_code, stdout) = (self.handler)(command);
            CommandOutput {
                exit_code,
                stdout,
                stderr: String::new(),
                duration_ms: 1,
            }
        }

        fn run_program(&self, program: &str, _args: &[&str], cwd: &Path) -> CommandOutput {
            self.run_shell(program, cwd)
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("ratchet-dst-{name}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn seeded_rng_is_deterministic_and_covers_edge_bounds() {
        let mut a = SeededRng::new(42);
        let mut b = SeededRng::new(42);
        for _ in 0..16 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        assert_eq!(a.next_range(0), 0);
        assert_eq!(a.next_range(1), 0);
        assert!(!a.next_bool(0));
        assert!(a.next_bool(100));
        let mut items = vec![1, 2, 3, 4, 5];
        a.shuffle(&mut items);
        assert_eq!(items.len(), 5);
        let zero_seed = SeededRng::new(0);
        assert_ne!(zero_seed.state, 0);
    }

    #[test]
    fn swarm_mask_and_replay_token_roundtrip_and_validate() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(SwarmMask::ALL.active_count(), 64);
        assert_eq!(SwarmMask::NONE.active_count(), 0);
        assert_eq!(SwarmMask::normalize_subset(0, 3), SwarmMask(8));
        assert_eq!(SwarmMask::normalize_subset(u64::MAX, 3), SwarmMask(!8));
        assert!(!SwarmMask::ALL.is_enabled(64));
        for seed in 1..=64_u64 {
            let mask = SwarmMask::for_seed(seed);
            assert!(mask.active_count() >= 1 && mask.active_count() < 64);
            assert_eq!(u64::from(mask.active_count()) + mask.masked_count(), 64);
            assert!(mask.to_hex().starts_with("0x"));
        }
        let _ = (0..512_u64).map(SwarmMask::for_seed).count();
        assert!(SwarmMask(1).is_enabled(0));
        assert!(!SwarmMask(1).is_enabled(1));

        let tok = ReplayToken {
            seed: 99,
            swarm_mask: SwarmMask::for_seed(99),
            step_limit: 2_500,
        };
        let encoded = tok.encode();
        assert!(encoded.starts_with("rt1_"));
        assert_eq!(ReplayToken::decode(&encoded)?, tok);

        let mut bad_sum = encoded.clone();
        bad_sum.pop();
        bad_sum.push(if encoded.ends_with('a') { 'b' } else { 'a' });
        let utf8_56 = format!("rt1_€{}", "0".repeat(53));
        for invalid in [
            "bad_prefix",
            "rt1_short",
            &utf8_56,
            &format!("rt1_{}", "z".repeat(56)),
            &bad_sum,
        ] {
            assert!(ReplayToken::decode(invalid).is_err(), "invalid={invalid}");
        }
        Ok(())
    }

    #[test]
    fn reach_tracker_and_seed_specs_cover_all_assertions() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(parse_seed_spec("0")?, Vec::<u64>::new());
        assert_eq!(parse_seed_spec("3")?, vec![1, 2, 3]);
        assert_eq!(parse_seed_spec("5..8")?, vec![5, 6, 7]);
        assert_eq!(parse_seed_spec("8..5")?, Vec::<u64>::new());
        assert_eq!(parse_seed_spec("5..=7")?, vec![5, 6, 7]);
        assert_eq!(parse_seed_spec("9..=7")?, Vec::<u64>::new());
        for bad in ["abc", "a..5", "5..b", "a..=5", "5..=b"] {
            assert!(parse_seed_spec(bad).is_err());
        }
        for bad_site in ["no_colon", "bogus:site", "always:   "] {
            assert!(ReachSiteSpec::parse(bad_site).is_err());
        }
        assert_eq!(ReachKind::Always.as_str(), "always");
        assert_eq!(ReachKind::Sometimes.as_str(), "sometimes");
        assert_eq!(ReachKind::Reachable.as_str(), "reachable");
        assert_eq!(ReachKind::Unreachable.as_str(), "unreachable");

        let specs = vec![
            ReachSiteSpec::parse("always:boot")?,
            ReachSiteSpec::parse("sometimes:retry")?,
            ReachSiteSpec::parse("reachable:heal")?,
            ReachSiteSpec::parse("unreachable:corrupt")?,
        ];
        let mut tracker = ReachTracker::new(&specs);
        tracker.ingest_seed_output(
            "RATCHET_REACH:boot:true\nRATCHET_REACH:retry:0\nRATCHET_REACH:ignored:bad\nRATCHET_REACH:nocolon\n{\"no_reach\":1}",
        );
        tracker.ingest_seed_output(
            "{\"ratchet_reach\":{\"boot\":1,\"retry\":true,\"heal\":2,\"corrupt\":false,\"neg\":-1,\"zero\":0,\"str\":\"x\"}}",
        );
        assert!(tracker.observed().contains_key("boot"));
        assert_eq!(tracker.evaluate(2), None);
        assert!(tracker.to_json_value().to_json().contains("\"boot\""));

        let mut fail_always = ReachTracker::new(&[ReachSiteSpec::parse("always:boot")?]);
        fail_always.ingest_seed_output("RATCHET_REACH:boot:false");
        assert!(fail_always.evaluate(1).is_some());

        let fail_some = ReachTracker::new(&[ReachSiteSpec::parse("sometimes:retry")?]);
        assert!(fail_some.evaluate(2).is_some());

        let fail_reach = ReachTracker::new(&[ReachSiteSpec::parse("reachable:heal")?]);
        assert!(fail_reach.evaluate(2).is_some());

        let mut fail_unreach = ReachTracker::new(&[ReachSiteSpec::parse("unreachable:bad")?]);
        fail_unreach.ingest_seed_output("{\"reach\":{\"bad\":3}}");
        assert!(fail_unreach.evaluate(1).is_some());
        Ok(())
    }

    #[test]
    fn target_dst_campaign_drives_commands_reach_and_diversity()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("campaign-a");
        assert_eq!(load_repo_dst_config(&dir)?, None);

        let ok_exec = FnExec::new(|cmd| (0, format!("RATCHET_REACH:boot:true\n{cmd}")));
        assert_eq!(ok_exec.run_program("echo", &[], &dir).exit_code, 0);
        let no_cmd = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &ok_exec)?;
        assert!(!no_cmd.passed);
        let is_no_cmd = matches!(
            no_cmd.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::NoTrials,
                ..
            }
        );
        assert!(is_no_cmd);

        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"demo\"\n\n[dst]\ncommand = \"sim-bin\"\nseeds = 3\nseed_env = \"MY_SEED\"\nswarm_mask_env = \"MY_MASK\"\nstep_limit = 500\nreach_sites = [\"always:boot\", \"reachable:heal\"]\nrequire_diversity = true\n",
        );
        let unhit = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &ok_exec)?;
        assert!(!unhit.passed);
        assert!(unhit.to_json().contains("reach:reachable:heal"));

        let hit_exec = FnExec::new(|cmd| {
            (
                0,
                format!("RATCHET_REACH:boot:true\nRATCHET_REACH:heal:1\n{cmd}"),
            )
        });
        let green = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &hit_exec)?;
        assert!(green.passed);
        assert_eq!(green.accepted_trials, 3);
        assert!(green.format_text().contains("verdict=sampled"));
        assert!(green.to_json().contains("\"status\":\"sampled\""));

        let zero_res = run_target_dst_campaign(
            &dir,
            &TargetDstOptions {
                seeds_spec: Some(String::from("0")),
                ..TargetDstOptions::default()
            },
            &hit_exec,
        );
        let zero_seeds = zero_res?;
        let is_zero = matches!(
            zero_seeds.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::NoTrials,
                ..
            }
        );
        assert!(is_zero);

        let same_exec = FnExec::new(|_| {
            (
                0,
                String::from("RATCHET_REACH:boot:true\nRATCHET_REACH:heal:1"),
            )
        });
        let undiverse = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &same_exec)?;
        let is_drifted = matches!(
            undiverse.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::DriftedReplay,
                ..
            }
        );
        assert!(is_drifted);

        let rej_exec = FnExec::new(|_| (0, String::from("RATCHET_DST_TRIAL:rejected")));
        let all_rej = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &rej_exec)?;
        let is_all_rej = matches!(
            all_rej.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::AllRejected,
                ..
            }
        );
        assert!(is_all_rej);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn target_dst_campaign_replays_failures_and_validates_config()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("campaign-b");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[dst]\ncommand = \"sim-bin\"\nseeds = 3\nseed_env = \"MY_SEED\"\nswarm_mask_env = \"MY_MASK\"\n",
        );
        let hit_exec = FnExec::new(|cmd| (0, format!("ok:{cmd}")));
        let crash_exec = FnExec::new(|cmd| {
            if cmd.contains("MY_SEED='2'") {
                (1, String::from("boom on seed 2"))
            } else {
                (0, String::from("ok"))
            }
        });
        let crashed = run_target_dst_campaign(&dir, &TargetDstOptions::default(), &crash_exec)?;
        assert!(!crashed.passed);
        assert_eq!(crashed.failing_seed, Some(2));
        let token = crashed.replay_token.clone().unwrap_or_default();
        assert!(crashed.format_text().contains("--replay rt1_"));
        assert!(crashed.to_json().contains("rt1_"));

        let rep_res = run_target_dst_campaign(
            &dir,
            &TargetDstOptions {
                replay: Some(token),
                ..TargetDstOptions::default()
            },
            &crash_exec,
        );
        let replayed = rep_res?;
        assert_eq!(replayed.failing_seed, Some(2));
        assert_eq!(replayed.seeds_run, 1);

        let ex_res = run_target_dst_campaign(
            &dir,
            &TargetDstOptions {
                exact_seed: Some(7),
                ..TargetDstOptions::default()
            },
            &hit_exec,
        );
        let exact = ex_res?;
        assert!(exact.passed && exact.seeds_run == 1);

        assert!(
            run_target_dst_campaign(
                &dir,
                &TargetDstOptions {
                    seed_env: Some(String::from("1BAD")),
                    ..TargetDstOptions::default()
                },
                &hit_exec,
            )
            .is_err()
        );
        assert!(
            run_target_dst_campaign(
                &dir,
                &TargetDstOptions {
                    swarm_mask_env: Some(String::from("1BAD")),
                    ..TargetDstOptions::default()
                },
                &hit_exec,
            )
            .is_err()
        );

        fs::write(dir.join("ratchet.toml"), "[dst]\nseeds = \"1..3\"\n")?;
        assert!(load_repo_dst_config(&dir)?.is_some());
        fs::write(dir.join("ratchet.toml"), "[project]\nname = \"no-dst\"\n")?;
        assert_eq!(load_repo_dst_config(&dir)?, None);
        fs::write(dir.join("ratchet.toml"), "[dst]\nreach_sites = [1]\n")?;
        assert!(load_repo_dst_config(&dir).is_err());
        fs::write(dir.join("ratchet.toml"), "not = [")?;
        assert!(load_repo_dst_config(&dir).is_err());
        fs::write(dir.join("ratchet.toml"), [0xff])?;
        assert!(load_repo_dst_config(&dir).is_err());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn virtual_clock_separates_monotonic_and_wall_jumps() {
        let mut clock = VirtualClock::new(10_000);
        let t1 = clock.schedule_timer("lease", 500);
        assert_eq!(t1, 1);
        clock.tick(200);
        assert_eq!(clock.monotonic_ms(), 200);
        assert_eq!(clock.wall_ms(), 10_200);
        clock.jump_wall(1_000);
        assert_eq!(clock.monotonic_ms(), 200);
        assert_eq!(clock.wall_ms(), 11_200);
        assert_eq!(clock.pop_expired_monotonic().len(), 0);
        let wall_fired = clock.pop_expired_wall();
        assert_eq!(wall_fired.len(), 1);
        assert_eq!(wall_fired[0].label, "lease");
        assert_eq!(clock.pop_expired_wall().len(), 0);

        let _t2 = clock.schedule_timer("retry", 100);
        clock.jump_wall(-5_000);
        clock.tick(100);
        let mono_fired = clock.pop_expired_monotonic();
        assert_eq!(mono_fired.len(), 1);
        assert_eq!(mono_fired[0].label, "retry");
    }

    #[test]
    fn fault_scheduler_handles_partitions_reorders_duplicates_and_crashes() {
        let cfg = FaultConfig {
            reorder_pct: 100,
            duplicate_pct: 100,
            drop_pct: 0,
            max_delay_ms: 5,
        };
        let mut sched = FaultScheduler::new(7, 1_000, cfg, &["a", "b"]);
        sched.nodes.entry(String::from("a")).and_modify(|a| {
            a.durable.insert(String::from("k"), String::from("durable"));
            a.volatile
                .insert(String::from("temp"), String::from("ephemeral"));
        });
        sched.send("a", "b", "m1");
        sched.send("a", "b", "m2");
        assert!(sched.in_flight.len() >= 2);
        let early = sched.deliver_ready();
        assert_eq!(early.len(), 0);
        sched.clock.tick(10);
        let delivered = sched.deliver_ready();
        assert!(delivered.len() >= 2);

        sched.set_partition(&["a"], &["b"]);
        assert!(sched.is_partitioned("a", "b"));
        assert!(sched.is_partitioned("b", "a"));
        sched.send("a", "b", "blocked");
        assert_eq!(sched.in_flight.len(), 0);
        sched.heal_partition();
        assert!(!sched.is_partitioned("a", "b"));

        sched.send("a", "b", "dropped_when_dead");
        sched.crash_node("b");
        sched.clock.tick(10);
        assert_eq!(sched.deliver_ready().len(), 0);
        sched.restart_node("b");
        sched.crash_node("unknown_node");
        sched.restart_node("unknown_node");

        sched.crash_node("a");
        assert!(!sched.nodes["a"].alive);
        assert!(sched.nodes["a"].volatile.is_empty());
        sched.restart_node("a");
        assert!(sched.nodes["a"].alive);
        assert_eq!(
            sched.nodes["a"].volatile.get("k").map(String::as_str),
            Some("durable")
        );
        assert!(!sched.nodes["a"].volatile.contains_key("temp"));
    }

    #[test]
    fn dst_suite_passes_clean_and_reproduces_bugs_deterministically_by_seed()
    -> Result<(), Box<dyn std::error::Error>> {
        let clean = run_dst_suite(&DstOptions {
            scenario: String::from("all"),
            seeds: 8,
            exact_seed: None,
            inject_bug: false,
        })?;
        assert!(clean.passed);
        assert_eq!(clean.outcomes.len(), 2);
        assert_eq!(clean.total_seeds, 16);
        assert!(clean.format_text().contains("ratchet dst: pass"));
        assert!(clean.to_json().contains("\"passed\":true"));
        assert!(clean.outcomes[0].trace_json().contains("\"seed\":null"));

        let dir = temp_dir("trace");
        let trace_path = dir.join("sub/trace.json");
        assert!(!write_failing_trace(&clean, &trace_path)?);

        let clock_bug = run_dst_suite(&DstOptions {
            scenario: String::from("clock-skew-bug"),
            seeds: 8,
            exact_seed: None,
            inject_bug: true,
        })?;
        assert!(!clock_bug.passed);
        let failing_seed = clock_bug.outcomes[0].failing_seed.unwrap_or(0);
        assert!(failing_seed > 0);
        let text = clock_bug.format_text();
        assert!(text.contains(&format!("SEED={failing_seed}")));

        let replay = run_dst_suite(&DstOptions {
            scenario: String::from("clock-skew-bug"),
            seeds: 1,
            exact_seed: Some(failing_seed),
            inject_bug: true,
        })?;
        assert!(!replay.passed);
        assert_eq!(replay.outcomes[0].trace, clock_bug.outcomes[0].trace);
        assert!(write_failing_trace(&replay, &trace_path)?);
        let written = fs::read_to_string(&trace_path)?;
        assert!(written.contains("single_active_lease_under_clock_skew"));

        let part_bug = run_dst_suite(&DstOptions {
            scenario: String::from("simulated-partition-split"),
            seeds: 4,
            exact_seed: None,
            inject_bug: true,
        })?;
        assert!(!part_bug.passed);
        assert!(
            part_bug
                .to_json()
                .contains("no_split_brain_dual_leader_commits")
        );

        assert!(matches!(
            DstScenario::parse_selection("bogus"),
            Err(DstError::UnknownScenario(_))
        ));
        assert!(matches!(
            run_dst_suite(&DstOptions {
                scenario: String::from("all"),
                seeds: 0,
                exact_seed: None,
                inject_bug: false,
            }),
            Err(DstError::InvalidOption(_))
        ));

        let blocker = dir.join("file_blocker");
        fs::write(&blocker, "x")?;
        assert!(matches!(
            write_failing_trace(&replay, &blocker.join("out.json")),
            Err(DstError::Io(_))
        ));
        assert!(matches!(
            write_failing_trace(&replay, &dir),
            Err(DstError::Io(_))
        ));
        assert!(matches!(
            write_failing_trace(&replay, Path::new("")),
            Err(DstError::Io(_))
        ));

        assert_ne!(DstError::UnknownScenario(String::from("x")).to_string(), "");
        assert_ne!(DstError::InvalidOption(String::from("x")).to_string(), "");
        assert_ne!(DstError::Io(String::from("x")).to_string(), "");
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
