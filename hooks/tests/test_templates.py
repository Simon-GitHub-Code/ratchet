import contextlib
import io
import itertools
import json
import os
import random
import re
import shlex
import shutil
import subprocess
import sys
import textwrap
import tomllib
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import pytest

import change_size
import conformance
import justfile_text
import merge_ready
import parallel
import pins
import plugin_pin
import schedule
import suites as suites_module
import with_service
from tests import repos
from tests.ratchet_shim import write_shim

TEMPLATES = Path(__file__).resolve().parents[2] / "skills/adopt/templates"
PLUGIN_ROOT = TEMPLATES.parents[2]
ADOPT = (TEMPLATES.parent / "SKILL.md").read_text(encoding="utf-8")
JUSTFILE = (TEMPLATES / "justfile").read_text(encoding="utf-8")
BINDING = (TEMPLATES / "docs/process/binding.md").read_text(encoding="utf-8")
MERGE = (TEMPLATES / ".github/workflows/merge.yml").read_text(encoding="utf-8")
WEEKLY = (TEMPLATES / ".github/workflows/weekly.yml").read_text(encoding="utf-8")
WORKFLOWS = {
    name: (TEMPLATES / ".github/workflows" / name).read_text(encoding="utf-8")
    for name in ("ci.yml", "deep.yml")
}
SHARDS_STEP = re.compile(r"      - id: shards\n        run: \|\n((?:          .*\n)+)")


def gate_list(name: str) -> list[str]:
    just = shutil.which("just")
    if just is None:
        pytest.skip("just is not installed")
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [just, "--justfile", str(TEMPLATES / "justfile"), "--evaluate", name],
        capture_output=True,
        text=True,
        check=True,
    )
    return done.stdout.split()


def suites_of(binding: str) -> tuple[list[suites_module.Suite] | None, list[str]]:
    return suites_module.parse(binding)


def recipe(name: str) -> str:
    match = re.search(
        rf"^{name}(?: [*+]\w+)?:(?: _plugin)?\n((?:    .*\n)+)", JUSTFILE, re.MULTILINE
    )
    assert match, name
    return match.group(1)


def shards(
    binding: str, tmp_path: Path, workflow: str, *, justfile: str = JUSTFILE
) -> tuple[int, dict[str, str], str]:
    step = SHARDS_STEP.search(WORKFLOWS[workflow])
    bash = shutil.which("bash")
    assert step, workflow
    assert bash
    (tmp_path / "docs/process").mkdir(parents=True, exist_ok=True)
    (tmp_path / "docs/process/binding.md").write_text(binding, encoding="utf-8")
    (tmp_path / "justfile").write_text(justfile, encoding="utf-8")
    output = tmp_path / "output"
    output.write_text("", encoding="utf-8")
    shim = write_shim(tmp_path / ".shim")
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the script is the template's own
        [bash, "-e", "-c", textwrap.dedent(step.group(1))],
        cwd=tmp_path,
        env={
            **os.environ,
            "GITHUB_OUTPUT": str(output),
            "RATCHET_PLUGIN": str(PLUGIN_ROOT),
            "RATCHET_BIN": str(shim),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    outputs = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
    return done.returncode, outputs, done.stdout


def needs_just() -> None:
    if shutil.which("just") is None:
        pytest.skip("just is not installed")


def test_ci_runs_tier_1_as_the_proof_and_one_job_for_every_other_gate(tmp_path: Path) -> None:
    needs_just()
    code, outputs, _ = shards(BINDING, tmp_path, "ci.yml")
    assert code == 0
    assert (json.loads(outputs["tier1"]), json.loads(outputs["tier1_long"])) == (
        ["rest"],
        gate_list("tier1_sharded"),
    )
    assert gate_list("tier1_jobs") == [*gate_list("tier1_sharded"), "rest"]
    assert "gate: ${{ fromJSON(needs.shape.outputs.tier1) }}" in WORKFLOWS["ci.yml"]
    assert 'just ci-job "${{ matrix.gate }}"' in WORKFLOWS["ci.yml"]
    assert "needs: [tier0" not in WORKFLOWS["ci.yml"], "tier 1 starts beside tier 0"


@pytest.mark.parametrize(("workflow", "tier"), [("deep.yml", "tier2")])
def test_ci_runs_every_gate_of_its_tier_once(workflow: str, tier: str, tmp_path: Path) -> None:
    needs_just()
    code, outputs, _ = shards(BINDING, tmp_path, workflow)
    assert code == 0
    plain, long = json.loads(outputs[tier]), json.loads(outputs[f"{tier}_long"])
    assert long == gate_list(f"{tier}_sharded")
    assert sorted([*plain, *long]) == sorted(gate_list(f"{tier}_gates"))
    assert f"gate: ${{{{ fromJSON(needs.shape.outputs.{tier}) }}}}" in WORKFLOWS[workflow]
    assert f"gate: ${{{{ fromJSON(needs.shape.outputs.{tier}_long) }}}}" in WORKFLOWS[workflow]


def test_no_workflow_keeps_a_gate_list_of_its_own() -> None:
    for name, text in WORKFLOWS.items():
        assert not re.search(r"^ +gate: \[", text, re.MULTILINE), name


@pytest.mark.parametrize(("workflow", "tier"), [("ci.yml", "tier1"), ("deep.yml", "tier2")])
def test_a_tier_with_no_long_gate_skips_its_long_job_rather_than_an_empty_matrix(
    workflow: str, tier: str, tmp_path: Path
) -> None:
    needs_just()
    emptied = f'{tier}_sharded := ""'
    none = re.sub(rf'^{tier}_sharded := ".*"$', emptied, JUSTFILE, flags=re.MULTILINE)
    assert none != JUSTFILE
    code, outputs, _ = shards(BINDING, tmp_path, workflow, justfile=none)
    assert (code, outputs[f"{tier}_long"]) == (0, "[]")
    assert re.search(
        rf"^    if: .*needs\.shape\.outputs\.{tier}_long != '\[\]'(?: \}}\}})?$",
        WORKFLOWS[workflow],
        flags=re.MULTILINE,
    )


@pytest.mark.parametrize("workflow", sorted(WORKFLOWS))
def test_the_long_gates_run_one_job_per_shard_the_binding_counts(
    workflow: str, tmp_path: Path
) -> None:
    text = WORKFLOWS[workflow]
    if workflow == "ci.yml":
        assert "include: ${{ fromJSON(needs.shape.outputs.tier1_long_matrix) }}" in text
        assert "SHARD: ${{ matrix.shard }}" in text
        assert "SHARDS: ${{ matrix.shards }}" in text
    else:
        assert "shard: ${{ fromJSON(needs.shape.outputs.shards) }}" in text
        assert "SHARD: ${{ matrix.shard }}" in text
        assert "SHARDS: ${{ needs.shape.outputs.count }}" in text
    needs_just()
    code, outputs, _ = shards(BINDING, tmp_path, workflow)
    assert (code, outputs["count"], outputs["list"]) == (0, "1", "[1]")
    four = BINDING.replace("- Shards: 1", "- Shards: 4")
    code, outputs, _ = shards(four, tmp_path, workflow)
    assert (code, outputs["count"], outputs["list"]) == (0, "4", "[1,2,3,4]")
    for unreadable in ("- Shards: 0", "- Shards: a few", "- Shards: 2 for now"):
        code, _, said = shards(BINDING.replace("- Shards: 1", unreadable), tmp_path, workflow)
        assert code == 1, unreadable
        assert said == "docs/process/binding.md: no '- Shards: N' line\n"


def dry_run(recipe_name: str, justfile: Path = TEMPLATES / "justfile") -> str:
    just = shutil.which("just")
    assert just
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [just, "--justfile", str(justfile), "--dry-run", recipe_name],
        env={**os.environ, "RATCHET_PLUGIN": "/plugin"},
        capture_output=True,
        text=True,
        check=True,
    )
    return " ".join(done.stderr.split())


PIN_CALL = re.compile(r'"\$RATCHET_BIN"\s+plugin-pin')
RUNNER = '"$RATCHET_BIN" check --runner'


@pytest.mark.parametrize(
    ("name", "lists", "flag", "first_list"),
    [
        ("tier0", ["tier0_gates"], "", ""),
        ("tier0-tree", ["tier0_tree_gates"], "", ""),
        ("tier0-staged", ["tier0_staged_gates"], "--fail-fast", "tier0_fast_gates"),
        ("tier1", ["tier1_gates"], "", ""),
        ("tier2", ["tier2_gates"], "", ""),
        ("check", ["tier0_gates", "tier1_gates"], "--budget loop", "tier0_gates"),
        ("check-fast", ["tier0_gates", "tier1_gates"], "--budget loop --fail-fast", "tier0_gates"),
        ("check-push", ["tier0_gates", "push_gates"], "--partial", "tier0_gates"),
        ("check-deep", ["tier0_gates", "tier1_gates", "tier2_gates"], "", "tier0_gates"),
    ],
)
def test_every_tier_runs_its_gates_at_once_through_the_runner(
    name: str, lists: list[str], *, flag: str, first_list: str
) -> None:
    needs_just()
    pin, runner, gates = dry_run(name).partition(RUNNER)
    said = runner + gates
    assert PIN_CALL.search(pin), "the pin is judged before any gate"
    assert runner
    assert ("--fail-fast" in said) is ("--fail-fast" in flag)
    assert ("--budget loop" in said) is ("--budget loop" in flag)
    assert ("--partial" in said) is ("--partial" in flag)
    if first_list:
        assert f"--first {' '.join(gate_list(first_list))}" in said
    else:
        assert "--first " not in said
    assert "--report .ratchet/timing.jsonl" in said
    assert said.endswith(" -- " + " ".join(gate for item in lists for gate in gate_list(item)))


def test_tier_zero_is_the_tree_gates_and_the_history_gate() -> None:
    assert gate_list("tier0_gates") == [*gate_list("tier0_tree_gates"), "commits"]
    pre_commit = recipe("pre-commit")
    assert "just tier0-staged" in pre_commit
    assert "unset GIT_DIR" in pre_commit
    assert "GIT_INDEX_FILE" not in pre_commit
    assert "fail_fast: true" in (TEMPLATES / ".pre-commit-config.yaml").read_text(encoding="utf-8")
    assert "bind:" in recipe("fmt")
    staged = gate_list("tier0_staged_gates")
    assert set(gate_list("tier0_fast_gates")) <= set(staged)
    expected = [
        {"markers": "markers-staged", "suppressions": "suppressions-staged"}.get(g, g)
        for g in gate_list("tier0_tree_gates")
    ]
    assert staged == expected


def test_hook_lanes_and_staged_recipes_are_configured_independently() -> None:
    needs_just()
    assert "ratchet.hook-jobs" in JUSTFILE
    assert "RATCHET_HOOK_JOBS" in JUSTFILE
    assert "gate suppressions --staged" in recipe("suppressions-staged")
    assert "gate markers --staged" in recipe("markers-staged")
    just = shutil.which("just")
    assert just
    env = {**os.environ, "RATCHET_HOOK_JOBS": "2", "RATCHET_JOBS": "7"}
    hook_jobs = subprocess.run(  # noqa: S603
        [just, "--justfile", str(TEMPLATES / "justfile"), "--evaluate", "hook_jobs"],
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    jobs = subprocess.run(  # noqa: S603
        [just, "--justfile", str(TEMPLATES / "justfile"), "--evaluate", "jobs"],
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    assert (hook_jobs.stdout.strip(), jobs.stdout.strip()) == ("2", "7")


def test_every_listed_gate_is_a_recipe_and_a_sharded_gate_is_listed() -> None:
    defined = set(re.findall(r"^([a-z][a-z0-9-]*)(?: [^:\n]*)?:", JUSTFILE, re.MULTILINE))
    listed = [g for tier in ("tier0_gates", "tier1_gates", "tier2_gates") for g in gate_list(tier)]
    assert len(set(listed)) == len(listed), "one run holds a gate once"
    assert set(listed) <= defined
    assert set(gate_list("tier0_staged_gates")) <= defined
    assert set(gate_list("tier1_sharded")) <= set(gate_list("tier1_gates"))
    assert set(gate_list("tier2_sharded")) <= set(gate_list("tier2_gates"))


def test_a_serial_group_is_declared_per_tier_and_empty_until_the_stack_needs_one(
    tmp_path: Path,
) -> None:
    needs_just()
    assert 'serial0 := ""' in JUSTFILE
    bound = tmp_path / "justfile"
    bound.write_text(
        JUSTFILE.replace(
            'serial1 := "--serial coverage mutation-changed"',
            'serial1 := "--serial coverage diff-coverage"',
        ),
        encoding="utf-8",
    )
    assert " --serial coverage diff-coverage -- " in dry_run("check", bound)
    assert " --serial coverage diff-coverage -- " in dry_run("tier1", bound)
    assert "--serial" not in dry_run("tier0", bound)


def test_the_gates_seen_to_starve_each_other_never_run_side_by_side_in_any_run_of_tiers() -> None:
    needs_just()
    seen = {"coverage", "mutation-changed", "mutation", "test-stability"}
    tiers = [gate_list(f"tier{n}_gates") for n in range(3)]
    groups = [
        [
            group.split()
            for group in " ".join(gate_list(f"serial{n}")).split("--serial")
            if group.split()
        ]
        for n in range(3)
    ]
    alone = set(gate_list("alone")[1:])
    for joined in ((1,), (2,), (0, 1), (0, 1, 2)):
        gates = [gate for n in joined for gate in tiers[n]]
        serial = [group for n in joined for group in groups[n]]
        units = parallel.plan(gates, serial, frozenset(alone & set(gates)))
        beside = [unit for unit in units if seen & set(unit)]
        assert len(beside) <= 1, (joined, beside)
        assert {"mutation", "test-stability"} & set(gates) <= alone


def test_a_recipe_learns_its_shard_from_the_environment_and_is_whole_without_one() -> None:
    assert 'shard := env_var_or_default("SHARD", "1")' in JUSTFILE
    assert 'shards := env_var_or_default("SHARDS", "1")' in JUSTFILE
    for name in ("suite-report", "mutation-changed", "mutation", "e2e"):
        assert "shard {{shard}} of {{shards}}" in recipe(name), name
    for gate in ("test", "coverage", "diff-coverage", "test-counts"):
        assert f"ci report --reader {gate}" in recipe(gate), f"{gate} reads the shared suite report"
    body = recipe("coverage")
    assert 'report="$(' in body, "coverage keeps report exit status"
    assert "--reader coverage --path " in body, "coverage asks for its path"
    assert (
        '&& {{ratchet_cli}} quality coverage-groups --report "$report" --check-unrecorded' in body
    )
    assert "--report coverage.xml" not in recipe("coverage")
    assert "test_runner" in recipe("suite-report"), "the producer runs the runner adoption set up"


def test_a_gate_that_requests_routes_boots_with_the_flags_due_for_removal_on() -> None:
    assert re.search(r'^flags_on := "bind: NAME=VALUE, ', JUSTFILE, re.MULTILINE)
    assert "probed := booted + ' --env \"' + flags_on + '\"'" in JUSTFILE
    assert "ratchet gate flags --temporary" in JUSTFILE
    for name in ("api-deep", "dast", "pentest", "load"):
        assert "booted through probed" in recipe(name), name
    for name in ("smoke", "telemetry-e2e"):
        assert "probed" not in recipe(name), f"{name} judges the defaults, which are what ships"


def test_the_three_service_gates_arrive_bound_to_the_shipped_scripts() -> None:
    assert "ci with-service --boot ' + quote(boot) + ' --ready ' + quote(ready)" in JUSTFILE
    assert recipe("smoke").strip() == "{{booted}}"
    assert recipe("load-smoke").startswith("    {{probed}} -- {{ratchet_cli}} ")
    assert 'quality load-smoke --url "bind: METHOD URL' in recipe("load-smoke")
    assert "{{ready}}" not in recipe("load-smoke"), "readiness alone overlaps nothing a user asks"
    assert 'telemetry-sink --service "{{service}}" -- {{booted}} --' in recipe("telemetry-e2e")
    for name in ("boot", "ready", "service", "test_runner"):
        assert re.search(rf'^{name} := "bind: ', JUSTFILE, re.MULTILINE), name
    for question, cmd in (
        ("starts and answers", "ratchet ci with-service"),
        ("load smoke", "ratchet quality load-smoke"),
        ("telemetry arrives", "ratchet telemetry-sink"),
    ):
        assert f"\n| {question} | `ratchet` plugin `{cmd}`" in BINDING


def all_recipes() -> set[str]:
    just = shutil.which("just")
    assert just
    done = subprocess.run(  # noqa: S603 # -- a fixed argv, no shell
        [just, "--justfile", str(TEMPLATES / "justfile"), "--summary"],
        capture_output=True,
        text=True,
        check=True,
    )
    return set(done.stdout.split())


def run_template(tmp_path: Path, settings: dict[str, str], *words: str) -> str:
    just = shutil.which("just")
    assert just
    sets = [word for name, value in settings.items() for word in ("--set", name, value)]
    done = subprocess.run(  # noqa: S603 # -- a fixed argv, no shell
        [just, "--justfile", str(TEMPLATES / "justfile"), *sets, *words],
        cwd=tmp_path,
        env={**os.environ, "RATCHET_PLUGIN": "/plugin"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr
    return done.stdout


def test_the_change_size_ceiling_is_there_before_the_first_feature_and_its_first_slice_fits(
    tmp_path: Path,
) -> None:
    path = TEMPLATES / "quality/thresholds.toml"
    ceiling = tomllib.loads(path.read_text(encoding="utf-8"))["ceilings"]["change"]
    assert ceiling == {"decision_points": 100, "architecture_parts": 4}
    (tmp_path / "quality").mkdir()
    shutil.copy(path, tmp_path / "quality/thresholds.toml")
    assert change_size.ceilings(tmp_path) == change_size.Ceilings(
        decision_points=100, architecture_parts=4
    ), "the gate reads the template's ceilings"


def test_the_binding_template_has_a_test_paths_row_the_gate_finds_unfilled() -> None:
    text = (TEMPLATES / "docs/process/binding.md").read_text(encoding="utf-8")
    assert "## Test paths\n" in text
    assert "- Tests: <" in text, "adoption fills the placeholder"


def test_start_runs_the_deliverable_on_its_port_and_says_where_to_open_it(tmp_path: Path) -> None:
    needs_just()
    server = {"boot": "echo started on {port}", "ready": "http://127.0.0.1:{port}/", "port": "3000"}
    out = run_template(tmp_path, server, "start")
    assert "open http://127.0.0.1:3000/ once it is up" in out
    assert "started on 3000" in out
    assert "{port}" not in out


def test_start_hands_a_tool_with_no_address_the_words_after_it(tmp_path: Path) -> None:
    needs_just()
    out = run_template(tmp_path, {"boot": "echo cli", "ready": "none"}, "start", "--version")
    assert "cli --version" in out
    assert "open " not in out, "no address to open"


def test_start_gives_the_port_to_the_whole_boot_line_as_the_gates_do(tmp_path: Path) -> None:
    needs_just()
    boot = {"boot": "true && sh -c 'echo port is $PORT'", "ready": "none", "port": "3000"}
    assert "port is 3000" in run_template(tmp_path, boot, "start")


@pytest.mark.parametrize(
    "ready",
    [
        "http://127.0.0.1:{port}/health",
        "https://[::1]:{port}/",
        "http://localhost/",
        "http://user:secret@127.0.0.1:{port}/",
        "http://user@[::1]:{port}/x?y=1",
        "http://LOCALHOST:{port}/",
        "http://Example.TEST/",
        "http://127.0.0.1?a=b@c",
    ],
)
def test_start_gives_the_ready_urls_host_as_the_gates_do(tmp_path: Path, ready: str) -> None:
    needs_just()
    host = with_service.host_of(ready.replace("{port}", "3000"))
    boot = {"boot": 'echo "on {host}:{port} with ${HOST-nothing}"', "ready": ready, "port": "3000"}
    assert f"on {host}:3000 with nothing" in run_template(tmp_path, boot, "start")


def test_start_leaves_host_as_written_when_nothing_answers_a_url(tmp_path: Path) -> None:
    needs_just()
    boot = {"boot": 'echo "on {host}:{port}"', "ready": "none", "port": "3000"}
    assert "on {host}:3000" in run_template(tmp_path, boot, "start")


def test_the_example_boot_line_hands_the_deliverable_its_address_and_port() -> None:
    boot = next(line for line in JUSTFILE.splitlines() if line.startswith("boot := "))
    assert "{host}" in boot
    assert "{port}" in boot


SERVE = f"{sys.executable} -m http.server --bind 127.0.0.1"


@pytest.mark.parametrize(
    ("boot", "port"),
    [
        (f"exec {SERVE} {{port}}", None),
        (f"exec {SERVE} $PORT", None),
        (f"exec {SERVE} $PORT", "1"),
        (f'exec "{sys.executable}" -m http.server --bind 127.0.0.1 "$PORT"', None),
        (f'exec "{sys.executable}" -m http.server --bind {{host}} {{port}}', None),
    ],
    ids=["the placeholder", "PORT", "PORT set to another port", "a double quote", "the host"],
)
def test_smoke_boots_a_deliverable_on_the_port_the_gate_picked(
    tmp_path: Path, boot: str, port: str | None
) -> None:
    out = smoke(tmp_path, ["--set", "boot", boot], port)
    assert "with_service: green" in out
    assert "note:" not in out, "the deliverable listens on loopback alone"


def smoke(tmp_path: Path, sets: list[str], port: str | None = None) -> str:
    just = shutil.which("just")
    if just is None:
        pytest.skip("just is not installed")
    copy = repos.installed_copy()
    pin = f"- Ratchet plugin: {plugin_pin.version_of(copy)} at {'1' * 40}"
    binding = tmp_path / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text(f"{pin} tree {plugin_pin.copy_tree_id(copy)}\n", encoding="utf-8")
    shim = write_shim(tmp_path / ".shim", copy)
    env = {k: v for k, v in os.environ.items() if k != "PORT"} | {
        "RATCHET_PLUGIN": str(copy),
        "RATCHET_BIN": str(shim),
    }
    sets = [*sets, "--set", "ready", "http://127.0.0.1:{port}/"]
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [just, "--justfile", str(TEMPLATES / "justfile"), "-d", str(tmp_path), *sets, "smoke"],
        cwd=tmp_path,
        env=env | ({"PORT": port} if port else {}),
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr
    return done.stdout + done.stderr


@pytest.mark.parametrize(
    ("sets", "said"),
    [
        ([], "with_service: note: the product listened on 0.0.0.0:"),
        (["--set", "listens", "0.0.0.0"], "when it first answered, as declared"),  # noqa: S104 # -- the declared address under test
    ],
    ids=["nothing declared", "declared"],
)
def test_smoke_passes_the_addresses_listens_declares(
    tmp_path: Path, sets: list[str], said: str
) -> None:
    boot = f"exec {sys.executable} -m http.server --bind 0.0.0.0 {{port}}"
    out = smoke(tmp_path, ["--set", "boot", boot, *sets])
    assert said in out, out
    assert "with_service: green" in out


@pytest.mark.parametrize(
    ("files", "ran"),
    [(["a.test.ts", "b.test.ts"], "ran a.test.ts b.test.ts"), ([], "ran")],
    ids=["the files named", "every test with none"],
)
def test_test_files_runs_the_runner_over_the_files_named(
    tmp_path: Path, files: list[str], ran: str
) -> None:
    needs_just()
    out = run_template(tmp_path, {"test_runner": "echo ran"}, "test-files", *files)
    assert out.strip() == ran


def test_start_and_test_files_are_entry_points_and_in_no_tier() -> None:
    needs_just()
    lists = (
        "tier0_gates",
        "tier0_tree_gates",
        "tier0_staged_gates",
        "tier1_gates",
        "tier2_gates",
        "tier1_sharded",
        "tier2_sharded",
        "weekly_gates",
    )
    for name in lists:
        assert not {"check-push", "start", "test-files", "ui-preview"} & set(gate_list(name)), name
    assert {"check-push", "start", "test-files", "ui-preview"} <= all_recipes()
    assert set(gate_list("push_gates")) <= set(gate_list("tier1_gates"))


def entry_point_blocks() -> tuple[list[str], list[list[str]]]:
    section = BINDING.split("\n## Entry points\n", 1)[1].split("\n## ", 1)[0]
    blocks = section.strip().split("\n\n")
    tables = [block.splitlines()[2:] for block in blocks if block.startswith("|")]
    return [block for block in blocks if not block.startswith("|")], tables


def test_every_entry_point_the_binding_names_is_a_recipe_of_the_justfile() -> None:
    needs_just()
    rows = [row for table in entry_point_blocks()[1] for row in table]
    row = re.compile(r"^\| [^|]+ \| `just ([a-z][a-z0-9-]*)[^`]*` \|$", re.MULTILINE)
    named = row.findall("\n".join(rows))
    assert len(named) == len(rows), "every row of the tables is read"
    assert set(named) <= all_recipes(), set(named) - all_recipes()


def test_the_binding_says_which_entry_points_the_conformance_gate_requires() -> None:
    paragraphs, tables = entry_point_blocks()
    names = [[row.split("|")[1].strip() for row in table] for table in tables]
    assert set(names[0]) == set(conformance.ENTRY_POINTS), "the first table is what it requires"
    assert len(names[0]) == len(conformance.ENTRY_POINTS), "each once"
    assert len(paragraphs) == len(tables) == 2, "a paragraph above each table"
    (intro, between), (gated_names, convenience_names) = paragraphs, names
    assert not set(convenience_names) & set(conformance.ENTRY_POINTS), (
        "the second, nothing it requires"
    )
    assert set(gated_names + convenience_names) <= set(conformance.template_rows())
    assert "every entry point of the first table below" in intro
    assert "the conformance gate requires each" in intro
    assert "which no gate requires or runs" in between
    for name in convenience_names:
        assert f"`{name}" in between, name
        assert f"`{name}" not in intro, name


def test_the_binding_names_the_tests_every_role_writes_and_how_they_run() -> None:
    tests = BINDING.split("\n## Tests\n", 1)[1].split("\n## ", 1)[0]
    assert "just test-files" in tests


def test_the_ci_templates_are_green_on_the_pins_gate() -> None:
    for name in ("ci.yml", "deep.yml", "weekly.yml"):
        path = f".github/workflows/{name}"
        text = (TEMPLATES / path).read_text(encoding="utf-8")
        assert pins.check_workflow(path, text) == [], name
        assert pins.check_images(path, text) == [], name
        assert 'repository: Simon-GitHub-Code/ratchet, ref: "<ratchet-sha>"' in text
        assert "RATCHET_PLUGIN: ${{ github.workspace }}/ratchet" in text


def test_ci_reports_tier0_and_tier1_ceilings_on_every_event_and_caches_timing_log() -> None:
    ci, deep = WORKFLOWS["ci.yml"], WORKFLOWS["deep.yml"]
    assert "  OVER:" not in ci
    assert '"$OVER"' not in ci
    assert ci.count("ci budget tier0 --over report --report") == 1
    assert ci.count('ci budget "${{ matrix.gate }}" --tier tier1 --over report --report') == 2
    assert ci.count("ci budget") == 3
    for job_name in ("tier0", "tier1", "tier1-long"):
        after_head = ci.split(f"\n  {job_name}:\n", 1)[1]
        section = re.split(r"\n  (?=[A-Za-z_][\w-]*:)", after_head, maxsplit=1)[0]
        assert (
            ".ratchet/timing.jsonl"
            in section.split("uses: actions/cache@", 1)[1].split("key:", 1)[0]
        )
    assert deep.count('ci budget "${{ matrix.gate }}" --tier tier2 --report') == 2
    assert "--over" not in deep, "the nightly and the default branch block"
    assert deep.count("ci budget") == 2
    for job_name in ("tier2", "tier2-long"):
        after_head = deep.split(f"\n  {job_name}:\n", 1)[1]
        section = re.split(r"\n  (?=[A-Za-z_][\w-]*:)", after_head, maxsplit=1)[0]
        assert (
            ".ratchet/timing.jsonl"
            in section.split("uses: actions/cache@", 1)[1].split("key:", 1)[0]
        )


def test_the_plugins_own_ci_reports_a_ceiling_on_every_event_as_the_template_does() -> None:
    own = (PLUGIN_ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    assert "  OVER:" not in own
    assert own.count("--over report --report") == 6
    assert own.count("budget.py") == 6


def test_budget_recipe_reads_timing_log_with_set_and_runs_gate_without_it(tmp_path: Path) -> None:
    needs_just()
    copy = repos.installed_copy()
    pin = f"- Ratchet plugin: {plugin_pin.version_of(copy)} at {'1' * 40}"
    binding = tmp_path / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text(f"{pin} tree {plugin_pin.copy_tree_id(copy)}\n", encoding="utf-8")
    (tmp_path / "quality").mkdir()
    (tmp_path / "quality/thresholds.toml").write_text("", encoding="utf-8")
    (tmp_path / ".ratchet").mkdir()
    (tmp_path / ".ratchet/timing.jsonl").write_text(
        "".join(
            json.dumps({"key": "bite-all", "seconds": 10.0, "status": "green", "exit": 0}) + "\n"
            for _ in range(5)
        ),
        encoding="utf-8",
    )
    shim = write_shim(tmp_path / ".shim", copy)
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [
            shutil.which("just") or "just",
            "--justfile",
            str(TEMPLATES / "justfile"),
            "-d",
            str(tmp_path),
            "budget",
            "bite-all",
            "--set",
        ],
        cwd=tmp_path,
        env={**os.environ, "RATCHET_PLUGIN": str(copy), "RATCHET_BIN": str(shim)},
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr
    assert "ceilings.seconds.bite-all set to 13" in done.stdout
    assert "no ceiling recorded" not in done.stdout
    assert "just bite-all" not in done.stdout
    no_set = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [
            shutil.which("just") or "just",
            "--justfile",
            str(TEMPLATES / "justfile"),
            "--dry-run",
            "budget",
            "tier0",
        ],
        env={**os.environ, "RATCHET_PLUGIN": "/plugin"},
        capture_output=True,
        text=True,
        check=True,
    )
    assert "-- just tier0" in no_set.stderr


def test_the_plugins_own_checkers_are_held_at_every_line_with_only_tests_omitted() -> None:
    config = tomllib.loads((PLUGIN_ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    coverage = config["tool"]["coverage"]
    assert coverage["report"]["fail_under"] == 100
    assert coverage["run"]["branch"] is True
    assert coverage["run"]["source"] == ["scripts", "hooks", "evals/first-hour/first_hour"]
    assert coverage["run"]["omit"] == [
        "*/hooks/tests/*",
        "*/evals/first-hour/first_hour/drive.py",
    ]
    assert coverage["run"]["patch"] == ["subprocess"]


def test_the_weekly_workflow_is_scheduled_and_may_only_read_and_write_issues() -> None:
    assert "on:\n  schedule:\n" in WEEKLY
    assert "\npermissions:\n  contents: read\n" in WEEKLY
    assert "    permissions:\n      contents: read\n      issues: write\n" in WEEKLY
    assert re.findall(r"^ +([a-z-]+): write$", WEEKLY, re.MULTILINE) == ["issues"]
    assert "        shell: bash\n        run: just weekly 2>&1 | tee weekly.txt\n" in WEEKLY


def test_the_weekly_entry_point_runs_its_gates_one_after_another() -> None:
    needs_just()
    gates = gate_list("weekly_gates")
    assert gates == [
        *("audit-all", "licenses", "drift", "load-soak"),
        *("restore-drill", "prod-probe"),
    ]
    said = dry_run("weekly")
    assert PIN_CALL.search(said)
    assert said.endswith(f"--serial {' '.join(gates)} -- {' '.join(gates)}")


class Clock:
    def __init__(self, seed: int) -> None:
        self.rng = random.Random(seed)  # noqa: S311 # -- a seeded order of finishes, not a secret
        self.now = 0.0
        self.live: dict[str, Any] = {}
        self.events: list[tuple[str, str]] = []

    def monotonic(self) -> float:
        return self.now

    def sleep(self, _seconds: float) -> None:
        self.now += 1
        running = sorted(name for name, gate in self.live.items() if gate.returncode is None)
        if running:
            name = self.rng.choice(running)
            self.live[name].returncode = 0
            self.events.append(("-", name))


class Done:
    def __init__(self) -> None:
        self.returncode: int | None = None
        self.pid = 0

    def poll(self) -> int | None:
        return self.returncode


def runner_argv(name: str) -> list[str]:
    return shlex.split("--runner" + dry_run(name).partition(RUNNER)[2])


def ran_beside(
    monkeypatch: pytest.MonkeyPatch, root: Path, argv: list[str], *, seed: int
) -> tuple[list[tuple[str, str]], str]:
    clock = Clock(seed)

    def launch(_scheduler: parallel.Scheduler, gate: str) -> parallel.Live:
        clock.events.append(("+", gate))
        clock.live[gate] = Done()
        return parallel.Live(gate, clock.live[gate], None, clock.now, tool=False)  # type: ignore[arg-type]

    def collect(gate: parallel.Live, code: int) -> parallel.Finished:
        return parallel.Finished(gate.name, 1.0, code, "")

    monkeypatch.setattr(parallel.Scheduler, "launch", launch)
    monkeypatch.setattr(parallel, "collect", collect)
    monkeypatch.setattr(parallel, "time", clock)
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        assert parallel.main(["parallel.py", "--root", str(root), *argv]) == 0
    return clock.events, out.getvalue()


def at_once(events: list[tuple[str, str]]) -> set[frozenset[str]]:
    running: set[str] = set()
    met: set[frozenset[str]] = set()
    for sign, name in events:
        if sign == "-":
            running.discard(name)
            continue
        met.update(frozenset((name, other)) for other in running)
        running.add(name)
    return met


def kept_apart(argv: list[str]) -> set[frozenset[str]]:
    flags = parallel.build_parser().parse_args(argv[: argv.index("--")])
    gates = argv[argv.index("--") + 1 :]
    apart = {frozenset(pair) for group in flags.serial for pair in itertools.combinations(group, 2)}
    alone = {frozenset((one, other)) for one in flags.alone for other in gates if other != one}
    return apart | alone


def test_every_runner_keeps_what_each_template_recipe_passes_and_nothing_is_said_of_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    needs_just()
    monkeypatch.setenv("RATCHET_JOBS", "4")
    monkeypatch.setenv("RATCHET_HOOK_JOBS", "4")
    stated, bare = tmp_path / "stated", tmp_path / "bare"
    repos.write(stated, "docs/process/binding.md", BINDING)
    bare.mkdir()
    lines = JUSTFILE.split("\n")
    names = [
        block.name
        for block in justfile_text.blocks(lines)
        if any(
            runner in "\n".join(lines[block.head + 1 : block.end])
            for runner in ("{{parallel}}", "{{hook_parallel}}")
        )
    ]
    assert {"check", "check-deep", "tier1", "weekly"} <= set(names)
    passed, unread, assumed = schedule.recipes(JUSTFILE)
    proof = schedule.stated(BINDING).joined(passed)
    assert (unread, assumed) == ([], [])
    for name in names:
        argv = runner_argv(name)
        apart = kept_apart(argv)
        assert apart or name in {"tier0", "tier0-tree", "tier0-staged"}, name
        assert not [pair for pair in apart if proof.beside(*pair)], name
        for seed in range(3):
            events, said = ran_beside(monkeypatch, stated, argv, seed=seed)
            assert events == ran_beside(monkeypatch, bare, argv, seed=seed)[0], (name, seed)
            assert not at_once(events) & apart, (name, seed)
            assert "binding" not in said, said


FAKE_ISSUES = """#!{python}
import os, sys
args = sys.argv[1:]
with open(os.environ["CALLS"], "a") as log:
    log.write(" ".join(args) + "\\n")
if args[:2] == ["issue", "list"]:
    print(os.environ["OPEN_ISSUE"])
"""
ISSUE_STEP = re.compile(
    r"      - name: Open or update.*\n        if: failure\(\)\n"
    r"        run: \|\n((?:          .*\n)+)"
)


def finding(root: Path, open_issue: str) -> tuple[list[str], str]:
    step = ISSUE_STEP.search(WEEKLY)
    bash = shutil.which("bash")
    assert step
    assert bash
    gh = root / "bin/gh"
    gh.parent.mkdir(exist_ok=True)
    gh.write_text(FAKE_ISSUES.format(python=sys.executable), encoding="utf-8")
    gh.chmod(0o755)
    calls = root / "calls"
    calls.write_text("", encoding="utf-8")
    shim = write_shim(root / ".shim")
    env = {
        "PATH": f"{gh.parent}:{os.environ['PATH']}",
        "CALLS": str(calls),
        "OPEN_ISSUE": open_issue,
        "RUN": "https://forge.example/run/1",
        "RATCHET_PLUGIN": str(PLUGIN_ROOT),
        "RATCHET_BIN": str(shim),
    }
    subprocess.run(  # noqa: S603 # -- a fixed argv; the script is the template's own
        [bash, "-e", "-c", textwrap.dedent(step.group(1))],
        cwd=root,
        env=env,
        check=True,
        capture_output=True,
    )
    return calls.read_text(encoding="utf-8").splitlines(), (root / "finding.md").read_text()


def test_a_red_weekly_run_opens_one_issue_and_then_comments_on_it(tmp_path: Path) -> None:
    (tmp_path / "weekly.txt").write_text("parallel: red: licenses\n", encoding="utf-8")
    calls, body = finding(tmp_path, "")
    assert calls[0].startswith("issue list --state open --search")
    assert calls[1:] == ["issue create --title Weekly gates: a finding --body-file finding.md"]
    assert "were red in https://forge.example/run/1" in body
    assert "parallel: red: licenses" in body
    calls, _ = finding(tmp_path, "7")
    assert calls[1:] == ["issue comment 7 --body-file finding.md"]
    (tmp_path / "weekly.txt").unlink()
    _, body = finding(tmp_path, "7")
    assert "the run failed before the gates started" in body


def test_the_issue_carries_the_output_of_each_red_gate_and_not_the_green_gates_that_followed(
    tmp_path: Path,
) -> None:
    noise = "".join(f"a green gate says {n}\n" for n in range(100))
    (tmp_path / "weekly.txt").write_text(
        "parallel: audit-all: started\n==> audit-all <==\nthe audit found CVE-1\n"
        "parallel: audit-all: red (exit 1) in 1.0s\n==> drift <==\n"
        + noise
        + "parallel: drift: green in 4.3s\naudit-all: red (exit 1)\nparallel: red\n",
        encoding="utf-8",
    )
    _, body = finding(tmp_path, "")
    assert "==> audit-all <==\nthe audit found CVE-1\nparallel: audit-all: red (exit 1)" in body
    assert "a green gate says" not in body
    (tmp_path / "weekly.txt").write_text("parallel: red\nsome other runner\n", encoding="utf-8")
    _, body = finding(tmp_path, "")
    assert "some other runner" in body


def test_the_plugin_version_has_one_home_the_binding() -> None:
    text = (TEMPLATES / "docs/adr/0001-adopt-the-ratchet-method.md").read_text(encoding="utf-8")
    assert "\n- Ratchet plugin: <X.Y.Z> at <ratchet-sha> tree <ratchet-tree-id>\n" in BINDING
    assert "<X.Y.Z>" not in text
    assert "<ratchet-sha>" not in text
    assert "https://github.com/Simon-GitHub-Code/ratchet" in text


def pin_recipe(
    root: Path, plugin: Path, *, shim: Path | None = None, isolated: bool = False
) -> tuple[int, str]:
    just = shutil.which("just")
    assert just
    if isolated:
        env = {
            "PATH": "/usr/bin:/bin",
            "HOME": str(root),
            "RATCHET_PLUGIN": str(plugin),
            "RATCHET_BIN": "",
            "RATCHET_NO_DOWNLOAD": "1",
        }
    else:
        env = {
            **os.environ,
            "RATCHET_PLUGIN": str(plugin),
            "RATCHET_BIN": str(shim or write_shim(root / ".shim", plugin)),
        }
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [just, "--justfile", str(TEMPLATES / "justfile"), "-d", str(root), "plugin-pin"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    return done.returncode, done.stdout


def test_a_tier_says_what_to_set_when_no_plugin_is_where_the_justfile_looks(
    tmp_path: Path,
) -> None:
    needs_just()
    code, said = pin_recipe(tmp_path, tmp_path / "absent", isolated=True)
    assert code == 1
    assert "no compiled ratchet binary found: set RATCHET_BIN" in said


def test_a_tier_is_red_until_the_binding_pins_the_plugin_it_runs_from(tmp_path: Path) -> None:
    needs_just()
    version = plugin_pin.version_of(PLUGIN_ROOT)
    binding = tmp_path / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    copy = repos.installed_copy()
    held = plugin_pin.copy_tree_id(copy)
    binding.write_text(
        f"- Ratchet plugin: {version}-other at {'1' * 40} tree {held}\n", encoding="utf-8"
    )
    code, said = pin_recipe(tmp_path, copy)
    assert (code, said.splitlines()[-1]) == (1, "plugin-pin: red")
    commit = plugin_pin.commit_of(copy) or "1" * 40
    binding.write_text(f"- Ratchet plugin: {version} at {commit} tree {held}\n", encoding="utf-8")
    code, said = pin_recipe(tmp_path, copy)
    assert (code, said.splitlines()[-1]) == (0, "plugin-pin: green")


def test_adopt_names_the_records_skill_and_the_owner_s_steps() -> None:
    assert "mattpocock-skills:grilling" not in ADOPT
    assert "`/mattpocock-skills:grill-with-docs`" in ADOPT
    assert "`mattpocock-skills:domain-modeling`" in ADOPT
    assert "Run `mattpocock-skills:grill-with-docs`" not in ADOPT
    assert "do not create `DESIGN.md`" in ADOPT
    assert "run `just hooks-install`" in ADOPT
    assert "An `owner:` line" in ADOPT
    assert "`git config --unset core.hooksPath`" not in ADOPT
    assert "exempts a range made only of such commits" in ADOPT
    assert 'ref: "<ratchet-sha>"' in ADOPT


FAKE_GH = """#!{python} -S
import json, os, subprocess, sys
def path_of(args):
    return " ".join(a for a in args if a.startswith("repos/"))
args = sys.argv[1:]
world = json.load(open(os.environ["WORLD"]))
with open(os.environ["CALLS"], "a") as log:
    log.write(" ".join(args) + "\\n")
fields = dict(a.split("=", 1) for a in args if "=" in a)
for a in args:
    if a.startswith("body=@"):
        with open(os.environ["CALLS"] + ".bodies", "a") as bodies:
            bodies.write(path_of(args) + "\\n" + open(a[6:]).read() + "---\\n")
path = [a for a in args if a.startswith("repos/")]
path = path[0] if path else ""
if args[:2] == ["pr", "list"]:
    print("\\n".join(world["open"]))
elif args[:2] == ["workflow", "run"]:
    if world.get("dispatch_fail"):
        print(world["dispatch_fail"], file=sys.stderr)
        sys.exit(1)
elif path.endswith("/workflows/deep.yml/runs"):
    print(json.dumps(world["deep"]))
elif path.endswith("/workflows/ci.yml/runs") and "branch" in fields:
    print(json.dumps(world["tier1"]))
elif path.endswith("/workflows/ci.yml/runs"):
    print(json.dumps(world["ci"][fields["head_sha"]]))
elif path.endswith("/pulls") and "base" in fields:
    body = world["above"][fields["base"]]
    if isinstance(body, dict):
        print(body["raw"])
        sys.exit(0)
    jq = ["jq", "-r", args[args.index("--jq") + 1]]
    sys.exit(subprocess.run(jq, input=body, text=True).returncode)
elif path.endswith("/pulls") and "GET" in args:
    print(json.dumps(world["pulls"][fields["head"].split(":", 1)[1]]))
elif "/events" in path:
    print(json.dumps(world["events"].get(path.split("/")[-2], [])))
elif path.endswith("/comments") and "-X" not in args:
    print(world["comments"].get(path.split("/")[-2], ""))
elif "/pulls/" in path and "-X" not in args:
    print(world["now"][path.split("/")[-1]])
elif "PUT" in args:
    if fields["sha"] in world["refused"]:
        print("Head branch was modified", file=sys.stderr)
        sys.exit(1)
    print("Pull Request successfully merged")
"""
FAKE_GIT = """#!/bin/sh
echo git "$@" >> "$CALLS"
if [ "$3" = rev-list ]; then printf '0\\t0\\n'; fi
"""
FAKE_JUDGE = """import json, os, sys
args = sys.argv[1:]
head = args[args.index("--head") + 1]
report = args[args.index("--report") + 1]
world = json.load(open(os.environ["WORLD"]))
open(os.environ["CALLS"], "a").write("judge " + " ".join(args) + "\\n")
verdict = (
    "agent" if head in world["agent"] else ("wait" if head in world.get("wait", []) else "owner")
)
print(f"merge: {verdict}")
open(report, "w").write(f"<!-- ratchet:merge -->\\n**merge: {verdict}** for " + head + "\\n")
sys.exit(0 if verdict == "agent" else 1)
"""
MERGE_STEP = re.compile(
    r"      - name: Judge every green.*\n        run: \|\n((?:          .*\n)+)"
)
OURS = {"full_name": "owner/repo"}
ON_THE_TIP = {"event": "push", "status": "completed", "conclusion": "success", "head_sha": "f" * 40}


def one_pull(number: int, sha: str, branch: str, *, base: str = "main") -> dict[str, object]:
    head = {"ref": branch, "sha": sha, "repo": OURS}
    return {"number": number, "state": "open", "head": head, "base": {"ref": base}}


def ci_runs(
    number: int, sha: str, branch: str, *, conclusion: str = "success"
) -> dict[str, object]:
    run = {
        "id": number,
        "event": "pull_request",
        "path": ".github/workflows/ci.yml",
        "status": "completed",
        "conclusion": conclusion,
        "head_sha": sha,
        "head_branch": branch,
        "head_repository": OURS,
        "created_at": "2026-11-12T10:00:00Z",
        "pull_requests": [{"number": number, "base": {"ref": "main"}}],
    }
    return {"total_count": 1, "workflow_runs": [run]}


def forge(heads: dict[int, tuple[str, str]]) -> dict[str, Any]:
    return {
        "open": [f"{n} {sha} {branch} main" for n, (sha, branch) in heads.items()],
        "deep": {"total_count": 1, "workflow_runs": [{**ON_THE_TIP, "head_repository": OURS}]},
        "tier1": {"total_count": 1, "workflow_runs": [{**ON_THE_TIP, "head_repository": OURS}]},
        "ci": {sha: ci_runs(n, sha, branch) for n, (sha, branch) in heads.items()},
        "pulls": {branch: [one_pull(n, sha, branch)] for n, (sha, branch) in heads.items()},
        "above": {branch: "[]" for _, branch in heads.values()},
        "events": {},
        "now": {str(n): f"open {sha} main" for n, (sha, _) in heads.items()},
        "comments": {},
        "agent": [sha for sha, _ in heads.values()],
        "refused": [],
    }


def merge_job(tmp_path: Path, world: dict[str, Any]) -> tuple[int, str, str]:
    step = MERGE_STEP.search(MERGE)
    bash = shutil.which("bash")
    assert step
    assert bash
    assert shutil.which("jq"), "the stand-in for the forge's client applies `--jq` with jq"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "gh").write_text(FAKE_GH.format(python=sys.executable), encoding="utf-8")
    (bin_dir / "git").write_text(FAKE_GIT, encoding="utf-8")
    for tool in (bin_dir / "gh", bin_dir / "git"):
        tool.chmod(0o755)
    scripts = tmp_path / "plugin/scripts"
    scripts.mkdir(parents=True)
    (scripts / "merge_ready.py").write_text(FAKE_JUDGE, encoding="utf-8")
    for name in ("forge_runs.py", "gatelib.py", "unproven.py"):
        shutil.copy(TEMPLATES.parents[2] / "scripts" / name, scripts / name)
    shim = write_shim(tmp_path / ".shim", tmp_path / "plugin")
    (tmp_path / "world.json").write_text(json.dumps(world), encoding="utf-8")
    calls = tmp_path / "calls"
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the script is the template's own
        [bash, "-e", "-c", textwrap.dedent(step.group(1))],
        cwd=tmp_path,
        env={
            **os.environ,
            "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
            "WORLD": str(tmp_path / "world.json"),
            "CALLS": str(calls),
            "RUNNER_TEMP": str(tmp_path),
            "RATCHET_PLUGIN": str(tmp_path / "plugin"),
            "RATCHET_BIN": str(shim),
            "DEFAULT_BRANCH": "main",
            "GITHUB_REPOSITORY": "owner/repo",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    return done.returncode, done.stdout, calls.read_text(encoding="utf-8")


def test_the_merge_job_judges_every_green_pull_request_not_only_the_one_that_woke_it(
    tmp_path: Path,
) -> None:
    heads = {n: (letter * 4, f"feat/{letter}") for n, letter in enumerate("abcdef", 1)}
    heads[7] = ("gggg", "feat/g#x")
    world = forge(heads)
    world["ci"] = {**world["ci"], "cccc": ci_runs(3, "cccc", "feat/c", conclusion="failure")}
    world["pulls"]["feat/e"].append(one_pull(8, "eeee", "feat/e", base="weak"))
    world["now"] = {**world["now"], "6": "open 9999 main"}
    world |= {"comments": {"2": "77"}, "refused": ["dddd"]}
    world["agent"] = ["aaaa", "dddd", "eeee", "ffff", "gggg"]
    code, out, log = merge_job(tmp_path, world)
    assert code == 1, "a merge the forge refused leaves the run red"
    assert "#3: ci is not green on cccc: left alone" in out
    assert "#5: #8 is a pull request from `feat/e` against `weak`" in out
    assert "::error::#6: its head or its base changed while it was judged" in out
    assert "branch feat/g#x stays" in out
    assert "issues/3/comments" not in log
    assert "-X POST repos/owner/repo/issues/5/comments" in log
    assert "-X POST repos/owner/repo/issues/1/comments" in log
    assert "-X PATCH repos/owner/repo/issues/comments/77" in log
    assert "-X POST repos/owner/repo/issues/4/comments" in log
    assert log.count("-X PUT") == 3
    for number in (2, 3, 5, 6):
        assert f"pulls/{number}/merge" not in log
    assert log.count("-X DELETE repos/owner/repo/git/refs/heads/feat/a") == 1
    assert log.count("-X DELETE") == 1
    assert log.count("workflow run deep.yml --ref main") == 1
    judged = [line for line in log.splitlines() if line.startswith("judge ")]
    assert len(judged) == 5
    assert all(" --tier1 green --deep " in line for line in judged)
    deep_asked = [line for line in log.splitlines() if "deep.yml/runs" in line]
    assert len(deep_asked) == 1
    assert "status=completed" not in deep_asked[0]
    fetches = [line for line in log.splitlines() if line.startswith("git fetch")]
    assert fetches[0].endswith("+refs/heads/main:refs/remotes/origin/main")
    assert [line.split()[-1] for line in fetches[1:]] == ["aaaa", "bbbb", "dddd", "ffff", "gggg"]


UNREAD = "branch feat/a stays: the forge did not say whether an open pull request targets it"


@pytest.mark.parametrize(
    ("above", "kept"),
    [
        ({"feat/a": '[{"number": 9}]'}, "branch feat/a stays: pull request #9 targets it"),
        ({}, UNREAD),
        ({"feat/a": "[]"}, None),
        ({"feat/a": "null"}, UNREAD),
        ({"feat/a": ""}, UNREAD),
        ({"feat/a": '{"message": "Not Found"}'}, UNREAD),
        ({"feat/a": '"[]"'}, UNREAD),
        ({"feat/a": '[{"title": "x"}]'}, UNREAD),
        ({"feat/a": {"raw": "gh: Not Found (HTTP 404)"}}, UNREAD),
    ],
    ids=[
        "targeted",
        "unread",
        "untargeted",
        "null",
        "empty",
        "object",
        "string",
        "no-number",
        "message",
    ],
)
def test_the_merge_job_keeps_a_merged_branch_while_an_open_pull_request_targets_it(
    tmp_path: Path, above: dict[str, str | dict[str, str]], kept: str | None
) -> None:
    world = forge({1: ("aaaa", "feat/a")})
    world["above"] = above
    code, out, log = merge_job(tmp_path, world)
    assert code == 0
    assert log.count("-X PUT") == 1, "the pull request below still merges"
    deleted = log.count("-X DELETE repos/owner/repo/git/refs/heads/feat/a")
    assert (deleted, kept is None or kept in out.splitlines()) == (int(kept is None), True)
    [asked] = [line for line in log.splitlines() if "base=feat/a" in line]
    assert "state=open" in asked.split()


def test_the_merge_job_counts_nothing_the_forge_did_not_answer(tmp_path: Path) -> None:
    world = forge({1: ("aaaa", "feat/a"), 2: ("bbbb", "feat/b"), 3: ("cccc", "feat/c")})
    del world["deep"]
    del world["tier1"]
    del world["ci"]["aaaa"]
    del world["pulls"]["feat/b"]
    code, out, log = merge_job(tmp_path, world)
    assert code == 0
    assert "#1: the forge's answer could not be read: left alone" in out
    assert "#2: the forge's answer could not be read: left alone" in out
    judged = [line for line in log.splitlines() if line.startswith("judge ")]
    assert len(judged) == 1
    assert " --head cccc " in judged[0]
    assert " --tier1 red --deep " in judged[0]
    assert log.count("-X PUT") == 1


def test_the_merge_job_hands_the_judge_the_ci_a_push_started_on_the_default_branch(
    tmp_path: Path,
) -> None:
    world = forge({1: ("aaaa", "feat/a"), 2: ("bbbb", "feat/b")})
    world["tier1"]["workflow_runs"][0]["conclusion"] = "failure"
    _, _, log = merge_job(tmp_path, world)
    asked = [line for line in log.splitlines() if "ci.yml/runs" in line and "branch=main" in line]
    assert len(asked) == 1
    assert all(f" {field} " in f"{asked[0]} " for field in ("event=push", "status=completed"))
    judged = [line for line in log.splitlines() if line.startswith("judge ")]
    assert len(judged) == 2
    assert all(" --tier1 red --deep " in line for line in judged)


def bodies(root: Path) -> dict[str, str]:
    sent = (root / "calls.bodies").read_text(encoding="utf-8").split("---\n")[:-1]
    return dict(entry.split("\n", 1) for entry in sent)


def test_the_merge_job_tells_the_owner_of_a_pull_request_it_leaves_alone_for_the_owner_s_sake(
    tmp_path: Path,
) -> None:
    heads = {n: (letter * 4, f"feat/{letter}") for n, letter in enumerate("abcde", 1)}
    world = forge(heads)
    world["ci"]["aaaa"]["workflow_runs"][0]["pull_requests"].append(
        {"number": 9, "base": {"ref": "weak"}}
    )
    world["pulls"]["feat/a"].append(one_pull(9, "aaaa", "feat/a", base="weak"))
    world["open"][1] = "2 bbbb feat/b develop"
    world["ci"]["bbbb"]["workflow_runs"][0]["pull_requests"] = [
        {"number": 2, "base": {"ref": "develop"}}
    ]
    world["pulls"]["feat/b"] = [one_pull(2, "bbbb", "feat/b", base="develop")]
    world["events"] = {"3": [{"event": "base_ref_changed"}]}
    world["ci"]["dddd"] = ci_runs(4, "dddd", "feat/d", conclusion="failure")
    first, second = tmp_path / "first", tmp_path / "second"
    first.mkdir()
    second.mkdir()
    code, out, log = merge_job(first, world)
    assert code == 0
    for number in (1, 2, 3):
        assert f"#{number}: merge: owner" in out
        assert log.count(f"-X POST repos/owner/repo/issues/{number}/comments") == 1
    sent = bodies(first)
    twin = "- `twin`: #9 is a pull request from `feat/a` against `weak`"
    target = "- `target`: the pull request targets `develop`, not the default branch `main`"
    assert twin in sent["repos/owner/repo/issues/1/comments"]
    assert target in sent["repos/owner/repo/issues/2/comments"]
    assert "- `retargeted`: its base" in sent["repos/owner/repo/issues/3/comments"]
    for number in (1, 2, 3):
        body = sent[f"repos/owner/repo/issues/{number}/comments"]
        assert body.startswith("<!-- ratchet:merge -->\n**merge: owner** at `")
    assert "#4: ci is not green on dddd: left alone" in out
    assert "issues/4/comments" not in log
    assert "pulls/1/merge" not in log
    assert log.count("-X PUT") == 1, "the clean pull request still merges"
    world["comments"] = {"1": "11", "2": "22", "3": "33"}
    code, _, log = merge_job(second, world)
    assert code == 0
    for number, comment in ((1, 11), (2, 22), (3, 33)):
        assert f"-X PATCH repos/owner/repo/issues/comments/{comment}" in log
        assert f"-X POST repos/owner/repo/issues/{number}/comments" not in log


def test_no_markdown_template_escapes_a_backtick_inside_inline_code() -> None:
    skills = TEMPLATES.parents[1]
    files = [*TEMPLATES.rglob("*.md"), *(skills / "init/templates").rglob("*.md")]
    assert files
    bad = [str(f.relative_to(PLUGIN_ROOT)) for f in files if "\\`" in f.read_text("utf-8")]
    assert not bad, f"use a double-backtick span instead of a backslash-escaped backtick: {bad}"


def test_every_plugin_script_runs_through_the_one_interpreter_variable() -> None:
    bare = [
        line
        for line in JUSTFILE.splitlines()
        if not line.lstrip().startswith("#") and re.search(r"\bpython3\b", line)
    ]
    assert bare == []


def test_the_tests_changed_recipe_runs_the_plugin_script_through_changed_and_takes_a_scope() -> (
    None
):
    body = recipe("tests-changed")
    assert body.strip() == (
        "{{changed}} -- {{ratchet_cli}} quality changed-tests --base {base} {{suites}}"
    )
    assert re.search(r"^tests-changed \*suites: _plugin$", JUSTFILE, re.MULTILINE)
    assert "tests-changed" in gate_list("tier1_gates")
    assert "tests-changed" not in gate_list("tier1_sharded")


def test_the_later_tier_suite_recipe_of_the_template_takes_files() -> None:
    assert re.search(r"^e2e \*files:$", JUSTFILE, re.MULTILINE)
    assert "with files given, only those files" in recipe("e2e")
    assert re.search(r"^test-files \*files:$", JUSTFILE, re.MULTILINE)


def test_the_binding_template_holds_the_suites_table_and_names_the_gate_in_affected_only() -> None:
    suites, problems = suites_of(BINDING)
    assert suites is None
    assert problems == [suites_module.PLACEHOLDER]
    assert "| changed tests run |" in BINDING
    assert "| `just tests-changed` |" in BINDING
    assert "| changed tests order-independent |" in BINDING
    assert "| `just test-stability-changed` |" in BINDING
    affected = next(line for line in BINDING.splitlines() if line.startswith("- Affected only:"))
    assert "`tests-changed`" in affected
    assert "`test-stability-changed`" in affected


def test_the_stability_recipes_point_to_test_stability_and_replay_output() -> None:
    assert "test-stability-changed" in gate_list("tier1_gates")
    assert "test-stability-changed" not in gate_list("tier1_sharded")
    assert "ratchet quality test-stability --changed" in recipe("test-stability-changed")
    assert "replay:" in recipe("test-stability-changed")
    assert "ratchet quality test-stability" in recipe("test-stability")
    assert "replay:" in recipe("test-stability")


def test_the_ci_template_job_that_runs_tests_changed_asks_for_the_later_tier_setup() -> None:
    job = WORKFLOWS["ci.yml"].partition("  tier1:\n")[2].partition("  tier1-long:")[0]
    assert '- { name: "bind: the setup each later-tier suite needs' in job
    assert "if: matrix.gate == 'tests-changed'" in job
    assert "deep.yml sets up the whole suite" in job
    assert "tests-changed" not in WORKFLOWS["deep.yml"]


def test_every_toolchain_placeholder_is_a_step_that_fails_until_the_project_replaces_it() -> None:
    for text in (*WORKFLOWS.values(), WEEKLY):
        placeholders = [line for line in text.splitlines() if "bind:" in line]
        assert placeholders
        for line in placeholders:
            assert re.fullmatch(r' +- \{ name: "bind: [^"]+", run: exit 1 \}', line), line


def concurrency_of(text: str) -> str:
    return text.partition("\nconcurrency:\n")[2].partition("\nenv:\n")[0]


def test_a_superseded_run_is_cancelled_but_a_default_branch_ci_or_a_merge_in_flight_runs_out() -> (
    None
):
    pulls_only = "  cancel-in-progress: ${{ github.event_name == 'pull_request' }}"
    assert concurrency_of(WORKFLOWS["ci.yml"]) == f"  group: ci-${{{{ github.ref }}}}\n{pulls_only}"
    assert concurrency_of(WORKFLOWS["deep.yml"]).endswith("\n  cancel-in-progress: false")
    assert concurrency_of(WEEKLY).endswith("\n  cancel-in-progress: true")
    assert concurrency_of(MERGE) == "  group: merge\n  cancel-in-progress: false"


def evaluate_merge_if(condition: str, github: dict[str, Any]) -> bool:
    expr = " ".join(condition.split())
    expr = expr.replace("&&", " and ").replace("||", " or ")

    def lookup(match: re.Match[str]) -> str:
        cur: Any = {"github": github}
        for part in match.group(0).split("."):
            cur = cur.get(part) if isinstance(cur, dict) else None
        return repr(cur)

    rendered = re.sub(r"github(?:\.[a-z_]+)+", lookup, expr)
    return bool(eval(rendered, {"__builtins__": {}}, {}))  # noqa: S307 # -- evaluates the workflow's own if: expression over test dicts


def test_the_merge_job_runs_after_green_ci_any_default_branch_deep_run_or_workflow_dispatch() -> (
    None
):
    assert "workflows: [ci, deep]" in MERGE
    assert "\n  workflow_dispatch:\n" in MERGE
    condition = MERGE.partition("  merge:\n    if: >-\n")[2].partition("\n    runs-on:")[0]
    base_repo = "owner/repo"
    assert evaluate_merge_if(
        condition, {"event_name": "workflow_dispatch", "repository": base_repo}
    )
    assert evaluate_merge_if(
        condition,
        {
            "event_name": "workflow_run",
            "repository": base_repo,
            "event": {
                "repository": {"default_branch": "main"},
                "workflow_run": {
                    "event": "pull_request",
                    "conclusion": "success",
                    "path": ".github/workflows/ci.yml",
                    "head_repository": {"full_name": base_repo},
                },
            },
        },
    )
    for conclusion in ("success", "failure", "cancelled", "timed_out", "skipped"):
        assert evaluate_merge_if(
            condition,
            {
                "event_name": "workflow_run",
                "repository": base_repo,
                "event": {
                    "repository": {"default_branch": "main"},
                    "workflow_run": {
                        "event": "workflow_dispatch",
                        "conclusion": conclusion,
                        "path": ".github/workflows/deep.yml",
                        "head_branch": "main",
                        "head_repository": {"full_name": base_repo},
                    },
                },
            },
        ), conclusion
    assert not evaluate_merge_if(
        condition,
        {
            "event_name": "workflow_run",
            "repository": base_repo,
            "event": {
                "repository": {"default_branch": "main"},
                "workflow_run": {
                    "event": "pull_request",
                    "conclusion": "failure",
                    "path": ".github/workflows/ci.yml",
                    "head_repository": {"full_name": base_repo},
                },
            },
        },
    )
    assert not evaluate_merge_if(
        condition,
        {
            "event_name": "workflow_run",
            "repository": base_repo,
            "event": {
                "repository": {"default_branch": "main"},
                "workflow_run": {
                    "event": "push",
                    "conclusion": "success",
                    "path": ".github/workflows/deep.yml",
                    "head_branch": "other",
                    "head_repository": {"full_name": base_repo},
                },
            },
        },
    )
    assert not evaluate_merge_if(
        condition,
        {
            "event_name": "workflow_run",
            "repository": base_repo,
            "event": {
                "repository": {"default_branch": "main"},
                "workflow_run": {
                    "event": "push",
                    "conclusion": "success",
                    "path": ".github/workflows/deep.yml",
                    "head_branch": "main",
                    "head_repository": {"full_name": "fork/repo"},
                },
            },
        },
    )


def test_the_merge_job_merges_only_the_head_it_judged_and_as_a_merge_commit(
    tmp_path: Path,
) -> None:
    code, _, log = merge_job(tmp_path, forge({1: ("aaaa", "feat/a")}))
    assert code == 0
    [merge] = [line for line in log.splitlines() if "-X PUT" in line]
    assert "repos/owner/repo/pulls/1/merge -f sha=aaaa -f merge_method=merge" in merge


def mutation_value(env_set: dict[str, str], tmp_path: Path) -> str:
    just = shutil.which("just")
    assert just
    bound = JUSTFILE.replace(
        "bind: the mutation tool's option that reuses the last run's results", "--mode-on"
    )
    path = tmp_path / "justfile"
    path.write_text(
        f'{bound}\nshow:\n    @echo "[{{{{mutation_incremental}}}}]"\n', encoding="utf-8"
    )
    env = {k: v for k, v in os.environ.items() if k not in ("CI", "RATCHET_BITING")}
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [just, "--justfile", str(path), "show"],
        env={**env, **env_set},
        capture_output=True,
        text=True,
        check=True,
    )
    return done.stdout.strip()


def test_the_mutation_incremental_variable_holds_the_bound_mode_locally_only(
    tmp_path: Path,
) -> None:
    needs_just()
    assert mutation_value({}, tmp_path) == "[--mode-on]"
    assert mutation_value({"CI": "true"}, tmp_path) == "[]"
    assert mutation_value({"RATCHET_BITING": "1"}, tmp_path) == "[]"


def test_the_binding_template_has_an_incremental_line_naming_the_justfile_variable() -> None:
    line = next(item for item in BINDING.splitlines() if item.startswith("- Incremental:"))
    assert "`mutation_incremental`" in line
    assert "`none: <reason>`" in line
    assert "mutation_incremental :=" in JUSTFILE
    assert "`mutation_incremental` option" in recipe("mutation-changed")


HASH_COMMENTED = sorted(
    path
    for root in (
        TEMPLATES,
        PLUGIN_ROOT / "skills/init/templates",
        PLUGIN_ROOT / "skills/method",
    )
    for path in root.rglob("*")
    if path.is_file()
    and (path.suffix in {".yml", ".yaml", ".toml"} or path.name in {"justfile", "gitignore"})
)


def prose_comment_lines(text: str) -> list[int]:
    found = []
    for number, line in enumerate(text.splitlines(), start=1):
        stripped = line.lstrip()
        if stripped.startswith("#!"):
            continue
        note = line[line.index(" # ") + 1 :] if " # " in line else ""
        if stripped.startswith("#") or (note and not pins.VERSION_COMMENT.match(note)):
            found.append(number)
    return found


@pytest.mark.parametrize(
    "path", HASH_COMMENTED, ids=lambda path: str(path.relative_to(PLUGIN_ROOT))
)
def test_a_template_or_catalogue_file_ships_no_comment_but_a_pin_note(path: Path) -> None:
    assert prose_comment_lines(path.read_text(encoding="utf-8")) == []


def test_a_comment_planted_in_a_template_is_found_and_a_pin_note_is_not() -> None:
    planted = JUSTFILE + "# a reason\nlint:\n    true  # a reason\n"
    pinned = "      - uses: owner/action@" + "0" * 40 + " # v4.2.2\n"
    lines = len(JUSTFILE.splitlines())
    assert prose_comment_lines(planted) == [lines + 1, lines + 3]
    assert prose_comment_lines("#!/bin/sh\n" + pinned) == []


PROVEN_STEP = re.compile(
    r"  proven:\n[\s\S]*?      - id: check\n"
    r"(?:        env:\n(?:          .*\n)+)?        run: \|\n((?:          .*\n)+)"
)
FAKE_PROVEN_GH = """#!__PYTHON__ -S
import json, os, pathlib, sys
args = sys.argv[1:]
mode = os.environ["GH_MODE"]
if mode == "fail":
    sys.exit(1)
runs_q = (
    f"repos/owner/repo/actions/workflows/ci.yml/runs"
    f"?head_sha={os.environ['HEAD_SHA']}&event=pull_request&status=completed&per_page=100"
)
if args[:2] == ["api", f"repos/owner/repo/commits/{os.environ.get('GITHUB_SHA', '')}/pulls"]:
    print(os.environ.get("PULL_HEAD_SHA", ""))
elif args[:2] == ["api", runs_q]:
    print(os.environ["RUNS_JSON"])
elif args[:2] == ["api", "repos/owner/repo/actions/runs/101"]:
    print(os.environ["RUN_JSON"])
elif args[:3] == ["run", "download", "101"]:
    target = pathlib.Path(args[args.index("--dir") + 1])
    if "--name" in args and args[args.index("--name") + 1] == "proven":
        (target / "proven.json").write_text(os.environ["PROVEN_JSON"], encoding="utf-8")
    elif "--pattern" in args and args[args.index("--pattern") + 1] == "timing-*":
        for name, content in json.loads(os.environ["TIMINGS_JSON"]).items():
            sub = target / name
            sub.mkdir(parents=True, exist_ok=True)
            (sub / "timing.jsonl").write_text(content, encoding="utf-8")
"""


def test_ci_wires_already_proven_skip_with_least_privilege_actions_read() -> None:
    ci = WORKFLOWS["ci.yml"]
    assert "\npermissions:\n  contents: read\n" in ci
    proven = ci.split("\n  proven:\n", 1)[1].split("\n  tier0:\n", 1)[0]
    assert "if: github.event_name == 'push'" in proven
    assert "actions: read" in proven
    assert "pull-requests: read" in proven
    rest = ci.split("\n  tier0:\n", 1)[1].split("\n  loop:\n", 1)[0]
    assert "actions:" not in rest
    assert "pull-requests:" not in rest
    loop_job = ci.split("\n  loop:\n", 1)[1]
    assert "actions: read" in loop_job
    assert "contents: read" in loop_job
    assert "needs: [proven, tier0, shape, tier1, tier1-long]" in loop_job
    assert "if: always()" in loop_job
    assert "RATCHET_RUN: ${{ github.run_id }}" in ci.split("\njobs:\n", 1)[0]
    for job_name, next_job in (("tier0", "shape"), ("shape", "tier1")):
        job = ci.split(f"\n  {job_name}:\n", 1)[1].split(f"\n  {next_job}:\n", 1)[0]
        assert "needs: proven" in job
        assert "needs.proven.result == 'skipped' || needs.proven.outputs.skip != 'true'" in job
    for job_name, next_job, output in (
        ("tier1", "tier1-long", "tier1"),
        ("tier1-long", "loop", "tier1_long"),
    ):
        job = ci.split(f"\n  {job_name}:\n", 1)[1].split(f"\n  {next_job}:\n", 1)[0]
        assert "!cancelled()" in job
        assert "needs.shape.result == 'success'" in job
        assert f"needs.shape.outputs.{output} != '[]'" in job
    tier0 = ci.split("\n  tier0:\n", 1)[1].split("\n  shape:\n", 1)[0]
    assert "ci already-proven" in tier0
    assert "proven.json" in tier0
    assert "name: proven" in tier0


def test_the_proven_check_step_decides_skip_safely_end_to_end(tmp_path: Path) -> None:
    step = PROVEN_STEP.search(WORKFLOWS["ci.yml"])
    bash = shutil.which("bash")
    assert step
    assert bash
    repo = tmp_path / "repo"
    repos.repository(repo)
    base_sha = repos.git(repo, "rev-parse", "HEAD")
    repos.git(repo, "switch", "-q", "-c", "feat")
    repos.write(repo, "app.txt", "ok\n")
    head_sha = repos.commit(repo, "feat(app): change")
    repos.git(repo, "switch", "-q", "main")
    repos.git(repo, "merge", "--no-ff", "--no-commit", "feat")
    repos.git(repo, "commit", "-q", "-m", "feat(app): merge")
    tree_sha = repos.git(repo, "rev-parse", "HEAD^{tree}")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    gh = bin_dir / "gh"
    gh.write_text(FAKE_PROVEN_GH.replace("__PYTHON__", sys.executable), encoding="utf-8")
    gh.chmod(0o755)
    now = datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    run_obj = {
        "id": 101,
        "repository": {"full_name": "owner/repo"},
        "path": ".github/workflows/ci.yml",
        "event": "pull_request",
        "status": "completed",
        "conclusion": "success",
        "head_sha": head_sha,
        "created_at": now,
        "pull_requests": [{"number": 1, "base": {"ref": "main"}}],
    }
    timings = {
        "timing-tier0": json.dumps({"key": "tier0", "seconds": 1.0, "status": "green", "exit": 0})
        + "\n"
    }
    proven_obj = {"schema": 1, "base": base_sha, "head": head_sha, "tree": tree_sha}

    shim = write_shim(tmp_path / ".shim")

    def run_step(*, attempt: str = "1", gh_mode: str = "ok") -> dict[str, str]:
        output = tmp_path / f"output-{attempt}-{gh_mode}"
        output.write_text("", encoding="utf-8")
        done = subprocess.run(  # noqa: S603 # -- fixed argv; script is the template's own
            [bash, "-e", "-c", textwrap.dedent(step.group(1))],
            cwd=repo,
            env={
                **os.environ,
                "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
                "GITHUB_OUTPUT": str(output),
                "GITHUB_REPOSITORY": "owner/repo",
                "GITHUB_REF_NAME": "main",
                "GITHUB_RUN_ATTEMPT": attempt,
                "RATCHET_PLUGIN": str(PLUGIN_ROOT),
                "RATCHET_BIN": str(shim),
                "HEAD_SHA": head_sha,
                "GH_MODE": gh_mode,
                "RUNS_JSON": json.dumps({"workflow_runs": [run_obj]}),
                "RUN_JSON": json.dumps(run_obj),
                "PROVEN_JSON": json.dumps(proven_obj),
                "TIMINGS_JSON": json.dumps(timings),
            },
            capture_output=True,
            text=True,
            check=False,
        )
        assert done.returncode == 0, done.stderr
        lines = output.read_text(encoding="utf-8").splitlines()
        assert len(lines) == 1
        return dict(line.split("=", 1) for line in lines)

    assert run_step()["skip"] == "true"
    assert run_step(attempt="2")["skip"] == "false"
    assert run_step(gh_mode="fail")["skip"] == "false"


def test_the_proven_check_step_skips_clean_squash_merges_end_to_end(tmp_path: Path) -> None:
    step = PROVEN_STEP.search(WORKFLOWS["ci.yml"])
    bash = shutil.which("bash")
    assert step
    assert bash
    squash = tmp_path / "squash"
    repos.repository(squash)
    sq_base = repos.git(squash, "rev-parse", "HEAD")
    repos.git(squash, "switch", "-q", "-c", "feat")
    repos.write(squash, "app.txt", "ok\n")
    sq_head = repos.commit(squash, "feat(app): change")
    repos.git(squash, "switch", "-q", "main")
    repos.git(squash, "merge", "--squash", "feat")
    sq_sha = repos.commit(squash, "feat(app): squash merge")
    sq_tree = repos.git(squash, "rev-parse", "HEAD^{tree}")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    gh = bin_dir / "gh"
    gh.write_text(FAKE_PROVEN_GH.replace("__PYTHON__", sys.executable), encoding="utf-8")
    gh.chmod(0o755)
    now = datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    sq_run = {
        "id": 101,
        "repository": {"full_name": "owner/repo"},
        "path": ".github/workflows/ci.yml",
        "event": "pull_request",
        "status": "completed",
        "conclusion": "success",
        "head_sha": sq_head,
        "created_at": now,
        "pull_requests": [{"number": 1, "base": {"ref": "main"}}],
    }
    timings = {
        "timing-tier0": json.dumps({"key": "tier0", "seconds": 1.0, "status": "green", "exit": 0})
        + "\n"
    }
    sq_proven = {"schema": 1, "base": sq_base, "head": sq_head, "tree": sq_tree}
    sq_out = tmp_path / "output-squash"
    sq_out.write_text("", encoding="utf-8")
    shim = write_shim(tmp_path / ".shim")
    done = subprocess.run(  # noqa: S603 # -- fixed argv; script is the template's own
        [bash, "-e", "-c", textwrap.dedent(step.group(1))],
        cwd=squash,
        env={
            **os.environ,
            "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
            "GITHUB_OUTPUT": str(sq_out),
            "GITHUB_REPOSITORY": "owner/repo",
            "GITHUB_REF_NAME": "main",
            "GITHUB_RUN_ATTEMPT": "1",
            "GITHUB_SHA": sq_sha,
            "RATCHET_PLUGIN": str(PLUGIN_ROOT),
            "RATCHET_BIN": str(shim),
            "HEAD_SHA": sq_head,
            "PULL_HEAD_SHA": sq_head,
            "GH_MODE": "ok",
            "RUNS_JSON": json.dumps({"workflow_runs": [sq_run]}),
            "RUN_JSON": json.dumps(sq_run),
            "PROVEN_JSON": json.dumps(sq_proven),
            "TIMINGS_JSON": json.dumps(timings),
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr
    assert dict(line.split("=", 1) for line in sq_out.read_text(encoding="utf-8").splitlines()) == {
        "skip": "true"
    }


def setup_real_merge_repo(tmp_path: Path, *, bound: int | None) -> tuple[Path, list[str]]:
    remote = tmp_path / "origin.git"
    remote.mkdir()
    repos.git(remote, "init", "--bare", "-q")
    thresholds = f"[ceilings.deep]\nunproven = {bound}\n" if bound is not None else ""
    binding = (
        "# Binding\n\n- Default branch: `main`\n\n"
        "## Gates\n\n| Question | Tool | Tier | Threshold | Command |\n"
        "| --- | --- | --- | --- | --- |\n"
        "| every gate bites | `ratchet` plugin `scripts/bite.py` and `scripts/project_bite.py`"
        " | 2 | | `just bite-all` |\n"
    )
    files = {
        "guards/manifest.toml": (TEMPLATES / "guards/manifest.toml").read_text(encoding="utf-8"),
        "docs/process/binding.md": binding,
        "quality/thresholds.toml": thresholds,
    }
    repo = repos.repository(tmp_path / "repo", files)
    commits = [repos.git(repo, "rev-parse", "HEAD")]
    for idx in (1, 2):
        repos.write(repo, f"m{idx}.txt", f"{idx}\n")
        commits.append(repos.commit(repo, f"feat(core): merge {idx}"))
    repos.git(repo, "remote", "add", "origin", str(remote))
    repos.git(repo, "push", "-q", "origin", "main")
    repos.git(repo, "branch", "feat/a")
    repos.git(repo, "switch", "-q", "feat/a")
    repos.write(repo, "src/a.py", "A = 1\n")
    repos.commit(repo, "feat(core): alpha")
    verdict = {
        "slug": "a",
        "ticket": "1",
        "verdict": "approve",
        "unresolved": [],
        "openQuestions": [],
        "assumptions": [],
    }
    assert merge_ready.write_record(repo, json.dumps(verdict)) == 0
    pr_sha = repos.commit(repo, "docs(core): verdict")
    repos.git(repo, "push", "-q", "origin", "feat/a")
    repos.git(repo, "switch", "-q", "main")
    commits.append(pr_sha)
    return repo, commits


def run_real_merge_step(tmp_path: Path, repo: Path, world: dict[str, Any]) -> tuple[int, str, str]:
    step = MERGE_STEP.search(MERGE)
    bash = shutil.which("bash")
    assert step
    assert bash
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    (bin_dir / "gh").write_text(FAKE_GH.format(python=sys.executable), encoding="utf-8")
    (bin_dir / "gh").chmod(0o755)
    (tmp_path / "world.json").write_text(json.dumps(world), encoding="utf-8")
    calls = tmp_path / "calls"
    calls.write_text("", encoding="utf-8")
    temp_dir = tmp_path / "runner_temp"
    temp_dir.mkdir(exist_ok=True)
    shim = write_shim(tmp_path / ".shim")
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the script is the template's own
        [bash, "-e", "-c", textwrap.dedent(step.group(1))],
        cwd=repo,
        env={
            **os.environ,
            "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
            "WORLD": str(tmp_path / "world.json"),
            "CALLS": str(calls),
            "RUNNER_TEMP": str(temp_dir),
            "RATCHET_PLUGIN": str(PLUGIN_ROOT),
            "RATCHET_BIN": str(shim),
            "DEFAULT_BRANCH": "main",
            "GITHUB_REPOSITORY": "owner/repo",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    return done.returncode, done.stdout, calls.read_text(encoding="utf-8")


def deep_run(
    run_id: int, sha: str, *, status: str = "completed", conclusion: str | None = "success", at: str
) -> dict[str, Any]:
    return {
        "id": run_id,
        "event": "push",
        "status": status,
        "conclusion": conclusion,
        "head_sha": sha,
        "head_repository": OURS,
        "created_at": at,
        "html_url": f"https://example.invalid/runs/{run_id}",
    }


def test_the_merge_job_comments_merge_wait_naming_an_in_flight_run_two_merges_back(
    tmp_path: Path,
) -> None:
    repo, commits = setup_real_merge_repo(tmp_path, bound=1)
    base_sha, merge1, _tip, pr_sha = commits
    world = forge({1: (pr_sha, "feat/a")})
    world["deep"] = {
        "total_count": 2,
        "workflow_runs": [
            deep_run(202, merge1, status="in_progress", conclusion=None, at="2026-11-22T10:05:00Z"),
            deep_run(
                201, base_sha, status="completed", conclusion="success", at="2026-11-22T10:00:00Z"
            ),
        ],
    }
    code, out, log = run_real_merge_step(tmp_path, repo, world)
    assert code == 0
    assert "#1: merge: wait" in out
    assert "-X PUT" not in log
    assert "workflow run deep.yml" not in log
    comment = bodies(tmp_path)["repos/owner/repo/issues/1/comments"]
    assert comment.startswith("<!-- ratchet:merge -->\n**merge: wait**")
    assert "`unproven`:" in comment
    assert "https://example.invalid/runs/202" in comment


def test_a_red_deep_run_comment_names_every_merge_since_the_last_green(tmp_path: Path) -> None:
    repo, commits = setup_real_merge_repo(tmp_path, bound=None)
    base_sha, merge1, tip, pr_sha = commits
    world = forge({1: (pr_sha, "feat/a")})
    world["deep"] = {
        "total_count": 2,
        "workflow_runs": [
            deep_run(302, tip, status="completed", conclusion="failure", at="2026-11-22T10:05:00Z"),
            deep_run(
                301, base_sha, status="completed", conclusion="success", at="2026-11-22T10:00:00Z"
            ),
        ],
    }
    code, out, log = run_real_merge_step(tmp_path, repo, world)
    assert code == 0
    assert "#1: merge: owner" in out
    assert "-X PUT" not in log
    comment = bodies(tmp_path)["repos/owner/repo/issues/1/comments"]
    assert comment.startswith("<!-- ratchet:merge -->\n**merge: owner**")
    assert "`tier2`:" in comment
    assert tip[:12] in comment
    assert merge1[:12] in comment
    assert base_sha[:12] not in comment


def test_a_failed_deep_dispatch_still_judges_every_pr_and_says_why_it_failed(
    tmp_path: Path,
) -> None:
    repo, commits = setup_real_merge_repo(tmp_path, bound=0)
    base_sha, _, _, pr_sha = commits
    world = forge({1: (pr_sha, "feat/a")})
    world["deep"] = {
        "total_count": 1,
        "workflow_runs": [
            deep_run(
                401, base_sha, status="completed", conclusion="success", at="2026-11-22T10:00:00Z"
            ),
        ],
    }
    world["dispatch_fail"] = "HTTP 403: workflow disabled\ndetails\tignored"
    code, out, log = run_real_merge_step(tmp_path, repo, world)
    assert code == 0
    assert "workflow run deep.yml --ref main" in log
    assert "#1: merge: wait" in out
    comment = bodies(tmp_path)["repos/owner/repo/issues/1/comments"]
    assert "`unproven`:" in comment
    assert "HTTP 403: workflow disabled" in comment
    assert "::warning::" in out


def test_a_failed_post_merge_deep_dispatch_does_not_fail_the_merge_job(tmp_path: Path) -> None:
    world = forge({1: ("aaaa", "feat/a")})
    world["dispatch_fail"] = "HTTP 403: workflow disabled"
    code, out, log = merge_job(tmp_path, world)
    assert code == 0
    assert log.count("-X PUT") == 1
    assert "workflow run deep.yml --ref main" in log
    assert "::warning::" in out


SPEAKS_STEP = re.compile(r"  speaks:\n[\s\S]*?      - run: \|\n((?:          .*\n?)+)")


def test_deep_workflow_speaks_job_writes_summary_and_dispatches_merge(tmp_path: Path) -> None:
    deep = WORKFLOWS["deep.yml"]
    assert "\n  speaks:\n" in deep
    speaks_block = deep.partition("\n  speaks:\n")[2]
    for marker in (
        "if: always()",
        "needs: [shape, tier2, tier2-long]",
        "contents: read",
        "actions: write",
    ):
        assert marker in speaks_block
    step = SPEAKS_STEP.search(deep)
    bash = shutil.which("bash")
    assert step
    assert bash
    repo = repos.repository(tmp_path / "repo")
    base_sha = repos.git(repo, "rev-parse", "HEAD")
    repos.write(repo, "m1.txt", "1\n")
    tip_sha = repos.commit(repo, "feat(core): landed")
    repos.git(repo, "update-ref", "refs/remotes/origin/main", tip_sha)
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    gh = bin_dir / "gh"
    gh.write_text(FAKE_GH.format(python=sys.executable), encoding="utf-8")
    gh.chmod(0o755)
    world = {
        "deep": {
            "total_count": 1,
            "workflow_runs": [
                deep_run(
                    501,
                    base_sha,
                    status="completed",
                    conclusion="success",
                    at="2026-11-22T10:00:00Z",
                )
            ],
        },
        "dispatch_fail": "",
    }
    shim = write_shim(tmp_path / ".shim")
    base_env = {
        **os.environ,
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "WORLD": str(tmp_path / "world.json"),
        "GITHUB_REPOSITORY": "owner/repo",
        "GITHUB_SHA": tip_sha,
        "DEFAULT_BRANCH": "main",
        "RATCHET_PLUGIN": str(PLUGIN_ROOT),
        "RATCHET_BIN": str(shim),
    }
    for shape_res, t2_res, t2_long_res, expected_state in (
        ("success", "success", "skipped", "green"),
        ("success", "failure", "skipped", "red"),
        ("failure", "skipped", "skipped", "red"),
    ):
        (tmp_path / "world.json").write_text(json.dumps(world), encoding="utf-8")
        calls = tmp_path / f"calls-{expected_state}-{t2_res}"
        summary = tmp_path / f"summary-{expected_state}-{t2_res}.md"
        calls.write_text("", encoding="utf-8")
        summary.write_text("", encoding="utf-8")
        done = subprocess.run(  # noqa: S603 # -- fixed argv; script is the template's own
            [bash, "-e", "-c", textwrap.dedent(step.group(1))],
            cwd=repo,
            env={
                **base_env,
                "CALLS": str(calls),
                "GITHUB_STEP_SUMMARY": str(summary),
                "SHAPE_RESULT": shape_res,
                "TIER2_RESULT": t2_res,
                "TIER2_LONG_RESULT": t2_long_res,
            },
            capture_output=True,
            text=True,
            check=False,
        )
        assert done.returncode == 0, done.stderr
        written = summary.read_text(encoding="utf-8")
        assert f"deep: {expected_state} at `{tip_sha[:12]}`." in written
        assert tip_sha[:12] in written
        assert "workflow run merge.yml --ref main" in calls.read_text(encoding="utf-8")
    world["dispatch_fail"] = "forbidden"
    (tmp_path / "world.json").write_text(json.dumps(world), encoding="utf-8")
    summary_fail = tmp_path / "summary-fail.md"
    summary_fail.write_text("", encoding="utf-8")
    done = subprocess.run(  # noqa: S603 # -- fixed argv; script is the template's own
        [bash, "-e", "-c", textwrap.dedent(step.group(1))],
        cwd=repo,
        env={
            **base_env,
            "CALLS": str(tmp_path / "calls-fail"),
            "GITHUB_STEP_SUMMARY": str(summary_fail),
            "SHAPE_RESULT": "success",
            "TIER2_RESULT": "success",
            "TIER2_LONG_RESULT": "success",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0
    assert "::warning::" in done.stdout


def test_ci_template_prints_and_records_restored_cache_size_in_every_cached_job() -> None:
    ci = WORKFLOWS["ci.yml"]
    assert ci.count("ci cache-restore") == 3
    for job_name in ("tier0", "tier1", "tier1-long"):
        after_head = ci.split(f"\n  {job_name}:\n", 1)[1]
        section = re.split(r"\n  (?=[A-Za-z_][\w-]*:)", after_head, maxsplit=1)[0]
        assert "id: cache" in section
        assert "ci cache-restore" in section
        assert "--report .ratchet/timing.jsonl" in section
        assert section.index("uses: actions/cache@") < section.index("ci cache-restore")


LOOP_STEP = re.compile(
    r"  loop:\n[\s\S]*?      - id: judge\n"
    r"(?:        env:\n(?:          .*\n)+)?        run: \|\n((?:          .*\n)+)"
)
FAKE_LOOP_GH = """#!__PYTHON__ -S
import os, sys
mode = os.environ["GH_MODE"]
if mode == "fail":
    sys.exit(1)
print(os.environ["JOBS_JSON"])
"""


def test_ci_template_wires_loop_cache_download_and_judges_end_to_end(tmp_path: Path) -> None:
    ci = WORKFLOWS["ci.yml"]
    loop_block = ci.split("\n  loop:\n", 1)[1]
    assert "uses: actions/cache/restore@" in loop_block
    assert "uses: actions/cache/save@" in loop_block
    assert "uses: actions/download-artifact@" in loop_block
    assert 'pattern: "timing-*"' in loop_block
    assert "ci forge-runs loop" in loop_block

    step = LOOP_STEP.search(ci)
    bash = shutil.which("bash")
    assert step
    assert bash
    repo = repos.repository(
        tmp_path / "repo",
        {
            ".github/workflows/ci.yml": ci,
            "quality/thresholds.toml": "[ceilings.loop]\nseconds = 20\n",
        },
    )
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    gh = bin_dir / "gh"
    gh.write_text(FAKE_LOOP_GH.replace("__PYTHON__", sys.executable), encoding="utf-8")
    gh.chmod(0o755)
    runner_temp = tmp_path / "runner_temp"
    runner_temp.mkdir()
    timings = repo / ".ratchet/timings/timing-tier0"
    timings.mkdir(parents=True)
    record = {
        "key": "fmt",
        "seconds": 15.0,
        "status": "green",
        "exit": 0,
        "m": 1.0,
        "machine_read": True,
    }
    (timings / "timing.jsonl").write_text(json.dumps(record) + "\n", encoding="utf-8")

    shim = write_shim(tmp_path / ".shim")

    def run_judge(event: str, *, end_s: int, gh_mode: str = "ok") -> tuple[int, str]:
        jobs = {
            "jobs": [
                {
                    "name": "tier0",
                    "status": "completed",
                    "conclusion": "success",
                    "created_at": "2026-11-22T10:00:00Z",
                    "started_at": "2026-11-22T10:00:00Z",
                    "completed_at": f"2026-11-22T10:00:{end_s:02d}Z",
                }
            ]
        }
        done = subprocess.run(  # noqa: S603 # -- fixed argv; script is the template's own
            [bash, "-e", "-c", textwrap.dedent(step.group(1))],
            cwd=repo,
            env={
                **os.environ,
                "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
                "RUNNER_TEMP": str(runner_temp),
                "GITHUB_REPOSITORY": "owner/repo",
                "GITHUB_RUN_ID": "99",
                "RATCHET_PLUGIN": str(PLUGIN_ROOT),
                "RATCHET_BIN": str(shim),
                "EVENT_NAME": event,
                "GH_MODE": gh_mode,
                "JOBS_JSON": json.dumps(jobs),
            },
            capture_output=True,
            text=True,
            check=False,
        )
        return done.returncode, done.stdout

    assert run_judge("pull_request", end_s=15)[0] == 0
    code_pr_over, out_pr_over = run_judge("pull_request", end_s=30)
    assert code_pr_over == 1
    assert "loop: over: 30.0s of 20s" in out_pr_over

    code_push_over, out_push_over = run_judge("push", end_s=30)
    assert code_push_over == 0
    assert "::warning title=ratchet-loop::loop: over: 30.0s of 20s" in out_push_over

    code_unread, out_unread = run_judge("pull_request", end_s=15, gh_mode="fail")
    assert code_unread == 0
    assert "::warning title=ratchet-loop::loop: not judged: times unread:" in out_unread


def dry_run_env(recipe_name: str, env: dict[str, str]) -> str:
    just = shutil.which("just")
    assert just
    done = subprocess.run(  # noqa: S603 # -- a fixed argv; the justfile is the template's own
        [just, "--justfile", str(TEMPLATES / "justfile"), "--dry-run", recipe_name],
        env={**os.environ, "RATCHET_PLUGIN": "/plugin", **env},
        capture_output=True,
        text=True,
        check=True,
    )
    return " ".join(done.stderr.split())


def test_bite_and_bite_all_shard_across_slices_and_deep_shape_checks_partition(
    tmp_path: Path,
) -> None:
    needs_just()
    assert "bite" in gate_list("tier1_sharded")
    assert "bite-all" in gate_list("tier2_sharded")

    assert 'bite --changed --shard "${SHARD:-1}/${SHARDS:-1}"' in dry_run("bite")
    bite_all = dry_run("bite-all")
    assert 'if [ "${SHARD:-1}" = "1" ]; then' in bite_all
    assert "bite --self" in bite_all
    assert 'bite --shard "${SHARD:-1}/${SHARDS:-1}"' in bite_all

    bash = shutil.which("bash")
    assert bash
    script = (
        'if [ "${SHARD:-1}" = "1" ]; then echo RAN_BITE; fi; echo "SLICE=${SHARD:-1}/${SHARDS:-1}"'
    )
    clean_env = {k: v for k, v in os.environ.items() if k not in {"SHARD", "SHARDS"}}
    default = subprocess.run(  # noqa: S603
        [bash, "-ec", script], env=clean_env, capture_output=True, text=True, check=True
    )
    assert default.stdout.splitlines() == ["RAN_BITE", "SLICE=1/1"]
    slice_two = subprocess.run(  # noqa: S603
        [bash, "-ec", script],
        env={**clean_env, "SHARD": "2", "SHARDS": "4"},
        capture_output=True,
        text=True,
        check=True,
    )
    assert slice_two.stdout.splitlines() == ["SLICE=2/4"]

    deep = WORKFLOWS["deep.yml"]
    shape_block = deep.split("\n  shape:\n", 1)[1].split("\n  tier2:\n", 1)[0]
    assert "quality/" in shape_block
    assert "repository: Simon-GitHub-Code/ratchet" in shape_block
    assert 'bite --shard-check "${{ steps.shards.outputs.count }}"' in shape_block

    _, outputs, _ = shards(BINDING.replace("- Shards: 1", "- Shards: 3"), tmp_path, "deep.yml")
    assert outputs["count"] == "3"
    assert "bite-all" in json.loads(outputs["tier2_long"])
    assert "bite-all" not in json.loads(outputs["tier2"])
