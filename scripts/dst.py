#!/usr/bin/env python3
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

MASK64 = (1 << 64) - 1
SPLITMIX_INC = 0x9E3779B97F4A7C15
SPLITMIX_M1 = 0xBF58476D1CE4E5B9
SPLITMIX_M2 = 0x94D049BB133111EB
XORSHIFT_MUL = 0x2545F4914F6CDD1D
VALID_SCENARIOS = ("clock-skew-bug", "simulated-partition-split")
PERCENT_MAX = 100
CLOCK_SKEW_STEPS = 8
CLOCK_SKEW_FORCE_STEP = 2
LEASE_TTL_MS = 1000
INITIAL_WALL_MS = 1_700_000_000_000


class DstError(ValueError):
    pass


class SeededRng:
    def __init__(self, seed: int) -> None:
        z = (seed + SPLITMIX_INC) & MASK64
        z = ((z ^ (z >> 30)) * SPLITMIX_M1) & MASK64
        z = ((z ^ (z >> 27)) * SPLITMIX_M2) & MASK64
        z = (z ^ (z >> 31)) & MASK64
        self.state = SPLITMIX_INC if z == 0 else z

    def next_u64(self) -> int:
        x = self.state
        x = (x ^ (x >> 12)) & MASK64
        x = (x ^ ((x << 25) & MASK64)) & MASK64
        x = (x ^ (x >> 27)) & MASK64
        self.state = x
        return (x * XORSHIFT_MUL) & MASK64

    def next_range(self, upper: int) -> int:
        if upper <= 1:
            return 0
        return self.next_u64() % upper

    def next_bool(self, percent_true: int) -> bool:
        if percent_true <= 0:
            return False
        if percent_true >= PERCENT_MAX:
            return True
        return self.next_range(PERCENT_MAX) < percent_true

    def shuffle(self, items: list[object]) -> None:
        idx = len(items)
        while idx > 1:
            idx -= 1
            swap_idx = self.next_range(idx + 1)
            items[idx], items[swap_idx] = items[swap_idx], items[idx]


@dataclass
class VirtualTimer:
    timer_id: int
    label: str
    deadline_mono_ms: int
    deadline_wall_ms: int
    fired: bool = False


class VirtualClock:
    def __init__(self, initial_wall_ms: int = INITIAL_WALL_MS) -> None:
        self.monotonic_ms = 0
        self.wall_ms = initial_wall_ms
        self._next_timer_id = 1
        self._timers: list[VirtualTimer] = []

    def tick(self, delta_ms: int) -> None:
        self.monotonic_ms += delta_ms
        self.wall_ms += delta_ms

    def jump_wall(self, delta_ms: int) -> None:
        self.wall_ms += delta_ms

    def schedule_timer(self, label: str, delay_ms: int) -> int:
        timer_id = self._next_timer_id
        self._next_timer_id += 1
        self._timers.append(
            VirtualTimer(
                timer_id=timer_id,
                label=label,
                deadline_mono_ms=self.monotonic_ms + delay_ms,
                deadline_wall_ms=self.wall_ms + delay_ms,
            )
        )
        return timer_id

    def pop_expired_monotonic(self) -> list[VirtualTimer]:
        fired: list[VirtualTimer] = []
        for timer in self._timers:
            if not timer.fired and timer.deadline_mono_ms <= self.monotonic_ms:
                timer.fired = True
                fired.append(timer)
        return fired

    def pop_expired_wall(self) -> list[VirtualTimer]:
        fired: list[VirtualTimer] = []
        for timer in self._timers:
            if not timer.fired and timer.deadline_wall_ms <= self.wall_ms:
                timer.fired = True
                fired.append(timer)
        return fired


@dataclass(frozen=True)
class Packet:
    sender: str
    receiver: str
    payload: str
    deliver_at_ms: int


@dataclass
class NodeState:
    alive: bool = True
    durable: dict[str, str] = field(default_factory=dict)
    volatile: dict[str, str] = field(default_factory=dict)


@dataclass(frozen=True)
class FaultConfig:
    reorder_pct: int = 35
    duplicate_pct: int = 20
    drop_pct: int = 10
    max_delay_ms: int = 40


class FaultScheduler:
    def __init__(
        self,
        seed: int,
        node_names: Sequence[str],
        *,
        config: FaultConfig | None = None,
        initial_wall_ms: int = INITIAL_WALL_MS,
    ) -> None:
        self.rng = SeededRng(seed)
        self.clock = VirtualClock(initial_wall_ms)
        self.config = config or FaultConfig()
        self.nodes: dict[str, NodeState] = {name: NodeState() for name in node_names}
        self.in_flight: list[Packet] = []
        self._partition_a: set[str] = set()
        self._partition_b: set[str] = set()
        self.trace: list[dict[str, object]] = []

    def record(self, action: str, state: Mapping[str, str]) -> None:
        self.trace.append({"step": len(self.trace), "action": action, "state": dict(state)})

    def set_partition(self, group_a: Sequence[str], group_b: Sequence[str]) -> None:
        self._partition_a = set(group_a)
        self._partition_b = set(group_b)

    def heal_partition(self) -> None:
        self._partition_a.clear()
        self._partition_b.clear()

    def is_partitioned(self, sender: str, receiver: str) -> bool:
        return (sender in self._partition_a and receiver in self._partition_b) or (
            sender in self._partition_b and receiver in self._partition_a
        )

    def send(self, sender: str, receiver: str, payload: str) -> None:
        if self.is_partitioned(sender, receiver) or self.rng.next_bool(self.config.drop_pct):
            return
        max_delay = max(self.config.max_delay_ms, 1)
        pkt = Packet(
            sender=sender,
            receiver=receiver,
            payload=payload,
            deliver_at_ms=self.clock.monotonic_ms + 1 + self.rng.next_range(max_delay),
        )
        self.in_flight.append(pkt)
        if self.rng.next_bool(self.config.duplicate_pct):
            dup_delay = 1 + self.rng.next_range(max_delay)
            self.in_flight.append(
                Packet(sender, receiver, payload, self.clock.monotonic_ms + dup_delay)
            )
        if len(self.in_flight) > 1 and self.rng.next_bool(self.config.reorder_pct):
            last = len(self.in_flight) - 1
            swap_idx = self.rng.next_range(last)
            self.in_flight[last], self.in_flight[swap_idx] = (
                self.in_flight[swap_idx],
                self.in_flight[last],
            )

    def deliver_ready(self) -> list[Packet]:
        now = self.clock.monotonic_ms
        ready: list[Packet] = []
        remaining: list[Packet] = []
        for pkt in self.in_flight:
            if pkt.deliver_at_ms <= now:
                node = self.nodes.get(pkt.receiver)
                if (
                    node is not None
                    and node.alive
                    and not self.is_partitioned(pkt.sender, pkt.receiver)
                ):
                    ready.append(pkt)
            else:
                remaining.append(pkt)
        self.in_flight = remaining
        if len(ready) > 1 and self.rng.next_bool(self.config.reorder_pct):
            shuffled: list[object] = list(ready)
            self.rng.shuffle(shuffled)
            ready = [item for item in shuffled if isinstance(item, Packet)]
        return ready

    def crash_node(self, node: str) -> None:
        state = self.nodes.get(node)
        if state is not None:
            state.alive = False
            state.volatile.clear()

    def restart_node(self, node: str) -> None:
        state = self.nodes.get(node)
        if state is not None:
            state.alive = True
            state.volatile = dict(state.durable)


def _run_clock_skew_seed(
    seed: int, *, inject_bug: bool
) -> tuple[bool, str, list[dict[str, object]]]:
    sched = FaultScheduler(seed, ("node-a", "node-b"))
    lease_mono_expiry = sched.clock.monotonic_ms + LEASE_TTL_MS
    lease_wall_expiry = sched.clock.wall_ms + LEASE_TTL_MS
    sched.clock.schedule_timer("lease_a", LEASE_TTL_MS)
    primary_active = True
    secondary_active = False
    sched.record(
        "acquire_lease_a",
        {
            "mono_ms": str(sched.clock.monotonic_ms),
            "wall_ms": str(sched.clock.wall_ms),
            "holder_a": "true",
            "holder_b": "false",
        },
    )
    for step_idx in range(CLOCK_SKEW_STEPS):
        sched.clock.tick(50 + sched.rng.next_range(120))
        jump_forward = step_idx == CLOCK_SKEW_FORCE_STEP or sched.rng.next_bool(50)
        jump_mag = 1500 + sched.rng.next_range(2000)
        jump = jump_mag if jump_forward else -jump_mag
        sched.clock.jump_wall(jump)
        mono_expired = sched.clock.monotonic_ms >= lease_mono_expiry
        wall_expired = sched.clock.wall_ms >= lease_wall_expiry
        if mono_expired:
            primary_active = False
        if (wall_expired if inject_bug else mono_expired) and not secondary_active:
            secondary_active = True
        sched.record(
            "clock_jump_forward" if jump > 0 else "clock_jump_backward",
            {
                "mono_ms": str(sched.clock.monotonic_ms),
                "wall_ms": str(sched.clock.wall_ms),
                "holder_a": str(primary_active).lower(),
                "holder_b": str(secondary_active).lower(),
            },
        )
        if primary_active and secondary_active:
            detail = (
                f"dual active lease after wall-clock jump of {jump}ms "
                f"at mono={sched.clock.monotonic_ms}ms"
            )
            return False, detail, sched.trace
    return (
        True,
        "monotonic lease expiry held under forward and backward clock jumps",
        sched.trace,
    )


def _run_partition_split_seed(
    seed: int, *, inject_bug: bool
) -> tuple[bool, str, list[dict[str, object]]]:
    sched = FaultScheduler(seed, ("n1", "n2", "n3"))
    sched.nodes["n1"].durable["term"] = "1"
    sched.nodes["n1"].volatile["term"] = "1"
    term_a = 1
    term_b = 2
    sched.record(
        "elect_initial_leader_n1",
        {
            "partition": "none",
            "leader_a": "n1",
            "leader_b": "none",
            "committed_a": "false",
            "committed_b": "false",
        },
    )
    sched.set_partition(("n1",), ("n2", "n3"))
    sched.send("n1", "n2", "heartbeat:term=1")
    sched.send("n2", "n3", "vote_req:term=2")
    sched.clock.tick(60)
    sched.deliver_ready()
    sched.record(
        "partition_n1_from_quorum_n2_n3",
        {
            "partition": "n1|n2,n3",
            "leader_a": "n1",
            "leader_b": "n2",
            "term_a": str(term_a),
            "term_b": str(term_b),
        },
    )
    committed_b = True
    committed_a = inject_bug
    sched.record(
        "concurrent_writes_during_partition",
        {
            "partition": "n1|n2,n3",
            "committed_a": str(committed_a).lower(),
            "committed_b": str(committed_b).lower(),
            "term_a": str(term_a),
            "term_b": str(term_b),
        },
    )
    if committed_a and committed_b:
        return (
            False,
            "split-brain: minority leader n1 committed concurrently with majority leader n2",
            sched.trace,
        )
    sched.crash_node("n3")
    sched.restart_node("n3")
    sched.heal_partition()
    sched.send("n2", "n1", "append_entries:term=2")
    sched.clock.tick(60)
    if sched.deliver_ready():
        term_a = term_b
    sched.record(
        "heal_partition_and_reconcile",
        {
            "partition": "healed",
            "term_a": str(term_a),
            "term_b": str(term_b),
            "committed_a": str(committed_a).lower(),
            "committed_b": str(committed_b).lower(),
        },
    )
    return True, "quorum fencing prevented dual-leader commits across partition", sched.trace


def select_scenarios(raw: str) -> tuple[str, ...]:
    cleaned = raw.strip().lower()
    if cleaned == "all":
        return VALID_SCENARIOS
    if cleaned in VALID_SCENARIOS:
        return (cleaned,)
    msg = f"unknown DST scenario '{cleaned}'"
    raise DstError(msg)


def run_scenario(
    scenario: str, seeds: Sequence[int], *, inject_bug: bool = False
) -> dict[str, object]:
    last_detail = ""
    last_trace: list[dict[str, object]] = []
    for run_idx, seed in enumerate(seeds, start=1):
        if scenario == "clock-skew-bug":
            ok, detail, trace = _run_clock_skew_seed(seed, inject_bug=inject_bug)
            inv = "single_active_lease_under_clock_skew"
        else:
            ok, detail, trace = _run_partition_split_seed(seed, inject_bug=inject_bug)
            inv = "no_split_brain_dual_leader_commits"
        if not ok:
            return {
                "scenario": scenario,
                "passed": False,
                "seeds_run": run_idx,
                "failing_seed": seed,
                "violated_invariant": inv,
                "detail": detail,
                "trace_steps": len(trace),
                "trace": trace,
            }
        last_detail = detail
        last_trace = trace
    return {
        "scenario": scenario,
        "passed": True,
        "seeds_run": len(seeds),
        "failing_seed": None,
        "violated_invariant": None,
        "detail": last_detail,
        "trace_steps": len(last_trace),
        "trace": last_trace,
    }


def run_suite(
    *,
    scenario: str = "all",
    seeds: int = 16,
    exact_seed: int | None = None,
    inject_bug: bool = False,
) -> dict[str, object]:
    if exact_seed is None and seeds < 1:
        msg = "--seeds must be at least 1"
        raise DstError(msg)
    chosen = select_scenarios(scenario)
    seed_list = [exact_seed] if exact_seed is not None else list(range(1, seeds + 1))
    outcomes = [run_scenario(name, seed_list, inject_bug=inject_bug) for name in chosen]
    total_seeds = sum(int(str(item["seeds_run"])) for item in outcomes)
    passed = all(bool(item["passed"]) for item in outcomes)
    return {"passed": passed, "total_seeds": total_seeds, "outcomes": outcomes}


def format_report_text(report: Mapping[str, object]) -> str:
    outcomes = report["outcomes"]
    rows = outcomes if isinstance(outcomes, list) else []
    status = "pass" if report.get("passed") else "fail"
    lines = [f"ratchet dst: {status} (scenarios={len(rows)}, total_seeds={report['total_seeds']})"]
    for outcome in rows:
        tag = "PASS" if outcome["passed"] else "FAIL"
        lines.append(
            f"  [{tag}] {outcome['scenario']}: {outcome['detail']} (seeds={outcome['seeds_run']})"
        )
        seed = outcome.get("failing_seed")
        if seed is not None:
            lines.append(
                f"    SEED={seed} replay: ratchet formal dst --scenario {outcome['scenario']}"
                f" --seed {seed}"
            )
    return "\n".join(lines) + "\n"


def write_failing_trace(report: Mapping[str, object], dest: Path) -> bool:
    outcomes = report.get("outcomes")
    if not isinstance(outcomes, list):
        return False
    failing = next((item for item in outcomes if not item.get("passed")), None)
    if failing is None:
        return False
    dest.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "model": failing["scenario"],
        "invariant": failing["violated_invariant"],
        "seed": failing["failing_seed"],
        "steps": failing["trace"],
    }
    dest.write_text(json.dumps(payload, separators=(",", ":")) + "\n", encoding="utf-8")
    return True


def _delegate_native(args: Sequence[str]) -> int | None:
    native = ratchet_bin.resolve_binary(allow_download=False)
    if native is None:
        return None
    proc = subprocess.run(
        [str(native), "formal", "dst", *args],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.stdout:
        sys.stdout.write(proc.stdout)
    if proc.stderr:
        sys.stderr.write(proc.stderr)
    return proc.returncode


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="dst.py")
    parser.add_argument("--scenario", default="all")
    parser.add_argument("--seeds", type=int, default=16)
    parser.add_argument("--seed", type=int, default=None)
    parser.add_argument("--inject-bug", action="store_true")
    parser.add_argument("--trace-out", type=Path, default=None)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--offline", action="store_true")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv[1:])
    options = _build_parser().parse_args(raw)
    if not options.offline:
        native_code = _delegate_native(raw)
        if native_code is not None:
            return native_code
    try:
        report = run_suite(
            scenario=options.scenario,
            seeds=options.seeds,
            exact_seed=options.seed,
            inject_bug=options.inject_bug,
        )
        if options.trace_out is not None:
            write_failing_trace(report, options.trace_out)
    except (DstError, OSError) as exc:
        sys.stderr.write(f"dst: {exc}\n")
        return 1
    if options.json:
        raw_outcomes = report["outcomes"]
        rows = raw_outcomes if isinstance(raw_outcomes, list) else []
        public_outcomes = [
            {k: v for k, v in item.items() if k != "trace"}
            for item in rows
            if isinstance(item, dict)
        ]
        public_report = {
            "passed": report["passed"],
            "total_seeds": report["total_seeds"],
            "outcomes": public_outcomes,
        }
        sys.stdout.write(json.dumps(public_report, separators=(",", ":")) + "\n")
    else:
        sys.stdout.write(format_report_text(report))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
