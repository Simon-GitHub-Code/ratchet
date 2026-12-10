from __future__ import annotations

import json
import shutil
import subprocess
import time
import tomllib
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

import instant_floor
import ratchet_bin
import ratchet_run
import shadow_mode

if TYPE_CHECKING:
    from collections.abc import Sequence

ROOT = Path(__file__).resolve().parents[2]
PACKS_DIR = ROOT / "packs"
GIT = shutil.which("git") or "git"

LEGACY_PY = (
    "#!/usr/bin/env python3\n"
    "# legacy prose explanation\n"
    "# another legacy note\n"
    "def legacy_fn(x, y):\n"
    "    if x > 0 and y > 0:\n"
    "        return x + y  # noqa: E501\n"
    "    elif x < 0 or y < 0:\n"
    "        return x - y  # type: ignore\n"
    "    return 0\n"
)
LEGACY_JS = (
    "/* legacy block */\n"
    "* block line\n"
    "// legacy slash comment\n"
    "function check(a, b) {\n"
    "  // eslint-disable-next-line\n"
    "  if (a && b || a > 1) {\n"
    "    return a > 0 ? 1 : 0;\n"
    "  }\n"
    "  return 0;\n"
    "}\n"
)
LEGACY_TEST = "def test_a():\n    assert True\n\nasync def test_b():\n    assert True\n"
SPIKY_PY = (
    "def giant(a, b, c, d, e, f):\n"
    "    if a:\n"
    "        if b:\n"
    "            if c:\n"
    "                for i in d:\n"
    "                    while e:\n"
    "                        if f and a or b:\n"
    "                            if c:\n"
    "                                if d:\n"
    "                                    if e:\n"
    "                                        return 1  # noqa: C901\n"
    "    return 0\n"
)


def _git(repo: Path, args: Sequence[str]) -> None:
    subprocess.run(  # noqa: S603
        [GIT, *args],
        cwd=repo,
        check=True,
        capture_output=True,
        env={
            "PATH": "/usr/local/bin:/usr/bin:/bin",
            "GIT_AUTHOR_NAME": "Test",
            "GIT_AUTHOR_EMAIL": "test@example.com",
            "GIT_COMMITTER_NAME": "Test",
            "GIT_COMMITTER_EMAIL": "test@example.com",
        },
    )


def _seed_brownfield_repo(tmp_path: Path) -> Path:
    repo = tmp_path / "messy-brownfield"
    (repo / "src").mkdir(parents=True)
    (repo / "tests").mkdir(parents=True)
    _git(repo, ["init", "-q", "-b", "main"])
    (repo / "src/legacy.py").write_text(LEGACY_PY, encoding="utf-8")
    (repo / "src/helper.js").write_text(LEGACY_JS, encoding="utf-8")
    (repo / "tests/test_legacy.py").write_text(LEGACY_TEST, encoding="utf-8")
    (repo / "coverage.xml").write_text(
        '<coverage line-rate="0.62" lines-valid="100" lines-covered="62"/>\n',
        encoding="utf-8",
    )
    (repo / ".gitignore").write_text("*.pyc", encoding="utf-8")
    _git(repo, ["add", "."])
    _git(repo, ["commit", "-q", "-m", "legacy initial"])
    return repo


def _setup_flaky_and_risky_commits(repo: Path, tmp_path: Path) -> None:
    flake_flag = tmp_path / "flake.marker"
    flaky_cmd = f"if [ ! -f '{flake_flag}' ]; then touch '{flake_flag}'; exit 1; else exit 0; fi"
    cfg = tomllib.loads((repo / instant_floor.CONFIG_FILENAME).read_text(encoding="utf-8"))
    for gate in cfg["gate"]:
        gate["command"] = flaky_cmd if gate["name"] == "unit" else "true"
    cfg["gate"].append({"name": "deep", "tier": "2", "command": "false"})
    (repo / instant_floor.CONFIG_FILENAME).write_text(
        shadow_mode._render_config_with_opt_ins(cfg),  # noqa: SLF001
        encoding="utf-8",
    )
    _git(
        repo,
        [
            "add",
            "ratchet.toml",
            "guards/manifest.toml",
            "quality/bites.toml",
            "quality/thresholds.toml",
            ".gitignore",
        ],
    )
    _git(repo, ["commit", "-q", "-m", "adopt shadow"])
    shadow_mode.record_shadow_eval(
        repo,
        shadow_mode.ShadowEvalRecord(
            commit="clean123",
            branch="feat/clean",
            passed=True,
            violations=(),
            guard_hits=(),
            tier0_ms=100,
            tier1_ms=250,
            flaky_checks=(),
        ),
    )
    (repo / shadow_mode.EVENTS_TSV_REL).write_text(
        "date\tevent\tsign\tanswer\n"
        "short\n"
        "2026-12-10\tguard\tguard:ratchet-core\tdenied\n"
        "2026-12-10\tdeny\tguard:test-contracts\tdenied\n"
        "2026-12-10\tdrift\thotspot:a\tdeclined\n",
        encoding="utf-8",
    )
    (repo / "coverage.xml").write_text('<coverage line-rate="0.55"/>\n', encoding="utf-8")
    (repo / "src/spiky.py").write_text(SPIKY_PY, encoding="utf-8")
    _git(repo, ["add", "src/spiky.py", "coverage.xml"])
    _git(repo, ["commit", "-q", "-m", "risky change"])


def _assert_shadow_report_catches(
    report: shadow_mode.ShadowReportResult,
) -> None:
    assert (report.mode, report.evaluated_count, report.would_auto_merge_count) == ("shadow", 4, 1)
    assert report.would_auto_merge_pct == 25.0
    assert report.would_catch_count >= 5
    expected_cats = {
        "coverage_drop",
        "complexity_spike",
        "new_suppressions",
        "guard_hit",
        "flaky_check",
    }
    assert expected_cats <= report.would_catch_breakdown.keys()
    assert report.guard_hits_count >= 3
    assert len(report.top_guard_rules) >= 2
    assert len(report.ceiling_headroom) == 2
    assert "would_auto_merge:" in report.format_text()
    assert report.to_dict()["baseline"]["coverage_pct"] == 62.0


def _assert_enforce_transition(repo: Path, gh_calls: list[list[str]]) -> None:
    dry_enf = shadow_mode.enforce_shadow(repo, branch="ratchet/enforce", apply=True, dry_run=True)
    assert (dry_enf.applied, dry_enf.branch_created) == (False, False)
    assert "62.0%" in dry_enf.pr_body
    assert "dry-run" in dry_enf.format_text()
    assert dry_enf.to_dict()["applied"] is False

    enforced = shadow_mode.enforce_shadow(repo, branch="ratchet/enforce", apply=True)
    assert gh_calls == []
    assert (enforced.applied, enforced.branch_created, enforced.pr_opened) == (True, True, False)
    assert (repo / shadow_mode.SHADOW_ENFORCE_PR_REL).is_file()
    assert "ratchet enforce: enforced" in enforced.format_text()
    assert enforced.to_dict()["branch_created"] is True
    post_cfg = tomllib.loads((repo / instant_floor.CONFIG_FILENAME).read_text(encoding="utf-8"))
    assert post_cfg["opt_ins"]["shadow_mode"] is False
    assert post_cfg["ceilings"]["thresholds"]["coverage.baseline"] == 62.0
    assert (repo / "src/legacy.py").read_text(encoding="utf-8") == LEGACY_PY

    with pytest.raises(shadow_mode.ShadowError, match="not currently in shadow mode"):
        shadow_mode.enforce_shadow(repo)


def test_synthetic_brownfield_adopt_and_shadow_report(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = _seed_brownfield_repo(tmp_path)
    started = time.monotonic()
    dry = shadow_mode.adopt_shadow(repo, PACKS_DIR)
    assert (dry.applied, dry.written_paths) == (False, ())
    assert (dry.baseline.coverage_pct, dry.baseline.coverage_source) == (62.0, "coverage.xml")
    assert (dry.baseline.suppressions, dry.baseline.legacy_prose_comments) == (3, 5)
    assert dry.baseline.test_count == 2
    assert "dry-run shadow mode" in dry.format_text()
    assert dry.to_dict()["mode"] == "shadow"

    applied = shadow_mode.adopt_shadow(
        repo, PACKS_DIR, options=shadow_mode.ShadowAdoptOptions(apply=True)
    )
    assert time.monotonic() - started < 5.0
    assert applied.applied is True
    assert "adopted shadow mode" in applied.format_text()
    assert (repo / "src/legacy.py").read_text(encoding="utf-8") == LEGACY_PY
    assert ".ratchet/shadow-log.jsonl" in (repo / ".gitignore").read_text(encoding="utf-8")
    assert (repo / shadow_mode.THRESHOLDS_REL).is_file()

    _setup_flaky_and_risky_commits(repo, tmp_path)

    gh_calls: list[list[str]] = []
    real_run = subprocess.run

    def spy_run(
        cmd: list[str], *args: object, **kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        if cmd and cmd[0] == "gh":
            gh_calls.append(cmd)
        return real_run(cmd, *args, **kwargs)  # type: ignore[arg-type, return-value]

    monkeypatch.setattr(subprocess, "run", spy_run)
    report = shadow_mode.shadow_report(repo, since_commits=3, run_eval=True)
    assert gh_calls == []
    _assert_shadow_report_catches(report)
    _assert_enforce_transition(repo, gh_calls)


def test_coverage_parsers() -> None:
    assert shadow_mode.parse_coverage_xml('<coverage line-rate="0.755"/>') == 75.5
    assert shadow_mode.parse_coverage_xml('<coverage line-rate="80"/>') == 80.0
    assert shadow_mode.parse_coverage_xml('<coverage line-rate="bad"/>') is None
    assert (
        shadow_mode.parse_coverage_xml('<coverage lines-valid="200" lines-covered="124"/>') == 62.0
    )
    assert shadow_mode.parse_coverage_xml('<coverage lines-valid="0" lines-covered="0"/>') is None
    assert shadow_mode.parse_coverage_xml("<coverage/>") is None

    assert shadow_mode.parse_lcov_info("SF:a.rs\nLF:50\nLH:31\nend_of_record\n") == 62.0
    assert shadow_mode.parse_lcov_info("SF:a.rs\nLF:0\nLH:0\n") is None

    assert shadow_mode.parse_coverage_json('{"totals":{"percent_covered":64.25}}') == 64.2
    assert shadow_mode.parse_coverage_json('{"total":{"lines":{"pct":71.0}}}') == 71.0
    assert shadow_mode.parse_coverage_json('{"coverage_pct":58.0}') == 58.0
    assert shadow_mode.parse_coverage_json('{"line_coverage":49.5}') == 49.5
    assert shadow_mode.parse_coverage_json('{"totals":"bad"}') is None
    assert shadow_mode.parse_coverage_json('{"coverage_pct":true}') is None
    assert shadow_mode.parse_coverage_json("[]") is None
    assert shadow_mode.parse_coverage_json("{") is None


def test_scan_edge_cases_and_helpers(tmp_path: Path) -> None:
    repo = tmp_path / "lcov"
    (repo / "sub/nested").mkdir(parents=True)
    (repo / "node_modules").mkdir()
    (repo / "node_modules/skip.js").write_text("// skip\n", encoding="utf-8")
    (repo / "lcov.info").write_text("LF:100\nLH:62\n", encoding="utf-8")
    (repo / "README.md").write_text("docs\n", encoding="utf-8")
    (repo / "sub/bad.rs").write_bytes(b"\xff\xfe")
    rust_src = (
        "#[derive(Debug)]\n#[allow(dead_code)]\nfn a() {\n  if x {}\n}\nfn b() {\n  match y {}\n}\n"
    )
    (repo / "sub/nested/mod.rs").write_text(rust_src, encoding="utf-8")
    base = shadow_mode.scan_baseline(repo)
    assert (base.coverage_pct, base.coverage_source) == (62.0, "lcov.info")

    json_repo = tmp_path / "cov-json"
    json_repo.mkdir()
    (json_repo / "coverage.xml").write_text("<empty/>\n", encoding="utf-8")
    (json_repo / "coverage.json").write_text('{"coverage_pct": 70.0}\n', encoding="utf-8")
    base_json = shadow_mode.scan_baseline(json_repo)
    assert (base_json.coverage_pct, base_json.coverage_source) == (70.0, "coverage.json")

    ov = shadow_mode.scan_baseline(json_repo, coverage=82.5, max_cyclomatic=14, test_count=7)
    assert (ov.coverage_pct, ov.coverage_source, ov.max_cyclomatic, ov.test_count) == (
        82.5,
        "override",
        14,
        7,
    )

    with pytest.raises(shadow_mode.ShadowError, match="coverage"):
        shadow_mode.scan_baseline(json_repo, coverage=150.0)
    with pytest.raises(shadow_mode.ShadowError, match="max_cyclomatic"):
        shadow_mode.scan_baseline(json_repo, max_cyclomatic=0)

    assert shadow_mode._toml_key("plain_key") == "plain_key"  # noqa: SLF001
    assert shadow_mode._toml_key("dotted.key") == '"dotted.key"'  # noqa: SLF001
    flag: object = True
    assert shadow_mode._as_int(flag, 5) == 5  # noqa: SLF001
    assert shadow_mode._as_float(flag, 1.5) == 1.5  # noqa: SLF001
    hr = shadow_mode._compute_tier_headroom("tier0", 0.0, [])  # noqa: SLF001
    assert (hr.headroom_pct, hr.avg_elapsed_ms) == (0.0, 0)


def _make_preexisting_repo(tmp_path: Path) -> Path:
    repo = tmp_path / "plain"
    repo.mkdir()
    (repo / ".gitignore").write_text(".ratchet/\n", encoding="utf-8")
    for sub in ("guards", "quality", ".ratchet"):
        (repo / sub).mkdir()
    (repo / "guards/manifest.toml").write_text("# kept\n", encoding="utf-8")
    (repo / "quality/bites.toml").write_text("# kept\n", encoding="utf-8")
    (repo / "quality/thresholds.toml").write_text("# kept\n", encoding="utf-8")
    (repo / ".ratchet/shadow-log.jsonl").write_text("", encoding="utf-8")
    return repo


def test_working_tree_fallback_and_validation_errors(tmp_path: Path) -> None:
    repo = _make_preexisting_repo(tmp_path)
    adopted = shadow_mode.adopt_shadow(
        repo, PACKS_DIR, options=shadow_mode.ShadowAdoptOptions(apply=True, test_count=2)
    )
    assert len(adopted.written_paths) == 2

    with pytest.raises(shadow_mode.ShadowError, match="--force"):
        shadow_mode.adopt_shadow(
            repo, PACKS_DIR, options=shadow_mode.ShadowAdoptOptions(apply=True)
        )
    with pytest.raises(shadow_mode.ShadowError, match="unknown stack pack"):
        shadow_mode.adopt_shadow(
            repo, PACKS_DIR, options=shadow_mode.ShadowAdoptOptions(pack_id="missing-pack")
        )

    forced = shadow_mode.adopt_shadow(
        repo,
        PACKS_DIR,
        options=shadow_mode.ShadowAdoptOptions(apply=True, force=True, test_count=2),
    )
    assert forced.applied is True

    cfg = tomllib.loads((repo / instant_floor.CONFIG_FILENAME).read_text(encoding="utf-8"))
    for gate in cfg["gate"]:
        gate["command"] = "exit 2" if gate["name"] == "unit" else "true"
    cfg["gate"][0].update({"paths": ["src/**"], "question": "", "tool": ""})
    cfg["gate"][0].pop("timeout_seconds", None)
    cfg["ceilings"] = {"thresholds": cfg["ceilings"]["thresholds"]}
    cfg["guard"][0]["reason"] = ""
    (repo / instant_floor.CONFIG_FILENAME).write_text(
        shadow_mode._render_config_with_opt_ins(cfg),  # noqa: SLF001
        encoding="utf-8",
    )
    (repo / shadow_mode.SHADOW_BASELINE_REL).unlink()
    (repo / shadow_mode.SHADOW_LOG_REL).unlink()

    empty_rep = shadow_mode.shadow_report(repo)
    assert (empty_rep.evaluated_count, empty_rep.baseline.coverage_source) == (0, "config")
    records = shadow_mode.evaluate_shadow(repo, since_commits=0)
    assert (len(records), records[0].commit, records[0].passed) == (1, "working-tree", False)
    assert shadow_mode._recent_commits(repo, 2) == []  # noqa: SLF001
    assert shadow_mode._commit_added_suppressions(repo, "deadbeef") == 0  # noqa: SLF001

    (repo / shadow_mode.SHADOW_BASELINE_REL).write_text("bad = [\n", encoding="utf-8")
    with pytest.raises(shadow_mode.ShadowError, match="invalid shadow baseline"):
        shadow_mode.shadow_report(repo)
    (repo / shadow_mode.SHADOW_BASELINE_REL).unlink()

    (repo / shadow_mode.SHADOW_LOG_REL).write_text("not-json\n", encoding="utf-8")
    with pytest.raises(shadow_mode.ShadowError, match="invalid shadow log"):
        shadow_mode.shadow_report(repo)
    (repo / shadow_mode.SHADOW_LOG_REL).write_text("[]\n", encoding="utf-8")
    with pytest.raises(shadow_mode.ShadowError, match="JSON object"):
        shadow_mode.shadow_report(repo)
    (repo / shadow_mode.SHADOW_LOG_REL).write_text("\n", encoding="utf-8")


def test_config_and_coverage_read_errors(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    repo = _make_preexisting_repo(tmp_path)
    with pytest.raises(shadow_mode.ShadowError, match="cannot load"):
        shadow_mode.shadow_report(tmp_path / "missing")
    with pytest.raises(shadow_mode.ShadowError, match="missing \\[project\\]"):
        shadow_mode._render_config_with_opt_ins({"project": "nope"})  # noqa: SLF001

    orig_is_file = Path.is_file
    (repo / "coverage.xml").mkdir()
    monkeypatch.setattr(
        Path,
        "is_file",
        lambda self: (
            True if (self.name == "coverage.xml" and self.parent == repo) else orig_is_file(self)
        ),
    )
    assert shadow_mode._detect_coverage(repo) == (0.0, "default")  # noqa: SLF001


def test_io_errors_open_pr_and_cli_offline(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    repo = _make_preexisting_repo(tmp_path)
    shadow_mode.adopt_shadow(repo, PACKS_DIR, options=shadow_mode.ShadowAdoptOptions(apply=True))

    blocker = tmp_path / "blocker"
    blocker.write_text("x", encoding="utf-8")
    with pytest.raises(shadow_mode.ShadowError, match="cannot write"):
        shadow_mode._write_text(blocker / "nested/a.txt", "x")  # noqa: SLF001
    rec = shadow_mode.ShadowEvalRecord(
        commit="a",
        branch="b",
        passed=True,
        violations=(),
        guard_hits=(),
        tier0_ms=0,
        tier1_ms=0,
        flaky_checks=(),
    )
    with pytest.raises(shadow_mode.ShadowError, match="cannot write"):
        shadow_mode.record_shadow_eval(blocker / "nested", rec)

    bare_project = {
        "name": "p",
        "ratchet_version": "0.1",
        "application_types": [],
        "lifecycle": "draft",
        "merge": "owner",
        "default_branch": "main",
    }
    assert shadow_mode._render_config_with_opt_ins({"project": bare_project}).startswith(  # noqa: SLF001
        "[project]\n"
    )
    minimal_toml = shadow_mode._render_config_with_opt_ins(  # noqa: SLF001
        {
            "project": bare_project,
            "gate": ["skip"],
            "guard": ["skip"],
            "ceilings": {},
            "opt_ins": {},
        }
    )
    assert minimal_toml.startswith("[project]\n")

    with pytest.raises(shadow_mode.ShadowError, match="git checkout"):
        shadow_mode.enforce_shadow(repo, branch="ratchet/enforce", apply=True)

    def fake_gh_fail(
        cmd: list[str], *_args: object, **_kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(cmd, 1, "", "gh failed")

    monkeypatch.setattr(subprocess, "run", fake_gh_fail)
    with pytest.raises(shadow_mode.ShadowError, match="gh pr create failed"):
        shadow_mode.enforce_shadow(repo, apply=True, open_pr=True)

    def fake_gh_ok(
        cmd: list[str], *_args: object, **_kwargs: object
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(cmd, 0, "https://example.invalid/pr/1\n", "")

    monkeypatch.setattr(subprocess, "run", fake_gh_ok)
    shadow_mode.adopt_shadow(
        repo, PACKS_DIR, options=shadow_mode.ShadowAdoptOptions(apply=True, force=True)
    )
    opened = shadow_mode.enforce_shadow(repo, apply=True, open_pr=True)
    assert opened.pr_opened is True
    assert shadow_mode.shadow_report(repo).mode == "enforced"

    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: None)
    adopt_argv = [
        "adopt-shadow",
        "--repo",
        str(repo),
        "--registry",
        str(PACKS_DIR),
        "--apply",
        "--force",
        "--json",
    ]
    assert shadow_mode.main(adopt_argv) == 0
    assert json.loads(capsys.readouterr().out)["mode"] == "shadow"
    assert shadow_mode.main(["shadow-report", "--repo", str(repo), "--offline"]) == 0
    assert "ratchet shadow-report" in capsys.readouterr().out
    assert shadow_mode.main(["enforce", "--repo", str(repo), "--dry-run", "--offline"]) == 0
    assert "ratchet enforce: dry-run" in capsys.readouterr().out
    missing_argv = ["shadow-report", "--repo", str(tmp_path / "missing"), "--offline"]
    assert shadow_mode.main(missing_argv) == 1
    assert "shadow-mode:" in capsys.readouterr().err


def test_native_delegation_and_ratchet_run_registry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert {"shadow-adopt", "shadow-report", "shadow-enforce"} <= ratchet_run.REGISTRY.keys()

    seen: list[list[str]] = []
    fake_bin = tmp_path / "ratchet"
    monkeypatch.setattr(ratchet_bin, "resolve_binary", lambda **_kw: fake_bin)

    def fake_run(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        seen.append(cmd)
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(subprocess, "run", fake_run)

    adopt_full = [
        "adopt-shadow",
        "--repo",
        str(tmp_path),
        "--registry",
        str(PACKS_DIR),
        "--pack",
        "python-uv",
        "--coverage",
        "62",
        "--max-cyclomatic",
        "12",
        "--test-count",
        "3",
        "--apply",
        "--force",
        "--json",
    ]
    assert shadow_mode.main(adopt_full) == 0
    assert seen[-1][:3] == [str(fake_bin), "adopt", "--shadow"]
    assert {"--coverage", "--max-cyclomatic", "--test-count", "--force", "--json"} <= set(seen[-1])

    assert shadow_mode.main(["adopt-shadow", "--repo", str(tmp_path)]) == 0
    assert "--force" not in seen[-1]

    rep_eval = ["shadow-report", "--repo", str(tmp_path), "--since-commits", "3", "--eval"]
    assert shadow_mode.main(rep_eval) == 0
    assert seen[-1][:2] == [str(fake_bin), "shadow-report"]
    assert "--eval" in seen[-1]

    assert shadow_mode.main(["shadow-report", "--repo", str(tmp_path)]) == 0
    assert "--eval" not in seen[-1]

    enf_full = [
        "enforce",
        "--repo",
        str(tmp_path),
        "--branch",
        "ratchet/enforce",
        "--apply",
        "--dry-run",
        "--open-pr",
    ]
    assert shadow_mode.main(enf_full) == 0
    assert seen[-1][:2] == [str(fake_bin), "enforce"]
    assert {"--branch", "--apply", "--dry-run", "--open-pr"} <= set(seen[-1])

    assert shadow_mode.main(["enforce", "--repo", str(tmp_path)]) == 0
    assert "--branch" not in seen[-1]
