import os
import subprocess
import sys
from pathlib import Path

import pytest

import build_cache
from tests.repos import git, repository

HEADER = "# Binding\n\n## Speed\n\n"


def speed_doc(line: str) -> str:
    return f"{HEADER}{line}\n"


def test_parse_returns_none_and_no_errors_when_absent_placeholder_or_none_with_reason() -> None:
    for text in (
        "",
        "# Binding\n\n## Speed\n\n- Parallel: all\n",
        speed_doc(
            "- Build: <gate `build`; caches `path`, ...; cold Ns; warm Ns;"
            " reuse moved | shared `ENV=dir` | none: reason; consumers `smoke`, ...;"
            " leave this placeholder while no gate builds>"
        ),
        speed_doc("- Build: none: interpreted project with no build step"),
    ):
        assert build_cache.parse_build_spec(text) is None
        assert build_cache.validate_build_spec(text) == []


def test_parse_extracts_moved_shared_and_none_reuse_policies() -> None:
    moved = speed_doc(
        "- Build: gate `build`; caches `.build-cache`, `dist`; cold 180s; warm 30s;"
        " reuse moved; consumers `smoke`, `e2e`"
    )
    spec = build_cache.parse_build_spec(moved)
    assert spec == build_cache.BuildSpec(
        gate="build",
        cache_paths=(".build-cache", "dist"),
        cold_seconds=180.0,
        warm_seconds=30.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
        consumers=("smoke", "e2e"),
    )
    assert build_cache.validate_build_spec(moved, known_gates={"build", "smoke", "e2e"}) == []

    shared = speed_doc(
        "- Build: gate `compile`; caches `out`; cold 90.5s; warm 0s;"
        " reuse shared `TOOL_CACHE=/var/cache/tool`; consumers none"
    )
    spec_shared = build_cache.parse_build_spec(shared)
    assert spec_shared == build_cache.BuildSpec(
        gate="compile",
        cache_paths=("out",),
        cold_seconds=90.5,
        warm_seconds=0.0,
        reuse=build_cache.ReusePolicy(
            kind=build_cache.ReuseKind.SHARED,
            env_name="TOOL_CACHE",
            env_dir="/var/cache/tool",
        ),
        consumers=(),
    )
    assert build_cache.validate_build_spec(shared, known_gates={"compile"}) == []

    none_reuse = speed_doc(
        "- Build: gate `build`; caches none; cold 45s; warm 45s;"
        " reuse none: compiler has no incremental mode"
    )
    spec_none = build_cache.parse_build_spec(none_reuse)
    assert spec_none == build_cache.BuildSpec(
        gate="build",
        cache_paths=(),
        cold_seconds=45.0,
        warm_seconds=45.0,
        reuse=build_cache.ReusePolicy(
            kind=build_cache.ReuseKind.NONE,
            reason="compiler has no incremental mode",
        ),
        consumers=(),
    )
    assert build_cache.validate_build_spec(none_reuse) == []


@pytest.mark.parametrize(
    ("line", "expected"),
    [
        ("- Build:", "unfilled"),
        ("- Build: none", "`none` with no reason"),
        ("- Build: none:", "`none` with no reason"),
        ("- Build: gate `build`; cold 10s; warm 2s; reuse moved", "missing"),
        ("- Build: ; gate `build`", "empty clause"),
        ("- Build: badclause", "expected `<key> <value>`"),
        ("- Build: unknown `x`", "unknown clause"),
        (
            "- Build: gate `a`; gate `b`; caches `c`; cold 10s; warm 2s; reuse moved",
            "duplicate clause",
        ),
        (
            "- Build: gate `a b`; caches `c`; cold 10s; warm 2s; reuse moved",
            "one backticked gate name",
        ),
        (
            "- Build: gate `a` `b`; caches `c`; cold 10s; warm 2s; reuse moved",
            "one backticked gate name",
        ),
        (
            "- Build: gate a; caches `c`; cold 10s; warm 2s; reuse moved",
            "one backticked gate name",
        ),
        (
            "- Build: gate `a`; caches c; cold 10s; warm 2s; reuse moved",
            "backticked relative paths",
        ),
        (
            "- Build: gate `a`; caches `/abs`; cold 10s; warm 2s; reuse moved",
            "relative paths without `..`",
        ),
        (
            "- Build: gate `a`; caches `../up`; cold 10s; warm 2s; reuse moved",
            "relative paths without `..`",
        ),
        (
            "- Build: gate `a`; caches `has space`; cold 10s; warm 2s; reuse moved",
            "without spaces",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 0s; warm 0s; reuse moved",
            "positive number of seconds",
        ),
        (
            "- Build: gate `a`; caches `c`; cold nope; warm 1s; reuse moved",
            "positive number of seconds",
        ),
        (
            "- Build: gate `a`; caches `c`; cold nopes; warm 1s; reuse moved",
            "positive number of seconds",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm -1s; reuse moved",
            "non-negative number of seconds",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm infs; reuse moved",
            "non-negative number of seconds",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse magic",
            "`moved`, `shared",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse shared DIR",
            "`ENV=dir`",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse shared `NOEQUALS`",
            "non-empty `ENV=dir`",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse shared `1BAD=/tmp`",
            "valid identifier",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse shared `ENV=a b`",
            "without spaces",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse none:",
            "reason after `none:`",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; consumers smoke",
            "backticked gate names",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; consumers `a b`",
            "without spaces",
        ),
    ],
)
def test_validate_reports_malformed_build_lines(line: str, expected: str) -> None:
    doc = speed_doc(line)
    assert build_cache.parse_build_spec(doc) is None
    errors = build_cache.validate_build_spec(doc)
    assert any(expected in err for err in errors), errors


def test_validate_checks_known_gates_and_self_consumption() -> None:
    doc = speed_doc(
        "- Build: gate `build`; caches `.build`; cold 20s; warm 2s; reuse moved;"
        " consumers `build`, `ghost`"
    )
    errors = build_cache.validate_build_spec(doc, known_gates={"smoke", "lint"})
    assert any("unknown gate `build`" in err for err in errors), errors
    assert any("cannot list its own gate `build`" in err for err in errors), errors
    assert any("unknown consumer gate `ghost`" in err for err in errors), errors


def test_seed_worktree_copies_moved_caches_with_metadata_and_records_missing(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source"
    dest = tmp_path / "dest"
    (source / ".build-cache" / "sub").mkdir(parents=True)
    (source / ".build-cache" / "sub" / "obj.o").write_text("obj", encoding="utf-8")
    (source / ".build-cache" / "link.o").symlink_to("sub/obj.o")
    (source / "dist.bin").write_bytes(b"bin")
    stamp = 1_700_000_000
    os.utime(source / "dist.bin", (stamp, stamp))
    dest.mkdir()
    spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=(".build-cache", "dist.bin", "absent.cache"),
        cold_seconds=60.0,
        warm_seconds=5.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
    )
    result = build_cache.seed_worktree(source, dest, spec)
    assert result == build_cache.SeedResult(
        kind=build_cache.ReuseKind.MOVED,
        copied=(".build-cache", "dist.bin"),
        missing=("absent.cache",),
        env={},
    )
    assert (dest / ".build-cache" / "sub" / "obj.o").read_text(encoding="utf-8") == "obj"
    assert (dest / ".build-cache" / "link.o").is_symlink()
    assert (dest / "dist.bin").read_bytes() == b"bin"
    assert int((dest / "dist.bin").stat().st_mtime) == stamp


def test_seed_worktree_falls_back_to_main_checkout_when_source_is_a_linked_worktree(
    tmp_path: Path,
) -> None:
    main = repository(tmp_path / "main", {"README.md": "ok\n"})
    (main / ".dart_tool/build").mkdir(parents=True)
    (main / ".dart_tool/build/asset_graph.json").write_text('{"warm": true}\n', encoding="utf-8")
    linked = tmp_path / "linked"
    git(main, "worktree", "add", "-q", str(linked), "-b", "side")
    dest = tmp_path / "bite-copy"
    dest.mkdir()
    spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=(".dart_tool/build", "still-absent"),
        cold_seconds=280.0,
        warm_seconds=50.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
    )
    result = build_cache.seed_worktree(linked, dest, spec)
    assert result == build_cache.SeedResult(
        kind=build_cache.ReuseKind.MOVED,
        copied=(".dart_tool/build",),
        missing=("still-absent",),
        env={},
    )
    assert (dest / ".dart_tool/build/asset_graph.json").read_text(encoding="utf-8") == (
        '{"warm": true}\n'
    )
    shared = build_cache.BuildSpec(
        gate="build",
        cache_paths=(),
        cold_seconds=60.0,
        warm_seconds=5.0,
        reuse=build_cache.ReusePolicy(
            kind=build_cache.ReuseKind.SHARED, env_name="CACHE_DIR", env_dir=".shared"
        ),
    )
    shared_res = build_cache.seed_worktree(linked, dest, shared)
    assert shared_res.env == {"CACHE_DIR": str((main / ".shared").resolve())}
    bare = tmp_path / "bare.git"
    bare.mkdir()
    git(bare, "init", "--bare", "-q")
    assert build_cache._common_checkout(bare) is None  # noqa: SLF001 # -- bare repo has no checkout
    assert build_cache._common_checkout(main) is None  # noqa: SLF001 # -- main checkout is not linked


def test_seed_worktree_rejects_escaping_cache_paths(tmp_path: Path) -> None:
    source = tmp_path / "source"
    dest = tmp_path / "dest"
    outside = tmp_path / "outside"
    source.mkdir()
    dest.mkdir()
    outside.mkdir()
    (source / "escape").symlink_to(outside)
    for bad in ("../outside", "/abs/path", ".", "escape"):
        spec = build_cache.BuildSpec(
            gate="build",
            cache_paths=(bad,),
            cold_seconds=10.0,
            warm_seconds=1.0,
            reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
        )
        with pytest.raises(ValueError, match="cache path"):
            build_cache.seed_worktree(source, dest, spec)


def test_seed_worktree_resolves_shared_env_and_handles_none(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "source"
    dest = tmp_path / "dest"
    home = tmp_path / "home"
    source.mkdir()
    dest.mkdir()
    home.mkdir()
    monkeypatch.setenv("HOME", str(home))

    rel_spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=("out",),
        cold_seconds=20.0,
        warm_seconds=2.0,
        reuse=build_cache.ReusePolicy(
            kind=build_cache.ReuseKind.SHARED,
            env_name="SHARED_CACHE",
            env_dir=".shared",
        ),
    )
    rel_result = build_cache.seed_worktree(source, dest, rel_spec)
    expected_rel = str((source / ".shared").resolve())
    assert rel_result == build_cache.SeedResult(
        kind=build_cache.ReuseKind.SHARED,
        env={"SHARED_CACHE": expected_rel},
    )
    assert Path(expected_rel).is_dir()

    tilde_spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=("out",),
        cold_seconds=20.0,
        warm_seconds=2.0,
        reuse=build_cache.ReusePolicy(
            kind=build_cache.ReuseKind.SHARED,
            env_name="SHARED_CACHE",
            env_dir="~/tool-cache",
        ),
    )
    tilde_result = build_cache.seed_worktree(source, dest, tilde_spec)
    expected_tilde = str((home / "tool-cache").resolve())
    assert tilde_result.env == {"SHARED_CACHE": expected_tilde}
    assert Path(expected_tilde).is_dir()

    none_spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=(),
        cold_seconds=20.0,
        warm_seconds=20.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.NONE, reason="no cache"),
    )
    assert build_cache.seed_worktree(source, dest, none_spec) == build_cache.SeedResult(
        kind=build_cache.ReuseKind.NONE
    )


def test_seed_from_binding_reads_binding_or_returns_none(tmp_path: Path) -> None:
    source = tmp_path / "source"
    dest = tmp_path / "dest"
    source.mkdir()
    dest.mkdir()
    assert build_cache.seed_from_binding(source, dest) is None

    binding = source / "docs" / "process" / "binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text("# Binding\n\n## Speed\n\n- Parallel: all\n", encoding="utf-8")
    assert build_cache.seed_from_binding(source, dest) is None

    binding.write_text(
        speed_doc("- Build: gate `build`; caches `.cache`; cold 30s; warm 5s; reuse moved"),
        encoding="utf-8",
    )
    (source / ".cache").mkdir()
    (source / ".cache" / "a").write_text("x", encoding="utf-8")
    seeded = build_cache.seed_from_binding(source, dest)
    assert seeded is not None
    assert seeded.copied == (".cache",)
    assert (dest / ".cache" / "a").read_text(encoding="utf-8") == "x"


def test_probe_moved_cache_judges_warm_cold_and_failures(tmp_path: Path) -> None:
    repo = repository(
        tmp_path / "repo",
        {
            ".gitignore": ".build-cache/\n",
            "src.txt": "ok\n",
            "deleted.txt": "gone\n",
        },
    )
    (repo / "deleted.txt").unlink()
    (repo / ".build-cache").mkdir()
    (repo / ".build-cache" / "warm.o").write_text("warm\n", encoding="utf-8")
    spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=(".build-cache",),
        cold_seconds=100.0,
        warm_seconds=10.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
    )

    seen_warm: list[str] = []

    def warm_runner(_cmd: list[str], cwd: Path) -> tuple[int, float]:
        seen_warm.append((cwd / ".build-cache" / "warm.o").read_text(encoding="utf-8"))
        assert (cwd / "src.txt").read_text(encoding="utf-8") == "ok\n"
        return 0, 12.0

    warm = build_cache.probe_moved_cache(repo, ["true"], spec, runner=warm_runner)
    assert seen_warm == ["warm\n"]
    assert warm == build_cache.ProbeResult(
        survived=True, seconds=12.0, threshold=55.0, reason="moved cache stayed warm"
    )

    cold = build_cache.probe_moved_cache(repo, ["true"], spec, runner=lambda _c, _d: (0, 80.0))
    assert cold == build_cache.ProbeResult(
        survived=False,
        seconds=80.0,
        threshold=55.0,
        reason="moved cache was rejected and ran cold",
    )

    failed = build_cache.probe_moved_cache(repo, ["false"], spec, runner=lambda _c, _d: (2, 1.0))
    assert failed == build_cache.ProbeResult(
        survived=False, seconds=1.0, threshold=55.0, reason="command exited 2"
    )

    equal_spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=(".build-cache",),
        cold_seconds=10.0,
        warm_seconds=10.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
    )
    assert build_cache.probe_threshold(equal_spec) == 12.5


def test_probe_moved_cache_handles_non_git_dir_and_real_subprocess(tmp_path: Path) -> None:
    plain = tmp_path / "plain"
    (plain / ".cache").mkdir(parents=True)
    (plain / "sub").mkdir()
    (plain / "sub" / "app.txt").write_text("hi", encoding="utf-8")
    (plain / ".cache" / "item").write_text("cached", encoding="utf-8")
    spec = build_cache.BuildSpec(
        gate="build",
        cache_paths=(".cache",),
        cold_seconds=60.0,
        warm_seconds=5.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
    )
    ok = build_cache.probe_moved_cache(
        plain,
        [sys.executable, "-c", "from pathlib import Path; Path('.cache/item').read_text()"],
        spec,
    )
    assert ok.survived is True
    missing_cmd = build_cache.probe_moved_cache(plain, ["nonexistent-command-xyz-358"], spec)
    assert missing_cmd.survived is False
    assert missing_cmd.reason == "command exited 127"


def test_cli_seed_and_probe(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    source = tmp_path / "source"
    dest = tmp_path / "dest"
    source.mkdir()
    dest.mkdir()
    assert (
        build_cache.main(["build_cache.py", "seed", "--source", str(source), "--dest", str(dest)])
        == 0
    )
    assert "no build spec" in capsys.readouterr().out
    assert build_cache.main(["build_cache.py", "probe", "--root", str(source), "--", "true"]) == 1
    assert "no build spec" in capsys.readouterr().out
    assert build_cache.main(["build_cache.py", "probe", "--root", str(source), "--"]) == 2
    assert "missing build command" in capsys.readouterr().out

    binding = source / "docs" / "process" / "binding.md"
    binding.parent.mkdir(parents=True)
    (source / ".cache").mkdir()
    (source / ".cache" / "warm").write_text("1", encoding="utf-8")
    binding.write_text(
        speed_doc("- Build: gate `build`; caches `.cache`; cold 30s; warm 5s; reuse moved"),
        encoding="utf-8",
    )
    assert (
        build_cache.main(["build_cache.py", "seed", "--source", str(source), "--dest", str(dest)])
        == 0
    )
    assert "moved:" in capsys.readouterr().out
    assert (
        build_cache.main(
            ["build_cache.py", "probe", "--root", str(source), "--", sys.executable, "-c", "pass"]
        )
        == 0
    )
    assert "survived" in capsys.readouterr().out
    assert (
        build_cache.main(
            [
                "build_cache.py",
                "probe",
                "--root",
                str(source),
                "--",
                sys.executable,
                "-c",
                "raise SystemExit(1)",
            ]
        )
        == 1
    )
    assert "rejected" in capsys.readouterr().out

    binding.write_text(
        speed_doc(
            "- Build: gate `build`; caches `.cache`; cold 30s; warm 5s;"
            " reuse shared `SHARED_DIR=.shared`"
        ),
        encoding="utf-8",
    )
    assert (
        build_cache.main(["build_cache.py", "seed", "--source", str(source), "--dest", str(dest)])
        == 0
    )
    assert "shared: SHARED_DIR=" in capsys.readouterr().out

    binding.write_text(
        speed_doc("- Build: gate `build`; caches none; cold 30s; warm 30s; reuse none: cold only"),
        encoding="utf-8",
    )
    assert (
        build_cache.main(["build_cache.py", "seed", "--source", str(source), "--dest", str(dest)])
        == 0
    )
    assert "build_cache: none" in capsys.readouterr().out


def test_copy_directory_uses_fast_copy_and_falls_back_when_cp_fails_or_dest_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "src"
    (source / "nested").mkdir(parents=True)
    (source / "nested/file.txt").write_text("hello\n", encoding="utf-8")

    fresh = tmp_path / "fresh"
    build_cache.copy_directory(source, fresh)
    assert (fresh / "nested/file.txt").read_text(encoding="utf-8") == "hello\n"

    existing = tmp_path / "existing"
    existing.mkdir()
    build_cache.copy_directory(source, existing)
    assert (existing / "nested/file.txt").read_text(encoding="utf-8") == "hello\n"

    fallback = tmp_path / "fallback"
    monkeypatch.setattr(
        subprocess,
        "run",
        lambda *_a, **_kw: subprocess.CompletedProcess([], 1),
    )
    build_cache.copy_directory(source, fallback)
    assert (fallback / "nested/file.txt").read_text(encoding="utf-8") == "hello\n"


def test_parse_and_seed_optional_env_clause_across_reuse_modes(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    shared_line = speed_doc(
        "- Build: gate `compile`; caches `out`; cold 60s; warm 5s;"
        " reuse shared `CACHE_DIR=.cache-root`; consumers none;"
        " env `WRAPPER=cache-tool`, `MODE=fast`"
    )
    spec = build_cache.parse_build_spec(shared_line)
    assert spec == build_cache.BuildSpec(
        gate="compile",
        cache_paths=("out",),
        cold_seconds=60.0,
        warm_seconds=5.0,
        reuse=build_cache.ReusePolicy(
            kind=build_cache.ReuseKind.SHARED,
            env_name="CACHE_DIR",
            env_dir=".cache-root",
        ),
        consumers=(),
        env=(("WRAPPER", "cache-tool"), ("MODE", "fast")),
    )
    assert build_cache.validate_build_spec(shared_line, known_gates={"compile"}) == []

    env_none = speed_doc(
        "- Build: gate `compile`; caches `out`; cold 60s; warm 5s; reuse moved; env none"
    )
    assert build_cache.parse_build_spec(env_none) == build_cache.BuildSpec(
        gate="compile",
        cache_paths=("out",),
        cold_seconds=60.0,
        warm_seconds=5.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
        env=(),
    )

    source = tmp_path / "src"
    dest = tmp_path / "dst"
    source.mkdir()
    dest.mkdir()
    seeded_shared = build_cache.seed_worktree(source, dest, spec)
    assert seeded_shared == build_cache.SeedResult(
        kind=build_cache.ReuseKind.SHARED,
        env={
            "WRAPPER": "cache-tool",
            "MODE": "fast",
            "CACHE_DIR": str((source / ".cache-root").resolve()),
        },
    )

    moved_spec = build_cache.BuildSpec(
        gate="compile",
        cache_paths=("out",),
        cold_seconds=60.0,
        warm_seconds=5.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.MOVED),
        env=(("WRAPPER", "cache-tool"),),
    )
    (source / "out").mkdir()
    (source / "out/stamp").write_text("ok", encoding="utf-8")
    seeded_moved = build_cache.seed_worktree(source, dest, moved_spec)
    assert seeded_moved.env == {"WRAPPER": "cache-tool"}

    none_spec = build_cache.BuildSpec(
        gate="compile",
        cache_paths=(),
        cold_seconds=60.0,
        warm_seconds=60.0,
        reuse=build_cache.ReusePolicy(kind=build_cache.ReuseKind.NONE, reason="cold"),
        env=(("MODE", "fast"),),
    )
    assert build_cache.seed_worktree(source, dest, none_spec).env == {"MODE": "fast"}

    binding = source / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text(
        speed_doc(
            "- Build: gate `compile`; caches `out`; cold 60s; warm 5s;"
            " reuse moved; env `WRAPPER=cache-tool`"
        ),
        encoding="utf-8",
    )
    assert (
        build_cache.main(["build_cache.py", "seed", "--source", str(source), "--dest", str(dest)])
        == 0
    )
    assert "env=WRAPPER=cache-tool" in capsys.readouterr().out

    probe_code = "import os, sys; sys.exit(0 if os.environ.get('WRAPPER') == 'cache-tool' else 1)"
    probed = build_cache.probe_moved_cache(
        source,
        [sys.executable, "-c", probe_code],
        moved_spec,
    )
    assert probed.survived is True


@pytest.mark.parametrize(
    ("line", "expected"),
    [
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; env bad",
            "backticked KEY=value pairs",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; env `NOEQ`",
            "must be non-empty `KEY=value`",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; env `=val`",
            "must be non-empty `KEY=value`",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; env `KEY=`",
            "must be non-empty `KEY=value`",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; env `1BAD=val`",
            "not a valid identifier",
        ),
        (
            "- Build: gate `a`; caches `c`; cold 10s; warm 2s; reuse moved; env `K=a`, `K=b`",
            "duplicate variable",
        ),
        (
            (
                "- Build: gate `a`; caches `c`; cold 10s; warm 2s;"
                " reuse shared `CACHE_DIR=.cache`; env `CACHE_DIR=other`"
            ),
            "cannot redefine shared cache variable",
        ),
    ],
)
def test_parse_rejects_malformed_env_clauses(line: str, expected: str) -> None:
    errors = build_cache.validate_build_spec(speed_doc(line))
    assert any(expected in error for error in errors), errors
    assert build_cache.parse_build_spec(speed_doc(line)) is None


def test_seed_expands_lane_placeholder_in_shared_and_env(tmp_path: Path) -> None:
    source = tmp_path / "src"
    dest = tmp_path / "dst"
    source.mkdir()
    dest.mkdir()
    binding = source / "docs/process/binding.md"
    binding.parent.mkdir(parents=True)
    binding.write_text(
        speed_doc(
            "- Build: gate `build`; caches `target`; cold 30s; warm 3s;"
            " reuse shared `CACHE_DIR=.cache/lane-{lane}`; env `SLOT=lane-{lane}`"
        ),
        encoding="utf-8",
    )
    seeded = build_cache.seed_from_binding(source, dest, lane=2)
    expected_dir = (source / ".cache/lane-2").resolve()
    assert expected_dir.is_dir()
    assert seeded == build_cache.SeedResult(
        kind=build_cache.ReuseKind.SHARED,
        env={"SLOT": "lane-2", "CACHE_DIR": str(expected_dir)},
    )


def test_inherit_worktree_opt_in_copies_warm_caches_without_mutating_primary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.delenv(build_cache.INHERIT_ENV, raising=False)
    primary = repository(
        tmp_path / "primary",
        {
            "docs/process/binding.md": speed_doc(
                "- Build: gate `build`; caches `.build-cache`, `.missing-cache`;"
                " cold 88s; warm 3s; reuse moved; env `SLOT=lane-{lane}`"
            ),
            ".gitignore": ".build-cache/\n.missing-cache/\n",
        },
    )
    (primary / ".build-cache").mkdir()
    (primary / ".build-cache/artifact.bin").write_text("warm-v1", encoding="utf-8")

    worktree = tmp_path / "wt-feat"
    git(primary, "worktree", "add", "-b", "feat/warm", str(worktree))

    assert not build_cache.is_inherit_opted_in(worktree)
    assert (
        build_cache.main(["build_cache.py", "inherit", "--root", str(worktree), "--if-opted-in"])
        == 0
    )
    assert capsys.readouterr().out == "build_cache: inherit: not-opted-in\n"

    monkeypatch.setenv(build_cache.INHERIT_ENV, "0")
    assert not build_cache.is_inherit_opted_in(worktree)
    monkeypatch.setenv(build_cache.INHERIT_ENV, "1")
    assert build_cache.is_inherit_opted_in(worktree)
    monkeypatch.delenv(build_cache.INHERIT_ENV)
    git(worktree, "config", build_cache.INHERIT_GIT_KEY, "true")
    assert build_cache.is_inherit_opted_in(worktree)

    env_file = tmp_path / "out/cache.env"
    assert (
        build_cache.main(
            [
                "build_cache.py",
                "inherit",
                "--root",
                str(worktree),
                "--if-opted-in",
                "--env-file",
                str(env_file),
            ]
        )
        == 0
    )
    out = capsys.readouterr().out
    assert "copied=['.build-cache'] skipped=[] missing=['.missing-cache']" in out
    assert (worktree / ".build-cache/artifact.bin").read_text(encoding="utf-8") == "warm-v1"
    assert env_file.read_text(encoding="utf-8") == "SLOT=lane-0\n"

    (worktree / ".build-cache/artifact.bin").write_text("worktree-edit", encoding="utf-8")
    assert (primary / ".build-cache/artifact.bin").read_text(encoding="utf-8") == "warm-v1"

    again = build_cache.inherit_worktree(worktree)
    assert again.status == "inherited"
    assert again.copied == ()
    assert again.skipped == (".build-cache",)
    assert again.missing == (".missing-cache",)
    assert (worktree / ".build-cache/artifact.bin").read_text(encoding="utf-8") == "worktree-edit"

    forced = build_cache.inherit_worktree(worktree, force=True)
    assert forced.copied == (".build-cache",)
    assert (worktree / ".build-cache/artifact.bin").read_text(encoding="utf-8") == "warm-v1"


def test_inherit_worktree_handles_shared_none_and_local_caches(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    standalone = tmp_path / "plain"
    standalone.mkdir()
    assert build_cache.inherit_worktree(standalone).status == "not-a-worktree"
    assert build_cache.inherit_worktree(standalone, source=standalone).status == "same-checkout"

    primary = tmp_path / "primary"
    dest = tmp_path / "dest"
    primary.mkdir()
    dest.mkdir()
    assert build_cache.inherit_worktree(dest, source=primary).status == "no-spec"

    (primary / "docs/process").mkdir(parents=True)
    (primary / "docs/process/binding.md").write_text("# Binding\n", encoding="utf-8")
    assert build_cache.inherit_worktree(dest, source=primary).status == "no-spec"

    (primary / "docs/process/binding.md").write_text(
        speed_doc("- Local caches: `.tool-cache`, `*.glob`, `/abs`, `../escape`"),
        encoding="utf-8",
    )
    (primary / ".tool-cache").mkdir()
    (primary / ".tool-cache/index").write_text("cached", encoding="utf-8")
    local_res = build_cache.inherit_worktree(dest, source=primary)
    assert local_res.status == "inherited"
    assert local_res.copied == (".tool-cache",)
    assert (dest / ".tool-cache/index").read_text(encoding="utf-8") == "cached"

    (dest / "docs/process").mkdir(parents=True)
    (dest / "docs/process/binding.md").write_text(
        speed_doc("- Build: gate `build`; caches none; cold 10s; warm 10s; reuse none: cold only"),
        encoding="utf-8",
    )
    assert build_cache.inherit_worktree(dest, source=primary).status == "disabled"

    ext_shared = tmp_path / "ext-shared"
    (dest / "docs/process/binding.md").write_text(
        speed_doc(
            f"- Build: gate `build`; caches `.out`; cold 20s; warm 2s;"
            f" reuse shared `SHARED_CACHE={ext_shared}`"
        ),
        encoding="utf-8",
    )
    assert (
        build_cache.main(
            ["build_cache.py", "inherit", "--root", str(dest), "--source", str(primary)]
        )
        == 0
    )
    assert f"SHARED_CACHE={ext_shared.resolve()}" in capsys.readouterr().out
    assert ext_shared.is_dir()


def test_inherit_worktree_enforces_primary_safety_checks(tmp_path: Path) -> None:
    primary = tmp_path / "primary"
    dest = tmp_path / "dest"
    (dest / "docs/process").mkdir(parents=True)
    primary.mkdir()
    (dest / "docs/process/binding.md").write_text(
        speed_doc(
            "- Build: gate `build`; caches `.out`; cold 20s; warm 2s;"
            " reuse shared `SHARED_CACHE=.inside-primary`"
        ),
        encoding="utf-8",
    )
    inside_res = build_cache.inherit_worktree(dest, source=primary)
    assert inside_res.status == "shared"
    assert not (primary / ".inside-primary").exists()

    (dest / "docs/process/binding.md").write_text(
        speed_doc("- Build: gate `build`; caches `shared-link`; cold 20s; warm 2s; reuse moved"),
        encoding="utf-8",
    )
    shared_real = primary / "shared-link"
    shared_real.mkdir()
    (dest / "shared-link").symlink_to(shared_real)
    with pytest.raises(ValueError, match="escapes tree"):
        build_cache.inherit_worktree(dest, source=primary)

    assert build_cache._paths_overlap(shared_real, shared_real)  # noqa: SLF001 # -- direct overlap helper proof
    nested_dest = primary / "nested"
    nested_dest.mkdir()
    (nested_dest / "docs/process").mkdir(parents=True)
    (nested_dest / "docs/process/binding.md").write_text(
        speed_doc("- Build: gate `build`; caches `nested`; cold 20s; warm 2s; reuse moved"),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="overlaps"):
        build_cache.inherit_worktree(nested_dest, source=primary)
