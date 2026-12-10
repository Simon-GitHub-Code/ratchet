from __future__ import annotations

import os
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import TYPE_CHECKING

import migrate_toml
import upgrade

if TYPE_CHECKING:
    import pytest

PIN_SHA = "0123456789abcdef0123456789abcdef01234567"
MORPHEUS_BINDING = f"""\
# Binding

## Runner

- Ratchet plugin: 0.28.1 at {PIN_SHA} tree {PIN_SHA}

## Forge

- Default branch: `main`
- Merge: owner-only

## Architecture

| Part | Path | May depend on |
| --- | --- | --- |
| domain | `src/domain/**` | nothing |
| api | `src/api/**`, `web/**` | domain |

## Gates

- Application types: `service`, `web-ui`, `cli`
- Life events: deployed

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| lint | linter | 0 | config | `just lint` |
| tests | runner | 1 | thresholds | `just test` |
| deep | fuzzer | 2 | config | `just fuzz` |
| weekly drill | drill | weekly | config | `just restore-drill` |
| skipped | none: not a library | 1 | | `just doctests` |
| deferred | later: code:outbound-call | 1 | | `just faults` |

## What each gate reads

- lint: `config/lint.toml`
- test: tests/config.toml

## Formal verification

- Model: `formal/state.spec`
- Mirrors: `src/domain/**`

### Suites

| Suite | Gate | Files | Run files |
| --- | --- | --- | --- |
| unit | `just test` | `tests/unit/**` | `just test-unit` |
| none: no e2e | `just e2e` | | |

## Speed

- Shards: 4
"""

MORPHEUS_JUSTFILE = """\
# recipes
tier1_sharded := "test"

lint:
    @echo lint-ok

test:
    echo test-ok

fuzz:
    echo {{VAR}}
"""

MORPHEUS_THRESHOLDS = """\
[ceilings.seconds]
tier0 = 30
tier1 = 120
tier2 = 600
lint = 15
test = 90

[ceilings.change]
decision_points = 120
architecture_parts = 5

[ceilings.extra]
clones = 0

[coverage]
core = 100.0
web = 88.5
"""

MORPHEUS_MANIFEST = """\
[[group]]
name = "harness"
reason = "Protects harness"
edit = "deny"
paths = [".claude/**"]

[[group]]
name = "records"
reason = "Append only"
edit = "append"
paths = ["docs/adr/**", "GLOSSARY.md"]

[[group]]
name = "ratchets"
reason = "Thresholds"
paths = ["quality/**"]

[[door]]
name = "one-way"
reason = "Migrations"
paths = ["migrations/**"]

[[door]]
name = "ratchets"
reason = "Door collision"
paths = ["schema/**"]
"""

MORPHEUS_BITES = """\
[[bite]]
gate = "lint"
name = "planted-lint"
expect = "lint-fail"
write = { path = "src/bad.txt", content = "bad" }
"""


def write_morpheus_fixture(root: Path) -> None:
    (root / "docs" / "process").mkdir(parents=True, exist_ok=True)
    (root / "quality").mkdir(parents=True, exist_ok=True)
    (root / "guards").mkdir(parents=True, exist_ok=True)
    (root / "docs" / "process" / "binding.md").write_text(MORPHEUS_BINDING, encoding="utf-8")
    (root / "justfile").write_text(MORPHEUS_JUSTFILE, encoding="utf-8")
    (root / "quality" / "thresholds.toml").write_text(MORPHEUS_THRESHOLDS, encoding="utf-8")
    (root / "guards" / "manifest.toml").write_text(MORPHEUS_MANIFEST, encoding="utf-8")
    (root / "quality" / "bites.toml").write_text(MORPHEUS_BITES, encoding="utf-8")


def _assert_morpheus_preserved(parsed: dict[str, object]) -> None:
    project = parsed["project"]
    assert isinstance(project, dict)
    assert project["schema_version"] == 1
    assert project["ratchet_version"] == "0.28.1"
    assert project["application_types"] == ["service", "web-ui", "cli"]
    assert project["lifecycle"] == "deployed"
    assert project["merge"] == "owner"
    assert project["default_branch"] == "main"

    arch = parsed["architecture"]
    assert isinstance(arch, dict)
    assert arch["layers"] == ["domain", "api"]
    parts = arch["part"]
    assert isinstance(parts, list)
    assert len(parts) == 2
    assert parts[1]["depends_on"] == ["domain"]

    gates = parsed["gate"]
    assert isinstance(gates, list)
    assert [g["name"] for g in gates] == ["lint", "test", "fuzz", "restore-drill"]
    assert gates[0]["command"] == "echo lint-ok"
    assert gates[0]["timeout_seconds"] == 15
    assert gates[0]["paths"] == ["config/lint.toml"]
    assert gates[1]["shards"] == 4
    assert gates[2]["command"] == "just fuzz"
    assert gates[3]["tier"] == "off-ci"

    ceilings = parsed["ceilings"]
    assert isinstance(ceilings, dict)
    assert ceilings["tier0_seconds"] == 30.0
    assert ceilings["tier1_seconds"] == 120.0
    assert ceilings["tier2_seconds"] == 600.0
    assert ceilings["decision_points"] == 120
    assert ceilings["architecture_parts"] == 5
    assert ceilings["per_gate"] == {"lint": 15.0, "test": 90.0}
    assert ceilings["thresholds"] == {
        "ceilings.extra.clones": 0.0,
        "coverage.core": 100.0,
        "coverage.web": 88.5,
    }

    guards = parsed["guard"]
    assert isinstance(guards, list)
    assert [(g["name"], g["mode"]) for g in guards] == [
        ("harness", "deny"),
        ("records", "additive"),
        ("ratchets", "immutable"),
        ("one-way", "immutable"),
        ("door-ratchets", "immutable"),
    ]
    assert parsed["suite"][0]["name"] == "unit"  # type: ignore[index] # -- validated TOML list
    assert parsed["formal"][0]["spec"] == "formal/state.spec"  # type: ignore[index] # -- validated TOML list


def test_python_migration_and_upgrade_to_toml_preserve_morpheus_fixture(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    repo = tmp_path / "morpheus"
    write_morpheus_fixture(repo)
    monkeypatch.setattr(migrate_toml.ratchet_bin, "resolve_binary", lambda **_kw: None)

    assert migrate_toml.main(["migrate_toml.py", "--root", str(repo), "--no-binary"]) == 0
    dry_out = capsys.readouterr().out
    assert not (repo / "ratchet.toml").exists()
    _assert_morpheus_preserved(tomllib.loads(dry_out))

    assert upgrade.main(["upgrade.py", "--root", str(repo), "--to-toml", "--apply"]) == 0
    apply_out = capsys.readouterr().out
    assert "migrated" in apply_out
    assert "bites=1" in apply_out
    assert (repo / "ratchet.toml").is_file()
    assert (repo / "docs" / "process" / "binding.md").is_file()
    assert (repo / "quality" / "bites.toml").is_file()
    _assert_morpheus_preserved(tomllib.loads((repo / "ratchet.toml").read_text(encoding="utf-8")))

    custom_out = tmp_path / "alt.toml"
    assert (
        migrate_toml.main(
            ["migrate_toml.py", "--from", str(repo), "--apply", "--output", str(custom_out)]
        )
        == 0
    )
    capsys.readouterr()
    assert custom_out.is_file()


def test_native_binary_migration_check_audit_and_docs_parity(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    env_bin = os.environ.get("RATCHET_BIN", "").strip()
    binary = Path(env_bin) if env_bin else None
    if binary is None or not binary.is_file():
        fake = tmp_path / "fake-ratchet"
        fake.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "sys.stdout.write('native-ok\\n')\n"
            "sys.stderr.write('native-note\\n')\n",
            encoding="utf-8",
        )
        fake.chmod(0o755)
        monkeypatch.setattr(migrate_toml.ratchet_bin, "resolve_binary", lambda **_kw: fake)
        assert migrate_toml.run_cli(tmp_path, apply=True, output=tmp_path / "x.toml") == 0
        captured = capsys.readouterr()
        assert captured.out == "native-ok\n"
        assert captured.err == "native-note\n"

        silent = tmp_path / "silent-ratchet"
        silent.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
        silent.chmod(0o755)
        monkeypatch.setattr(migrate_toml.ratchet_bin, "resolve_binary", lambda **_kw: silent)
        assert migrate_toml.run_cli(tmp_path, apply=False) == 0
        return

    repo = tmp_path / "morpheus-native"
    write_morpheus_fixture(repo)
    native = migrate_toml.migrate_with_binary(repo, apply=True, binary=binary)
    assert native is not None
    code, out, err = native
    assert code == 0, err
    assert "migrated" in out
    native_parsed = tomllib.loads((repo / "ratchet.toml").read_text(encoding="utf-8"))
    _assert_morpheus_preserved(native_parsed)

    py_res = migrate_toml.migrate_directory(repo, apply=False)
    assert tomllib.loads(py_res.toml_text) == native_parsed

    check = subprocess.run(  # noqa: S603 # -- compiled binary under test
        [str(binary), "check"],
        cwd=repo,
        capture_output=True,
        text=True,
        check=False,
    )
    assert check.returncode == 0, check.stderr
    assert "ratchet check: ok" in check.stdout

    audit = subprocess.run(  # noqa: S603 # -- compiled binary under test
        [str(binary), "audit"],
        cwd=repo,
        capture_output=True,
        text=True,
        check=False,
    )
    assert audit.returncode == 0, audit.stderr
    assert "ratchet audit: ok" in audit.stdout

    docs = subprocess.run(  # noqa: S603 # -- compiled binary under test
        [str(binary), "docs"],
        cwd=repo,
        capture_output=True,
        text=True,
        check=False,
    )
    assert docs.returncode == 0, docs.stderr
    assert "# Binding" in docs.stdout
    assert "Read-only view generated from `ratchet.toml`" in docs.stdout


def test_migration_edge_cases_and_error_handling(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(migrate_toml.ratchet_bin, "resolve_binary", lambda **_kw: None)
    assert migrate_toml.run_cli(tmp_path, apply=False) == 1
    assert "missing legacy binding file" in capsys.readouterr().err

    minimal = tmp_path / "minimal"
    (minimal / "docs" / "process").mkdir(parents=True)
    (minimal / "docs" / "process" / "binding.md").write_text(
        "# Binding\n"
        "- Ratchet plugin: <X.Y.Z>\n"
        "- Default branch: none\n"
        "- Application types: <placeholder>\n"
        "- Life events: none\n"
        "- Merge: agent\n"
        "## Architecture\n"
        "| Part | Path | May depend on |\n"
        "| --- | --- | --- |\n"
        "| short |\n"
        "| <placeholder> | `a` | nothing |\n"
        "## Gates\n"
        "| Question | Tool | Tier | Threshold source | Entry point |\n"
        "| --- | --- | --- | --- | --- |\n"
        "| short |\n"
        "| blank-entry | t | 0 | | |\n"
        "| ok | t | 0 | | `just ok` |\n"
        "| dup | t | 0 | | `just ok` |\n"
        "## What each gate reads\n"
        "- no-colon\n"
        "- empty:\n"
        "- ok: `a`\n"
        "### Suites\n"
        "| Suite | Gate | Files | Run files |\n"
        "| --- | --- | --- | --- |\n"
        "| short |\n"
        "| s1 | | `tests/**` | |\n"
        "## Formal verification\n"
        "- Model: <placeholder>\n"
        "## Speed\n"
        "- Shards: auto\n"
        "## Tail\n",
        encoding="utf-8",
    )
    res = migrate_toml.migrate_directory(minimal, apply=False)
    assert res.gates_count == 1
    assert res.guards_count == 0
    assert res.thresholds_count == 0
    assert res.bites_count == 0
    assert "[architecture]" not in res.toml_text
    assert "[ceilings]" not in res.toml_text

    edge = tmp_path / "edge"
    (edge / "docs" / "process").mkdir(parents=True)
    (edge / "quality").mkdir(parents=True)
    (edge / "guards").mkdir(parents=True)
    (edge / "docs" / "process" / "binding.md").write_text(
        "# Binding\n"
        "## Gates\n"
        "| Question | Tool | Tier | Threshold source | Entry point |\n"
        "| not-sep | x | x | x | x |\n"
        "| --- | --- | --- | --- | --- |\n"
        "| ok | t | 0 | | `just ok` |\n"
        "after table\n",
        encoding="utf-8",
    )
    (edge / "justfile").write_text(
        "    orphan_indent\n"
        "empty_recipe:\n"
        "    @\n"
        "[attr]:\n"
        "    echo skip\n"
        "plain_text\n"
        "ok:\n"
        "    echo ok\n",
        encoding="utf-8",
    )
    (edge / "quality" / "thresholds.toml").write_text(
        "ceilings = 1\nflag = true\ntext = 'x'\n[nested]\nv = 1.0\n",
        encoding="utf-8",
    )
    (edge / "guards" / "manifest.toml").write_text(
        'group = [1, { name = "" }, { name = "g", paths = ["a"] }, { name = "g", paths = ["b"] }]\n'
        'door = [1, { name = "" }]\n',
        encoding="utf-8",
    )
    (edge / "quality" / "bites.toml").write_text("bite = 1\n", encoding="utf-8")
    edge_res = migrate_toml.migrate_directory(edge, apply=False)
    assert edge_res.gates_count == 1
    assert edge_res.guards_count == 1
    assert edge_res.bites_count == 0

    (edge / "quality" / "thresholds.toml").write_text(
        "[ceilings]\nseconds = 1\nchange = 1\n[ceilings.extra]\nnum = 2\n",
        encoding="utf-8",
    )
    assert migrate_toml.migrate_directory(edge, apply=False).thresholds_count == 1

    (edge / "quality" / "thresholds.toml").write_text(
        '[ceilings.seconds]\nok = "str"\nneg = -1\n[ceilings.change]\ndecision_points = true\n',
        encoding="utf-8",
    )
    assert migrate_toml.migrate_directory(edge, apply=False).thresholds_count == 1

    assert migrate_toml._format_key("a.b") == '"a.b"'  # noqa: SLF001 # -- helper branch coverage
    assert migrate_toml._format_float(1e20) == "1e+20"  # noqa: SLF001 # -- scientific notation branch
    nums: dict[str, float] = {}
    migrate_toml._flatten_numbers("", {"a": 1}, nums)  # noqa: SLF001 # -- empty prefix branch
    assert nums == {"a": 1.0}
    assert migrate_toml._render_toml(  # noqa: SLF001 # -- gate without tool / ceil without seconds
        migrate_toml.MigrationData(
            migrate_toml.ProjectData(
                name="p",
                ratchet_version="0.1",
                schema_version=1,
                application_types=(),
                lifecycle="draft",
                merge="agent",
                default_branch="main",
            ),
            [],
            [],
            [
                migrate_toml.GateData(
                    name="g",
                    question="q",
                    tier="0",
                    command="true",
                    timeout_seconds=None,
                    shards=None,
                    paths=(),
                    tool="",
                )
            ],
            migrate_toml.CeilingsData(decision_points=10),
            [migrate_toml.GuardData(name="g1", reason="", mode="deny", paths=())],
            [],
            [],
        )
    )


def test_migrate_toml_cli_entrypoint_via_subprocess(tmp_path: Path) -> None:
    repo = tmp_path / "sub"
    write_morpheus_fixture(repo)
    script = Path(__file__).resolve().parents[2] / "scripts" / "migrate_toml.py"
    done = subprocess.run(  # noqa: S603 # -- local script entrypoint
        [sys.executable, str(script), "--root", str(repo), "--no-binary"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr
    assert "[project]" in done.stdout
