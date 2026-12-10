use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::Path;

use crate::json::JsonValue;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualTimer {
    pub id: u64,
    pub label: String,
    pub deadline_mono_ms: u64,
    pub deadline_wall_ms: i64,
    pub fired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualClock {
    monotonic_ms: u64,
    wall_ms: i64,
    next_timer_id: u64,
    timers: Vec<VirtualTimer>,
}

impl VirtualClock {
    #[must_use]
    pub const fn new(initial_wall_ms: i64) -> Self {
        Self {
            monotonic_ms: 0,
            wall_ms: initial_wall_ms,
            next_timer_id: 1,
            timers: Vec::new(),
        }
    }

    #[must_use]
    pub const fn monotonic_ms(&self) -> u64 {
        self.monotonic_ms
    }

    #[must_use]
    pub const fn wall_ms(&self) -> i64 {
        self.wall_ms
    }

    pub fn tick(&mut self, delta_ms: u64) {
        self.monotonic_ms = self.monotonic_ms.saturating_add(delta_ms);
        let delta_i64 = i64::try_from(delta_ms).unwrap_or(i64::MAX);
        self.wall_ms = self.wall_ms.saturating_add(delta_i64);
    }

    pub fn jump_wall(&mut self, delta_ms: i64) {
        self.wall_ms = self.wall_ms.saturating_add(delta_ms);
    }

    pub fn schedule_timer(&mut self, label: &str, delay_ms: u64) -> u64 {
        let id = self.next_timer_id;
        self.next_timer_id += 1;
        let delay_i64 = i64::try_from(delay_ms).unwrap_or(i64::MAX);
        self.timers.push(VirtualTimer {
            id,
            label: label.to_owned(),
            deadline_mono_ms: self.monotonic_ms.saturating_add(delay_ms),
            deadline_wall_ms: self.wall_ms.saturating_add(delay_i64),
            fired: false,
        });
        id
    }

    pub fn pop_expired_monotonic(&mut self) -> Vec<VirtualTimer> {
        let now = self.monotonic_ms;
        let mut fired = Vec::new();
        for timer in &mut self.timers {
            if !timer.fired && timer.deadline_mono_ms <= now {
                timer.fired = true;
                fired.push(timer.clone());
            }
        }
        fired
    }

    pub fn pop_expired_wall(&mut self) -> Vec<VirtualTimer> {
        let now = self.wall_ms;
        let mut fired = Vec::new();
        for timer in &mut self.timers {
            if !timer.fired && timer.deadline_wall_ms <= now {
                timer.fired = true;
                fired.push(timer.clone());
            }
        }
        fired
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub from: String,
    pub to: String,
    pub payload: String,
    pub deliver_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeState {
    pub alive: bool,
    pub durable: BTreeMap<String, String>,
    pub volatile: BTreeMap<String, String>,
}

impl NodeState {
    fn new() -> Self {
        Self {
            alive: true,
            durable: BTreeMap::new(),
            volatile: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultConfig {
    pub reorder_pct: u8,
    pub duplicate_pct: u8,
    pub drop_pct: u8,
    pub max_delay_ms: u64,
}

impl Default for FaultConfig {
    fn default() -> Self {
        Self {
            reorder_pct: 35,
            duplicate_pct: 20,
            drop_pct: 10,
            max_delay_ms: 40,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceStep {
    pub step: usize,
    pub action: String,
    pub state: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultScheduler {
    pub rng: SeededRng,
    pub clock: VirtualClock,
    pub config: FaultConfig,
    pub nodes: BTreeMap<String, NodeState>,
    pub in_flight: Vec<Packet>,
    partition_a: BTreeSet<String>,
    partition_b: BTreeSet<String>,
    pub trace: Vec<TraceStep>,
}

impl FaultScheduler {
    #[must_use]
    pub fn new(seed: u64, initial_wall_ms: i64, config: FaultConfig, node_names: &[&str]) -> Self {
        let mut nodes = BTreeMap::new();
        for name in node_names {
            nodes.insert((*name).to_owned(), NodeState::new());
        }
        Self {
            rng: SeededRng::new(seed),
            clock: VirtualClock::new(initial_wall_ms),
            config,
            nodes,
            in_flight: Vec::new(),
            partition_a: BTreeSet::new(),
            partition_b: BTreeSet::new(),
            trace: Vec::new(),
        }
    }

    pub fn record(&mut self, action: &str, state: BTreeMap<String, String>) {
        let step = self.trace.len();
        self.trace.push(TraceStep {
            step,
            action: action.to_owned(),
            state,
        });
    }

    pub fn set_partition(&mut self, group_a: &[&str], group_b: &[&str]) {
        self.partition_a = group_a.iter().map(|s| (*s).to_owned()).collect();
        self.partition_b = group_b.iter().map(|s| (*s).to_owned()).collect();
    }

    pub fn heal_partition(&mut self) {
        self.partition_a.clear();
        self.partition_b.clear();
    }

    #[must_use]
    pub fn is_partitioned(&self, from: &str, to: &str) -> bool {
        (self.partition_a.contains(from) && self.partition_b.contains(to))
            || (self.partition_b.contains(from) && self.partition_a.contains(to))
    }

    pub fn send(&mut self, from: &str, to: &str, payload: &str) {
        if self.is_partitioned(from, to) || self.rng.next_bool(self.config.drop_pct) {
            return;
        }
        let delay = 1 + self.rng.next_range(self.config.max_delay_ms.max(1));
        let pkt = Packet {
            from: from.to_owned(),
            to: to.to_owned(),
            payload: payload.to_owned(),
            deliver_at_ms: self.clock.monotonic_ms().saturating_add(delay),
        };
        self.in_flight.push(pkt.clone());
        if self.rng.next_bool(self.config.duplicate_pct) {
            let dup_delay = 1 + self.rng.next_range(self.config.max_delay_ms.max(1));
            self.in_flight.push(Packet {
                deliver_at_ms: self.clock.monotonic_ms().saturating_add(dup_delay),
                ..pkt
            });
        }
        if self.in_flight.len() > 1 && self.rng.next_bool(self.config.reorder_pct) {
            let last = self.in_flight.len() - 1;
            let swap_idx = usize::try_from(self.rng.next_range(last as u64)).unwrap_or(0);
            self.in_flight.swap(last, swap_idx);
        }
    }

    pub fn deliver_ready(&mut self) -> Vec<Packet> {
        let now = self.clock.monotonic_ms();
        let mut ready = Vec::new();
        let mut remaining = Vec::new();
        let queued = std::mem::take(&mut self.in_flight);
        for pkt in queued {
            if pkt.deliver_at_ms <= now {
                let alive = self.nodes.get(&pkt.to).is_some_and(|n| n.alive);
                if alive && !self.is_partitioned(&pkt.from, &pkt.to) {
                    ready.push(pkt);
                }
            } else {
                remaining.push(pkt);
            }
        }
        self.in_flight = remaining;
        if ready.len() > 1 && self.rng.next_bool(self.config.reorder_pct) {
            self.rng.shuffle(&mut ready);
        }
        ready
    }

    pub fn crash_node(&mut self, node: &str) {
        if let Some(state) = self.nodes.get_mut(node) {
            state.alive = false;
            state.volatile.clear();
        }
    }

    pub fn restart_node(&mut self, node: &str) {
        if let Some(state) = self.nodes.get_mut(node) {
            state.alive = true;
            state.volatile = state.durable.clone();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DstScenario {
    ClockSkewBug,
    SimulatedPartitionSplit,
}

impl DstScenario {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClockSkewBug => "clock-skew-bug",
            Self::SimulatedPartitionSplit => "simulated-partition-split",
        }
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn parse_selection(raw: &str) -> Result<Vec<Self>, DstError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(vec![Self::ClockSkewBug, Self::SimulatedPartitionSplit]),
            "clock-skew-bug" => Ok(vec![Self::ClockSkewBug]),
            "simulated-partition-split" => Ok(vec![Self::SimulatedPartitionSplit]),
            other => Err(DstError::UnknownScenario(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioOutcome {
    pub scenario: String,
    pub passed: bool,
    pub seeds_run: u64,
    pub failing_seed: Option<u64>,
    pub violated_invariant: Option<String>,
    pub detail: String,
    pub trace: Vec<TraceStep>,
}

impl ScenarioOutcome {
    #[must_use]
    pub fn trace_json(&self) -> String {
        let steps: Vec<JsonValue> = self
            .trace
            .iter()
            .map(|step| {
                let state_fields = step
                    .state
                    .iter()
                    .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
                    .collect();
                JsonValue::Object(vec![
                    (String::from("step"), JsonValue::U64(step.step as u64)),
                    (String::from("action"), JsonValue::Str(step.action.clone())),
                    (String::from("state"), JsonValue::Object(state_fields)),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("model"), JsonValue::Str(self.scenario.clone())),
            (
                String::from("invariant"),
                self.violated_invariant
                    .as_ref()
                    .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
            ),
            (
                String::from("seed"),
                self.failing_seed.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (String::from("steps"), JsonValue::Array(steps)),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DstReport {
    pub passed: bool,
    pub total_seeds: u64,
    pub outcomes: Vec<ScenarioOutcome>,
}

impl DstReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        let rows: Vec<JsonValue> = self
            .outcomes
            .iter()
            .map(|o| {
                JsonValue::Object(vec![
                    (String::from("scenario"), JsonValue::Str(o.scenario.clone())),
                    (String::from("passed"), JsonValue::Bool(o.passed)),
                    (String::from("seeds_run"), JsonValue::U64(o.seeds_run)),
                    (
                        String::from("failing_seed"),
                        o.failing_seed.map_or(JsonValue::Null, JsonValue::U64),
                    ),
                    (
                        String::from("violated_invariant"),
                        o.violated_invariant
                            .as_ref()
                            .map_or(JsonValue::Null, |v| JsonValue::Str(v.clone())),
                    ),
                    (String::from("detail"), JsonValue::Str(o.detail.clone())),
                    (
                        String::from("trace_steps"),
                        JsonValue::U64(o.trace.len() as u64),
                    ),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("total_seeds"),
                JsonValue::U64(self.total_seeds),
            ),
            (String::from("outcomes"), JsonValue::Array(rows)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.passed { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "ratchet dst: {status} (scenarios={}, total_seeds={})",
            self.outcomes.len(),
            self.total_seeds
        );
        for outcome in &self.outcomes {
            let tag = if outcome.passed { "PASS" } else { "FAIL" };
            let _ = writeln!(
                out,
                "  [{tag}] {}: {} (seeds={})",
                outcome.scenario, outcome.detail, outcome.seeds_run
            );
            if let Some(seed) = outcome.failing_seed {
                let _ = writeln!(
                    out,
                    "    SEED={seed} replay: ratchet formal dst --scenario {} --seed {seed}",
                    outcome.scenario
                );
            }
        }
        out
    }
}

fn state_map(pairs: &[(&str, String)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn run_clock_skew_seed(seed: u64, inject_bug: bool) -> (bool, String, Vec<TraceStep>) {
    let mut sched = FaultScheduler::new(
        seed,
        1_700_000_000_000,
        FaultConfig::default(),
        &["node-a", "node-b"],
    );
    let lease_ttl_ms = 1_000_u64;
    let lease_mono_expiry = sched.clock.monotonic_ms() + lease_ttl_ms;
    let lease_wall_expiry = sched.clock.wall_ms() + i64::try_from(lease_ttl_ms).unwrap_or(1_000);
    let _timer_id = sched.clock.schedule_timer("lease_a", lease_ttl_ms);

    let mut primary_holder_active = true;
    let mut secondary_holder_active = false;

    sched.record(
        "acquire_lease_a",
        state_map(&[
            ("mono_ms", sched.clock.monotonic_ms().to_string()),
            ("wall_ms", sched.clock.wall_ms().to_string()),
            ("holder_a", String::from("true")),
            ("holder_b", String::from("false")),
        ]),
    );

    for step_idx in 0..8_u64 {
        let tick = 50 + sched.rng.next_range(120);
        sched.clock.tick(tick);
        let jump_forward = step_idx == 2 || sched.rng.next_bool(50);
        let jump_mag = i64::try_from(1_500 + sched.rng.next_range(2_000)).unwrap_or(1_500);
        let jump = if jump_forward { jump_mag } else { -jump_mag };
        sched.clock.jump_wall(jump);

        let mono_expired = sched.clock.monotonic_ms() >= lease_mono_expiry;
        let wall_expired = sched.clock.wall_ms() >= lease_wall_expiry;
        let service_sees_expired = if inject_bug {
            wall_expired
        } else {
            mono_expired
        };

        if mono_expired {
            primary_holder_active = false;
        }
        if service_sees_expired && !secondary_holder_active {
            secondary_holder_active = true;
        }

        sched.record(
            if jump > 0 {
                "clock_jump_forward"
            } else {
                "clock_jump_backward"
            },
            state_map(&[
                ("mono_ms", sched.clock.monotonic_ms().to_string()),
                ("wall_ms", sched.clock.wall_ms().to_string()),
                ("holder_a", primary_holder_active.to_string()),
                ("holder_b", secondary_holder_active.to_string()),
            ]),
        );

        if primary_holder_active && secondary_holder_active {
            return (
                false,
                format!(
                    "dual active lease after wall-clock jump of {jump}ms at mono={}ms",
                    sched.clock.monotonic_ms()
                ),
                sched.trace,
            );
        }
    }

    (
        true,
        String::from("monotonic lease expiry held under forward and backward clock jumps"),
        sched.trace,
    )
}

fn run_partition_split_seed(seed: u64, inject_bug: bool) -> (bool, String, Vec<TraceStep>) {
    let mut sched = FaultScheduler::new(
        seed,
        1_700_000_000_000,
        FaultConfig::default(),
        &["n1", "n2", "n3"],
    );
    let n1 = sched
        .nodes
        .entry(String::from("n1"))
        .or_insert_with(NodeState::new);
    n1.durable.insert(String::from("term"), String::from("1"));
    n1.volatile.insert(String::from("term"), String::from("1"));

    let mut term_a = 1_u64;
    let term_b = 2_u64;

    sched.record(
        "elect_initial_leader_n1",
        state_map(&[
            ("partition", String::from("none")),
            ("leader_a", String::from("n1")),
            ("leader_b", String::from("none")),
            ("committed_a", String::from("false")),
            ("committed_b", String::from("false")),
        ]),
    );

    sched.set_partition(&["n1"], &["n2", "n3"]);
    sched.send("n1", "n2", "heartbeat:term=1");
    sched.send("n2", "n3", "vote_req:term=2");
    sched.clock.tick(60);
    let _ = sched.deliver_ready();

    sched.record(
        "partition_n1_from_quorum_n2_n3",
        state_map(&[
            ("partition", String::from("n1|n2,n3")),
            ("leader_a", String::from("n1")),
            ("leader_b", String::from("n2")),
            ("term_a", term_a.to_string()),
            ("term_b", term_b.to_string()),
        ]),
    );

    let majority_acks = 2_u64;
    let minority_acks = 1_u64;
    let quorum = 2_u64;

    let committed_b = majority_acks >= quorum;
    let committed_a = inject_bug || minority_acks >= quorum;

    sched.record(
        "concurrent_writes_during_partition",
        state_map(&[
            ("partition", String::from("n1|n2,n3")),
            ("committed_a", committed_a.to_string()),
            ("committed_b", committed_b.to_string()),
            ("term_a", term_a.to_string()),
            ("term_b", term_b.to_string()),
        ]),
    );

    if committed_a && committed_b {
        return (
            false,
            String::from(
                "split-brain: minority leader n1 committed concurrently with majority leader n2",
            ),
            sched.trace,
        );
    }

    sched.crash_node("n3");
    sched.restart_node("n3");
    sched.heal_partition();
    sched.send("n2", "n1", "append_entries:term=2");
    sched.clock.tick(60);
    let delivered = sched.deliver_ready();
    if !delivered.is_empty() {
        term_a = term_b;
    }
    sched.record(
        "heal_partition_and_reconcile",
        state_map(&[
            ("partition", String::from("healed")),
            ("term_a", term_a.to_string()),
            ("term_b", term_b.to_string()),
            ("committed_a", committed_a.to_string()),
            ("committed_b", committed_b.to_string()),
        ]),
    );

    (
        true,
        String::from("quorum fencing prevented dual-leader commits across partition"),
        sched.trace,
    )
}

#[must_use]
pub fn run_scenario(scenario: DstScenario, seeds: &[u64], inject_bug: bool) -> ScenarioOutcome {
    let mut run_count = 0_u64;
    let mut last_trace = Vec::new();
    let mut last_detail = String::new();
    for &seed in seeds {
        run_count += 1;
        let (ok, detail, trace) = match scenario {
            DstScenario::ClockSkewBug => run_clock_skew_seed(seed, inject_bug),
            DstScenario::SimulatedPartitionSplit => run_partition_split_seed(seed, inject_bug),
        };
        if !ok {
            let inv = match scenario {
                DstScenario::ClockSkewBug => "single_active_lease_under_clock_skew",
                DstScenario::SimulatedPartitionSplit => "no_split_brain_dual_leader_commits",
            };
            return ScenarioOutcome {
                scenario: String::from(scenario.as_str()),
                passed: false,
                seeds_run: run_count,
                failing_seed: Some(seed),
                violated_invariant: Some(String::from(inv)),
                detail,
                trace,
            };
        }
        last_detail = detail;
        last_trace = trace;
    }
    ScenarioOutcome {
        scenario: String::from(scenario.as_str()),
        passed: true,
        seeds_run: run_count,
        failing_seed: None,
        violated_invariant: None,
        detail: last_detail,
        trace: last_trace,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DstOptions {
    pub scenario: String,
    pub seeds: u64,
    pub exact_seed: Option<u64>,
    pub inject_bug: bool,
}

#[allow(clippy::missing_errors_doc)]
pub fn run_dst_suite(options: &DstOptions) -> Result<DstReport, DstError> {
    if options.exact_seed.is_none() && options.seeds == 0 {
        return Err(DstError::InvalidOption(String::from(
            "--seeds must be at least 1",
        )));
    }
    let scenarios = DstScenario::parse_selection(&options.scenario)?;
    let seed_list: Vec<u64> = if let Some(exact) = options.exact_seed {
        vec![exact]
    } else {
        (1..=options.seeds).collect()
    };
    let mut outcomes = Vec::with_capacity(scenarios.len());
    let mut total_seeds = 0_u64;
    let mut all_passed = true;
    for sc in scenarios {
        let outcome = run_scenario(sc, &seed_list, options.inject_bug);
        total_seeds += outcome.seeds_run;
        if !outcome.passed {
            all_passed = false;
        }
        outcomes.push(outcome);
    }
    Ok(DstReport {
        passed: all_passed,
        total_seeds,
        outcomes,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn write_failing_trace(report: &DstReport, dest: &Path) -> Result<bool, DstError> {
    let Some(failing) = report.outcomes.iter().find(|o| !o.passed) else {
        return Ok(false);
    };
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| DstError::Io(e.to_string()))?;
    }
    fs::write(dest, failing.trace_json()).map_err(|e| DstError::Io(e.to_string()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        DstError, DstOptions, DstScenario, FaultConfig, FaultScheduler, SeededRng, VirtualClock,
        run_dst_suite, write_failing_trace,
    };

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
