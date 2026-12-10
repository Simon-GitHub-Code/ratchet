import io
import json
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path

import pytest

import ci_watch as ci_watch_shim
from ratchet_guards import ci_watch
from ratchet_guards.ci_watch import Env, Trigger, WatchEntry
from tests.support import PLUGIN_ROOT


def _git_repo(tmp_path: Path, name: str = "repo", branch: str = "feat/x") -> tuple[Path, Path]:
    root = tmp_path / name
    root.mkdir(parents=True)
    subprocess.run(  # noqa: S603 # -- fixed git command in temporary repo
        ["git", "-C", str(root), "init", "-q", "-b", branch],  # noqa: S607 # -- git from PATH
        check=True,
    )
    return root, root / ".git"


def test_default_run_handles_success_and_missing_binary(tmp_path: Path) -> None:
    code, out = ci_watch.default_run([sys.executable, "-c", "print('ok')"], tmp_path, 5.0)
    assert (code, out) == (0, "ok\n")
    code, out = ci_watch.default_run(["/nonexistent-ratchet-ci-watch-bin"], tmp_path, 5.0)
    assert (code, out) == (127, "")


def test_detect_trigger_handles_gh_pr_create_variants_and_drafts(tmp_path: Path) -> None:
    sub = tmp_path / "sub"
    sub.mkdir()
    assert ci_watch.detect_trigger("gh pr create --title x --body y", tmp_path) == Trigger(
        kind="pr_create", target=tmp_path
    )
    assert ci_watch.detect_trigger(
        "GH_CONFIG_DIR=/cfg env -v -u FOO -- timeout 30 gh pr create -R org/repo -H feat/a -t hi",
        tmp_path,
    ) == Trigger(kind="pr_create", target=tmp_path, repo="org/repo", branch="feat/a")
    assert ci_watch.detect_trigger(
        "gh pr create --repo=org/r --head=feat/b --fill", tmp_path
    ) == Trigger(kind="pr_create", target=tmp_path, repo="org/r", branch="feat/b")
    assert ci_watch.detect_trigger("gh pr create --draft --title wip", tmp_path) is None
    assert ci_watch.detect_trigger("gh pr create -d --title wip", tmp_path) is None
    assert ci_watch.detect_trigger("gh pr view 123", tmp_path) is None
    assert ci_watch.detect_trigger("cd -- sub && gh pr create --fill", tmp_path) == Trigger(
        kind="pr_create", target=sub.resolve()
    )
    assert ci_watch.detect_trigger("cd -L sub && gh pr create --fill", tmp_path) == Trigger(
        kind="pr_create", target=sub.resolve()
    )
    assert ci_watch.detect_trigger("cd - && gh pr create --fill", tmp_path) == Trigger(
        kind="pr_create", target=tmp_path
    )
    assert ci_watch.detect_trigger("cd nonexistent && gh pr create --fill", tmp_path) == Trigger(
        kind="pr_create", target=tmp_path
    )
    assert ci_watch.detect_trigger("env", tmp_path) is None
    assert ci_watch.detect_trigger("timeout 5", tmp_path) is None


def test_detect_trigger_handles_git_push_variants(tmp_path: Path) -> None:
    other = tmp_path / "other"
    other.mkdir()
    assert ci_watch.detect_trigger("git push -u origin feat/a", tmp_path) == Trigger(
        kind="git_push", target=tmp_path, branch="feat/a", source_ref="feat/a"
    )
    assert ci_watch.detect_trigger("git push origin HEAD:feat/remote", tmp_path) == Trigger(
        kind="git_push", target=tmp_path, branch="feat/remote", source_ref="HEAD"
    )
    assert ci_watch.detect_trigger(
        "git push origin +HEAD:refs/heads/feat/forced", tmp_path
    ) == Trigger(kind="git_push", target=tmp_path, branch="feat/forced", source_ref="HEAD")
    assert ci_watch.detect_trigger("git push --tags origin feat/a", tmp_path) == Trigger(
        kind="git_push", target=tmp_path, branch="feat/a", source_ref="feat/a"
    )
    assert ci_watch.detect_trigger("git push -o ci.skip origin -- feat/b", tmp_path) == Trigger(
        kind="git_push", target=tmp_path, branch="feat/b", source_ref="feat/b"
    )
    assert ci_watch.detect_trigger("git push origin HEAD", tmp_path) == Trigger(
        kind="git_push", target=tmp_path, branch="", source_ref="HEAD"
    )
    assert ci_watch.detect_trigger("git -C other -c a=b --no-pager push", tmp_path) == Trigger(
        kind="git_push", target=other.resolve()
    )
    assert ci_watch.detect_trigger("git -C missing push", tmp_path) == Trigger(
        kind="git_push", target=tmp_path
    )
    assert ci_watch.detect_trigger("git push --delete origin feat/a", tmp_path) is None
    assert ci_watch.detect_trigger("git push --dry-run origin feat/a", tmp_path) is None
    assert ci_watch.detect_trigger("git push --tags", tmp_path) is None
    assert ci_watch.detect_trigger("git push --tags origin", tmp_path) is None
    assert ci_watch.detect_trigger("git push origin :feat/a", tmp_path) is None
    assert ci_watch.detect_trigger("git push origin refs/tags/v1.0", tmp_path) is None
    assert ci_watch.detect_trigger("git push origin HEAD:refs/tags/v1.0", tmp_path) is None
    assert ci_watch.detect_trigger("git push origin +", tmp_path) is None
    assert ci_watch.detect_trigger("git status", tmp_path) is None
    assert ci_watch.detect_trigger("git --version", tmp_path) is None
    assert ci_watch.detect_trigger(
        "git push -u origin feat/a && gh pr create --fill", tmp_path
    ) == Trigger(kind="pr_create", target=tmp_path)


def test_detect_trigger_handles_gh_pr_ready_variants(tmp_path: Path) -> None:
    assert ci_watch.detect_trigger("gh pr ready", tmp_path) == Trigger(
        kind="pr_ready", target=tmp_path
    )
    assert ci_watch.detect_trigger("gh pr ready 42 -R org/repo", tmp_path) == Trigger(
        kind="pr_ready", target=tmp_path, repo="org/repo", pr_ref="42"
    )
    assert ci_watch.detect_trigger(
        "gh pr ready https://github.com/org/repo/pull/9", tmp_path
    ) == Trigger(kind="pr_ready", target=tmp_path, pr_ref="https://github.com/org/repo/pull/9")
    assert ci_watch.detect_trigger("gh pr ready feat/ready-branch", tmp_path) == Trigger(
        kind="pr_ready", target=tmp_path, branch="feat/ready-branch"
    )
    assert ci_watch.detect_trigger("gh pr ready --undo 42", tmp_path) is None


def test_post_tool_filters_errors_non_shell_and_non_applicable_states(tmp_path: Path) -> None:
    root, git_dir = _git_repo(tmp_path)
    state_path = git_dir / ci_watch.STATE_NAME

    def runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--abbrev-ref" in argv:
            return 0, "feat/x\n"
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        return 0, "abc12345\n"

    env = Env(run=runner, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT)

    assert (
        ci_watch.handle_post_tool(
            {
                "hookEventName": "PostToolUse",
                "toolCall": {"name": "run_command", "args": {"CommandLine": "gh pr create"}},
                "error": "exit status 1",
            },
            root,
            env,
        )
        == "{}"
    )
    assert (
        ci_watch.handle_post_tool(
            {"hookEventName": "PostToolUse", "toolCall": {"name": "read_file", "args": {}}},
            root,
            env,
        )
        == "{}"
    )
    assert (
        ci_watch.handle_post_tool(
            {"hookEventName": "PostToolUse", "toolCall": {"name": "run_command", "args": "bad"}},
            root,
            env,
        )
        == "{}"
    )
    assert (
        ci_watch.handle_post_tool(
            {
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "gh pr create"},
                "tool_response": {"is_error": True},
            },
            root,
            env,
        )
        == ""
    )
    assert (
        ci_watch.handle_post_tool(
            {
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "gh pr create"},
                "tool_response": {"exitCode": 1},
            },
            root,
            env,
        )
        == ""
    )
    assert (
        ci_watch.handle_post_tool(
            {
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": "bad",
                "tool_response": {"exitCode": 0},
            },
            root,
            env,
        )
        == ""
    )
    assert (
        ci_watch.handle_post_tool(
            {
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "ls"},
            },
            root,
            env,
        )
        == ""
    )
    assert not state_path.exists()

    (root / ci_watch.IGNORE_FILE).write_text("", encoding="utf-8")
    ci_watch.handle_post_tool(
        {
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "gh pr create"},
        },
        root,
        env,
    )
    assert not state_path.exists()
    (root / ci_watch.IGNORE_FILE).unlink()

    def main_branch(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--abbrev-ref" in argv:
            return 0, "main\n"
        return 0, "abc12345\n"

    ci_watch.handle_post_tool(
        {
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "gh pr create"},
        },
        root,
        Env(run=main_branch, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT),
    )
    assert not state_path.exists()

    def no_common(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 1, ""
        if "--abbrev-ref" in argv:
            return 0, "feat/x\n"
        return 0, "abc12345\n"

    ci_watch.handle_post_tool(
        {
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "gh pr create"},
        },
        root,
        Env(run=no_common, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT),
    )
    assert not state_path.exists()


def test_post_tool_records_pr_create_and_git_push_only_for_open_non_draft_pr(
    tmp_path: Path,
) -> None:
    root, git_dir = _git_repo(tmp_path)
    state_path = git_dir / ci_watch.STATE_NAME
    pr_list_response: list[tuple[int, str]] = [(0, "[]")]
    sha = "11111111"

    def runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--abbrev-ref" in argv:
            return 0, "feat/x\n"
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        if argv[:3] == ["gh", "pr", "list"]:
            return pr_list_response[0]
        return 0, f"{sha}\n"

    env = Env(run=runner, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT)
    push_payload = {
        "hook_event_name": "PostToolUse",
        "session_id": "s1",
        "tool_name": "Bash",
        "tool_input": {"command": "git push -u origin feat/x"},
    }
    ci_watch.handle_post_tool(push_payload, root, env)
    assert not state_path.exists()

    pr_list_response[0] = (0, json.dumps([{"number": 9, "isDraft": True}]))
    ci_watch.handle_post_tool(push_payload, root, env)
    assert not state_path.exists()

    pr_list_response[0] = (1, "")
    ci_watch.handle_post_tool(push_payload, root, env)
    assert not state_path.exists()

    pr_list_response[0] = (0, "{bad")
    ci_watch.handle_post_tool(push_payload, root, env)
    assert not state_path.exists()

    pr_list_response[0] = (0, "{}")
    ci_watch.handle_post_tool(push_payload, root, env)
    assert not state_path.exists()

    pr_list_response[0] = (0, json.dumps([{"number": 9, "isDraft": False}]))
    ci_watch.handle_post_tool(push_payload, root, env)
    loaded = ci_watch.load_watches(state_path, 1000.0)
    assert loaded["s1"] == WatchEntry(
        branch="feat/x", sha="11111111", repo="", root=str(root), created_at=1000.0
    )

    pr_create_payload = {
        "hookEventName": "PostToolUse",
        "conversationId": "c1",
        "toolCall": {
            "name": "run_command",
            "args": {"CommandLine": "gh pr create -R org/repo --title feat"},
        },
    }
    assert ci_watch.handle_post_tool(pr_create_payload, root, env) == "{}"
    loaded = ci_watch.load_watches(state_path, 1000.0)
    assert loaded["c1"].repo == "org/repo"

    sha = "22222222"
    pr_list_response[0] = (0, "[]")
    ci_watch.handle_post_tool(
        {
            "hookEventName": "PostToolUse",
            "conversationId": "c1",
            "toolCall": {"name": "run_command", "args": {"CommandLine": "git push"}},
        },
        root,
        env,
    )
    loaded = ci_watch.load_watches(state_path, 1000.0)
    assert loaded["c1"].sha == "22222222"
    assert loaded["c1"].repo == "org/repo"


def test_stop_blocks_while_registering_and_in_progress_then_caps_and_clears_on_green(
    tmp_path: Path,
) -> None:
    root, git_dir = _git_repo(tmp_path)
    state_path = git_dir / ci_watch.STATE_NAME
    now = [1000.0]
    runs_reply: list[tuple[int, str]] = [(0, "[]")]

    def runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        if argv[:3] == ["gh", "run", "list"]:
            return runs_reply[0]
        return 0, "feat/x\n"

    env = Env(run=runner, clock=lambda: now[0], plugin_root=PLUGIN_ROOT)
    ci_watch.save_watches(
        state_path,
        {
            "c1": WatchEntry(
                branch="feat/x",
                sha="abcdef1234",
                repo="org/repo",
                root=str(root),
                created_at=1000.0,
            )
        },
    )

    stop_agy = {
        "hookEventName": "Stop",
        "conversationId": "c1",
        "terminationReason": "NO_TOOL_CALL",
    }
    now[0] = 1005.0
    reply = json.loads(ci_watch.handle_stop(stop_agy, root, env))
    assert reply["decision"] == "continue"
    assert "still registering" in reply["reason"]
    assert "--repo org/repo" in reply["reason"]

    runs_reply[0] = (
        0,
        json.dumps(
            [
                {
                    "databaseId": 555,
                    "workflowName": "ci",
                    "status": "in_progress",
                    "conclusion": "",
                },
                "skip",
                {"databaseId": True, "workflowName": "x", "status": "queued"},
            ]
        ),
    )
    reply2 = json.loads(ci_watch.handle_stop(stop_agy, root, env))
    assert reply2["decision"] == "continue"
    assert "#555 (ci: in_progress)" in reply2["reason"]

    reply3 = json.loads(ci_watch.handle_stop(stop_agy, root, env))
    assert reply3["decision"] == "continue"

    assert ci_watch.handle_stop(stop_agy, root, env) == "{}"
    assert "c1" not in ci_watch.load_watches(state_path, now[0])

    ci_watch.save_watches(
        state_path,
        {
            "s2": WatchEntry(
                branch="feat/x", sha="abcdef1234", repo="", root=str(root), created_at=1000.0
            )
        },
    )
    runs_reply[0] = (
        0,
        json.dumps(
            [
                {
                    "databaseId": 556,
                    "workflowName": "ci",
                    "status": "completed",
                    "conclusion": "success",
                }
            ]
        ),
    )
    assert ci_watch.handle_stop({"hook_event_name": "Stop", "session_id": "s2"}, root, env) == ""
    assert "s2" not in ci_watch.load_watches(state_path, now[0])


def test_stop_blocks_once_per_failed_sha_and_respects_grace_expiry_and_fail_open(
    tmp_path: Path,
) -> None:
    root, git_dir = _git_repo(tmp_path)
    state_path = git_dir / ci_watch.STATE_NAME
    now = [1000.0]
    runs_reply: list[tuple[int, str]] = [
        (
            0,
            json.dumps(
                [
                    {
                        "databaseId": 777,
                        "workflowName": "ci",
                        "status": "completed",
                        "conclusion": "failure",
                    }
                ]
            ),
        )
    ]

    def runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        if argv[:3] == ["gh", "run", "list"]:
            return runs_reply[0]
        return 0, "feat/x\n"

    env = Env(run=runner, clock=lambda: now[0], plugin_root=PLUGIN_ROOT)
    ci_watch.save_watches(
        state_path,
        {
            "branch:feat/x": WatchEntry(
                branch="feat/x", sha="deadbeef", repo="", root=str(root), created_at=1000.0
            )
        },
    )
    stop_claude = {"hook_event_name": "Stop"}
    first = json.loads(ci_watch.handle_stop(stop_claude, root, env))
    assert first["decision"] == "block"
    assert "gh run view 777 --log-failed" in first["reason"]

    assert ci_watch.handle_stop(stop_claude, root, env) == ""
    assert "branch:feat/x" not in ci_watch.load_watches(state_path, now[0])

    ci_watch.save_watches(
        state_path,
        {
            "c2": WatchEntry(
                branch="feat/x", sha="deadbeef", repo="", root=str(root), created_at=1000.0
            )
        },
    )
    runs_reply[0] = (0, "[]")
    now[0] = 1000.0 + ci_watch.REGISTER_GRACE_SECONDS + 1.0
    assert (
        ci_watch.handle_stop(
            {"hookEventName": "Stop", "conversationId": "c2", "terminationReason": "NO_TOOL_CALL"},
            root,
            env,
        )
        == "{}"
    )

    ci_watch.save_watches(
        state_path,
        {
            "c3": WatchEntry(
                branch="feat/x", sha="deadbeef", repo="", root=str(root), created_at=1000.0
            )
        },
    )
    assert (
        ci_watch.handle_stop(
            {"hookEventName": "Stop", "conversationId": "c3", "terminationReason": "USER_CANCELED"},
            root,
            env,
        )
        == "{}"
    )

    for bad_reply in [(1, ""), (0, "{bad"), (0, "{}")]:
        runs_reply[0] = bad_reply
        assert (
            ci_watch.handle_stop(
                {
                    "hookEventName": "Stop",
                    "conversationId": "c3",
                    "terminationReason": "NO_TOOL_CALL",
                },
                root,
                env,
            )
            == "{}"
        )


def test_state_loading_saving_and_edge_cases(tmp_path: Path) -> None:
    missing = tmp_path / "missing.json"
    assert ci_watch.load_watches(missing, 100.0) == {}

    bad_root = tmp_path / "bad_root.json"
    bad_root.write_text("[]", encoding="utf-8")
    assert ci_watch.load_watches(bad_root, 100.0) == {}

    mixed = tmp_path / "mixed.json"
    mixed.write_text(
        json.dumps(
            {
                "watches": {
                    "not_dict": "x",
                    "bad_entry": {"branch": "", "sha": "a", "created_at": 90},
                    "expired": {"branch": "b", "sha": "a", "created_at": 0},
                    "valid": {"branch": "b", "sha": "a", "created_at": 90},
                }
            }
        ),
        encoding="utf-8",
    )
    loaded = ci_watch.load_watches(mixed, 50.0 + ci_watch.TTL_SECONDS)
    assert list(loaded) == ["valid"]

    ci_watch.save_watches(tmp_path / "nonexistent-dir/state.json", loaded)

    def no_git(_argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        return 1, ""

    env_no_git = Env(run=no_git, clock=lambda: 100.0, plugin_root=PLUGIN_ROOT)
    assert ci_watch.handle_stop({"hook_event_name": "Stop"}, tmp_path, env_no_git) == ""

    root, git_dir = _git_repo(tmp_path, name="empty-stop")

    def empty_git(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        return 0, "feat/none\n"

    env_empty = Env(run=empty_git, clock=lambda: 100.0, plugin_root=PLUGIN_ROOT)
    assert (
        ci_watch.handle_stop({"hook_event_name": "Stop", "session_id": "missing"}, root, env_empty)
        == ""
    )

    assert (
        ci_watch.has_open_non_draft_pr(tmp_path, "feat/a", repo="org/repo", env=env_no_git) is False
    )


def test_main_dispatch_and_shim_entrypoint(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    def no_git(_argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        return 1, ""

    env = Env(run=no_git, clock=lambda: 100.0, plugin_root=PLUGIN_ROOT)
    assert ci_watch.main(tmp_path, {"hookEventName": "PostToolUse"}, env) == 0
    assert capsys.readouterr().out.strip() == "{}"
    assert ci_watch.main(tmp_path, {"hookEventName": "Stop"}, env) == 0
    assert capsys.readouterr().out.strip() == "{}"
    assert ci_watch.main(tmp_path, {"hookEventName": "Other"}, env) == 0
    assert capsys.readouterr().out == ""

    monkeypatch.setattr(sys, "path", list(sys.path))
    monkeypatch.setattr(sys, "stdin", io.StringIO(json.dumps({"cwd": str(tmp_path)})))
    monkeypatch.setattr(sys, "version_info", (3, 10, 0))
    assert ci_watch_shim.main() == 0
    assert capsys.readouterr().out == ""

    monkeypatch.setattr(sys, "version_info", (3, 12, 0))
    monkeypatch.setattr(sys, "stdin", io.StringIO(json.dumps({"cwd": str(tmp_path)})))
    monkeypatch.setitem(sys.modules, "ratchet_guards.ci_watch", None)
    assert ci_watch_shim.main() == 0
    assert capsys.readouterr().out == ""

    completed = subprocess.run(  # noqa: S603 # -- fixed python invocation of plugin shim
        [sys.executable, "-E", "-s", str(PLUGIN_ROOT / "hooks/ci_watch.py")],
        input=json.dumps({"hookEventName": "Stop", "cwd": str(tmp_path)}),
        capture_output=True,
        text=True,
        check=True,
    )
    assert completed.stdout.strip() == "{}"

    monkeypatch.setitem(sys.modules, "ratchet_guards.ci_watch", None)
    monkeypatch.setattr(
        sys,
        "stdin",
        io.StringIO(
            json.dumps(
                {
                    "hook_event_name": "PostToolUse",
                    "tool_name": "Bash",
                    "tool_input": {"command": "echo hi"},
                }
            )
        ),
    )
    assert ci_watch_shim.main() == 0
    assert capsys.readouterr().out == ""

    monkeypatch.setattr(
        sys,
        "stdin",
        io.StringIO(
            json.dumps(
                {
                    "hookEventName": "PostToolUse",
                    "toolCall": {"name": "run_command", "args": {"CommandLine": "echo hi"}},
                }
            )
        ),
    )
    assert ci_watch_shim.main() == 0
    assert capsys.readouterr().out == "{}\n"


def test_post_tool_resolves_sha_from_explicit_head_branch_over_checked_out_head(
    tmp_path: Path,
) -> None:
    root, git_dir = _git_repo(tmp_path, name="worktree-head", branch="main")
    state_path = git_dir / ci_watch.STATE_NAME

    def runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        if "--verify" in argv:
            ref = argv[-1]
            if ref == "feat/local^{commit}":
                return 0, "aaaa1111\n"
            if ref == "refs/remotes/origin/feat/remote^{commit}":
                return 0, "bbbb2222\n"
            return 1, ""
        if argv[-1] == "HEAD":
            return 0, "99990000\n"
        return 0, "main\n"

    env = Env(run=runner, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT)
    ci_watch.handle_post_tool(
        {
            "hookEventName": "PostToolUse",
            "conversationId": "c-local",
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "gh pr create --base main --head feat/local --title t"},
            },
        },
        root,
        env,
    )
    ci_watch.handle_post_tool(
        {
            "hookEventName": "PostToolUse",
            "conversationId": "c-remote",
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "gh pr create --head owner:feat/remote --title t"},
            },
        },
        root,
        env,
    )
    ci_watch.handle_post_tool(
        {
            "hookEventName": "PostToolUse",
            "conversationId": "c-fallback",
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "gh pr create --head feat/missing --title t"},
            },
        },
        root,
        env,
    )
    loaded = ci_watch.load_watches(state_path, 1000.0)
    assert loaded["c-local"].sha == "aaaa1111"
    assert loaded["c-remote"].sha == "bbbb2222"
    assert loaded["c-fallback"].sha == "99990000"


def test_stop_allows_antigravity_turn_yield_while_background_tasks_are_active(
    tmp_path: Path,
) -> None:
    root, git_dir = _git_repo(tmp_path, name="bg-watch")
    state_path = git_dir / ci_watch.STATE_NAME
    gh_calls: list[list[str]] = []

    def runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        if argv[:3] == ["gh", "run", "list"]:
            gh_calls.append(list(argv))
            return (
                0,
                json.dumps(
                    [
                        {
                            "databaseId": 888,
                            "workflowName": "ci",
                            "status": "in_progress",
                            "conclusion": "",
                        }
                    ]
                ),
            )
        return 0, "feat/x\n"

    env = Env(run=runner, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT)
    ci_watch.save_watches(
        state_path,
        {
            "c-bg": WatchEntry(
                branch="feat/x", sha="abcdef12", repo="", root=str(root), created_at=1000.0
            )
        },
    )
    assert (
        ci_watch.handle_stop(
            {
                "hookEventName": "Stop",
                "conversationId": "c-bg",
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": False,
            },
            root,
            env,
        )
        == "{}"
    )
    assert gh_calls == []
    assert ci_watch.load_watches(state_path, 1000.0)["c-bg"].in_progress_prompts == 0

    blocked = json.loads(
        ci_watch.handle_stop(
            {
                "hookEventName": "Stop",
                "conversationId": "c-bg",
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": True,
            },
            root,
            env,
        )
    )
    assert blocked["decision"] == "continue"
    assert "#888" in blocked["reason"]


def test_pr_ready_and_push_refspec_resolve_target_branch_and_sha(tmp_path: Path) -> None:
    root, git_dir = _git_repo(tmp_path, name="refspec", branch="main")
    state_path = git_dir / ci_watch.STATE_NAME
    pr_view_reply: list[tuple[int, str]] = [
        (0, json.dumps({"headRefName": "feat/from-pr", "headRefOid": "5555aaaa"}))
    ]

    ref_shas = {"feat/other^{commit}": "aaaa2222\n", "HEAD^{commit}": "bbbb3333\n"}

    def runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        if argv[:3] == ["gh", "pr", "view"]:
            return pr_view_reply[0]
        if argv[:3] == ["gh", "pr", "list"]:
            return 0, json.dumps([{"number": 7, "isDraft": False}])
        if "--verify" in argv:
            resolved = ref_shas.get(argv[-1], "")
            return (0, resolved) if resolved else (1, "")
        return (0, "feat/current\n") if "--abbrev-ref" in argv else (0, "cccc4444\n")

    env = Env(run=runner, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT)
    ci_watch.handle_post_tool(
        {
            "hook_event_name": "PostToolUse",
            "session_id": "ready-num",
            "tool_name": "Bash",
            "tool_input": {"command": "gh pr ready 42 -R org/repo"},
        },
        root,
        env,
    )
    loaded = ci_watch.load_watches(state_path, 1000.0)
    assert loaded["ready-num"].branch == "feat/from-pr"
    assert loaded["ready-num"].sha == "5555aaaa"
    assert loaded["ready-num"].repo == "org/repo"

    for bad_view in [(1, ""), (0, "{bad"), (0, "[]")]:
        pr_view_reply[0] = bad_view
        ci_watch.handle_post_tool(
            {
                "hook_event_name": "PostToolUse",
                "session_id": "ready-fallback",
                "tool_name": "Bash",
                "tool_input": {"command": "gh pr ready 42"},
            },
            root,
            env,
        )
        loaded = ci_watch.load_watches(state_path, 1000.0)
        assert loaded["ready-fallback"].branch == "feat/current"
        assert loaded["ready-fallback"].sha == "cccc4444"

    ci_watch.handle_post_tool(
        {
            "hook_event_name": "PostToolUse",
            "session_id": "push-branch",
            "tool_name": "Bash",
            "tool_input": {"command": "git push origin feat/other"},
        },
        root,
        env,
    )
    ci_watch.handle_post_tool(
        {
            "hook_event_name": "PostToolUse",
            "session_id": "push-refspec",
            "tool_name": "Bash",
            "tool_input": {"command": "git push --tags origin HEAD:feat/remote"},
        },
        root,
        env,
    )
    loaded = ci_watch.load_watches(state_path, 1000.0)
    assert (loaded["push-branch"].branch, loaded["push-branch"].sha) == ("feat/other", "aaaa2222")
    assert (loaded["push-refspec"].branch, loaded["push-refspec"].sha) == (
        "feat/remote",
        "bbbb3333",
    )


def test_antigravity_cwd_multi_repo_workspace_and_watch_command_quoting(tmp_path: Path) -> None:
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    repo_a, git_a = _git_repo(workspace, name="repo a", branch="feat/a")
    repo_b, git_b = _git_repo(workspace, name="repo-b", branch="feat/b")
    worktree_dir = workspace / "wt-c"
    worktree_dir.mkdir()
    wt_common = tmp_path / "wt-common.git"
    wt_common.mkdir()
    (worktree_dir / ".git").write_text(f"gitdir: {wt_common}\n", encoding="utf-8")

    common_dirs = {repo_a: f"{git_a}\n", repo_b: f"{git_b}\n", worktree_dir: f"{wt_common}\n"}

    def runner(argv: Sequence[str], cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            found = common_dirs.get(Path(argv[2]), "")
            return (0, found) if found else (1, "")
        if argv[:3] == ["gh", "run", "list"]:
            payload = [
                {
                    "databaseId": 901,
                    "workflowName": "ci",
                    "status": "in_progress",
                    "conclusion": "",
                }
            ]
            return 0, json.dumps(payload)
        if "--abbrev-ref" in argv:
            return 0, "feat/a(1)\n" if cwd == repo_a else "feat/b\n"
        return 0, "deadbeef1234\n"

    env = Env(run=runner, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT)

    assert (
        ci_watch.handle_post_tool(
            {
                "hookEventName": "PostToolUse",
                "conversationId": "c-empty",
                "toolCall": {"name": "run_command", "args": {"CommandLine": ""}},
            },
            workspace,
            env,
        )
        == "{}"
    )

    ci_watch.handle_post_tool(
        {
            "hookEventName": "PostToolUse",
            "conversationId": "c-missing-cwd",
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "gh pr create --title x", "Cwd": "/nonexistent-xyz"},
            },
        },
        repo_b,
        env,
    )
    assert (git_b / ci_watch.STATE_NAME).is_file()
    assert (git_b / f"{ci_watch.STATE_NAME}.lock").is_file()

    ci_watch.handle_post_tool(
        {
            "hookEventName": "PostToolUse",
            "conversationId": "c-multi",
            "toolCall": {
                "name": "run_command",
                "args": {
                    "CommandLine": "gh pr create -R 'org/my repo' --title x",
                    "Cwd": str(repo_a),
                },
            },
        },
        workspace,
        env,
    )
    assert (git_a / ci_watch.STATE_NAME).is_file()

    blocked = json.loads(
        ci_watch.handle_stop(
            {
                "hookEventName": "Stop",
                "conversationId": "c-multi",
                "terminationReason": "NO_TOOL_CALL",
            },
            workspace,
            env,
        )
    )
    assert blocked["decision"] == "continue"
    assert f"--cwd '{repo_a}'" in blocked["reason"]
    assert "--branch 'feat/a(1)'" in blocked["reason"]
    assert "--repo 'org/my repo'" in blocked["reason"]

    ci_watch.save_watches(
        wt_common / ci_watch.STATE_NAME,
        {"c-wt": WatchEntry(branch="feat/wt", sha="12345678", repo="", root="", created_at=1000.0)},
    )
    blocked_wt = json.loads(
        ci_watch.handle_stop(
            {
                "hookEventName": "Stop",
                "conversationId": "c-wt",
                "terminationReason": "NO_TOOL_CALL",
                "workspaceRoots": [
                    str(workspace / "missing"),
                    str(worktree_dir),
                    str(worktree_dir),
                ],
            },
            workspace,
            env,
        )
    )
    assert blocked_wt["decision"] == "continue"
    assert "--cwd" not in blocked_wt["reason"]

    assert (
        ci_watch.handle_stop(
            {"hookEventName": "Stop", "conversationId": "c-none"},
            workspace / "nonexistent-dir",
            env,
        )
        == "{}"
    )


def test_lock_fail_open_concurrent_stop_guard_and_timeout_budgets(tmp_path: Path) -> None:
    hooks_cfg = json.loads((PLUGIN_ROOT / "hooks/hooks.json").read_text(encoding="utf-8"))
    post_timeout = hooks_cfg["hooks"]["PostToolUse"][0]["hooks"][0]["timeout"]
    stop_timeout = hooks_cfg["hooks"]["Stop"][0]["hooks"][0]["timeout"]
    assert post_timeout > ci_watch.POST_TOOL_BUDGET_SECONDS
    assert stop_timeout > ci_watch.STOP_BUDGET_SECONDS

    root, git_dir = _git_repo(tmp_path, name="race")
    missing_common = tmp_path / "missing-dir"

    def missing_lock_runner(argv: Sequence[str], _cwd: Path, _timeout: float) -> tuple[int, str]:
        if "--git-common-dir" in argv:
            return 0, f"{missing_common}\n"
        return (0, "feat/r\n") if "--abbrev-ref" in argv else (0, "abcd1234\n")

    assert (
        ci_watch.handle_post_tool(
            {
                "hook_event_name": "PostToolUse",
                "session_id": "s-lock-fail",
                "tool_name": "Bash",
                "tool_input": {"command": "gh pr create --title x"},
            },
            root,
            Env(run=missing_lock_runner, clock=lambda: 1000.0, plugin_root=PLUGIN_ROOT),
        )
        == ""
    )

    state_path = git_dir / ci_watch.STATE_NAME
    ci_watch.save_watches(
        state_path,
        {
            "c-race": WatchEntry(
                branch="feat/r", sha="oldsha11", repo="", root=str(root), created_at=1000.0
            )
        },
    )

    seen_timeouts: list[float] = []
    now = [1000.0]

    def racing_runner(argv: Sequence[str], _cwd: Path, timeout: float) -> tuple[int, str]:
        seen_timeouts.append(timeout)
        if "--git-common-dir" in argv:
            return 0, f"{git_dir}\n"
        if argv[:3] == ["gh", "run", "list"]:
            ci_watch.save_watches(
                state_path,
                {
                    "c-race": WatchEntry(
                        branch="feat/r",
                        sha="newsha22",
                        repo="",
                        root=str(root),
                        created_at=1001.0,
                    )
                },
            )
            return 0, "[]"
        return 0, "feat/r\n"

    env = Env(run=racing_runner, clock=lambda: now[0], plugin_root=PLUGIN_ROOT)
    assert (
        ci_watch.handle_stop(
            {"hookEventName": "Stop", "conversationId": "c-race"},
            root,
            env,
        )
        == "{}"
    )
    assert ci_watch.load_watches(state_path, 1001.0)["c-race"].sha == "newsha22"
    assert all(timeout <= ci_watch.GH_TIMEOUT_SECONDS for timeout in seen_timeouts)

    clamped_timeouts: list[float] = []
    ticks = iter([1000.0, 1007.5, 1009.0, 1009.0])

    def slow_runner(_argv: Sequence[str], _cwd: Path, timeout: float) -> tuple[int, str]:
        clamped_timeouts.append(timeout)
        return 0, "feat/slow\n"

    budget_env = Env(run=slow_runner, clock=lambda: next(ticks, 1009.0), plugin_root=PLUGIN_ROOT)
    assert (
        ci_watch.handle_post_tool(
            {
                "hook_event_name": "PostToolUse",
                "session_id": "s-slow",
                "tool_name": "Bash",
                "tool_input": {"command": "gh pr create --title slow"},
            },
            root,
            budget_env,
        )
        == ""
    )
    assert clamped_timeouts == [0.5]
