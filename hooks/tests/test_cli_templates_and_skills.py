import json
import re
import subprocess
import tomllib
from pathlib import Path

from tests import repos

ROOT = Path(__file__).resolve().parents[2]
LEGACY_PY_RE = re.compile(
    r"(?:python3\b[^\n]*\bscripts/[a-zA-Z0-9_]+\.py"
    r"|scripts/[a-zA-Z0-9_]+\.py"
    r"|hooks/(?:guard|ci_watch|session)\.py"
    r"|hooks/ratchet_guards)"
)
CLI_CMD_RE = re.compile(r"(?:^|[\s`'\"(])ratchet\s+([a-z][a-z0-9-]*)\b")
IGNORED_CLI_WORDS = frozenset(
    {
        "adopted",
        "and",
        "as",
        "binary",
        "builds",
        "can",
        "cli",
        "commands",
        "config",
        "core",
        "daemon",
        "default",
        "dir",
        "does",
        "enforces",
        "floor",
        "for",
        "from",
        "gate",
        "gates",
        "guard",
        "guards",
        "hook",
        "hooks",
        "in",
        "is",
        "keeps",
        "method",
        "mode",
        "never",
        "on",
        "only",
        "or",
        "plugin",
        "reads",
        "ref",
        "release",
        "repo",
        "repositories",
        "runs",
        "safety",
        "ships",
        "skills",
        "that",
        "the",
        "to",
        "toml",
        "uses",
        "version",
        "versions",
        "when",
        "with",
        "without",
        "workflow",
        "workflows",
    }
)


def _run_cli(
    ratchet_bin: Path, args: list[str], *, cwd: Path | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(  # noqa: S603 # -- compiled ratchet CLI invocation
        [str(ratchet_bin), *args],
        cwd=str(cwd or ROOT),
        capture_output=True,
        text=True,
        check=False,
    )


def _known_subcommands(ratchet_bin: Path) -> set[str]:
    res = _run_cli(ratchet_bin, ["--help"])
    assert res.returncode == 0, res.stderr
    commands: set[str] = set()
    in_commands = False
    for line in res.stdout.splitlines():
        if line.strip() == "Commands:":
            in_commands = True
            continue
        if in_commands:
            if not line.startswith("  "):
                break
            token = line.strip().split()[0]
            commands.add(token)
    return commands


def test_version_sync_and_self_check_and_self_bites(ratchet_bin: Path) -> None:
    plugin = json.loads((ROOT / ".claude-plugin/plugin.json").read_text(encoding="utf-8"))
    market = json.loads((ROOT / ".claude-plugin/marketplace.json").read_text(encoding="utf-8"))
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    pyproject = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))

    version = plugin["version"]
    assert market["plugins"][0]["source"]["ref"] == f"v{version}"
    assert cargo["workspace"]["package"]["version"] == version
    assert pyproject["project"]["version"] == version

    cli_ver = _run_cli(ratchet_bin, ["version", "--json"])
    assert cli_ver.returncode == 0, cli_ver.stderr
    info = json.loads(cli_ver.stdout)
    assert info["version"] == version
    assert info["protocol"] == 2

    self_check = _run_cli(ratchet_bin, ["self-check"])
    assert self_check.returncode == 0, self_check.stdout + self_check.stderr

    bite = _run_cli(ratchet_bin, ["bite", "--self"])
    assert bite.returncode == 0, bite.stdout + bite.stderr


def test_adopt_and_conformance_and_lowered_bite(ratchet_bin: Path, tmp_path: Path) -> None:
    repo = repos.repository(
        tmp_path / "app",
        {
            "AGENTS.md": "Load `ratchet:method` before any work.\n",
            "quality/thresholds.toml": "[coverage]\nlines = 80\n",
            "src/lib.rs": "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        },
    )
    adopted = _run_cli(ratchet_bin, ["adopt", "--repo", str(repo), "--apply"])
    assert adopted.returncode == 0, adopted.stdout + adopted.stderr

    conf = _run_cli(ratchet_bin, ["conformance", "--root", str(repo)])
    assert conf.returncode == 0, conf.stdout + conf.stderr

    clean_low = _run_cli(
        ratchet_bin, ["gate", "ratchet-lowered", "--root", str(repo), "--base", "HEAD"]
    )
    assert clean_low.returncode == 0, clean_low.stdout + clean_low.stderr

    (repo / "quality/thresholds.toml").write_text("[coverage]\nlines = 70\n", encoding="utf-8")
    bitten = _run_cli(
        ratchet_bin, ["gate", "ratchet-lowered", "--root", str(repo), "--base", "HEAD"]
    )
    assert bitten.returncode != 0


def test_every_ratchet_command_in_skills_and_workflows_answers_help(ratchet_bin: Path) -> None:
    known = _known_subcommands(ratchet_bin)
    assert "check" in known
    assert "conformance" in known

    referenced: set[str] = set()
    targets = [
        *(ROOT / "skills").rglob("*.md"),
        *(ROOT / ".github/workflows").glob("*.yml"),
    ]
    for path in targets:
        text = path.read_text(encoding="utf-8")
        for line in text.splitlines():
            stripped = line.strip()
            if not (
                "ratchet " in stripped
                and (
                    stripped.startswith(("ratchet ", "`ratchet ", "- `ratchet ", "run:", "$ "))
                    or "`ratchet " in stripped
                    or '"$RATCHET_BIN" ' in stripped
                )
            ):
                continue
            for match in CLI_CMD_RE.finditer(line):
                cmd = match.group(1)
                if cmd not in IGNORED_CLI_WORDS and cmd in known:
                    referenced.add(cmd)

    assert referenced, "expected at least one ratchet CLI command reference"
    for cmd in sorted(referenced):
        argv = ["help"] if cmd == "help" else [cmd, "--help"]
        res = _run_cli(ratchet_bin, argv)
        assert res.returncode == 0, (cmd, res.stdout, res.stderr)


def test_zero_legacy_python_runtime_files_or_invocations_remain() -> None:
    assert list((ROOT / "scripts").glob("*.py")) == []
    assert list((ROOT / "hooks").glob("*.py")) == []
    assert not (ROOT / "hooks/ratchet_guards").exists()
    assert not (ROOT / "hooks/tests/ratchet_shim.py").exists()

    scan_paths: list[Path] = [
        ROOT / "hooks/hooks.json",
        ROOT / "hooks/ratchet-hook.sh",
        ROOT / "workflows/pipeline.js",
        ROOT / "workflows/pipeline.py",
        *(ROOT / "adapters").rglob("*.ts"),
        *(ROOT / "skills").rglob("*.md"),
        *(ROOT / ".github/workflows").glob("*.yml"),
    ]
    hits: list[str] = []
    for path in scan_paths:
        text = path.read_text(encoding="utf-8")
        for lineno, line in enumerate(text.splitlines(), 1):
            if LEGACY_PY_RE.search(line):
                rel = path.relative_to(ROOT).as_posix()
                hits.append(f"{rel}:{lineno}: {line.strip()}")
    assert hits == [], "\n".join(hits)
