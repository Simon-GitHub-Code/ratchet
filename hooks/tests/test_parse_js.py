import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/parse-js.mjs"
WORKFLOW = ROOT / "workflows/pipeline.js"
ADAPTERS = [ROOT / "adapters/pi/ratchet-guard.ts", ROOT / "adapters/opencode/ratchet-guard.ts"]


def parse(kind: str, *files: Path) -> subprocess.CompletedProcess[str]:
    node = shutil.which("node")
    assert node, "node runs the syntax checks"
    return subprocess.run(  # noqa: S603 # -- a fixed argv, no shell
        [node, "--no-warnings", str(SCRIPT), kind, *map(str, files)],
        capture_output=True,
        text=True,
        check=False,
    )


def broken(tmp_path: Path, name: str, text: str) -> Path:
    path = tmp_path / name
    path.write_text(text, encoding="utf-8")
    return path


def test_the_shipped_workflow_and_adapters_parse() -> None:
    assert parse("workflow", WORKFLOW).returncode == 0
    assert parse("adapter", *ADAPTERS).returncode == 0


def test_a_workflow_may_return_and_await_at_the_top_level_and_export_its_meta(
    tmp_path: Path,
) -> None:
    source = (
        "export const meta = { name: 'x' }\n"
        "if (!args) {\n  return { verdict: 'blocked' }\n}\n"
        "await agent()\n"
    )
    assert parse("workflow", broken(tmp_path, "ok.js", source)).returncode == 0


@pytest.mark.parametrize(
    "source",
    [
        "const x = = 1\n",
        "export const meta = {\nreturn 1\n",
        "import fs from 'node:fs'\n",
        "function f( {\n",
        "const a = 1\nconst a = 2\n",
    ],
)
def test_a_workflow_with_a_syntax_error_is_red(tmp_path: Path, source: str) -> None:
    done = parse("workflow", broken(tmp_path, "bad.js", source))
    assert done.returncode == 1
    assert "bad.js:" in done.stderr


@pytest.mark.parametrize(
    "source",
    [
        "const x: number = = 1\n",
        "const x: Record<string, string> = {{\n",
        "type T = <{\n",
        "export const a = 1\nexport const a = 2\n",
    ],
)
def test_an_adapter_with_a_syntax_error_is_red(tmp_path: Path, source: str) -> None:
    done = parse("adapter", broken(tmp_path, "bad.ts", source))
    assert done.returncode == 1
    assert "bad.ts:" in done.stderr


def test_one_bad_file_among_good_ones_fails_the_run_and_names_only_it(tmp_path: Path) -> None:
    bad = broken(tmp_path, "bad.ts", "const x: = 1\n")
    done = parse("adapter", ADAPTERS[0], bad, ADAPTERS[1])
    assert done.returncode == 1
    assert [line.split(":")[0] for line in done.stderr.splitlines() if "bad.ts" in line] == [
        str(bad)
    ]
    assert str(ADAPTERS[0]) not in done.stderr


@pytest.mark.parametrize(
    "arguments", [(), ("workflow",), ("typescript", "x.ts"), ("constructor", "x")]
)
def test_a_wrong_command_line_is_a_usage_error(arguments: tuple[str, ...]) -> None:
    node = shutil.which("node")
    assert node
    done = subprocess.run(  # noqa: S603 # -- a fixed argv, no shell
        [node, str(SCRIPT), *arguments], capture_output=True, text=True, check=False
    )
    assert done.returncode == 2
    assert "usage:" in done.stderr


def test_opencode_and_pi_adapters_forward_edit_and_write_content(tmp_path: Path) -> None:
    node = shutil.which("node")
    assert node
    from tests.repos import commit, repository, write  # noqa: PLC0415 # -- test-only helper
    from tests.support import LABELS_RECORD  # noqa: PLC0415 # -- test-only fixture

    glossary = "# Glossary\n\n## Core\n\n**Client**:\nA buyer.\n_Avoid_: customer\n"
    manifest = (ROOT / "skills/adopt/templates/guards/manifest.toml").read_text(encoding="utf-8")
    repo = repository(
        tmp_path / "repo",
        {
            "guards/manifest.toml": manifest,
            "GLOSSARY.md": glossary,
            ".scratch/f/issues/01-a.md": "# 01\n\nStatus: needs-triage\n",
        },
    )
    write(repo, "docs/agents/triage-labels.md", LABELS_RECORD)
    commit(repo, "docs: triage labels")

    opencode_copy = tmp_path / "opencode-guard.ts"
    opencode_copy.write_text(
        (ROOT / "adapters/opencode/ratchet-guard.ts")
        .read_text(encoding="utf-8")
        .replace("__RATCHET_PLUGIN_ROOT__", str(ROOT)),
        encoding="utf-8",
    )
    pi_path = ROOT / "adapters/pi/ratchet-guard.ts"

    driver = f"""
import {{ pathToFileURL }} from "node:url";
const {{ RatchetGuard }} = await import(pathToFileURL({str(opencode_copy)!r}).href);
const {{ default: registerPi }} = await import(pathToFileURL({str(pi_path)!r}).href);

const repo = {str(repo)!r};
const oc = await RatchetGuard({{ directory: repo }});
await oc["tool.execute.before"](
  {{ tool: "edit" }},
  {{
    args: {{
      filePath: "GLOSSARY.md",
      oldString: "_Avoid_: customer",
      newString: "_Avoid_: customer, user",
    }},
  }},
);
let ocTicketBlocked = false;
try {{
  await oc["tool.execute.before"](
    {{ tool: "write" }},
    {{ args: {{ filePath: ".scratch/f/issues/01-a.md", content: "Status: agent:ready\\n" }} }},
  );
}} catch (err) {{
  ocTicketBlocked = String(err).includes("agent:ready");
}}

const handlers = {{}};
registerPi({{ on: (name, fn) => {{ handlers[name] = fn; }} }});
const piAllow = await handlers.tool_call(
  {{
    toolName: "edit",
    input: {{
      path: "GLOSSARY.md",
      oldText: "_Avoid_: customer",
      newText: "_Avoid_: customer, user",
    }},
  }},
  {{ cwd: repo, hasUI: false }},
);
const piAsk = await handlers.tool_call(
  {{
    toolName: "edit",
    input: {{
      path: ".scratch/f/issues/01-a.md",
      oldText: "needs-triage",
      newText: "agent:ready",
    }},
  }},
  {{ cwd: repo, hasUI: false }},
);
console.log(JSON.stringify({{ ocTicketBlocked, piAllow: piAllow ?? null, piAsk }}));
"""
    done = subprocess.run(  # noqa: S603 # -- a fixed argv, no shell
        [node, "--no-warnings", "--input-type=module", "-e", driver],
        capture_output=True,
        text=True,
        check=True,
    )
    assert done.stdout.strip() == (
        '{"ocTicketBlocked":true,"piAllow":null,'
        '"piAsk":{"block":true,"reason":"[ratchet:agent-ready-label] This marks a ticket ready '
        "for agents to build without you, which is yours to decide (01-a.md gets the status "
        "`agent:ready`). Next: Allow it? "
        'No one can approve this in a session without a UI."}}'
    )
