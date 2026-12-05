import itertools
import json
import shutil
from pathlib import Path

import pytest

import companions
import conformance
import feature_preflight as preflight
import route
from ratchet_guards import session
from tests.repos import commit, git, repository, write
from tests.support import PLUGIN_ROOT
from tests.test_companions import write_skill
from tests.test_conformance import pristine
from tests.test_pipeline import (
    CRITIQUED,
    IMPLEMENTED,
    PREFLIGHT,
    REVIEW,
    SPECIFIED,
    _quoted,
    _run,
)

ALL_PLUGINS = ("mattpocock-skills", "pstack", "impeccable")
ALL_SUBSETS = [
    combo
    for size in range(len(ALL_PLUGINS) + 1)
    for combo in itertools.combinations(ALL_PLUGINS, size)
]


def _install_subset(home: Path, subset: tuple[str, ...]) -> None:
    for role in companions.roles().values():
        if role.plugin not in subset:
            continue
        plug_root = home / ".gemini/config/plugins" / role.plugin
        desc = " ".join(role.signals)
        write_skill(
            plug_root,
            role.slug,
            desc,
            user_only=role.kind == companions.OWNER,
        )


def test_marketplace_pipeline_and_fallbacks_have_zero_tight_coupling() -> None:
    marketplace = json.loads((PLUGIN_ROOT / ".claude-plugin/marketplace.json").read_text("utf-8"))
    [entry] = [p for p in marketplace["plugins"] if p["name"] == "ratchet"]
    assert "dependencies" not in entry
    assert "allowCrossMarketplaceDependenciesOn" not in marketplace

    pipeline_src = (PLUGIN_ROOT / "workflows/pipeline.js").read_text("utf-8").lower()
    for plugin in ALL_PLUGINS:
        assert plugin not in pipeline_src
        assert plugin.split("-")[0] not in pipeline_src

    for role in companions.roles().values():
        lowered = role.fallback.lower()
        for plugin in ALL_PLUGINS:
            assert plugin not in lowered
            assert plugin.split("-")[0] not in lowered


@pytest.mark.parametrize("subset", ALL_SUBSETS, ids=lambda s: "+".join(s) or "standalone")
def test_every_companion_subset_composes_without_leaking_uninstalled_plugins(
    tmp_path: Path, subset: tuple[str, ...]
) -> None:
    _install_subset(tmp_path, subset)
    assert companions.installed_plugins(home=tmp_path) == frozenset(subset)
    for role in companions.roles().values():
        res = companions.resolve(role.name, home=tmp_path)
        if role.plugin in subset:
            assert res.installed
            assert not res.drifted
            assert res.slug == role.slug
            assert role.plugin in res.text
        else:
            assert not res.installed
            assert not res.drifted
            assert res.slug is None
            assert res.text == role.fallback
            for plugin in ALL_PLUGINS:
                assert plugin not in res.text
    mapped = companions.pipeline_map(home=tmp_path)
    for name in companions.PIPELINE_ROLES:
        role = companions.roles()[name]
        if role.plugin in subset:
            assert mapped[name] == f"{role.plugin}:{role.slug}"
        else:
            assert mapped[name] == ""


def _owed(number: int) -> dict[str, object]:
    finding = {"severity": "major", "title": f"open {number}"}
    return _quoted({**CRITIQUED, "findings": [finding]})


def test_pipeline_runs_standalone_with_zero_companion_mentions_and_composed_with_all_three(
    tmp_path: Path,
) -> None:
    ui_spec = {**SPECIFIED, "touchesUI": True}
    ui_impl = {
        **IMPLEMENTED,
        "visualVerification": {
            "applicable": True,
            "command": "just preview",
            "surfaces": [
                {
                    "target": "/ home view",
                    "screenshot": "scratch/home.png",
                    "observation": "Matches DESIGN.md spacing and contrast",
                }
            ],
            "defectsFixed": [],
        },
    }
    rounds = {
        "critique": _owed(1),
        "fix-1": ui_impl,
        "critique-1": _owed(2),
        "fix-2": ui_impl,
        "critique-2": CRITIQUED,
    }
    standalone = _run(
        {"ref": "4"},
        preflight={**PREFLIGHT, "companions": companions.pipeline_map(home=tmp_path)},
        spec=ui_spec,
        implement=ui_impl,
        review=REVIEW,
        **rounds,
    )
    assert standalone["result"]["verdict"] == "approve"
    all_standalone_prompts = "\n".join(standalone["prompts"].values()).lower()
    for plugin in ALL_PLUGINS:
        assert plugin not in all_standalone_prompts
        assert plugin.split("-")[0] not in all_standalone_prompts

    _install_subset(tmp_path, ALL_PLUGINS)
    composed = _run(
        {"ref": "4"},
        preflight={**PREFLIGHT, "companions": companions.pipeline_map(home=tmp_path)},
        spec=ui_spec,
        implement=ui_impl,
        review=REVIEW,
        **rounds,
    )
    assert composed["result"]["verdict"] == "approve"
    prompts = composed["prompts"]
    assert "mattpocock-skills:tdd" in prompts["spec"]
    assert "mattpocock-skills:codebase-design" in prompts["spec"]
    assert "pstack:architect" in prompts["spec"]
    assert "pstack:blast-radius" in prompts["spec"]
    assert "mattpocock-skills:tdd" in prompts["implement"]
    assert "impeccable:impeccable" in prompts["implement"]
    assert "impeccable:impeccable" in prompts["critique"]
    assert "pstack:interrogate" in prompts["critique"]
    assert "pstack:blast-radius" in prompts["critique"]
    assert "pstack:benchmark-checklist" in prompts["critique"]
    assert "mattpocock-skills:diagnosing-bugs" in prompts["fix-1"]
    assert "pstack:principle-attack-the-premise" not in prompts["fix-1"]
    assert "mattpocock-skills:diagnosing-bugs" in prompts["fix-2"]
    assert "pstack:principle-attack-the-premise" in prompts["fix-2"]
    assert "mattpocock-skills:code-review" in prompts["review"]
    assert "mattpocock-skills:codebase-design" in prompts["review"]


def test_route_preflight_session_and_conformance_work_standalone_and_composed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    empty_home = tmp_path / "home-empty"
    empty_home.mkdir()
    monkeypatch.setenv("HOME", str(empty_home))

    bare = repository(tmp_path / "bare")
    banner = session.message(bare, PLUGIN_ROOT)
    assert banner is not None
    for plugin in ALL_PLUGINS:
        assert plugin not in banner

    step_init = route.decide(bare, None)
    assert step_init.stage == "init"
    assert "mattpocock-skills" not in step_init.then

    write(bare, "AGENTS.md", "Load `ratchet:method` first.\n")
    commit(bare, "chore(method): init")
    step_tracker = route.decide(bare, None)
    assert step_tracker.stage == "tracker"
    assert "mattpocock-skills" not in step_tracker.command

    git(bare, "switch", "-c", "feat/x")
    write(bare, "a.txt", "1\n")
    commit(bare, "feat(core): add a")
    write(bare, "docs/agents/issue-tracker.md", "GitHub Issues\n")
    write(bare, "docs/process/binding.md", "- Ratchet plugin: 0.19.0 at " + "a" * 40 + "\n")
    commit(bare, "chore(method): bind")
    git(bare, "remote", "add", "origin", "https://github.com/o/r.git")
    assert "mattpocock-skills" not in route.pull_request_line()

    assert "mattpocock-skills" not in preflight.produce_for("ticket")
    assert "mattpocock-skills" not in preflight.produce_for("label")

    standalone_repo = tmp_path / "standalone-repo"
    shutil.copytree(pristine(), standalone_repo, symlinks=True)
    assert list(conformance.check_companion_lines(standalone_repo)) == []
    assert "- `mattpocock-skills`" not in (standalone_repo / "AGENTS.md").read_text("utf-8")

    composed_home = tmp_path / "home-composed"
    _install_subset(composed_home, ALL_PLUGINS)
    monkeypatch.setenv("HOME", str(composed_home))
    assert "mattpocock-skills:pr" in route.pull_request_line()
    assert "/mattpocock-skills:to-spec" in preflight.produce_for("ticket")
    assert "/mattpocock-skills:triage" in preflight.produce_for("label")


def test_check_playbooks_validates_with_pstack_and_is_silent_standalone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    home = tmp_path / "home"
    home.mkdir()

    assert companions.check_playbooks(repo, home=home) is None

    (repo / ".agents/playbooks").mkdir(parents=True)
    (repo / ".agents/playbooks/ratchet.md").write_text("---\nextends: [feature]\n---\n", "utf-8")
    assert companions.check_playbooks(repo, home=home) is None

    _install_subset(home, ("pstack",))
    pstack = home / ".gemini/config/plugins/pstack"
    assert companions.check_playbooks(repo, home=home) is None

    checker = pstack / companions.PLAYBOOK_CHECKER
    checker.parent.mkdir(parents=True)
    checker.write_text("process.exit(0);\n", encoding="utf-8")
    assert companions.check_playbooks(repo, home=home) is None
    assert companions.check_all(home=home, root=repo) == []

    checker.write_text("console.error('anchor missing'); process.exit(1);\n", encoding="utf-8")
    issue = companions.check_playbooks(repo, home=home)
    assert issue is not None
    assert "anchor missing" in issue
    assert (
        companions.main(["companions.py", "--check", "--home", str(home), "--root", str(repo)]) == 1
    )

    checker.write_text("process.exit(2);\n", encoding="utf-8")
    quiet_issue = companions.check_playbooks(repo, home=home)
    assert quiet_issue is not None
    assert "exit 2" in quiet_issue

    monkeypatch.setattr(shutil, "which", lambda _cmd: None)
    assert companions.check_playbooks(repo, home=home) is None


def test_antigravity_slug_note_and_session_hint(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    empty_home = tmp_path / "home-empty"
    empty_home.mkdir()
    assert companions.antigravity_slug_note(home=empty_home) == ""

    flat_home = tmp_path / "home-flat"
    _install_subset(flat_home, ("pstack",))
    assert companions.antigravity_slug_note(home=flat_home) == ""

    nested_home = tmp_path / "home-nested"
    base = nested_home / ".gemini/config/plugins/mattpocock-skills/skills"
    for rel in ("engineering/triage/SKILL.md", "productivity/grill-with-docs/SKILL.md"):
        path = base / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("---\nname: s\ndescription: d\n---\n", encoding="utf-8")
    note = companions.antigravity_slug_note(home=nested_home)
    assert "/mattpocock-skills:engineering:<skill>" in note
    assert "/mattpocock-skills:productivity:<skill>" in note

    repo = tmp_path / "adopted"
    (repo / ".git").mkdir(parents=True)
    (repo / "AGENTS.md").write_text("ratchet:method\n", encoding="utf-8")
    (repo / "docs/process").mkdir(parents=True)
    (repo / "docs/process/binding.md").write_text("# Binding\n", encoding="utf-8")
    monkeypatch.setenv("HOME", str(nested_home))
    claude_msg = session.message(repo, run=lambda _argv: None, antigravity=False) or ""
    agy_msg = session.message(repo, run=lambda _argv: None, antigravity=True) or ""
    assert "Antigravity slash commands:" not in claude_msg
    assert "Antigravity slash commands:" in agy_msg
