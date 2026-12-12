import shutil
import subprocess
from pathlib import Path

import ci_jobs
import conformance
import pins
import plugin_pin
import upgrade
from tests import repos

PLUGIN_ROOT = Path(__file__).resolve().parents[2]
REUSABLE_WORKFLOWS = ("reusable-ci.yml", "reusable-deep.yml", "reusable-merge.yml")
CALLER_TEMPLATES = PLUGIN_ROOT / "skills/adopt/templates/reusable/.github/workflows"
SHA_A = "0" * 40
SHA_B = "1" * 40


def make_reusable_repo(tmp_path: Path, *, commit: str = SHA_A) -> Path:
    root = tmp_path / "repo"
    shutil.copytree(PLUGIN_ROOT / "skills/init/templates", root, symlinks=True)
    shutil.copytree(PLUGIN_ROOT / "skills/adopt/templates", root, symlinks=True, dirs_exist_ok=True)
    conformance.fill_placeholders(root)
    conformance.install_reusable_workflows(
        root, PLUGIN_ROOT / "skills/adopt/templates", commit=commit
    )
    return root


def red(root: Path) -> list[str]:
    return [str(finding) for finding in conformance.findings(root)]


def test_reusable_workflows_exist_declare_workflow_call_and_pin_every_action() -> None:
    actionlint = shutil.which("actionlint")
    paths = [PLUGIN_ROOT / ".github/workflows" / name for name in REUSABLE_WORKFLOWS]
    for path in paths:
        assert path.is_file(), path
        text = path.read_text(encoding="utf-8")
        assert "workflow_call:" in text, path.name
        assert "ratchet_ref:" in text, path.name
        assert "permissions:" in text, path.name
        assert "concurrency:" in text, path.name
        rel = f".github/workflows/{path.name}"
        assert pins.check_workflow(rel, text) == [], path.name
        assert pins.check_images(rel, text) == [], path.name
    if actionlint is not None:
        done = subprocess.run(  # noqa: S603 # -- fixed tool argv over tracked repo workflows
            [actionlint, *(str(path) for path in paths)],
            capture_output=True,
            text=True,
            check=False,
        )
        assert done.returncode == 0, done.stdout + done.stderr


def test_caller_templates_are_compact_lint_clean_and_pass_conformance(tmp_path: Path) -> None:
    for name in ("ci.yml", "deep.yml", "merge.yml"):
        text = (CALLER_TEMPLATES / name).read_text(encoding="utf-8")
        lines = text.splitlines()
        assert len(lines) <= 20, (name, len(lines))
        assert f"reusable-{name}@<ratchet-sha>" in text
        assert 'ratchet_ref: "<ratchet-sha>"' in text
        pinned = text.replace("@<ratchet-sha>", f"@{SHA_A} # v1").replace(
            '"<ratchet-sha>"', f'"{SHA_A}"'
        )
        assert pins.check_workflow(f".github/workflows/{name}", pinned) == []
    merge_template = (CALLER_TEMPLATES / "merge.yml").read_text(encoding="utf-8")
    assert "id-token: write" in merge_template
    assert "# v" in merge_template
    merge_pinned = merge_template.replace("<ratchet-sha>", SHA_A)
    assert pins.check_workflow(".github/workflows/merge.yml", merge_pinned) == []
    root = make_reusable_repo(tmp_path)
    assert red(root) == []
    actionlint = shutil.which("actionlint")
    if actionlint is not None:
        caller_paths = [
            str(root / ".github/workflows" / name) for name in ("ci.yml", "deep.yml", "merge.yml")
        ]
        done = subprocess.run(  # noqa: S603 # -- fixed tool argv over generated caller workflows
            [actionlint, *caller_paths],
            capture_output=True,
            text=True,
            check=False,
        )
        assert done.returncode == 0, done.stdout + done.stderr


def test_reusable_caller_conformance_catches_ref_drift_and_missing_ref(
    tmp_path: Path,
) -> None:
    assert not conformance.is_reusable_caller("weekly.yml", "uses: anything")

    root = make_reusable_repo(tmp_path / "branch")
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(ci.read_text(encoding="utf-8").replace(f"@{SHA_A}", "@main"), encoding="utf-8")
    found = red(root)
    assert any("'@main'" in line for line in found), found
    assert any("not the commit the binding pins" in line for line in found), found

    root = make_reusable_repo(tmp_path / "mismatch")
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(
        ci.read_text(encoding="utf-8").replace(
            f'ratchet_ref: "{SHA_A}"', f'ratchet_ref: "{SHA_B}"'
        ),
        encoding="utf-8",
    )
    found = red(root)
    assert any("does not match the workflow `uses:` ref" in line for line in found), found
    assert any(f"at '{SHA_B}'" in line for line in found), found

    root = make_reusable_repo(tmp_path / "missing-ref")
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(
        ci.read_text(encoding="utf-8").replace(f'    with:\n      ratchet_ref: "{SHA_A}"\n', ""),
        encoding="utf-8",
    )
    assert any("omits `with.ratchet_ref`" in line for line in red(root))


def test_reusable_caller_conformance_catches_permissions_concurrency_and_target(
    tmp_path: Path,
) -> None:
    root = make_reusable_repo(tmp_path / "no-perms")
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(
        ci.read_text(encoding="utf-8").replace(
            "permissions:\n  contents: read\n  actions: read\n  pull-requests: read\n", ""
        ),
        encoding="utf-8",
    )
    assert any("no top-level `permissions:` block" in line for line in red(root))

    root = make_reusable_repo(tmp_path / "write-all")
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(
        ci.read_text(encoding="utf-8").replace(
            "permissions:\n  contents: read\n  actions: read\n  pull-requests: read\n",
            "permissions: write-all\n",
        ),
        encoding="utf-8",
    )
    assert any("not `write-all`" in line for line in red(root))

    root = make_reusable_repo(tmp_path / "no-concurrency")
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(
        ci.read_text(encoding="utf-8").replace(
            "concurrency:\n  group: ci-${{ github.ref }}\n"
            "  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n",
            "",
        ),
        encoding="utf-8",
    )
    assert any("'concurrency:' absent" in line for line in red(root))

    root = make_reusable_repo(tmp_path / "deep-cancel")
    deep = root / ".github/workflows/deep.yml"
    deep.write_text(
        deep.read_text(encoding="utf-8").replace(
            "cancel-in-progress: false", "cancel-in-progress: true"
        ),
        encoding="utf-8",
    )
    assert any("cancel-in-progress: false" in line for line in red(root))

    root = make_reusable_repo(tmp_path / "wrong-target")
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(
        ci.read_text(encoding="utf-8").replace("reusable-ci.yml", "reusable-deep.yml"),
        encoding="utf-8",
    )
    assert red(root) != []

    root = make_reusable_repo(tmp_path / "merge-perms")
    merge = root / ".github/workflows/merge.yml"
    merge.write_text(
        merge.read_text(encoding="utf-8").replace("  issues: write\n", ""),
        encoding="utf-8",
    )
    assert any("'issues: write' absent" in line for line in red(root))


def test_reusable_ci_interacts_cleanly_with_later_tier_suites_and_job_lists(tmp_path: Path) -> None:
    root = make_reusable_repo(tmp_path)
    ci_text = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    binding = (root / "docs/process/binding.md").read_text(encoding="utf-8")
    found_own = list(
        conformance.job_list_findings(
            ci_jobs.Own("`tier1_jobs` is not one plain string"),
            ci_jobs.Facts(),
            justfile="",
            workflow=ci_text,
        )
    )
    assert len(found_own) == 1
    assert "shape job refuses it" in found_own[0].problem

    e2e_suite = conformance.suites.Suite(
        name="e2e",
        gate="e2e",
        globs=("tests/e2e/**",),
        run="just e2e",
        reason="",
    )
    assert list(conformance.later_tier_setup(root, binding, [e2e_suite])) == []


def test_plugin_pin_reads_and_rewrites_reusable_uses_and_ratchet_ref() -> None:
    caller = (
        "jobs:\n"
        "  ci:\n"
        f"    uses: Simon-GitHub-Code/ratchet/.github/workflows/reusable-ci.yml@{SHA_A} # v0.28.0\n"
        "    with:\n"
        f'      ratchet_ref: "{SHA_A}"\n'
    )
    assert plugin_pin.refs(caller) == {SHA_A}
    updated = plugin_pin.with_refs(SHA_B)(caller)
    assert f"reusable-ci.yml@{SHA_B} # v0.28.0" in updated
    assert f'ratchet_ref: "{SHA_B}"' in updated
    assert plugin_pin.refs(updated) == {SHA_B}


def test_upgrade_bumps_reusable_callers_atomically_in_one_pass(tmp_path: Path) -> None:
    root = make_reusable_repo(tmp_path, commit=SHA_A)
    ci = root / ".github/workflows/ci.yml"
    ci.write_text(
        ci.read_text(encoding="utf-8").replace(f"@{SHA_A}", "@main"),
        encoding="utf-8",
    )
    shutil.copytree(repos.skeleton(), root / ".git", symlinks=True)
    repos.git(root, "add", "-A")
    repos.git(root, "commit", "-m", "chore: adopted with reusable callers")

    result = upgrade.plan(root, PLUGIN_ROOT)
    assert isinstance(result, upgrade.Plan), result
    assert [
        name for name, _ in result.workflow_diffs if name != ".github/workflows/weekly.yml"
    ] == []
    assert not any("--previous-deep" in title for title, _ in result.opt_ins)

    upgrade.apply(root, result.changes)
    target = plugin_pin.commit_of(PLUGIN_ROOT)
    assert target is not None
    for name in ("ci.yml", "deep.yml", "merge.yml"):
        text = (root / ".github/workflows" / name).read_text(encoding="utf-8")
        assert f"reusable-{name}@{target}" in text
        assert f'ratchet_ref: "{target}"' in text
        assert plugin_pin.refs(text) == {target}
    assert red(root) == []


def test_conformance_accepts_ratchet_toml_in_comments_and_ratchet_check_in_justfile(
    tmp_path: Path,
) -> None:
    root = make_reusable_repo(tmp_path)
    (root / "ratchet.toml").write_text(
        '[project]\nname = "demo"\nschema_version = 1\n', encoding="utf-8"
    )
    shutil.copytree(repos.skeleton(), root / ".git", symlinks=True)
    repos.git(root, "add", "-A")
    repos.git(root, "commit", "-m", "chore: add ratchet.toml")
    assert list(conformance.check_comments_section(root)) == []

    binding = (root / "docs/process/binding.md").read_text(encoding="utf-8")
    cli_justfile = (
        "plugin-pin:\n    @true\n\n"
        "tier0: plugin-pin\n    ratchet check --tier 0\n\n"
        "tier1: plugin-pin\n    ratchet check --tier 1\n"
    )
    assert list(conformance.unrun_gates(binding, cli_justfile)) == []
    assert conformance.recipe_runs_ratchet_cli(cli_justfile, "tier0")
    assert not conformance.recipe_runs_ratchet_cli("tier0:\n    echo ok\n", "tier0")
