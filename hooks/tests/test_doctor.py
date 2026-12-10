import json
import os
import subprocess
from pathlib import Path

import pytest

import doctor
import plugin_pin
from tests.repos import git, repository, write

PLUGIN = Path(__file__).resolve().parents[2]
SKILLS = PLUGIN / "skills"


def _make_fake_plugin(folder: Path, version: str = "1.2.3", extra: str = "") -> Path:
    folder.mkdir(parents=True, exist_ok=True)
    manifest = folder / ".claude-plugin/plugin.json"
    manifest.parent.mkdir(parents=True, exist_ok=True)
    manifest.write_text(json.dumps({"version": version}), encoding="utf-8")
    if extra:
        (folder / "extra.txt").write_text(extra, encoding="utf-8")
    return folder


def test_doctor_skill_runs_doctor_and_ends_with_route() -> None:
    text = (SKILLS / "doctor/SKILL.md").read_text(encoding="utf-8")
    assert "disable-model-invocation: true" in text
    assert 'scripts/doctor.py" --root .' in text
    assert 'scripts/route.py" --root .' in text
    assert "--repair-pins" in text
    assert "--prune-pins" in text


def test_versions_dir_and_safe_version_and_pinned_version(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    explicit = tmp_path / "explicit"
    assert doctor.versions_dir(explicit) == explicit
    monkeypatch.setenv(doctor.VERSIONS_ENV, str(tmp_path / "env-vers"))
    assert doctor.versions_dir() == tmp_path / "env-vers"
    monkeypatch.delenv(doctor.VERSIONS_ENV, raising=False)
    assert doctor.versions_dir(home=tmp_path) == tmp_path / ".ratchet/versions"

    assert doctor.safe_version(None) is None
    assert doctor.safe_version("..") is None
    assert doctor.safe_version("../bad") is None
    assert doctor.safe_version("0.27.0") == "0.27.0"

    assert doctor.pinned_version(tmp_path) == (None, None)
    (tmp_path / ".ratchet").mkdir()
    (tmp_path / ".ratchet/version").write_text("0.20.0\n", encoding="utf-8")
    assert doctor.pinned_version(tmp_path) == (None, "0.20.0")

    binding = tmp_path / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text(f"- Ratchet plugin: 0.21.0 at {'1' * 40}\n", encoding="utf-8")
    pin, ver = doctor.pinned_version(tmp_path)
    assert pin is not None
    assert ver == "0.21.0"


def test_pin_cache_check_and_repair(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    root = tmp_path / "repo"
    root.mkdir()
    versions = tmp_path / "versions"
    plugin = _make_fake_plugin(tmp_path / "plugin", "1.2.3")
    tree = plugin_pin.copy_tree_id(plugin)
    assert tree is not None

    assert doctor.check_pin_cache(root, plugin, versions=versions).status == "pass"
    assert doctor.repair_pin_cache(root, plugin, versions=versions).status == "pass"
    assert doctor.prune_pin_cache(root, plugin, versions=versions).status == "pass"

    binding = root / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text(f"- Ratchet plugin: 1.2.3 at {'1' * 40} tree {tree}\n", encoding="utf-8")

    warn = doctor.check_pin_cache(root, plugin, versions=versions)
    assert warn.status == "warn"
    assert "--repair-pins" in warn.action

    sym_versions = tmp_path / "sym-versions"
    sym_versions.symlink_to(tmp_path / "plugin")
    assert doctor.repair_pin_cache(root, plugin, versions=sym_versions).status == "fail"

    repaired = doctor.repair_pin_cache(root, plugin, versions=versions)
    assert repaired.status == "pass"
    assert doctor.check_pin_cache(root, plugin, versions=versions).status == "pass"
    assert "already healthy" in doctor.repair_pin_cache(root, plugin, versions=versions).summary

    (versions / "1.2.3/extra.txt").write_text("tampered", encoding="utf-8")
    assert doctor.check_pin_cache(root, plugin, versions=versions).status == "warn"
    other = _make_fake_plugin(tmp_path / "other", "9.9.9")
    assert doctor.check_pin_cache(root, other, versions=versions).status == "fail"
    assert "does not match" in doctor.check_pin_cache(root, other, versions=versions).details[0]

    home = tmp_path / "home"
    claude_copy = _make_fake_plugin(home / ".claude/plugins/cache/ratchet/ratchet/1.2.3", "1.2.3")
    assert plugin_pin.copy_tree_id(claude_copy) == tree
    assert doctor.repair_pin_cache(root, other, versions=versions, home=home).status == "pass"

    broken_home = tmp_path / "empty-home"
    (versions / "1.2.3/extra.txt").write_text("tampered", encoding="utf-8")
    assert (
        doctor.repair_pin_cache(root, other, versions=versions, home=broken_home).status == "fail"
    )

    def fail_stage(_src: Path, _base: Path, _dst: Path) -> None:
        raise OSError

    monkeypatch.setattr(doctor, "_stage_copy", fail_stage)
    assert doctor.repair_pin_cache(root, plugin, versions=versions).status == "fail"


def test_pin_cache_prune_and_no_tree_pin(tmp_path: Path) -> None:
    root = tmp_path / "repo"
    root.mkdir()
    versions = tmp_path / "versions"
    plugin = _make_fake_plugin(tmp_path / "plugin", "1.2.3")
    other = _make_fake_plugin(tmp_path / "other", "9.9.9")
    tree = plugin_pin.copy_tree_id(plugin)
    assert tree is not None

    binding = root / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text(f"- Ratchet plugin: 1.2.3 at {'1' * 40} tree {tree}\n", encoding="utf-8")

    assert doctor.repair_pin_cache(root, plugin, versions=versions).status == "pass"
    (versions / "1.2.3").rename(versions / "old-1.0.0")
    assert doctor.check_pin_cache(root, other, versions=versions).status == "fail"
    assert "no cached copy" in doctor.check_pin_cache(root, other, versions=versions).details[0]

    (versions / ".staging-dead").mkdir(parents=True)
    (versions / "1.2.3").mkdir(parents=True)
    (versions / "symlink-skip").symlink_to(plugin)
    (versions / "not-a-dir").write_text("x", encoding="utf-8")
    pruned = doctor.prune_pin_cache(root, plugin, versions=versions)
    assert pruned.status == "pass"
    assert "pruned 2" in pruned.summary
    assert (versions / "1.2.3").is_dir()
    assert doctor.prune_pin_cache(root, plugin, versions=versions).summary == (
        "no stale pin caches to prune"
    )

    no_tree_root = tmp_path / "no-tree-repo"
    (no_tree_root / ".ratchet").mkdir(parents=True)
    (no_tree_root / ".ratchet/version").write_text("1.2.3\n", encoding="utf-8")
    assert doctor.check_pin_cache(no_tree_root, plugin, versions=versions).status == "warn"


def test_stage_copy_cleans_up_on_error(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    source = _make_fake_plugin(tmp_path / "src", "1.2.3")
    (source / "__pycache__").mkdir()
    (source / "__pycache__/x.pyc").write_bytes(b"0")
    base = tmp_path / "dest"
    target = base / "1.2.3"
    doctor._stage_copy(source, base, target)  # noqa: SLF001
    assert not (target / "__pycache__").exists()

    def boom(*_args: object, **_kwargs: object) -> None:
        raise PermissionError

    monkeypatch.setattr(doctor.shutil, "copytree", boom)
    with pytest.raises(PermissionError):
        doctor._stage_copy(source, base, target)  # noqa: SLF001


def test_hook_latency_probes_pass_warn_and_fail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fast = doctor.check_hook_latency(tmp_path, PLUGIN, warn_ms=10_000.0)
    assert fast.status == "pass"
    assert "guard.py" in fast.summary

    slow = doctor.check_hook_latency(tmp_path, PLUGIN, warn_ms=0.0)
    assert slow.status == "warn"

    empty_plugin = tmp_path / "empty-plugin"
    empty_plugin.mkdir()
    missing = doctor.check_hook_latency(tmp_path, empty_plugin)
    assert missing.status == "fail"

    bad_plugin = tmp_path / "bad-plugin"
    (bad_plugin / "hooks").mkdir(parents=True)
    (bad_plugin / "hooks/guard.py").write_text(
        "import sys; sys.stderr.write('boom\\n'); raise SystemExit(2)\n", encoding="utf-8"
    )
    (bad_plugin / "hooks/ci_watch.py").write_text("raise SystemExit(1)\n", encoding="utf-8")
    failed = doctor.check_hook_latency(tmp_path, bad_plugin)
    assert failed.status == "fail"
    assert any("boom" in d for d in failed.details)
    assert any("exit 1" in d for d in failed.details)

    def raise_timeout(*_args: object, **_kwargs: object) -> None:
        raise subprocess.TimeoutExpired(["python3"], 0.1)

    monkeypatch.setattr(doctor.subprocess, "run", raise_timeout)
    ok, _elapsed, detail = doctor.probe_hook(PLUGIN / "hooks/guard.py", {})
    assert not ok
    assert "guard.py" in detail


def test_companions_check(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    standalone = doctor.check_companions(tmp_path, home=tmp_path)
    assert standalone.status == "pass"
    assert "standalone" in standalone.summary

    monkeypatch.setattr(doctor.companions, "installed_plugins", lambda **_kw: {"pstack"})
    monkeypatch.setattr(doctor.companions, "check_all", lambda **_kw: [])
    healthy = doctor.check_companions(tmp_path, home=tmp_path)
    assert healthy.status == "pass"
    assert "pstack" in healthy.summary

    monkeypatch.setattr(doctor.companions, "check_all", lambda **_kw: ["drift: missing slug"])
    drifted = doctor.check_companions(tmp_path, home=tmp_path)
    assert drifted.status == "warn"
    assert "drift: missing slug" in drifted.details


def test_companions_check_opt_in_discovery_and_config_advisories(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("RATCHET_USER_CONFIG", raising=False)
    repo = tmp_path / "repo"
    repo.mkdir()
    home = tmp_path / "home"
    home.mkdir()

    standalone = doctor.check_companions(repo, home=home)
    assert standalone.status == "pass"
    assert "standalone" in standalone.summary
    assert standalone.details == ()
    assert standalone.action == ""

    acme = home / ".gemini/config/plugins/acme/skills/code-review"
    acme.mkdir(parents=True)
    (acme / "SKILL.md").write_text("---\nname: code-review\n---\n", encoding="utf-8")
    worker = home / ".gemini/config/plugins/acme/skills/worker.md"
    worker.write_text("rules\n", encoding="utf-8")

    discovered = doctor.check_companions(repo, home=home)
    assert discovered.status == "pass"
    assert "acme" in discovered.summary
    assert any("opt-in ~/.ratchet/config.toml snippet" in d for d in discovered.details)
    assert any("worker_preamble_files" in d for d in discovered.details)
    assert "--discover" in discovered.action

    user_cfg = home / ".ratchet/config.toml"
    user_cfg.parent.mkdir(parents=True)
    user_cfg.write_text(
        f'worker_preamble_files = ["{worker}", "{home / "missing-worker.md"}"]\n'
        '[companions.roles]\nreview = "acme:code-review"\n',
        encoding="utf-8",
    )
    advisory = doctor.check_companions(repo, home=home)
    assert advisory.status == "warn"
    assert "advisory" in advisory.summary
    assert any("missing worker preamble file" in d for d in advisory.details)
    assert str(user_cfg) in advisory.action


def test_companions_check_configured_status_and_repo_toml_cases(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("RATCHET_USER_CONFIG", raising=False)
    repo = tmp_path / "repo"
    repo.mkdir()
    home = tmp_path / "home"
    acme = home / ".gemini/config/plugins/acme/skills/code-review"
    acme.mkdir(parents=True)
    (acme / "SKILL.md").write_text("---\nname: code-review\n---\n", encoding="utf-8")
    worker = home / ".gemini/config/plugins/acme/skills/worker.md"
    worker.write_text("rules\n", encoding="utf-8")
    user_cfg = home / ".ratchet/config.toml"
    user_cfg.parent.mkdir(parents=True)
    user_cfg.write_text(
        f'worker_preamble_files = ["{worker}"]\n[companions.roles]\nreview = "acme:code-review"\n',
        encoding="utf-8",
    )
    (repo / "ratchet.toml").write_text(
        '[companions.roles]\nspec = "uninstalled:spec"\n',
        encoding="utf-8",
    )
    configured = doctor.check_companions(repo, home=home)
    assert configured.status == "pass"
    assert any("user config:" in d for d in configured.details)
    assert any("repo config:" in d for d in configured.details)
    assert any("worker preamble: 1 line(s)" in d for d in configured.details)
    assert any("role hooks: review=acme:code-review" in d for d in configured.details)
    assert not any("opt-in ~/.ratchet/config.toml snippet" in d for d in configured.details)
    assert configured.action == ""

    empty_home = tmp_path / "empty-home"
    empty_home.mkdir()
    bad_repo = tmp_path / "bad-repo"
    bad_repo.mkdir()
    (bad_repo / "ratchet.toml").write_text("broken = [toml\n", encoding="utf-8")
    bad_toml = doctor.check_companions(bad_repo, home=empty_home)
    assert bad_toml.status == "warn"
    assert str(bad_repo / "ratchet.toml") in bad_toml.action

    clean_repo = tmp_path / "clean-repo"
    clean_repo.mkdir()
    (clean_repo / "ratchet.toml").write_text("[companions]\n", encoding="utf-8")
    repo_only = doctor.check_companions(clean_repo, home=empty_home)
    assert repo_only.status == "pass"
    assert "configured" in repo_only.summary


def test_ci_watch_and_locks_check(tmp_path: Path) -> None:
    assert doctor.check_ci_watch_and_locks(tmp_path).status == "pass"

    root = repository(tmp_path / "repo")
    assert doctor.check_ci_watch_and_locks(root, now=10000.0).status == "pass"

    state = root / ".git/ratchet-ci-watch.json"
    state.write_text("{bad json", encoding="utf-8")
    assert doctor.check_ci_watch_and_locks(root, now=10000.0).status == "fail"

    state.write_text("[]", encoding="utf-8")
    assert doctor.check_ci_watch_and_locks(root, now=10000.0).status == "fail"

    state.write_text(
        json.dumps(
            {
                "watches": {
                    "active": {"created_at": 9500.0},
                    "expired": {"created_at": 100.0},
                    "bad-entry": {"created_at": True},
                }
            }
        ),
        encoding="utf-8",
    )
    lock_file = root / ".git/ratchet-ci-watch.json.lock"
    lock_file.write_text("", encoding="utf-8")
    os.utime(lock_file, (1000.0, 1000.0))
    fresh_lock = root / ".git/fresh.lock"
    fresh_lock.write_text("", encoding="utf-8")
    os.utime(fresh_lock, (9990.0, 9990.0))
    sym_lock = root / ".git/sym.lock"
    sym_lock.symlink_to(lock_file)

    warn = doctor.check_ci_watch_and_locks(root, stale_lock_seconds=3600.0, now=10000.0)
    assert warn.status == "warn"
    assert "1 active watch(es)" in warn.summary
    assert any("2 expired" in d for d in warn.details)
    assert any("stale lock" in d for d in warn.details)


def test_orphan_worktrees_check(tmp_path: Path) -> None:
    assert doctor.check_orphan_worktrees(tmp_path).status == "pass"

    root = repository(tmp_path / "repo")
    assert doctor.check_orphan_worktrees(root, temp_roots=(tmp_path / "fake-tmp",)).status == "pass"

    wt_normal = tmp_path / "normal-wt"
    git(root, "worktree", "add", "-q", "-b", "wt-normal", str(wt_normal), "main")
    assert doctor.check_orphan_worktrees(root, temp_roots=(tmp_path / "fake-tmp",)).status == "pass"

    fake_tmp = tmp_path / "fake-tmp"
    fake_tmp.mkdir()
    wt_temp = fake_tmp / "temp-wt"
    git(root, "worktree", "add", "-q", "-b", "wt-temp", str(wt_temp), "main")
    wt_prunable = tmp_path / "gone-wt"
    git(root, "worktree", "add", "-q", "-b", "wt-gone", str(wt_prunable), "main")
    subprocess.run(["rm", "-rf", str(wt_prunable)], check=True)  # noqa: S603, S607

    warn = doctor.check_orphan_worktrees(root, temp_roots=(fake_tmp,))
    assert warn.status == "warn"
    assert any("temp worktree" in d for d in warn.details)
    assert any("prunable worktree" in d for d in warn.details)

    assert doctor._parse_worktree_porcelain("worktree /a\n\n\n") == [(Path("/a"), False)]  # noqa: SLF001


def test_main_and_rendering_text_and_json(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = repository(tmp_path / "repo")
    versions = tmp_path / "versions"
    write(root, "README.md", "hi\n")

    code = doctor.main(
        [
            "doctor.py",
            "--root",
            str(root),
            "--plugin",
            str(PLUGIN),
            "--versions-dir",
            str(versions),
            "--home",
            str(tmp_path),
            "--repair-pins",
            "--prune-pins",
            "--hook-warn-ms",
            "10000",
        ]
    )
    assert code == 0
    out = capsys.readouterr().out
    assert out.startswith("ratchet-doctor: ")

    code_json = doctor.main(
        [
            "doctor.py",
            "--root",
            str(root),
            "--plugin",
            str(PLUGIN),
            "--versions-dir",
            str(versions),
            "--home",
            str(tmp_path),
            "--hook-warn-ms",
            "10000",
            "--json",
        ]
    )
    assert code_json == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["verdict"] in ("pass", "warn")
    assert len(payload["checks"]) == 5

    rendered = doctor.render_text(
        [
            doctor.CheckResult("a", "pass", "ok"),
            doctor.CheckResult("b", "warn", "slow", ("d1",), "fix b"),
            doctor.CheckResult("c", "fail", "bad", ("d2",), "fix c"),
        ]
    )
    assert rendered.startswith("ratchet-doctor: fail (1 pass, 1 warn, 1 fail)\n")
    assert "  next: fix c\n" in rendered
    payload_fail = json.loads(
        doctor.render_json([doctor.CheckResult("c", "fail", "bad", action="fix c")])
    )
    assert payload_fail["verdict"] == "fail"
    assert payload_fail["actions"] == ["fix c"]
