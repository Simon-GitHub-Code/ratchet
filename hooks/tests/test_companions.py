import json
import re
import tomllib
from pathlib import Path

import pytest

import companions

ROOT = Path(__file__).resolve().parents[2]


def write_skill(
    root: Path,
    slug: str,
    description: str,
    *,
    category: str = "",
    user_only: bool = False,
) -> Path:
    folder = root / "skills" / category / slug if category else root / "skills" / slug
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / "SKILL.md"
    flag = "disable-model-invocation: true\n" if user_only else ""
    body = f'---\nname: {slug}\ndescription: "{description}"\n{flag}  ignored: value\n---\nbody\n'
    path.write_text(body, encoding="utf-8")
    return path


def test_registry_matches_declared_companions_and_pipeline_defaults() -> None:
    declared = companions.declared_plugins()
    all_roles = companions.roles()
    assert all_roles
    for role in all_roles.values():
        assert role.plugin in declared
        assert role.kind in (companions.OWNER, companions.AGENT)
        assert role.slug
        assert role.fallback
        assert role.signals
    pipeline = (ROOT / "workflows/pipeline.js").read_text(encoding="utf-8")
    matched = re.search(r"const DEFAULT_COMPANIONS = \{(.*?)\}", pipeline, re.DOTALL)
    assert matched is not None
    for name in companions.PIPELINE_ROLES:
        assert f"{name}: ''" in matched.group(1)


def test_plugin_root_discovers_harnesses_and_picks_newest_claude_version(tmp_path: Path) -> None:
    empty_env: dict[str, str] = {}
    assert companions.plugin_root("mattpocock-skills", home=tmp_path, environ=empty_env) is None
    cache = tmp_path / ".claude/plugins/cache/mattpocock/mattpocock-skills"
    (cache / "0.9.2/skills").mkdir(parents=True)
    (cache / "0.9.10/skills").mkdir(parents=True)
    (cache / "not-a-dir").write_text("", encoding="utf-8")
    assert (
        companions.plugin_root("mattpocock-skills", home=tmp_path, environ=empty_env)
        == cache / "0.9.10"
    )
    agy = tmp_path / ".gemini/config/plugins/mattpocock-skills"
    (agy / "skills").mkdir(parents=True)
    assert (
        companions.plugin_root("mattpocock-skills", home=tmp_path, environ=empty_env)
        == cache / "0.9.10"
    )
    assert companions.plugin_root("mattpocock-skills", home=tmp_path, runtime="antigravity") == agy
    bad = tmp_path / "empty"
    bad.mkdir()
    assert companions.plugin_root("mattpocock-skills", overrides={"mattpocock-skills": bad}) is None
    good = tmp_path / "override"
    (good / "skills").mkdir(parents=True)
    assert (
        companions.plugin_root("mattpocock-skills", overrides={"mattpocock-skills": good}) == good
    )
    empty_cache = tmp_path / "empty_claude"
    (empty_cache / ".claude/plugins/cache/pstack-claude/pstack/1.0").mkdir(parents=True)
    assert companions.plugin_root("pstack", home=empty_cache, environ=empty_env) is None
    assert companions.plugin_root("unknown-plugin", home=empty_cache, environ=empty_env) is None


def test_resolve_uses_direct_slug_standalone_fallback_and_detects_flag_drift(
    tmp_path: Path,
) -> None:
    offline = companions.resolve("to_spec", home=tmp_path)
    assert offline.slug is None
    assert not offline.installed
    assert offline.text == companions.roles()["to_spec"].fallback
    assert not offline.drifted

    plug = tmp_path / "mp"
    write_skill(plug, "to-spec", "Turn into a spec on the issue tracker", category="engineering")
    (plug / "skills/README.md").write_text("note", encoding="utf-8")
    found = companions.resolve("to_spec", overrides={"mattpocock-skills": plug})
    assert found.slug == "to-spec"
    assert found.text == "/mattpocock-skills:to-spec"
    assert not found.drifted

    pstack = tmp_path / "pstack"
    write_skill(pstack, "poteto-mode", "poteto's agent style", user_only=True)
    flagged = companions.resolve("poteto_mode", overrides={"pstack": pstack})
    assert flagged.drifted
    assert "disable-model-invocation: true" in flagged.note


def test_resolve_heals_renamed_slug_and_falls_back_when_missing_or_ambiguous(
    tmp_path: Path,
) -> None:
    plug = tmp_path / "mp"
    write_skill(
        plug,
        "write-spec",
        "Turn the conversation into a spec on the project issue tracker.",
        category="engineering",
        user_only=True,
    )
    healed = companions.resolve("to_spec", overrides={"mattpocock-skills": plug})
    assert healed.drifted
    assert healed.slug == "write-spec"
    assert healed.text == "/mattpocock-skills:write-spec"
    assert "resolved to mattpocock-skills:write-spec" in healed.note

    missing = companions.resolve("triage", overrides={"mattpocock-skills": plug})
    assert missing.drifted
    assert missing.slug is None
    assert missing.text == companions.roles()["triage"].fallback

    write_skill(plug, "tdd-owner", "test-driven red-green-refactor", user_only=True)
    assert companions.resolve("tdd", overrides={"mattpocock-skills": plug}).slug is None

    write_skill(plug, "tdd-a", "test-driven red-green-refactor")
    write_skill(plug, "tdd-b", "test-driven red-green-refactor")
    ambiguous = companions.resolve("tdd", overrides={"mattpocock-skills": plug})
    assert ambiguous.drifted
    assert ambiguous.slug is None


def test_read_skill_handles_missing_frontmatter_and_pipeline_map(tmp_path: Path) -> None:
    plain = tmp_path / "p/skills/plain-skill/SKILL.md"
    plain.parent.mkdir(parents=True)
    plain.write_text("# No frontmatter\n", encoding="utf-8")
    meta = companions.read_skill(plain)
    assert meta == companions.SkillMeta("plain-skill", "", user_only=False)
    mapped = companions.pipeline_map(home=tmp_path)
    assert set(mapped) == set(companions.PIPELINE_ROLES)
    assert mapped["tdd"] == ""
    plug = tmp_path / "mp"
    write_skill(plug, "tdd", "test-driven red-green-refactor")
    installed_map = companions.pipeline_map(home=tmp_path, overrides={"mattpocock-skills": plug})
    assert installed_map["tdd"] == "mattpocock-skills:tdd"


def test_cli_check_json_and_errors(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    assert companions.main(["companions.py", "--home", str(tmp_path)]) == 0
    assert companions.main(["companions.py", "--check", "--home", str(tmp_path)]) == 0
    assert "companions: green" in capsys.readouterr().out

    assert (
        companions.main(
            ["companions.py", "--check", "--require-installed", "--home", str(tmp_path)]
        )
        == 1
    )
    out = capsys.readouterr().out
    assert "mattpocock-skills: plugin not installed" in out
    assert out.count("mattpocock-skills: plugin not installed") == 1

    assert companions.main(["companions.py", "--json", "--home", str(tmp_path)]) == 0
    parsed = json.loads(capsys.readouterr().out)
    assert parsed["to_spec"] == companions.roles()["to_spec"].fallback

    assert companions.main(["companions.py", "--plugin-dir", "bad-spec"]) == 2
    assert "expected NAME=PATH" in capsys.readouterr().err

    plug = tmp_path / "imp"
    write_skill(plug, "wrong", "unrelated")
    override = f"impeccable={plug}"
    args = ["companions.py", "--check", "--home", str(tmp_path), "--plugin-dir", override]
    assert companions.main(args) == 1
    assert "ui_design: impeccable:impeccable not found" in capsys.readouterr().out

    healthy = tmp_path / "imp_ok"
    write_skill(healthy, "impeccable", "Use to design a frontend.")
    ok_args = [
        "companions.py",
        "--check",
        "--home",
        str(tmp_path),
        "--plugin-dir",
        f"impeccable={healthy}",
    ]
    assert companions.main(ok_args) == 0
    assert "companions: green" in capsys.readouterr().out


def test_resolve_formats_antigravity_nested_owner_slugs_and_keeps_agent_flat(
    tmp_path: Path,
) -> None:
    agy = tmp_path / ".gemini/config/plugins/mattpocock-skills"
    write_skill(
        agy,
        "to-spec",
        "Turn into a spec on the issue tracker",
        category="engineering",
        user_only=True,
    )
    write_skill(agy, "tdd", "test-driven red-green-refactor", category="engineering")
    write_skill(agy, "triage", "triage and label agent-ready", user_only=True)

    direct = companions.resolve("to_spec", home=tmp_path)
    assert not direct.drifted
    assert direct.text == "/mattpocock-skills:engineering:to-spec"

    flat_owner = companions.resolve("triage", home=tmp_path)
    assert not flat_owner.drifted
    assert flat_owner.text == "/mattpocock-skills:triage"

    agent_nested = companions.resolve("tdd", home=tmp_path)
    assert not agent_nested.drifted
    assert agent_nested.text == "mattpocock-skills:tdd"

    renamed_home = tmp_path / "renamed"
    agy_renamed = renamed_home / ".gemini/config/plugins/mattpocock-skills"
    write_skill(
        agy_renamed,
        "write-spec",
        "Turn the conversation into a spec on the project issue tracker.",
        category="engineering",
        user_only=True,
    )
    healed = companions.resolve("to_spec", home=renamed_home)
    assert healed.drifted
    assert healed.text == "/mattpocock-skills:engineering:write-spec"

    claude_home = tmp_path / "claude"
    claude_plug = claude_home / ".claude/plugins/cache/mattpocock/mattpocock-skills/1.0.0"
    write_skill(
        claude_plug,
        "to-spec",
        "Turn into a spec on the issue tracker",
        category="engineering",
        user_only=True,
    )
    assert companions.resolve("to_spec", home=claude_home).text == "/mattpocock-skills:to-spec"


def test_cross_runtime_detection_prioritizes_active_harness_and_blocks_nested_leak(
    tmp_path: Path,
) -> None:
    assert companions.detect_runtime({}) is None
    assert companions.detect_runtime({"CLAUDECODE": "1"}) == "claude"
    assert companions.detect_runtime({"CLAUDE_CODE_SSE_PORT": "1"}) == "claude"
    assert (
        companions.detect_runtime(
            {"CLAUDE_PLUGIN_ROOT": "/h/.claude/plugins/cache/ratchet/ratchet/1.0"}
        )
        == "claude"
    )
    assert (
        companions.detect_runtime(
            {
                "ANTIGRAVITY_AGENT": "1",
                "CLAUDE_PLUGIN_ROOT": "/h/.gemini/config/plugins/ratchet",
            }
        )
        == "antigravity"
    )
    assert companions.detect_runtime({"GEMINI_CLI": "1"}) == "antigravity"
    assert companions.detect_runtime({"CODEX_THREAD_ID": "t1"}) == "codex"
    assert companions.detect_runtime({"PI_CODING_AGENT_DIR": "/h/.pi/agent"}) == "pi"
    assert companions.detect_runtime({"GROK_HOME": "/h/.grok"}) == "grok"
    assert companions.detect_runtime({"OPENCODE_CONFIG": "/h/.config/opencode"}) == "opencode"
    assert companions.detect_runtime({}, script_root=Path("/h/.codex/plugins/ratchet")) == "codex"

    dual = tmp_path / "dual"
    agy_plug = dual / ".gemini/config/plugins/mattpocock-skills"
    claude_plug = dual / ".claude/plugins/cache/mattpocock/mattpocock-skills/1.0.0"
    write_skill(agy_plug, "to-spec", "spec on issue tracker", category="engineering")
    write_skill(claude_plug, "to-spec", "spec on issue tracker", category="engineering")
    claude_env = {"CLAUDE_PLUGIN_ROOT": "/h/.claude/plugins/cache/ratchet/ratchet/1.0"}
    agy_env = {
        "ANTIGRAVITY_AGENT": "1",
        "CLAUDE_PLUGIN_ROOT": "/h/.gemini/config/plugins/ratchet",
    }
    assert companions.plugin_root("mattpocock-skills", home=dual, environ=claude_env) == claude_plug
    assert companions.resolve("to_spec", home=dual, environ=claude_env).text == (
        "/mattpocock-skills:to-spec"
    )
    assert companions.plugin_root("mattpocock-skills", home=dual, environ=agy_env) == agy_plug
    assert companions.resolve("to_spec", home=dual, environ=agy_env).text == (
        "/mattpocock-skills:engineering:to-spec"
    )

    agy_only = tmp_path / "agy-only"
    write_skill(
        agy_only / ".gemini/config/plugins/mattpocock-skills",
        "to-spec",
        "spec on issue tracker",
        category="engineering",
    )
    assert companions.resolve("to_spec", home=agy_only, environ=claude_env).text == (
        "/mattpocock-skills:to-spec"
    )


def test_cross_runtime_plugin_paths_support_codex_pi_grok_and_opencode(tmp_path: Path) -> None:
    codex_home = tmp_path / "codex"
    codex_cached = codex_home / ".codex/plugins/cache/pstack-claude/pstack/0.5.0"
    (codex_cached / "skills").mkdir(parents=True)
    assert (
        companions.plugin_root("pstack", home=codex_home, environ={"CODEX_THREAD_ID": "1"})
        == codex_cached
    )

    pi_home = tmp_path / "pi"
    pi_ext = pi_home / ".pi/agent/extensions/pstack"
    (pi_ext / "skills").mkdir(parents=True)
    assert (
        companions.plugin_root("pstack", home=pi_home, environ={"PI_CODING_AGENT_DIR": "x"})
        == pi_ext
    )

    grok_home = tmp_path / "grok"
    grok_plug = grok_home / ".grok/installed-plugins/impeccable"
    (grok_plug / "skills").mkdir(parents=True)
    assert (
        companions.plugin_root("impeccable", home=grok_home, environ={"GROK_HOME": "x"})
        == grok_plug
    )

    opencode_home = tmp_path / "opencode"
    oc_plug = opencode_home / ".config/opencode/plugins/impeccable"
    (oc_plug / "skills").mkdir(parents=True)
    assert (
        companions.plugin_root("impeccable", home=opencode_home, environ={"OPENCODE_CONFIG": "x"})
        == oc_plug
    )


def test_standalone_config_and_discover_are_silent_with_zero_warnings(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    home = tmp_path / "home"
    home.mkdir()
    repo = tmp_path / "repo"
    repo.mkdir()
    monkeypatch.delenv(companions.USER_CONFIG_ENV, raising=False)

    cfg = companions.resolve_config(root=repo, home=home, environ={})
    assert cfg.worker_preamble == ""
    assert cfg.preamble_lines == ()
    assert cfg.roles == {}
    assert cfg.playbooks == ()
    assert cfg.warnings == ()
    assert cfg.user_config is None
    assert cfg.repo_config is None
    assert companions.worker_preamble(root=repo, home=home, environ={}) == ""
    assert companions.stage_roles(root=repo, home=home, environ={}) == {}
    assert companions.discover_plugins(home=home, environ={}) == {}
    assert companions.discover_snippet(home=home, environ={}) == ""

    assert companions.main(["companions.py", "--preamble", "--home", str(home)]) == 0
    assert capsys.readouterr().out == ""
    assert companions.main(["companions.py", "--roles", "--home", str(home)]) == 0
    assert json.loads(capsys.readouterr().out) == {}
    assert companions.main(["companions.py", "--discover", "--home", str(home)]) == 0
    assert capsys.readouterr().out == ""
    assert (
        companions.main(["companions.py", "--config", "--home", str(home), "--root", str(repo)])
        == 0
    )
    payload = json.loads(capsys.readouterr().out)
    assert payload["worker_preamble"] == ""
    assert payload["roles"] == {}
    assert payload["warnings"] == []
    assert payload["user_config"] is None
    assert payload["repo_config"] is None


def _seed_merge_fixture(tmp_path: Path) -> tuple[Path, Path, Path, Path]:
    home = tmp_path / "home"
    home.mkdir()
    repo = tmp_path / "repo"
    repo.mkdir()
    acme = home / ".claude/plugins/cache/org/acme/1.2.0"
    for slug, desc in (
        ("spec-craft", "Write specs"),
        ("code-review", "Review diffs"),
        ("write-tdd", "Build features"),
        ("fix-bug", "Fix defects"),
    ):
        write_skill(acme, slug, desc)
    (home / ".claude/plugins/cache/not-a-dir").write_text("x", encoding="utf-8")
    (home / ".claude/plugins/cache/org/not-a-dir").write_text("x", encoding="utf-8")
    (home / ".claude/plugins/cache/org/ratchet/1.0.0/skills").mkdir(parents=True)
    (home / ".claude/plugins/cache/org/empty-plug/1.0.0").mkdir(parents=True)
    (home / ".gemini/config/plugins/agy-extra/skills").mkdir(parents=True)
    (home / ".gemini/config/plugins/ratchet/skills").mkdir(parents=True)
    (home / ".gemini/config/plugins/readme.txt").write_text("x", encoding="utf-8")
    for path, name in (
        (repo / ".agents/skills/local-holdout/SKILL.md", "local-holdout"),
        (home / ".claude/skills/user-ui/SKILL.md", "user-ui"),
    ):
        path.parent.mkdir(parents=True)
        path.write_text(f"---\nname: {name}\n---\n", encoding="utf-8")
    user_worker = home / "rules/worker.md"
    user_worker.parent.mkdir(parents=True)
    user_worker.write_text("worker rules\n", encoding="utf-8")
    repo_worker = repo / "docs/team-worker.md"
    repo_worker.parent.mkdir(parents=True)
    repo_worker.write_text("team rules\n", encoding="utf-8")
    playbook = repo / ".agents/playbooks/ratchet.md"
    playbook.parent.mkdir(parents=True)
    playbook.write_text("playbook\n", encoding="utf-8")
    return home, repo, user_worker, repo_worker


def test_user_and_repo_config_merge_preambles_roles_and_graceful_skips(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(companions.USER_CONFIG_ENV, raising=False)
    home, repo, user_worker, repo_worker = _seed_merge_fixture(tmp_path)
    (repo / "ratchet.toml").write_text(
        "[companions]\n"
        'worker_preamble_files = ["docs/team-worker.md", "docs/missing-advisory.md"]\n'
        'worker_preamble_lines = ["Repo advisory line", "User inline line"]\n'
        'playbooks = [".agents/playbooks/ratchet.md", ".agents/playbooks/missing.md"]\n'
        "[companions.roles]\n"
        'spec = ["acme:spec-craft", "missing-plugin:spec"]\n'
        'holdout = "local-holdout"\n'
        'review = ["acme:code-review", "ghost:audit"]\n'
        'write = "missing-plugin:nope"\n'
        'codebase_design = "acme:spec-craft"\n',
        encoding="utf-8",
    )
    user_cfg = home / ".ratchet/config.toml"
    user_cfg.parent.mkdir(parents=True)
    user_cfg.write_text(
        'worker_preamble_files = ["~/rules/worker.md", "~", "missing-rel.md"]\n'
        'worker_preamble_lines = ["User inline line", ""]\n'
        "[companions.roles]\n"
        'spec = ["acme:write-tdd", "acme:write-tdd", "missing-user:skill"]\n'
        'review = ""\n'
        'critic = ["fix-bug", "uninstalled-plain"]\n'
        'ui = "user-ui"\n'
        'tdd = "acme:write-tdd"\n'
        "code_review = []\n"
        "bad_type = 42\n",
        encoding="utf-8",
    )
    cfg = companions.resolve_config(root=repo, home=home, environ={})
    assert cfg.user_config == user_cfg
    assert cfg.repo_config == repo / "ratchet.toml"
    assert cfg.preamble_lines == (
        f"Read {user_worker.resolve()} before anything else.",
        "User inline line",
        f"Read {repo_worker.resolve()} before anything else.",
        "Repo advisory line",
    )
    assert cfg.roles["spec"] == ("acme:write-tdd",)
    assert cfg.roles["holdout"] == ("local-holdout",)
    assert "review" not in cfg.roles
    assert "write" not in cfg.roles
    assert cfg.roles["critic"] == ("fix-bug",)
    assert cfg.roles["ui"] == ("user-ui",)
    assert cfg.playbooks == (".agents/playbooks/ratchet.md",)
    assert any("missing worker preamble file" in w for w in cfg.warnings)
    assert any("missing-user:skill" in w for w in cfg.warnings)
    assert any("uninstalled-plain" in w for w in cfg.warnings)
    assert not any("missing-advisory.md" in w for w in cfg.warnings)
    assert not any("missing-plugin:spec" in w for w in cfg.warnings)
    mapped = companions.pipeline_map(root=repo, home=home, environ={})
    assert (mapped["tdd"], mapped["codebase_design"], mapped["code_review"]) == (
        "acme:write-tdd",
        "acme:spec-craft",
        "",
    )
    assert companions.stage_roles(root=repo, home=home, environ={}) == {
        "spec": ["acme:write-tdd"],
        "holdout": ["local-holdout"],
        "critic": ["fix-bug"],
        "ui": ["user-ui"],
    }
    assert companions.resolve_config(home=home, environ={}).roles["ui"] == ("user-ui",)


def test_user_config_env_override_malformed_toml_and_json_output(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    home, repo, user_worker, _repo_worker = _seed_merge_fixture(tmp_path)
    override_cfg = tmp_path / "custom-config.toml"
    override_cfg.write_text('worker_preamble_lines = ["From env override"]\n', encoding="utf-8")
    monkeypatch.setenv(companions.USER_CONFIG_ENV, str(override_cfg))
    assert companions.user_config_path(home=home) == override_cfg
    assert companions.worker_preamble(home=home) == "From env override"
    assert companions.main(["companions.py", "--preamble", "--home", str(home)]) == 0
    assert capsys.readouterr().out.strip() == "From env override"

    override_cfg.write_text("not valid = [toml\n", encoding="utf-8")
    broken = companions.resolve_config(home=home)
    assert broken.user_config == override_cfg
    assert any("unreadable TOML" in w for w in broken.warnings)

    override_cfg.write_text('[companions]\nroles = "not-a-table"\n', encoding="utf-8")
    assert companions.resolve_config(home=home).roles == {}

    monkeypatch.delenv(companions.USER_CONFIG_ENV, raising=False)
    user_cfg = home / ".ratchet/config.toml"
    user_cfg.parent.mkdir(parents=True)
    user_cfg.write_text(
        'worker_preamble_files = ["~/rules/worker.md"]\n'
        '[companions.roles]\nspec = "acme:write-tdd"\n',
        encoding="utf-8",
    )
    assert (
        companions.main(["companions.py", "--json", "--home", str(home), "--root", str(repo)]) == 0
    )
    as_json = json.loads(capsys.readouterr().out)
    assert as_json["worker_preamble"] == f"Read {user_worker.resolve()} before anything else."
    assert as_json["roles"]["spec"] == ["acme:write-tdd"]


def test_discover_plugins_and_opt_in_snippet_across_custom_and_legacy_plugins(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    home = tmp_path / "home"
    acme = home / ".claude/plugins/cache/acme-market/acme/2.0.0"
    write_skill(acme, "architect-plan", "Sketch architecture")
    write_skill(acme, "code-review", "Review code")
    write_skill(acme, "owner-only", "Owner skill", user_only=True)
    write_skill(acme, "unrelated", "Other tool")
    worker = acme / "skills/core/worker.md"
    worker.parent.mkdir(parents=True, exist_ok=True)
    worker.write_text("Always verify.\n", encoding="utf-8")
    (acme / "skills/dir-named/worker.md").mkdir(parents=True)

    pstack = home / ".gemini/config/plugins/pstack"
    write_skill(pstack, "architect", "sketch types module structure")

    bad_override = tmp_path / "no-skills"
    bad_override.mkdir()
    good_override = tmp_path / "custom"
    write_skill(good_override, "frontend-ui", "Design UI")
    discovered = companions.discover_plugins(
        home=home,
        overrides={"bad": bad_override, "custom": good_override},
        environ={},
    )
    assert {"acme", "pstack", "custom"} <= set(discovered)
    assert "bad" not in discovered

    snippet = companions.discover_snippet(
        home=home, overrides={"custom": good_override}, environ={}
    )
    parsed = tomllib.loads(snippet)
    assert parsed["worker_preamble_files"] == [str(worker)]
    assert "acme:architect-plan" in parsed["companions"]["roles"]["spec"]
    assert "pstack:architect" in parsed["companions"]["roles"]["spec"]
    assert "acme:code-review" in parsed["companions"]["roles"]["review"]
    assert "custom:frontend-ui" in parsed["companions"]["roles"]["ui"]
    assert all(
        "owner-only" not in s for bucket in parsed["companions"]["roles"].values() for s in bucket
    )
    assert companions.main(["companions.py", "--discover", "--home", str(home)]) == 0
    assert "worker_preamble_files" in capsys.readouterr().out


def test_discover_snippet_handles_unmapped_and_roles_only_plugins(tmp_path: Path) -> None:
    plain_home = tmp_path / "plain-home"
    write_skill(plain_home / ".gemini/config/plugins/plain", "misc-helper", "General helper")
    plain_snippet = companions.discover_snippet(home=plain_home, environ={})
    assert tomllib.loads(plain_snippet) == {"companions": {"roles": {}}}
    assert "plain" in plain_snippet

    roles_only_home = tmp_path / "roles-only"
    write_skill(roles_only_home / ".gemini/config/plugins/team", "holdout-check", "Holdout check")
    roles_only_snippet = companions.discover_snippet(home=roles_only_home, environ={})
    assert tomllib.loads(roles_only_snippet) == {
        "companions": {"roles": {"holdout": ["team:holdout-check"]}}
    }
