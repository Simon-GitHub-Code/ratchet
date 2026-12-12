import json
import os
import re
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

import plugin_pin
from ratchet_guards import events, session
from tests import repos
from tests.support import PLUGIN_ROOT

STANZA = "This repository follows the method: load the `ratchet:method` skill first.\n"
STANCE = "## The stance\n\nWork as a critical rationalist.\n\n- One.\n- Two.\n"
SKILL = "---\nname: method\n---\n\n# The method\n\nIntro.\n\n" + STANCE + "\n## Working\n\nLater.\n"
STEP = '{"command": "/ratchet:adopt", "why": "no binding", "then": "grill", "stage": "adopt"}'


def silent(_argv: list[str]) -> str | None:
    return None


def checkout(tmp_path: Path, *, stanza: bool, binding: bool, file: str = "AGENTS.md") -> Path:
    root = tmp_path / "repo"
    (root / ".git").mkdir(parents=True)
    if stanza:
        (root / file).write_text(STANZA, encoding="utf-8")
    if binding:
        (root / session.BINDING).parent.mkdir(parents=True)
        (root / session.BINDING).write_text("# Binding\n", encoding="utf-8")
    return root


def plugin(tmp_path: Path, *, skill: str | None = SKILL, route: bool = False) -> Path:
    root = tmp_path / "plugin"
    (root / session.METHOD_SKILL).parent.mkdir(parents=True, exist_ok=True)
    if skill is not None:
        (root / session.METHOD_SKILL).write_text(skill, encoding="utf-8")
    if route:
        (root / session.ROUTE_SCRIPT).parent.mkdir(parents=True, exist_ok=True)
        (root / session.ROUTE_SCRIPT).write_text("print('{}')\n", encoding="utf-8")
    return root


def test_a_directory_that_is_not_a_repository_gets_nothing(tmp_path: Path) -> None:
    assert session.message(tmp_path / "loose", plugin(tmp_path)) is None


def test_a_bare_repository_gets_one_quiet_safety_mode_line_and_skips_route(
    tmp_path: Path,
) -> None:
    root = checkout(tmp_path, stanza=False, binding=False)
    calls: list[list[str]] = []
    line = session.message(root, plugin(tmp_path, route=True), calls.append)
    assert line is not None
    assert line.startswith(f"Ratchet Safety: active for {root}")
    assert "\n" not in line
    assert ".ratchet-ignore" in line
    assert "/ratchet:init" in line
    assert "names no method" not in line
    assert "## The stance" not in line
    assert calls == []


def test_a_ratchet_ignore_sentinel_silences_the_session_banner(tmp_path: Path) -> None:
    bare = checkout(tmp_path / "bare", stanza=False, binding=False)
    (bare / ".ratchet-ignore").write_text("", encoding="utf-8")
    assert session.message(bare, plugin(tmp_path)) is None

    adopted_root = checkout(tmp_path / "adopted", stanza=True, binding=True)
    (adopted_root / ".ratchet-ignore").write_text("", encoding="utf-8")
    assert session.message(adopted_root, plugin(tmp_path)) is None


def test_a_stanza_without_a_binding_is_told_to_adopt(tmp_path: Path) -> None:
    root = checkout(tmp_path, stanza=True, binding=False)
    line = session.message(root, plugin(tmp_path))
    assert line is not None
    assert "no docs/process/binding.md" in line
    assert "/ratchet:adopt" in line
    assert "/ratchet:init" not in line


def test_an_adopted_repository_gets_the_stance(tmp_path: Path) -> None:
    root = checkout(tmp_path, stanza=True, binding=True)
    text = session.message(root, plugin(tmp_path))
    assert text is not None
    assert text.startswith(f"Ratchet Method: {root} is on the method.")
    assert text.endswith(STANCE.strip())
    assert "## Working" not in text
    assert session.message(root / "src/deep", plugin(tmp_path)) == text


def test_a_session_on_a_copy_that_is_not_the_pinned_release_says_so_in_one_line(
    tmp_path: Path,
) -> None:
    root = checkout(tmp_path, stanza=True, binding=True)
    copy = plugin(tmp_path)
    tree = plugin_pin.copy_tree_id(copy)
    binding = root / session.BINDING
    binding.write_text(f"- Ratchet plugin: 1.0.0 at {'1' * 40} tree {tree}\n", encoding="utf-8")
    assert "which is not the release" not in (session.message(root, copy) or "")
    binding.write_text(f"- Ratchet plugin: 1.0.0 at {'1' * 40} tree {'2' * 40}\n", encoding="utf-8")
    text = session.message(root, copy) or ""
    line = session.NOT_PINNED.format(plugin=copy)
    assert text.count(line) == 1
    assert "\n" not in line
    binding.write_text(f"- Ratchet plugin: 1.0.0 at {'1' * 40}\n", encoding="utf-8")
    assert line not in (session.message(root, copy) or "")


def test_claude_md_alone_counts_as_the_stanza(tmp_path: Path) -> None:
    root = checkout(tmp_path, stanza=True, binding=True, file="CLAUDE.md")
    text = session.message(root, plugin(tmp_path))
    assert text is not None
    assert "is on the method" in text


def test_a_missing_or_headingless_skill_leaves_only_the_one_line(tmp_path: Path) -> None:
    root = checkout(tmp_path, stanza=True, binding=True)
    assert session.stance(plugin(tmp_path, skill=None)) == ""
    assert session.stance(plugin(tmp_path, skill="# No stance here\n")) == ""
    text = session.message(root, plugin(tmp_path, skill=None))
    assert text == session.ADOPTED.format(root=root)


def test_the_real_skill_carries_a_stance() -> None:
    text = session.stance()
    assert text.startswith(session.STANCE_HEADING)
    assert "critical rationalist" in text
    assert "## Working" not in text


def test_shipped_stance_card_and_cold_start_drop_by_at_least_seventy_percent() -> None:
    baseline_stance = 3954
    baseline_method_skill = 28926
    baseline_total = baseline_stance + baseline_method_skill

    card = session.stance(PLUGIN_ROOT)
    card_bytes = len(card.encode("utf-8"))
    method_bytes = len((PLUGIN_ROOT / "skills/method/SKILL.md").read_bytes())

    assert card_bytes <= session.STANCE_BUDGET_BYTES
    assert card_bytes <= int(baseline_stance * 0.25)
    assert method_bytes <= 4096
    assert (card_bytes + method_bytes) <= int(baseline_total * 0.30)
    assert "guard paths" in card
    assert "dispute" in card
    assert "skills/method/SKILL.md" in card


def test_render_is_plain_for_a_session_and_json_for_a_subagent() -> None:
    assert session.render("SessionStart", "hello") == "hello"
    assert session.render("", "hello") == "hello"
    assert json.loads(session.render("SubagentStart", "hello")) == {
        "hookSpecificOutput": {"hookEventName": "SubagentStart", "additionalContext": "hello"}
    }


def test_render_injects_a_system_message_for_antigravity() -> None:
    assert json.loads(session.render("SessionStart", "hello", antigravity=True)) == {
        "injectSteps": [{"systemMessage": {"systemMessage": "hello"}}]
    }


def shim(payload: dict[str, object], cwd: Path) -> str:
    result = subprocess.run(
        [sys.executable, str(PLUGIN_ROOT / "hooks/session.py")],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        check=True,
        cwd=cwd,
    )
    return result.stdout


def test_the_shim_answers_each_event_in_its_form(tmp_path: Path) -> None:
    bare = checkout(tmp_path, stanza=False, binding=False)
    nudge = shim({"hook_event_name": "SessionStart", "cwd": str(bare)}, tmp_path)
    assert nudge.startswith("Ratchet Safety:")
    adopted = checkout(tmp_path / "other", stanza=True, binding=True)
    text = shim({"hook_event_name": "SessionStart", "cwd": str(adopted)}, tmp_path)
    assert text.startswith("Ratchet Method:")
    assert "## The stance" in text
    output = json.loads(shim({"hook_event_name": "SubagentStart", "cwd": str(adopted)}, tmp_path))
    assert "## The stance" in output["hookSpecificOutput"]["additionalContext"]
    assert "Next, for the owner to type:" not in output["hookSpecificOutput"]["additionalContext"]
    assert shim({"cwd": str(tmp_path / "loose")}, tmp_path) == ""


def test_the_shim_answers_antigravity_with_inject_steps(tmp_path: Path) -> None:
    adopted = checkout(tmp_path, stanza=True, binding=True)
    start = {"hookEventName": "SessionStart", "conversationId": "c", "cwd": str(adopted)}
    output = json.loads(shim(start, tmp_path))
    (step,) = output["injectSteps"]
    assert "## The stance" in step["systemMessage"]["systemMessage"]
    assert shim({**start, "cwd": str(tmp_path / "loose")}, tmp_path) == ""


def test_the_next_step_closes_every_message(tmp_path: Path) -> None:
    root = checkout(tmp_path, stanza=True, binding=False)
    plugin_root = plugin(tmp_path, route=True)
    calls: list[list[str]] = []

    def run(argv: list[str]) -> str | None:
        calls.append(argv)
        return STEP

    text = session.message(root, plugin_root, run)
    assert text is not None
    assert text.endswith(
        "Next, for the owner to type: /ratchet:adopt. Why: no binding. Then: grill."
    )
    assert calls[0][1:] == [
        str(plugin_root / session.ROUTE_SCRIPT),
        "--root",
        str(root),
        "--offline",
        "--json",
        "--fast",
    ]
    adopted = session.message(checkout(tmp_path / "b", stanza=True, binding=True), plugin_root, run)
    assert adopted is not None
    assert "## The stance" in adopted
    assert adopted.endswith("Then: grill.")
    sub_calls: list[list[str]] = []
    sub = session.message(
        checkout(tmp_path / "c", stanza=True, binding=True),
        plugin_root,
        sub_calls.append,
        subagent=True,
    )
    assert sub is not None
    assert "## The stance" in sub
    assert sub_calls == []


def test_a_route_that_cannot_answer_adds_nothing(tmp_path: Path) -> None:
    root = checkout(tmp_path, stanza=True, binding=True)
    plugin_root = plugin(tmp_path, route=True)
    for output in (None, "not json", "[]", '{"command": 1}'):
        assert session.next_step(root, plugin_root, lambda _a, o=output: o) == ""
    assert session.next_step(root, plugin(tmp_path / "noroute"), silent) == ""
    assert session.message(root, plugin_root, silent) == session.message(root, plugin(tmp_path))


def test_run_route_survives_a_missing_or_failing_interpreter(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(session, "ROUTE_TIMEOUT", 120)
    assert session.run_route(["/nonexistent/python"]) is None
    assert session.run_route([sys.executable, "-c", "raise SystemExit(1)"]) is None
    assert session.run_route([sys.executable, "-c", "print('ok')"]) == "ok\n"


def test_run_route_gives_up_on_a_route_that_outlasts_the_limit(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(session, "ROUTE_TIMEOUT", 0.2)
    assert session.run_route([sys.executable, "-c", "import time; time.sleep(30)"]) is None


def test_the_shipped_stance_links_nothing_relative() -> None:
    text = session.stance(PLUGIN_ROOT)
    assert text.startswith(session.STANCE_HEADING)
    assert re.findall(r"\]\((?!https?://)[^)]*\)", text) == []


def recorded(root: Path) -> Path:
    return root / ".git" / events.PLUGIN_RECORD


def adopted(root: Path) -> Path:
    return repos.repository(root, {"docs/process/binding.md": "# Binding\n"})


def test_a_session_in_a_repository_records_the_plugin_it_runs_from(tmp_path: Path) -> None:
    root = adopted(tmp_path / "repo")
    shim({"hook_event_name": "SessionStart", "cwd": str(root)}, tmp_path)
    assert recorded(root).read_text(encoding="utf-8") == f"{PLUGIN_ROOT}\n"
    shim({"hook_event_name": "SessionStart", "cwd": str(root)}, tmp_path)
    assert recorded(root).read_text(encoding="utf-8") == f"{PLUGIN_ROOT}\n"


def test_a_session_in_a_linked_worktree_records_in_the_common_directory(tmp_path: Path) -> None:
    root = adopted(tmp_path / "repo")
    linked = tmp_path / "linked"
    repos.git(root, "worktree", "add", "-q", str(linked), "-b", "side")
    shim({"hook_event_name": "SessionStart", "cwd": str(linked)}, tmp_path)
    assert recorded(root).read_text(encoding="utf-8") == f"{PLUGIN_ROOT}\n"
    assert not (linked / ".git").is_dir()


def test_a_session_in_a_repository_with_no_binding_records_nothing(tmp_path: Path) -> None:
    root = repos.repository(tmp_path / "repo")
    shim({"hook_event_name": "SessionStart", "cwd": str(root)}, tmp_path)
    assert not recorded(root).exists()


def test_a_session_outside_a_repository_records_nothing(tmp_path: Path) -> None:
    loose = tmp_path / "loose"
    loose.mkdir()
    shim({"hook_event_name": "SessionStart", "cwd": str(loose)}, tmp_path)
    assert list(tmp_path.rglob(events.PLUGIN_RECORD)) == []


def test_a_symbolic_link_at_the_record_is_not_followed(tmp_path: Path) -> None:
    root = adopted(tmp_path / "repo")
    target = tmp_path / "target"
    target.write_text("keep\n", encoding="utf-8")
    recorded(root).symlink_to(target)
    shim({"hook_event_name": "SessionStart", "cwd": str(root)}, tmp_path)
    assert target.read_text(encoding="utf-8") == "keep\n"
    assert not recorded(root).is_symlink()
    assert recorded(root).read_text(encoding="utf-8") == f"{PLUGIN_ROOT}\n"


def test_a_hard_link_at_the_record_is_never_written_through(tmp_path: Path) -> None:
    root = adopted(tmp_path / "repo")
    other = tmp_path / "other"
    other.write_text("keep\n", encoding="utf-8")
    os.link(other, recorded(root))
    shim({"hook_event_name": "SessionStart", "cwd": str(root)}, tmp_path)
    assert other.read_text(encoding="utf-8") == "keep\n"
    assert recorded(root).read_text(encoding="utf-8") == f"{PLUGIN_ROOT}\n"


def test_a_failed_record_leaves_the_old_one_whole_and_no_stray_file(tmp_path: Path) -> None:
    record = tmp_path / events.PLUGIN_RECORD
    record.write_text("/old\n", encoding="utf-8")
    events.replace(record, "/new\n")
    assert record.read_text(encoding="utf-8") == "/new\n"
    with pytest.raises(FileNotFoundError):
        events.replace(tmp_path / "absent" / events.PLUGIN_RECORD, "/x\n")
    assert sorted(path.name for path in tmp_path.iterdir()) == [events.PLUGIN_RECORD]


def test_a_fifo_at_the_record_is_not_waited_on(tmp_path: Path) -> None:
    root = adopted(tmp_path / "repo")
    os.mkfifo(recorded(root))
    shim({"hook_event_name": "SessionStart", "cwd": str(root)}, tmp_path)


def test_recording_changes_nothing_the_hook_prints(tmp_path: Path) -> None:
    root = adopted(tmp_path / "repo")
    payload = {"hook_event_name": "SessionStart", "cwd": str(root)}
    first = shim(payload, tmp_path)
    assert first.startswith("Ratchet Safety:")
    assert shim(payload, tmp_path) == first
    assert first == f"{session.message(root)}\n"


def test_the_record_is_never_seen_partly_written_and_a_short_write_is_finished(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    record = tmp_path / events.PLUGIN_RECORD
    record.write_text("/old\n", encoding="utf-8")
    before = record.stat().st_ino
    seen: list[str] = []
    real = os.write

    def short(descriptor: int, data: bytes) -> int:
        seen.append(record.read_text(encoding="utf-8"))
        return real(descriptor, bytes(data)[:2])

    monkeypatch.setattr(events.os, "write", short)
    events.replace(record, "/new/path\n")
    assert len(seen) > 1
    assert set(seen) == {"/old\n"}
    assert record.read_text(encoding="utf-8") == "/new/path\n"
    assert record.stat().st_ino != before


def test_a_directory_at_the_record_is_left_alone_and_nothing_is_raised(tmp_path: Path) -> None:
    root = adopted(tmp_path / "repo")
    recorded(root).mkdir()
    session.record_plugin(root, PLUGIN_ROOT)
    assert recorded(root).is_dir()
    assert [p.name for p in (root / ".git").iterdir() if p.name.startswith(".ratchet-plugin")] == []
    with pytest.raises(OSError, match="directory"):
        events.replace(recorded(root), "/x\n")


def test_the_route_runs_with_the_options_the_hook_was_started_with(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(sys, "flags", SimpleNamespace(ignore_environment=1, no_user_site=1))
    assert session.child_interpreter() == [sys.executable, "-E", "-s"]


def test_a_non_matching_plugin_does_not_overwrite_a_pinned_record(tmp_path: Path) -> None:
    pinned_copy = tmp_path / "pinned"
    pinned_copy.mkdir()
    (pinned_copy / "marker.txt").write_text("v1\n", encoding="utf-8")
    tree = plugin_pin.copy_tree_id(pinned_copy)
    assert tree is not None
    other_copy = tmp_path / "other"
    other_copy.mkdir()
    (other_copy / "marker.txt").write_text("v2\n", encoding="utf-8")
    same_copy = tmp_path / "same"
    same_copy.mkdir()
    (same_copy / "marker.txt").write_text("v1\n", encoding="utf-8")
    pin_line = f"- Ratchet plugin: 0.15.9 at {'a' * 40} tree {tree}\n"
    root = repos.repository(tmp_path / "repo", {"docs/process/binding.md": pin_line})

    session.record_plugin(root, other_copy)
    assert recorded(root).read_text(encoding="utf-8") == f"{other_copy}\n"

    session.record_plugin(root, pinned_copy)
    assert recorded(root).read_text(encoding="utf-8") == f"{pinned_copy}\n"

    session.record_plugin(root, other_copy)
    assert recorded(root).read_text(encoding="utf-8") == f"{pinned_copy}\n"

    session.record_plugin(root, same_copy)
    assert recorded(root).read_text(encoding="utf-8") == f"{same_copy}\n"

    recorded(root).write_text(f"{tmp_path / 'gone'}\n", encoding="utf-8")
    session.record_plugin(root, other_copy)
    assert recorded(root).read_text(encoding="utf-8") == f"{other_copy}\n"

    recorded(root).unlink()
    recorded(root).symlink_to(tmp_path / "target")
    session.record_plugin(root, other_copy)
    assert not recorded(root).is_symlink()
    assert recorded(root).read_text(encoding="utf-8") == f"{other_copy}\n"


def test_session_announces_soft_change_size_escalation_ceilings(
    tmp_path: Path,
) -> None:
    root = checkout(tmp_path, stanza=True, binding=True)
    thresholds = root / "quality/thresholds.toml"
    thresholds.parent.mkdir(parents=True)
    thresholds.write_text("[other]\nvalue = 1\n", encoding="utf-8")
    assert session.change_size_note(root) == ""
    assert "Change size (ADR 0124)" not in (session.message(root, plugin(tmp_path)) or "")

    thresholds.write_text(
        "[ceilings.change]\ndecision_points = 100\narchitecture_parts = 4\n",
        encoding="utf-8",
    )
    text = session.message(root, plugin(tmp_path)) or ""
    assert "Change size (ADR 0124):" in text
    assert "100 added decision points" in text
    assert "4 touched architecture parts" in text
    assert "never fails CI red" in text
    assert "net-negative refactors and pre-`deployed` builds are exempt" in text

    thresholds.write_text(
        "[ceilings.change]\nproduct_files = 25\nproduct_lines = 1000\n",
        encoding="utf-8",
    )
    legacy_text = session.change_size_note(root)
    assert "1000 added product lines" in legacy_text
    assert "25 product files" in legacy_text


def test_cache_release_and_record_plugin_preserve_pinned_version_across_in_place_upgrades(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    versions_dir = tmp_path / "versions"
    monkeypatch.setenv(session.VERSIONS_ENV, str(versions_dir))

    agy_copy = tmp_path / "agy/ratchet"
    (agy_copy / ".claude-plugin").mkdir(parents=True)
    (agy_copy / ".claude-plugin/plugin.json").write_text(
        '{"name": "ratchet", "version": "0.16.0"}\n', encoding="utf-8"
    )
    (agy_copy / ".claude-plugin/commit").write_text(f"{'a' * 40}\n", encoding="utf-8")
    (agy_copy / "marker.txt").write_text("v0.16.0\n", encoding="utf-8")
    pinned_tree = plugin_pin.copy_tree_id(agy_copy)
    assert pinned_tree is not None

    pin_line = f"- Ratchet plugin: 0.16.0 at {'a' * 40} tree {pinned_tree}\n"
    root = repos.repository(tmp_path / "repo", {"docs/process/binding.md": pin_line})

    session.record_plugin(root, agy_copy)
    cached_v16 = versions_dir / "0.16.0"
    assert cached_v16.is_dir()
    assert (cached_v16 / ".claude-plugin/commit").read_text(encoding="utf-8").strip() == "a" * 40
    assert plugin_pin.copy_tree_id(cached_v16) == pinned_tree

    (agy_copy / ".claude-plugin/plugin.json").write_text(
        '{"name": "ratchet", "version": "0.16.1"}\n', encoding="utf-8"
    )
    (agy_copy / "marker.txt").write_text("v0.16.1\n", encoding="utf-8")
    fresh_repo = repos.repository(tmp_path / "fresh", {"docs/process/binding.md": pin_line})

    session.record_plugin(fresh_repo, agy_copy)
    assert (versions_dir / "0.16.1").is_dir()
    assert recorded(fresh_repo).read_text(encoding="utf-8") == f"{cached_v16}\n"
    assert session.unpinned(fresh_repo, agy_copy) == ""

    dev_copy = tmp_path / "dev/ratchet"
    (dev_copy / ".git").mkdir(parents=True)
    (dev_copy / ".claude-plugin").mkdir(parents=True)
    (dev_copy / ".claude-plugin/plugin.json").write_text(
        '{"name": "ratchet", "version": "9.9.9"}\n', encoding="utf-8"
    )
    assert session.cache_release(dev_copy) is None
    assert not (versions_dir / "9.9.9").exists()

    installed_agy = tmp_path / ".gemini/config/plugins/ratchet"
    (installed_agy / ".git").mkdir(parents=True)
    (installed_agy / ".claude-plugin").mkdir(parents=True)
    (installed_agy / ".claude-plugin/plugin.json").write_text(
        '{"name": "ratchet", "version": "0.29.0"}\n', encoding="utf-8"
    )
    (installed_agy / "marker.txt").write_text("installed\n", encoding="utf-8")
    cached_agy = session.cache_release(installed_agy, versions_dir=versions_dir)
    assert cached_agy == versions_dir / "0.29.0"
    assert cached_agy is not None
    assert (cached_agy / "marker.txt").read_text(encoding="utf-8") == "installed\n"
    assert not (cached_agy / ".git").exists()


def test_cache_release_and_find_cached_pin_edge_cases(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    copy = tmp_path / "release"
    (copy / ".claude-plugin").mkdir(parents=True)
    (copy / ".claude-plugin/plugin.json").write_text(
        '{"name": "ratchet", "version": "0.16.1"}\n', encoding="utf-8"
    )
    (copy / "file.txt").write_text("hello\n", encoding="utf-8")

    versions = tmp_path / "versions"
    first = session.cache_release(copy, versions_dir=versions)
    assert first == versions / "0.16.1"
    assert session.cache_release(copy, versions_dir=versions) == first

    link_base = tmp_path / "link-versions"
    link_base.symlink_to(tmp_path / "elsewhere")
    assert session.cache_release(copy, versions_dir=link_base) is None

    file_base = tmp_path / "not-a-dir"
    file_base.write_text("blocked\n", encoding="utf-8")
    assert session.cache_release(copy, versions_dir=file_base) is None

    race_base = tmp_path / "race-versions"
    real_rename = Path.rename

    def racing_rename(self: Path, dst: Path) -> Path:
        if self.name.startswith(".staging-"):
            dst.mkdir(parents=True, exist_ok=True)
            raise OSError
        return real_rename(self, dst)

    monkeypatch.setattr(Path, "rename", racing_rename)
    assert session.cache_release(copy, versions_dir=race_base) == race_base / "0.16.1"

    fail_base = tmp_path / "fail-versions"

    def failing_rename(self: Path, dst: Path) -> Path:
        if self.name.startswith(".staging-"):
            raise OSError
        return real_rename(self, dst)

    monkeypatch.setattr(Path, "rename", failing_rename)
    assert session.cache_release(copy, versions_dir=fail_base) is None
    assert [p for p in fail_base.iterdir() if p.name.startswith(".staging-")] == []

    assert session.find_cached_pin(None, versions_dir=versions) is None
    assert session.find_cached_pin(plugin_pin.Pin("0.16.1", "a" * 40, None), versions) is None
    assert session.find_cached_pin(plugin_pin.Pin("../bad", "a" * 40, "b" * 40), versions) is None
    assert session.find_cached_pin(plugin_pin.Pin("0.99.0", "a" * 40, "b" * 40), versions) is None
    assert session.find_cached_pin(plugin_pin.Pin("0.16.1", "a" * 40, "b" * 40), versions) is None


def test_check_push_note_surfaces_only_on_forge_repos_defining_check_push(tmp_path: Path) -> None:
    root = checkout(tmp_path, stanza=True, binding=True)
    assert session.check_push_note(root) == ""

    (root / "justfile").write_text("check:\n    true\n", encoding="utf-8")
    assert session.check_push_note(root) == ""

    (root / ".github/workflows").mkdir(parents=True)
    (root / ".github/workflows/ci.yml").write_text("name: ci\n", encoding="utf-8")
    assert session.check_push_note(root) == ""

    (root / "justfile").write_text(
        "check:\n    true\ncheck-push: plugin-pin\n    true\n", encoding="utf-8"
    )
    note = session.check_push_note(root)
    assert "Fast local loop (ADR 0113)" in note
    assert "changed Tier-1 and Tier-2 tests" in note
    assert "`just check-push`" in (session.message(root, plugin(tmp_path)) or "")


def test_cached_trees_runs_copy_tree_id_once_and_change_size_handles_bad_toml(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    copy = plugin(tmp_path)
    tree = plugin_pin.copy_tree_id(copy)
    assert tree is not None
    root = repos.repository(
        tmp_path / "repo",
        {
            "AGENTS.md": STANZA,
            "docs/process/binding.md": f"- Ratchet plugin: 1.0.0 at {'1' * 40} tree {tree}\n",
        },
    )
    calls: list[Path] = []
    real = plugin_pin.copy_tree_id

    def counting(path: Path) -> str | None:
        calls.append(path)
        return real(path)

    monkeypatch.setattr(plugin_pin, "copy_tree_id", counting)
    with session.cached_trees():
        session.record_plugin(root, copy)
        assert session.unpinned(root, copy) == ""
    assert calls == [copy]

    thresholds = root / session.THRESHOLDS_FILE
    thresholds.parent.mkdir(parents=True, exist_ok=True)
    thresholds.write_text("not valid = [ ceilings\n", encoding="utf-8")
    assert session.change_size_note(root) == ""
    thresholds.write_text("[ceilings]\nchange = 10\n", encoding="utf-8")
    assert session.change_size_note(root) == ""
    thresholds.write_text("[ceilings.change]\nnote = 1\n", encoding="utf-8")
    assert session.change_size_note(root) == ""
