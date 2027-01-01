import ast
import enum
import io
import re
import shutil
import subprocess
import tokenize
import tomllib
from collections import Counter
from collections.abc import Callable, Iterable
from pathlib import Path, PurePosixPath
from typing import NamedTuple

import pytest
from pygments.lexer import Lexer
from pygments.lexers import get_lexer_by_name
from pygments.token import Comment

ROOT = Path(__file__).resolve().parents[2]
JS_LISTER = Path(__file__).with_name("js_comments.mjs")

OUT_OF_SCOPE_PATTERNS = (
    re.compile(r"^evals/[^/]+/(repo|branch|hidden)/"),
    re.compile(r"^evals/_common/justfile$"),
    re.compile(r"^\.github/"),
    re.compile(r"^crates/"),
    re.compile(r"^packs/"),
)
NODE_SUFFIXES = (".js", ".mjs")

DIRECTIVE_PATTERNS = tuple(
    re.compile(pattern)
    for pattern in (
        r"^\s*#!/",
        r"#\s*noqa\b",
        r"#\s*type:\s*ignore\b",
        r"#\s*pragma:\s*no\s+(cover|branch)\b",
        r"#\s*pragma:\s*no\s+mutate\b",
        r"ratchet:waive\b",
        r"uses:\s*[^\s#]+@([0-9a-f]{40}|<ratchet-sha>)\s+#\s*v?[0-9]",
    )
)
SCRIPT_METADATA = re.compile(
    r"(?m)^# /// (?P<type>[a-zA-Z0-9-]+)$\s(?P<content>(^#(| .*)$\s)+)^# ///$"
)
SOURCE_READERS = frozenset({"getdoc", "getsource"})
DOCUMENTED = (ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)


class Kind(enum.Enum):
    COMMENT = "comment"
    DOC = "docstring"


class Record(NamedTuple):
    path: str
    line: int
    kind: Kind
    text: str


class Tally(NamedTuple):
    comments: int
    docstrings: int


class Readers(NamedTuple):
    kept: frozenset[tuple[str, str]]
    unresolved: tuple[str, ...]


Lister = Callable[[str, str], list[Record]]


def docstrings(text: str) -> dict[int, str | None]:
    tree = ast.parse(text)
    found: dict[int, str | None] = {
        node.lineno: None
        for node in ast.walk(tree)
        if isinstance(node, ast.Expr)
        and isinstance(node.value, ast.Constant)
        and isinstance(node.value.value, str)
    }
    if ast.get_docstring(tree, clean=False) is not None:
        found[tree.body[0].lineno] = ""

    def walk(node: ast.AST, prefix: str) -> None:
        for child in ast.iter_child_nodes(node):
            if not isinstance(child, DOCUMENTED):
                walk(child, prefix)
                continue
            name = f"{prefix}{child.name}"
            if ast.get_docstring(child, clean=False) is not None:
                found[child.body[0].lineno] = name
            walk(child, f"{name}." if isinstance(child, ast.ClassDef) else f"{name}.<locals>.")

    walk(tree, "")
    return found


def python_records(path: str, text: str) -> list[Record]:
    tokens = tokenize.generate_tokens(io.StringIO(text).readline)
    found = [
        Record(path, token.start[0], Kind.COMMENT, token.string[1:].strip())
        for token in tokens
        if token.type == tokenize.COMMENT
    ]
    lines = text.split("\n")
    for line in docstrings(text):
        shown = lines[line - 1].strip().lstrip("rRuU").strip("\"'").strip()
        found.append(Record(path, line, Kind.DOC, shown))
    return found


def lexed(lexer: Lexer) -> Lister:
    def records(path: str, text: str) -> list[Record]:
        found = []
        for index, kind, value in lexer.get_tokens_unprocessed(text):
            if kind in Comment:
                first = text.count("\n", 0, index) + 1
                parts = value.rstrip("\n").split("\n")
                found += [
                    Record(path, first + offset, Kind.COMMENT, part.strip("# "))
                    for offset, part in enumerate(parts)
                ]
        return found

    return records


def gitignore_records(path: str, text: str) -> list[Record]:
    return [
        Record(path, number, Kind.COMMENT, line[1:].strip())
        for number, line in enumerate(text.split("\n"), 1)
        if line.startswith("#")
    ]


BASH = lexed(get_lexer_by_name("bash"))
BY_NAME: dict[str, Lister] = {
    "justfile": BASH,
    ".gitignore": gitignore_records,
    "gitignore": gitignore_records,
}
BY_SUFFIX: dict[str, Lister] = {
    ".py": python_records,
    ".sh": BASH,
    ".yml": lexed(get_lexer_by_name("yaml")),
    ".yaml": lexed(get_lexer_by_name("yaml")),
    ".toml": lexed(get_lexer_by_name("toml")),
    ".ts": lexed(get_lexer_by_name("typescript")),
}


def lister(path: str) -> Lister | None:
    pure = PurePosixPath(path)
    return BY_NAME.get(pure.name) or BY_SUFFIX.get(pure.suffix)


def in_a_counted_language(path: str) -> bool:
    return path.endswith(NODE_SUFFIXES) or lister(path) is not None


def _excluded(path: str) -> bool:
    return any(pattern.search(path) for pattern in OUT_OF_SCOPE_PATTERNS)


def tracked(root: Path) -> list[str]:
    done = subprocess.run(  # noqa: S603 # -- fixed git command on repo root
        ["git", "-C", str(root), "ls-files", "-z"],  # noqa: S607 # -- git from PATH
        capture_output=True,
        text=True,
        check=True,
    )
    paths = done.stdout.split("\0")
    return sorted(
        path
        for path in paths
        if path and in_a_counted_language(path) and not _excluded(path) and (root / path).is_file()
    )


def node_records(root: Path, paths: list[str]) -> list[Record]:
    if not paths:
        return []
    node = shutil.which("node")
    assert node, "node lists the comments of the JavaScript files"
    listed = subprocess.run(  # noqa: S603 # -- fixed node comment lister argv
        [node, "--expose-internals", "--no-warnings", str(JS_LISTER), str(root), *paths],
        capture_output=True,
        text=True,
        check=True,
    )
    found: list[Record] = []
    allowed_paths = frozenset(paths)
    for row in listed.stdout.splitlines():
        parts = row.split("\t", 3)
        if len(parts) == 4 and parts[0] in allowed_paths:
            found.append(Record(parts[0], int(parts[1]), Kind.COMMENT, parts[3]))
    return found


def metadata_lines(block: str) -> list[int]:
    rows = block.rstrip("\n").split("\n")
    content = [row.removeprefix("#").removeprefix(" ") for row in rows[1:-1]]
    try:
        tomllib.loads("\n".join(content))
    except tomllib.TOMLDecodeError:
        return []
    kept = [n + 1 for n, line in enumerate(content) if not line.lstrip().startswith("#")]
    return [0, *kept, len(rows) - 1]


def script_metadata(root: Path, paths: Iterable[str]) -> set[tuple[str, int]]:
    lines = set()
    for path in paths:
        if path.endswith(".py"):
            text = (root / path).read_text(encoding="utf-8")
            for block in SCRIPT_METADATA.finditer(text):
                first = text.count("\n", 0, block.start()) + 1
                lines |= {(path, first + n) for n in metadata_lines(block.group(0))}
    return lines


def readers(root: Path, paths: Iterable[str]) -> Readers:
    kept: set[tuple[str, str]] = set()
    unresolved = []
    for path in paths:
        if not path.endswith(".py"):
            continue
        for node in ast.walk(ast.parse((root / path).read_text(encoding="utf-8"))):
            where = f"{path}:{getattr(node, 'lineno', 0)}"
            if isinstance(node, ast.Name) and node.id == "__doc__":
                kept.add((path, ""))
            elif (
                isinstance(node, ast.Attribute)
                and (node.attr == "__doc__" or node.attr in SOURCE_READERS)
            ) or (isinstance(node, ast.Name) and node.id in SOURCE_READERS):
                unresolved.append(f"{where}: {ast.unparse(node)}")
    return Readers(frozenset(kept), tuple(unresolved))


def kept_lines(root: Path, kept: frozenset[tuple[str, str]]) -> set[tuple[str, int]]:
    lines = set()
    for path in {path for path, _ in kept}:
        source = root / path
        if source.is_file():
            names = {name for kept_path, name in kept if kept_path == path}
            text = source.read_text(encoding="utf-8")
            lines |= {(path, line) for line, name in docstrings(text).items() if name in names}
    return lines


def _is_directive(source_line: str) -> bool:
    return any(pattern.search(source_line) for pattern in DIRECTIVE_PATTERNS)


def prose(root: Path, paths: list[str]) -> list[Record]:
    records = node_records(root, [path for path in paths if path.endswith(NODE_SUFFIXES)])
    source_cache: dict[str, list[str]] = {}
    for path in paths:
        text = (root / path).read_text(encoding="utf-8")
        source_cache[path] = text.split("\n")
        read = lister(path)
        if read is not None:
            records += read(path, text)
    metadata = script_metadata(root, paths)
    kept = kept_lines(root, readers(root, paths).kept)
    found: list[Record] = []
    for record in records:
        if (record.path, record.line) in metadata:
            continue
        if record.kind is Kind.DOC and (record.path, record.line) in kept:
            continue
        if record.kind is Kind.COMMENT:
            lines = source_cache.get(record.path, [])
            line_text = lines[record.line - 1] if 1 <= record.line <= len(lines) else ""
            if _is_directive(line_text):
                continue
        found.append(record)
    return found


def count(root: Path, paths: list[str]) -> dict[str, Tally]:
    kinds = Counter((record.path, record.kind) for record in prose(root, paths))
    return {
        path: Tally(kinds[path, Kind.COMMENT], kinds[path, Kind.DOC])
        for path in sorted({path for path, _ in kinds})
    }


def test_the_plugin_holds_no_prose_comment_and_no_docstring_its_code_does_not_read() -> None:
    found = prose(ROOT, tracked(ROOT))
    assert not found, "\n".join(f"{r.path}:{r.line}: {r.kind.value}: {r.text}" for r in found)


def test_every_reader_of_a_docstring_names_the_docstrings_it_reads() -> None:
    assert readers(ROOT, tracked(ROOT)).unresolved == ()


def test_the_lister_reads_the_plugin_and_its_skills_but_not_eval_projects_or_workflows() -> None:
    paths = set(tracked(ROOT))
    assert {"justfile", ".gitignore", "workflows/pipeline.js", "scripts/parse-js.mjs"} <= paths
    assert {"hooks/ratchet-hook.sh", "pyproject.toml", "adapters/pi/ratchet-guard.ts"} <= paths
    assert {"evals/first-hour/first_hour/leaks.py", "skills/adopt/templates/justfile"} <= paths
    assert not [path for path in paths if path.endswith((".md", ".json", ".lock"))]
    assert not [path for path in paths if path.startswith(".github/")]
    assert not [path for path in paths if re.match(r"evals/[^/]+/(repo|branch|hidden)/", path)]


PLANTED = [
    pytest.param("hooks/ratchet-hook.sh", "# planted\n", Tally(1, 0), id="hook shell"),
    pytest.param(
        "evals/first-hour/first_hour/gates.py", "x = 1  # planted\n", Tally(1, 0), id="py comment"
    ),
    pytest.param(
        "evals/first-hour/first_hour/gates.py",
        'def planted() -> None:\n    """Planted."""\n',
        Tally(0, 1),
        id="py docstring",
    ),
    pytest.param("scripts/parse-js.mjs", "// planted\n", Tally(1, 0), id="module comment"),
    pytest.param(
        "adapters/pi/ratchet-guard.ts",
        "type T = {\n  // planted\n  a: string\n}\n",
        Tally(1, 0),
        id="comment inside a type",
    ),
    pytest.param("pyproject.toml", "# planted\n", Tally(1, 0), id="settings"),
    pytest.param("justfile", "# planted\n", Tally(1, 0), id="justfile"),
    pytest.param(".gitignore", "# planted\n", Tally(1, 0), id="gitignore"),
]


@pytest.mark.parametrize(("path", "planted", "found"), PLANTED)
def test_a_comment_planted_in_a_copy_of_a_file_is_red(
    tmp_path: Path, *, path: str, planted: str, found: Tally
) -> None:
    copy = tmp_path / path
    copy.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(ROOT / path, copy)
    assert count(tmp_path, [path]) == {}
    with copy.open("a", encoding="utf-8") as file:
        file.write(planted)
    assert count(tmp_path, [path]) == {path: found}


SHA = "fbc6f3992d24b796d5a048ff273f7fcc4a7b6c09"
METADATA = '# /// script\n# requires-python = ">=3.11"\n# dependencies = []\n# ///\n'
ALLOWED = [
    pytest.param("a.py", "#!/usr/bin/env python3\nx = 1\n", id="interpreter line"),
    pytest.param("a.py", "x = 1  # noqa: E501 # -- reason\n", id="lint ignore"),
    pytest.param("a.py", "x = f()  # type: ignore[arg-type]\n", id="type ignore"),
    pytest.param("a.py", "x = 1  # pragma: no cover\n", id="coverage pragma"),
    pytest.param("a.py", f"{METADATA}x = 1\n", id="inline script metadata"),
    pytest.param("a.yml", f"steps:\n  - uses: a/b@{SHA} # v5\n", id="pinned version note"),
]


@pytest.mark.parametrize(("path", "text"), ALLOWED)
def test_a_directive_and_a_reason_on_its_line_are_not_prose(
    tmp_path: Path, path: str, text: str
) -> None:
    (tmp_path / path).write_text(text, encoding="utf-8")
    assert count(tmp_path, [path]) == {}
