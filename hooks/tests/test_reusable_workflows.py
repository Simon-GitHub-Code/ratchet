import json
import shutil
import subprocess
from pathlib import Path

from tests import repos

PLUGIN_ROOT = Path(__file__).resolve().parents[2]
REUSABLE_WORKFLOWS = ("reusable-ci.yml", "reusable-deep.yml", "reusable-merge.yml")
REPO_WORKFLOWS = (
    "ci.yml",
    "release.yml",
    "companion-canary.yml",
    *REUSABLE_WORKFLOWS,
)
CALLER_TEMPLATES = PLUGIN_ROOT / "skills/adopt/templates/reusable/.github/workflows"
SHA_A = "0" * 40
SHA_B = "1" * 40


def _run_cli(
    ratchet_bin: Path, args: list[str], *, cwd: Path | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603 # -- compiled ratchet CLI invocation
        [str(ratchet_bin), *args],
        cwd=str(cwd or PLUGIN_ROOT),
        capture_output=True,
        text=True,
        check=False,
    )


def _make_adopted_reusable_repo(tmp_path: Path, *, commit: str = SHA_A) -> Path:
    root = tmp_path / "repo"
    root.mkdir(parents=True, exist_ok=True)
    version = json.loads((PLUGIN_ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))[
        "version"
    ]
    repos.write(root, "AGENTS.md", "Load `ratchet:method` before work.\n")
    repos.write(
        root,
        "ratchet.toml",
        (
            "[project]\n"
            'name = "demo"\n'
            f'ratchet_version = "{version}"\n'
            "schema_version = 1\n"
            'application_types = ["cli"]\n'
            'lifecycle = "draft"\n'
            'merge = "agent"\n'
            'default_branch = "main"\n\n'
            "[[gate]]\n"
            'name = "lint"\n'
            'question = "lint clean"\n'
            'tier = "0"\n'
            'command = "true"\n\n'
            "[[gate]]\n"
            'name = "test"\n'
            'question = "tests pass"\n'
            'tier = "1"\n'
            'command = "true"\n'
        ),
    )
    repos.write(
        root,
        "quality/bites.toml",
        (
            "[[bite]]\n"
            'gate = "lint"\n'
            'name = "lint bite"\n'
            'path = "src/lib.rs"\n'
            'append = "bad"\n'
            'expect = "err"\n\n'
            "[[bite]]\n"
            'gate = "test"\n'
            'name = "test bite"\n'
            'path = "src/lib.rs"\n'
            'append = "bad"\n'
            'expect = "err"\n'
        ),
    )
    for name in ("ci.yml", "deep.yml", "merge.yml"):
        raw = (CALLER_TEMPLATES / name).read_text(encoding="utf-8")
        rendered = raw.replace("<ratchet-sha>", commit)
        if "# v" not in rendered:
            rendered = rendered.replace(f"@{commit}", f"@{commit} # v{version}")
        repos.write(root, f".github/workflows/{name}", rendered)
    shutil.copytree(repos.skeleton(), root / ".git", symlinks=True)
    repos.snapshot(root, "chore: adopted with reusable workflows")
    return root


def test_repo_and_reusable_workflows_are_pinned_and_actionlint_clean(
    ratchet_bin: Path,
) -> None:
    for name in REUSABLE_WORKFLOWS:
        path = PLUGIN_ROOT / ".github/workflows" / name
        assert path.is_file(), path
        text = path.read_text(encoding="utf-8")
        assert "workflow_call:" in text, name
        assert "ratchet_ref:" in text, name
        assert "permissions:" in text, name
        assert "concurrency:" in text, name

    pins = _run_cli(ratchet_bin, ["gate", "pins", "--root", str(PLUGIN_ROOT)])
    assert pins.returncode == 0, pins.stdout + pins.stderr

    actionlint = shutil.which("actionlint")
    if actionlint is not None:
        paths = [str(PLUGIN_ROOT / ".github/workflows" / name) for name in REPO_WORKFLOWS]
        done = subprocess.run(  # noqa: S603 # -- fixed actionlint invocation
            [actionlint, *paths],
            capture_output=True,
            text=True,
            check=False,
        )
        assert done.returncode == 0, done.stdout + done.stderr


def test_caller_templates_pass_pins_conformance_ci_jobs_and_upgrade(
    ratchet_bin: Path, tmp_path: Path
) -> None:
    for name in ("ci.yml", "deep.yml", "merge.yml"):
        text = (CALLER_TEMPLATES / name).read_text(encoding="utf-8")
        assert len(text.splitlines()) <= 20, name
        assert f"reusable-{name}@<ratchet-sha>" in text
        assert 'ratchet_ref: "<ratchet-sha>"' in text

    root = _make_adopted_reusable_repo(tmp_path)
    pins = _run_cli(ratchet_bin, ["gate", "pins", "--root", str(root)])
    assert pins.returncode == 0, pins.stdout + pins.stderr

    conf = _run_cli(ratchet_bin, ["conformance", "--root", str(root)])
    assert conf.returncode == 0, conf.stdout + conf.stderr

    jobs = _run_cli(ratchet_bin, ["ci", "jobs", "--root", str(root)])
    assert jobs.returncode == 0, jobs.stdout + jobs.stderr

    upg = _run_cli(
        ratchet_bin,
        ["upgrade", "--apply", "--version", "1.0.0", "--ref", SHA_B, "--root", str(root)],
    )
    assert upg.returncode == 0, upg.stdout + upg.stderr
    for name in ("ci.yml", "deep.yml", "merge.yml"):
        updated = (root / ".github/workflows" / name).read_text(encoding="utf-8")
        assert f"reusable-{name}@{SHA_B}" in updated
        assert f'ratchet_ref: "{SHA_B}"' in updated

    actionlint = shutil.which("actionlint")
    if actionlint is not None:
        caller_paths = [
            str(root / ".github/workflows" / name) for name in ("ci.yml", "deep.yml", "merge.yml")
        ]
        done = subprocess.run(  # noqa: S603 # -- fixed actionlint invocation
            [actionlint, *caller_paths],
            capture_output=True,
            text=True,
            check=False,
        )
        assert done.returncode == 0, done.stdout + done.stderr
