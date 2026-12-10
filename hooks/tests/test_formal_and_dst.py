from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

import dst
import formal
import formal_model
import ratchet_bin

if TYPE_CHECKING:
    from collections.abc import Sequence

ROOT = Path(__file__).resolve().parents[2]


def _native_bin() -> Path | None:
    configured = os.environ.get("RATCHET_BIN", "").strip()
    if configured and Path(configured).is_file():
        return Path(configured)
    for candidate in (ROOT / "target/release/ratchet", ROOT / "target/debug/ratchet"):
        if candidate.is_file():
            return candidate
    return None


def test_dst_prng_and_virtual_clock() -> None:
    rng_a = dst.SeededRng(42)
    rng_b = dst.SeededRng(42)
    assert [rng_a.next_u64() for _ in range(10)] == [rng_b.next_u64() for _ in range(10)]
    assert rng_a.next_range(0) == 0
    assert rng_a.next_range(1) == 0
    assert rng_a.next_bool(0) is False
    assert rng_a.next_bool(100) is True
    items: list[object] = [1, 2, 3, 4]
    rng_a.shuffle(items)
    assert sorted(int(str(x)) for x in items) == [1, 2, 3, 4]
    assert dst.SeededRng(0).state != 0

    clock = dst.VirtualClock(10_000)
    assert clock.schedule_timer("lease", 500) == 1
    clock.tick(200)
    assert (clock.monotonic_ms, clock.wall_ms) == (200, 10_200)
    clock.jump_wall(1_000)
    assert clock.pop_expired_monotonic() == []
    assert [t.label for t in clock.pop_expired_wall()] == ["lease"]
    assert clock.pop_expired_wall() == []
    clock.schedule_timer("retry", 100)
    clock.jump_wall(-5_000)
    clock.tick(100)
    assert [t.label for t in clock.pop_expired_monotonic()] == ["retry"]


def test_dst_fault_scheduler_partitions_and_crashes() -> None:
    cfg = dst.FaultConfig(reorder_pct=100, duplicate_pct=100, drop_pct=0, max_delay_ms=5)
    sched = dst.FaultScheduler(7, ("a", "b"), config=cfg)
    sched.nodes["a"].durable["k"] = "durable"
    sched.nodes["a"].volatile["temp"] = "ephemeral"
    sched.send("a", "b", "m1")
    sched.send("a", "b", "m2")
    assert sched.deliver_ready() == []
    sched.clock.tick(10)
    assert len(sched.deliver_ready()) >= 2

    sched.set_partition(("a",), ("b",))
    assert sched.is_partitioned("a", "b")
    assert sched.is_partitioned("b", "a")
    sched.send("a", "b", "blocked")
    assert sched.in_flight == []
    sched.heal_partition()
    assert not sched.is_partitioned("a", "b")

    sched.send("a", "b", "lost")
    sched.crash_node("b")
    sched.clock.tick(10)
    assert sched.deliver_ready() == []
    sched.restart_node("b")
    sched.crash_node("missing")
    sched.restart_node("missing")

    sched.crash_node("a")
    assert not sched.nodes["a"].alive
    assert sched.nodes["a"].volatile == {}
    sched.restart_node("a")
    assert sched.nodes["a"].volatile == {"k": "durable"}


def test_dst_scenarios_and_deterministic_replay(tmp_path: Path) -> None:
    clean = dst.run_suite(scenario="all", seeds=6, inject_bug=False)
    assert clean["passed"] is True
    assert clean["total_seeds"] == 12
    assert "ratchet dst: pass" in dst.format_report_text(clean)
    assert dst.write_failing_trace(clean, tmp_path / "none.json") is False
    assert dst.write_failing_trace({}, tmp_path / "empty.json") is False

    clock_fail = dst.run_suite(scenario="clock-skew-bug", seeds=6, inject_bug=True)
    assert clock_fail["passed"] is False
    outcomes = clock_fail["outcomes"]
    assert isinstance(outcomes, list)
    seed = outcomes[0]["failing_seed"]
    assert isinstance(seed, int)
    replay = dst.run_suite(scenario="clock-skew-bug", exact_seed=seed, inject_bug=True)
    assert replay["outcomes"][0]["trace"] == outcomes[0]["trace"]  # type: ignore[index]
    assert f"SEED={seed}" in dst.format_report_text(replay)

    part_fail = dst.run_suite(scenario="simulated-partition-split", seeds=4, inject_bug=True)
    assert part_fail["passed"] is False

    with pytest.raises(dst.DstError):
        dst.run_suite(scenario="unknown", seeds=2)
    with pytest.raises(dst.DstError):
        dst.run_suite(scenario="all", seeds=0)


def test_dst_cli_and_native_delegation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    trace_out = tmp_path / "dst/trace.json"
    assert dst.main(["dst.py", "--offline", "--scenario", "all", "--seeds", "2"]) == 0
    assert "ratchet dst: pass" in capsys.readouterr().out
    assert (
        dst.main(
            [
                "dst.py",
                "--offline",
                "--scenario",
                "clock-skew-bug",
                "--seed",
                "1",
                "--inject-bug",
                "--trace-out",
                str(trace_out),
                "--json",
            ]
        )
        == 1
    )
    payload = json.loads(capsys.readouterr().out)
    assert payload["passed"] is False
    assert payload["outcomes"][0]["failing_seed"] == 1
    assert trace_out.is_file()

    assert dst.main(["dst.py", "--offline", "--scenario", "nope"]) == 1
    assert "unknown DST scenario" in capsys.readouterr().err

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: None)
    assert dst.main(["dst.py", "--scenario", "clock-skew-bug", "--seeds", "2"]) == 0
    capsys.readouterr()

    def fake_native(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="native-dst\n", stderr="warn\n")

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: Path("/fake/ratchet"))
    monkeypatch.setattr(subprocess, "run", fake_native)
    assert dst.main(["dst.py", "--seeds", "2"]) == 0
    captured = capsys.readouterr()
    assert (captured.out, captured.err) == ("native-dst\n", "warn\n")

    def fake_quiet(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="", stderr="")

    monkeypatch.setattr(subprocess, "run", fake_quiet)
    assert dst.main(["dst.py", "--seeds", "2"]) == 0


def test_formal_expression_evaluator_and_proof_scanner() -> None:
    env: dict[str, formal.ExprValue] = {"x": 6, "y": 2, "flag": True, "mode": "ready"}
    assert formal.eval_expr("(x + y) * 2 - 4 / 2 + x % 4", env) == 16
    assert formal.eval_expr("-y", env) == -2
    assert formal.eval_expr("x > y && y < x && x >= 6 && y <= 2", env) is True
    assert formal.eval_expr('mode == "ready" /\\ mode /= "bad"', env) is True
    assert formal.eval_expr("flag == TRUE \\/ !flag || ~false and not false or false", env) is True
    assert formal.eval_expr("x != y", env) is True
    assert formal.eval_expr("x == 6", env) is True

    for bad in (
        "",
        "x +",
        "(x + 1",
        "x 1",
        "@",
        "missing_var",
        "x / 0",
        "x % 0",
        "flag + 1",
        "x && true",
        ")",
    ):
        with pytest.raises(formal.FormalError):
            formal.eval_expr(bad, env)

    clean_proof = "-- sorry\n# admit\n/- sorry\n admit -/\naxiom propext : Prop\n"
    assert formal.scan_proof_text(clean_proof, ("propext",)) == []
    bad_proof = (
        "axiom custom_ax : Prop\ntheorem t : True := by sorry\ntheorem u : True := by admit\n"
    )
    assert len(formal.scan_proof_text(bad_proof, ())) == 3


def test_formal_init_check_cache_and_prove_bite_cli(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert formal.normalize_backend("state-machine-spec") == "state-machine-spec"
    assert formal.normalize_backend("theorem-proof") == "theorem-proof"
    assert formal.normalize_backend("deterministic-sim") == "deterministic-sim"
    with pytest.raises(formal.FormalError):
        formal.normalize_backend("bogus")
    with pytest.raises(formal.FormalError):
        formal.init_formal(tmp_path, name="  ")

    repo = tmp_path / "repo"
    init_cmd = [
        "formal.py",
        "init",
        "--offline",
        "--root",
        str(repo),
        "--backend",
        "state-machine-spec",
        "--name",
        "mutex",
    ]
    assert formal.main(init_cmd) == 0
    assert "formal/manifest.toml" in capsys.readouterr().out
    assert formal.main(init_cmd) == 1
    assert "already exists" in capsys.readouterr().err
    (repo / "formal/manifest.toml").unlink()
    assert formal.main(init_cmd) == 1
    capsys.readouterr()
    assert formal.main([*init_cmd, "--force", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["backend"] == "state-machine-spec"

    assert formal.main(["formal.py", "check", "--offline", "--root", str(repo), "--json"]) == 0
    first = json.loads(capsys.readouterr().out)
    assert first["passed"] is True
    assert first["results"][0]["cached"] is False

    assert formal.main(["formal.py", "check", "--offline", "--root", str(repo)]) == 0
    assert "[cached]" in capsys.readouterr().out

    assert (
        formal.main(
            [
                "formal.py",
                "check",
                "--offline",
                "--root",
                str(repo),
                "--model",
                "mutex",
                "--prove-bite",
                "--json",
            ]
        )
        == 0
    )
    assert json.loads(capsys.readouterr().out)["results"][0]["bite_verified"] is True
    assert (
        formal.main(["formal.py", "check", "--offline", "--root", str(repo), "--model", "missing"])
        == 1
    )
    assert "no matching model" in capsys.readouterr().err


def test_formal_trace_dst_subcommand_and_native_delegation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = tmp_path / "repo"
    formal.init_formal(repo, backend="state-machine-spec", name="mutex")
    (repo / "formal/mutex.toml").write_text(
        "[init]\nx = 0\n"
        '[[action]]\nname = "stay"\nguard = "true"\nupdates = ["x = x"]\n'
        '[[action]]\nname = "bump"\nguard = "true"\n'
        'updates = ["x = x + 1"]\n[[invariant]]\nname = "stay_zero"\nexpr = "x == 0"\n',
        encoding="utf-8",
    )
    trace_file = repo / "out/trace.json"
    assert (
        formal.main(
            [
                "formal.py",
                "check",
                "--offline",
                "--root",
                str(repo),
                "--no-cache",
                "--trace-out",
                str(trace_file),
            ]
        )
        == 1
    )
    fail_out = capsys.readouterr().out
    assert "stateDiagram-v2" in fail_out
    assert "VIOLATES stay_zero" in fail_out
    assert trace_file.is_file()

    stub_file = repo / "out/test_stub.py"
    assert (
        formal.main(
            [
                "formal.py",
                "trace",
                "--offline",
                "--input",
                str(trace_file),
                "--out-test",
                str(stub_file),
            ]
        )
        == 0
    )
    assert "stateDiagram-v2" in capsys.readouterr().out
    assert "def test_formal_counterexample_mutex" in stub_file.read_text(encoding="utf-8")

    assert (
        formal.main(["formal.py", "trace", "--offline", "--input", str(trace_file), "--json"]) == 0
    )
    assert json.loads(capsys.readouterr().out)["invariant"] == "stay_zero"
    assert formal.main(["formal.py", "dst", "--offline", "--scenario", "all", "--seeds", "2"]) == 0
    capsys.readouterr()

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: None)
    assert formal.main(["formal.py", "trace", "--input", str(trace_file)]) == 0
    capsys.readouterr()

    def fake_native(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="native-formal\n", stderr="err\n")

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: Path("/fake/ratchet"))
    monkeypatch.setattr(subprocess, "run", fake_native)
    assert formal.main(["formal.py", "trace", "--input", str(trace_file)]) == 0
    captured = capsys.readouterr()
    assert (captured.out, captured.err) == ("native-formal\n", "err\n")

    def fake_quiet(cmd: Sequence[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(list(cmd), 0, stdout="", stderr="")

    monkeypatch.setattr(subprocess, "run", fake_quiet)
    assert formal.main(["formal.py", "trace", "--input", str(trace_file)]) == 0


def test_formal_proof_dst_and_external_prover_backends(tmp_path: Path) -> None:
    proof_repo = tmp_path / "proof"
    formal.init_formal(proof_repo, backend="theorem-proof", name="arith")
    assert formal.run_check(proof_repo, options=formal.CheckOptions(prove_bite=True))["passed"]

    (proof_repo / "formal/arith.proof").write_text(
        "theorem bad : True := by sorry\n", encoding="utf-8"
    )
    assert not formal.run_check(proof_repo, options=formal.CheckOptions(no_cache=True))["passed"]

    (proof_repo / "formal/arith.proof").write_text(
        "theorem ok : True := by trivial\n", encoding="utf-8"
    )
    (proof_repo / "formal/manifest.toml").write_text(
        'version = 1\n[[model]]\nname = "arith"\nbackend = "theorem-proof"\n'
        'spec = "formal/arith.proof"\ndifferential_cmd = "exit 1"\n',
        encoding="utf-8",
    )
    assert not formal.run_check(proof_repo, options=formal.CheckOptions(no_cache=True))["passed"]
    (proof_repo / "formal/manifest.toml").write_text(
        'version = 1\n[[model]]\nname = "arith"\nbackend = "theorem-proof"\n'
        'spec = "formal/arith.proof"\ndifferential_cmd = "exit 0"\n',
        encoding="utf-8",
    )
    assert formal.run_check(proof_repo, options=formal.CheckOptions(no_cache=True))["passed"]

    dst_repo = tmp_path / "dst"
    formal.init_formal(dst_repo, backend="deterministic-sim", name="sim")
    assert formal.run_check(dst_repo, options=formal.CheckOptions(prove_bite=True))["passed"]
    (dst_repo / "formal/sim.toml").write_text('scenario = "all"\nseeds = 2\n', encoding="utf-8")
    assert formal.run_check(dst_repo, options=formal.CheckOptions(no_cache=True, prove_bite=True))[
        "passed"
    ]
    (dst_repo / "formal/sim.toml").write_text(
        'scenario = "clock-skew-bug"\nseeds = 2\ninject_bug = true\n', encoding="utf-8"
    )
    dst_fail = formal.run_check(dst_repo, options=formal.CheckOptions(no_cache=True))
    assert dst_fail["passed"] is False
    assert formal.write_first_trace(dst_fail, dst_repo / "dst_trace.json") is True
    (dst_repo / "formal/sim.toml").write_text("not = [", encoding="utf-8")
    with pytest.raises(formal.FormalError):
        formal.run_check(dst_repo, options=formal.CheckOptions(no_cache=True))

    ext_repo = tmp_path / "ext"
    formal.init_formal(ext_repo, backend="bounded-checker", name="b")
    ext_ok = formal.run_check(
        ext_repo,
        options=formal.CheckOptions(
            prover_cmd_override="printf 'states=25 depth=3'", no_cache=True
        ),
    )
    assert ext_ok["passed"] is True
    assert ext_ok["results"][0]["states_explored"] == 25  # type: ignore[index]
    assert formal.write_first_trace(ext_ok, ext_repo / "no_trace.json") is False

    ext_fail = formal.run_check(
        ext_repo,
        options=formal.CheckOptions(
            prover_cmd_override=(
                "printf 'Error: Invariant Cap is violated.\\n"
                "State 1: <Initial predicate>\\n/\\\\ x = 0\\n"
                "State 2: <Step>\\n/\\\\ x = 9\\n'; exit 1"
            ),
            no_cache=True,
        ),
    )
    assert ext_fail["results"][0]["violated_invariant"] == "Cap"  # type: ignore[index]

    ext_plain = formal.run_check(
        ext_repo,
        options=formal.CheckOptions(prover_cmd_override="printf 'crash'; exit 1", no_cache=True),
    )
    assert ext_plain["results"][0]["violated_invariant"] == "external_prover_failure"  # type: ignore[index]


def test_formal_manifest_spec_cache_and_trace_edge_cases(tmp_path: Path) -> None:
    ext_repo = tmp_path / "vacuous"
    formal.init_formal(ext_repo, backend="state-machine-spec", name="b")
    (ext_repo / "formal/manifest.toml").write_text(
        'version = 1\n[[model]]\nname = "b"\nbackend = "state-machine-spec"\n'
        'spec = "formal/b.toml"\nplanted_fault_spec = "formal/b.toml"\n',
        encoding="utf-8",
    )
    vacuous = formal.run_check(
        ext_repo, options=formal.CheckOptions(no_cache=True, prove_bite=True)
    )
    assert vacuous["passed"] is False
    assert vacuous["results"][0]["bite_verified"] is False  # type: ignore[index]

    (ext_repo / ".ratchet/formal-cache.json").write_text("{bad", encoding="utf-8")
    assert formal.load_cache(ext_repo) == {}
    (ext_repo / ".ratchet/formal-cache.json").write_text("{}", encoding="utf-8")
    assert formal.load_cache(ext_repo) == {}

    spec_init_fail = formal.parse_toml_spec(
        '[init]\nx = 5\n[[invariant]]\nname = "small"\nexpr = "x < 2"\n', 10
    )
    assert formal.run_bfs_check("m", spec_init_fail)["passed"] is False
    spec_min_fail = formal.parse_toml_spec(
        'max_states = true\n[init]\nx = 0\n[[invariant]]\nname = "ok"\nexpr = "x == 0"\n', 10
    )
    assert formal.run_bfs_check("m", spec_min_fail, min_states=5)["passed"] is False
    spec_capped = formal.parse_toml_spec(
        'max_states = 2\n[init]\nx = 0\n[[action]]\nname = ""\nguard = "true"\n'
        'updates = ["x = x + 1"]\n[[invariant]]\nname = "ok"\nexpr = "x >= 0"\n',
        2,
    )
    assert formal.run_bfs_check("m", spec_capped)["states_explored"] == 2

    for bad_manifest in (
        "not = [",
        "version = 1\n",
        "model = [1]\n",
        '[[model]]\nbackend = "state-machine-spec"\nspec = "a"\n',
        '[[model]]\nname = "a"\nbackend = "state-machine-spec"\n',
        '[[model]]\nname = "a"\nbackend = "state-machine-spec"\nspec = "a"\nmirrors = "x"\n',
        '[[model]]\nname = "a"\nbackend = "state-machine-spec"\nspec = "a"\nmirrors = [1]\n',
    ):
        with pytest.raises(formal.FormalError):
            formal.parse_manifest(bad_manifest)
    with pytest.raises(formal.FormalError):
        formal.load_manifest(tmp_path / "missing/manifest.toml")

    for bad_spec in (
        "not = [",
        "max_states = 1\n",
        "[init]\nx = [1]\n",
        'action = "bad"\n[init]\nx = 0\n[[invariant]]\nname = "i"\nexpr = "true"\n',
        'action = [1]\n[init]\nx = 0\n[[invariant]]\nname = "i"\nexpr = "true"\n',
        (
            '[init]\nx = 0\n[[action]]\nname = "a"\nupdates = ["no_eq"]\n'
            '[[invariant]]\nname = "i"\nexpr = "true"\n'
        ),
        (
            '[init]\nx = 0\n[[action]]\nname = "a"\nupdates = [" = 1"]\n'
            '[[invariant]]\nname = "i"\nexpr = "true"\n'
        ),
        "[init]\nx = 0\n",
        "invariant = [1]\n[init]\nx = 0\n",
        '[init]\nx = 0\n[[invariant]]\nname = "i"\nexpr = ""\n',
    ):
        with pytest.raises(formal.FormalError):
            formal.parse_toml_spec(bad_spec, 10)

    parsed_q = formal.parse_trace('{"states":[{"x":0},{"x":2}]}')
    assert len(parsed_q["steps"]) == 2  # type: ignore[arg-type]
    parsed_seeded = formal.parse_trace(
        '{"model":"---","invariant":"inv","seed":9,"steps":[1,{"action":"a","state":"raw"}]}'
    )
    assert "seed = 9" in formal.render_regression_stub(parsed_seeded)
    for bad_trace in ("", "{bad", "[]", "{}", '{"steps":[1]}', "no states here"):
        with pytest.raises(formal.FormalError):
            formal.parse_trace(bad_trace)

    sample_binding = "## Formal verification\n- Mirrors: `src/**`\n- Synced: `abc`\n"
    assert formal_model.read(sample_binding) is not None


def test_native_cli_formal_and_dst_parity(tmp_path: Path) -> None:
    native = _native_bin()
    if native is None:
        return
    repo = tmp_path / "native-repo"
    repo.mkdir()
    subprocess.run(  # noqa: S603
        [str(native), "formal", "init", "--backend", "tla", "--name", "mutex"],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    )
    first = subprocess.run(  # noqa: S603
        [str(native), "formal", "check", "--json"],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    )
    assert json.loads(first.stdout)["results"][0]["cached"] is False
    second = subprocess.run(  # noqa: S603
        [str(native), "formal", "check", "--json"],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    )
    assert json.loads(second.stdout)["results"][0]["cached"] is True

    dst_proc = subprocess.run(  # noqa: S603
        [str(native), "formal", "dst", "--scenario", "all", "--seeds", "4", "--json"],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    )
    assert json.loads(dst_proc.stdout)["passed"] is True
