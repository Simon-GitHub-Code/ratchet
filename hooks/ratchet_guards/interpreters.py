import ast
import functools
import os
import re
import shlex
from collections.abc import Sequence
from dataclasses import dataclass, field
from pathlib import PurePosixPath

from ratchet_guards.options import Spec, scan
from ratchet_guards.writes import WRITERS

ADVICE = "A read of a guard path goes in a tool call of its own, apart from an unrelated write."
_NEVER = re.compile(r"(?!)")
_ARG = r"""(?:'[^'\n]*'|"[^"\n]*"|[^,()'"]|\((?:[^()]|\([^()]*\))*\))*"""
_PYTHON_MODE = r"""(?:'[rbtU]*[wax+][rbtU]*'|"[rbtU]*[wax+][rbtU]*")"""
_NODE_MODE = r"""['"][rwaxs+]*[wax+][rwaxs+]*['"]"""
_RUBY_MODE = r"""['"][rbt]*[wax+][rbt]*['"]"""
_PERL_SIMPLE = "acilnpsStTuUwWX0-9"
_RUBY_SIMPLE = "acdlnpsSvwWx0-9"
_LITERAL = re.compile(
    r"""'''(?P<a>.*?)'''|\"\"\"(?P<b>.*?)\"\"\"|'(?P<c>(?:\\.|[^'\\\n])*)'"""
    r"""|"(?P<d>(?:\\.|[^"\\\n])*)"|`(?P<e>(?:\\.|[^`\\])*)`""",
    re.DOTALL,
)
_WORD = re.compile(r"""[^\s'"`<>|;&(),=]+""")
_DOT_STR_BEFORE = re.compile(
    r"\.\s*(?:split|rsplit|partition|rpartition|startswith|endswith|"
    r"strip|lstrip|rstrip|count|find|rfind|index|rindex|replace)\s*\(\s*$"
)
_DOT_STR_AFTER = re.compile(r"^\s*\.\s*join\s*\(")
_ARGS_OPTION = re.compile(r"\{\s*args\s*:")
_ARGV = re.compile(
    r"""(['"])(?:[^'"\n]*/)?git\1(?P<rest>(?:\s*,\s*(?:\{\s*args\s*:\s*)?\[?\s*"""
    r"""(?:'[^'\n]*'|"[^"\n]*"|[\w.]+(?:\([^()]*\))?))*)"""
)
_ARGV_ITEM = re.compile(r"""'(?P<a>[^'\n]*)'|"(?P<b>[^"\n]*)"|(?P<c>[\w.]+(?:\([^()]*\))?)""")
_COMMAND_STRING = re.compile(r"(?:^|[\s;&|(/])git\s")
_PLACEHOLDER = re.compile(r"<[\w./-]*>")
UNKNOWN = "$ratchet_unknown"


@dataclass(frozen=True, slots=True)
class Call:
    pattern: re.Pattern[str]
    removes: bool = False


def _specs(*patterns: str, removes: bool = False) -> tuple[tuple[str, bool], ...]:
    return tuple((pattern, removes) for pattern in patterns)


@functools.lru_cache(maxsize=16)
def _compiled(specs: tuple[tuple[str, bool], ...]) -> tuple[Call, ...]:
    return tuple(Call(re.compile(pattern), removes) for pattern, removes in specs)


PYTHON_CALLS = _specs(
    rf"\bopen\s*\(\s*{_ARG},\s*(?:mode\s*=\s*)?{_PYTHON_MODE}",
    rf"\bopen\s*\((?:\s*{_ARG},)*\s*mode\s*=\s*{_PYTHON_MODE}",
    rf"\.open\s*\(\s*(?:mode\s*=\s*)?{_PYTHON_MODE}",
    r"\.(?:write_text|write_bytes|touch|chmod|truncate|symlink_to|hardlink_to)\s*\(",
    r"\bos\.(?:chmod|chown|truncate|symlink|link|write|open)\b",
    r"\bO_(?:WRONLY|RDWR|CREAT|APPEND|TRUNC)\b",
    r"\binplace\s*=\s*(?:True|1)\b",
    r"\bshutil\.",
    r"\bsubprocess\b",
    r"\bos\.(?:system|popen|exec\w*|spawn\w*)\b",
) + _specs(
    r"\.(?:unlink|rename|rmdir)\s*\(",
    rf"\.replace\s*\(\s*{_ARG}\)",
    r"\bos\.(?:remove|unlink|rename|replace|rmdir|removedirs|renames)\b",
    r"\bshutil\.(?:rmtree|move)\b",
    removes=True,
)
NODE_CALLS = _specs(
    r"\b(?:writeFile|appendFile|createWriteStream|copyFile|chmod|truncate)\w*",
    r"\b(?:cp|symlink|link)(?:Sync)?\s*\(",
    rf"\bopen(?:Sync)?\s*\(\s*{_ARG},\s*{_NODE_MODE}",
    r"\bchild_process\b",
    r"\bDeno\.(?:write|copy|chmod|truncate|Command|run)\w*",
    r"\bBun\.(?:write|spawn)\w*",
) + _specs(
    r"\b(?:rm|rmdir|unlink|rename)(?:Sync)?\s*\(",
    r"\bDeno\.(?:remove|rename)\w*",
    removes=True,
)
PERL_CALLS = _specs(
    r"""\bopen\b[^;\n]*['"]\s*(?:\+[<>]|>)""",
    r"\b(?:system|exec|qx|sysopen|chmod|chown|truncate|symlink|link)\b|`",
    r"\b(?:File::Copy|File::Path|File::Slurp|Path::Tiny)\b",
) + _specs(r"\b(?:unlink|rename|rmdir|rmtree)\b", removes=True)
RUBY_CALLS = _specs(
    rf"\b(?:open|File\.open|File\.new|IO\.new)\s*\(?\s*{_ARG},\s*{_RUBY_MODE}",
    r"\b(?:File|IO)\.(?:write|binwrite|chmod|chown|truncate|symlink|link|utime)\b",
    r"\bFile::(?:WRONLY|RDWR|CREAT|APPEND|TRUNC)\b",
    r"\b(?:system|exec|spawn|fork|Open3|FileUtils)\b|`|%x",
) + _specs(
    r"\b(?:File|Dir|FileUtils|Pathname)\.(?:delete|unlink|rename|rmdir|rm\w*|mv|remove\w*)\b",
    r"\.(?:unlink|rename)\b",
    removes=True,
)


_TWO_ARGS = 2
_OS_WRITE_FLAGS = os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_APPEND | os.O_TRUNC
_MODE_CHARS = frozenset("rbtUwax+")
_WRITE_MODES = frozenset("wax+")
_OPEN_MODULES = frozenset({"builtins", "io", "codecs", "gzip", "bz2", "lzma"})
_OS_REMOVES = frozenset({"remove", "unlink", "rename", "replace", "rmdir", "removedirs", "renames"})
_OS_WRITES = frozenset(
    {
        "chmod",
        "chown",
        "truncate",
        "symlink",
        "link",
        "write",
        "pwrite",
        "writev",
        "ftruncate",
        "lchown",
    }
)
_OS_SHELLS = frozenset({"system", "popen"})
_SHUTIL_REMOVES = frozenset({"rmtree", "move"})
_TREE_REMOVES = frozenset({"shutil.rmtree", "os.rmdir", "os.removedirs", "Path.rmdir"})
_METHOD_REMOVES = frozenset({"unlink", "rename", "rmdir"})
_METHOD_WRITES = frozenset(
    {"write_text", "write_bytes", "touch", "chmod", "truncate", "symlink_to", "hardlink_to"}
)
_SUBPROCESS_CALLS = frozenset(
    {"run", "Popen", "call", "check_call", "check_output", "getoutput", "getstatusoutput"}
)
_SUBPROCESS_SHELL_CALLS = frozenset({"getoutput", "getstatusoutput"})
_SUBPROCESS_REMOVES = frozenset({"rm", "rmdir", "unlink", "shred", "truncate", "mv"})
_SHELLS = frozenset({"sh", "bash", "zsh", "dash", "ksh"})
_SED_SPEC = Spec("efl", frozenset({"--expression", "--file"}))
_TEMP_CALLS = frozenset({"TemporaryDirectory", "mkdtemp"})
_TEMP_WRAPPERS = frozenset({"Path", "PosixPath", "str", "join"})
_PATH_MODULES = frozenset(
    {
        "os",
        "shutil",
        "subprocess",
        "pathlib",
        "fileinput",
        "glob",
        "io",
        "fs",
        "FileUtils",
        "File",
        "Dir",
        "Deno",
        "Bun",
    }
)
_PATH_FUNCTIONS = frozenset(
    {
        "open",
        "Path",
        "PurePath",
        "PosixPath",
        "PurePosixPath",
        "WindowsPath",
        "unlink",
        "rmdir",
        "rename",
        "rmtree",
        "move",
        "chmod",
        "chown",
        "truncate",
        "symlink",
        "link",
        "symlink_to",
        "hardlink_to",
        "write_text",
        "write_bytes",
        "touch",
        "rm",
        "rmSync",
        "rmdirSync",
        "unlinkSync",
        "renameSync",
        "cp",
        "cpSync",
        "copyFile",
        "copyFileSync",
        "symlinkSync",
        "linkSync",
        "writeFile",
        "writeFileSync",
        "appendFile",
        "appendFileSync",
        "openSync",
        "chmodSync",
        "rm_rf",
        "rm_r",
        "delete",
    }
)


@dataclass(frozen=True, slots=True)
class PythonAnalysis:
    writes: bool
    removes: bool
    call_name: str | None = None
    git_commands: tuple[str, ...] = ()
    removes_tree: bool = False


@dataclass(frozen=True, slots=True)
class _Scope:
    modules: dict[str, str]
    symbols: dict[str, str]
    temp_vars: set[str]


def _keyword(node: ast.Call, name: str) -> ast.expr | None:
    return next((kw.value for kw in node.keywords if kw.arg == name), None)


def _is_truthy(node: ast.expr) -> bool:
    return not (isinstance(node, ast.Constant) and not node.value)


def _is_write_mode(mode: str) -> bool:
    return bool(mode) and set(mode) <= _MODE_CHARS and bool(set(mode) & _WRITE_MODES)


def _is_path_replace(node: ast.Call) -> bool:
    if len(node.args) == 1 and not node.keywords:
        return True
    return not node.args and len(node.keywords) == 1 and node.keywords[0].arg == "target"


def _eval_os_flags(node: ast.expr) -> int | None:
    if (
        isinstance(node, ast.Constant)
        and isinstance(node.value, int)
        and not isinstance(node.value, bool)
    ):
        return node.value
    if isinstance(node, ast.Name) and node.id.startswith("O_") and hasattr(os, node.id):
        return int(getattr(os, node.id))
    if isinstance(node, ast.Attribute) and node.attr.startswith("O_") and hasattr(os, node.attr):
        return int(getattr(os, node.attr))
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        left = _eval_os_flags(node.left)
        right = _eval_os_flags(node.right)
        if left is not None and right is not None:
            return left | right
    return None


def _imports(tree: ast.AST) -> tuple[dict[str, str], dict[str, str]]:
    modules: dict[str, str] = {}
    symbols: dict[str, str] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                modules[alias.asname or alias.name] = alias.name
        elif isinstance(node, ast.ImportFrom) and node.module:
            for alias in node.names:
                symbols[alias.asname or alias.name] = f"{node.module}.{alias.name}"
    return modules, symbols


def _resolve_call(
    func: ast.expr, modules: dict[str, str], symbols: dict[str, str]
) -> tuple[str | None, str | None]:
    if isinstance(func, ast.Name):
        target = symbols.get(func.id)
        if target is not None:
            mod, _, attr = target.rpartition(".")
            return mod, attr
        return None, func.id
    if isinstance(func, ast.Attribute):
        if isinstance(func.value, ast.Name):
            return modules.get(func.value.id, func.value.id), func.attr
        return None, func.attr
    return None, None


def _is_temp_path(text: str) -> bool:
    parts = PurePosixPath(text).parts
    return ".." not in parts and parts[:2] == ("/", "tmp")


def _is_temp_call(node: ast.Call, temp_vars: set[str]) -> bool:
    leaf = _resolve_call(node.func, {}, {})[1]
    if leaf in _TEMP_CALLS:
        return True
    return leaf in _TEMP_WRAPPERS and bool(node.args) and _is_temp_expr(node.args[0], temp_vars)


def _is_temp_expr(node: ast.expr, temp_vars: set[str]) -> bool:
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return _is_temp_path(node.value)
    if isinstance(node, ast.Name):
        return node.id == "tmp_path" or node.id in temp_vars
    if isinstance(node, ast.Attribute) and node.attr == "name":
        return _is_temp_expr(node.value, temp_vars)
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
        return _is_temp_expr(node.left, temp_vars)
    if isinstance(node, ast.Call):
        return _is_temp_call(node, temp_vars)
    return False


def _temp_vars(tree: ast.AST) -> set[str]:
    found: set[str] = set()

    def visit(node: ast.AST) -> None:
        if isinstance(node, ast.With):
            for item in node.items:
                if isinstance(item.optional_vars, ast.Name) and _is_temp_expr(
                    item.context_expr, found
                ):
                    found.add(item.optional_vars.id)
        elif (
            isinstance(node, ast.Assign)
            and len(node.targets) == 1
            and isinstance(node.targets[0], ast.Name)
            and _is_temp_expr(node.value, found)
        ):
            found.add(node.targets[0].id)
        for child in ast.iter_child_nodes(node):
            visit(child)

    visit(tree)
    return found


def _join_git(elts: Sequence[ast.expr]) -> str:
    words = [
        elt.value if isinstance(elt, ast.Constant) and isinstance(elt.value, str) else UNKNOWN
        for elt in elts
    ]
    return shlex.join(["git", *words]).replace(f"'{UNKNOWN}'", UNKNOWN)


def _sed_writes(elts: Sequence[ast.expr]) -> bool:
    words = [
        elt.value for elt in elts if isinstance(elt, ast.Constant) and isinstance(elt.value, str)
    ]
    if len(words) != len(elts):
        return True
    flags = scan(words, _SED_SPEC).flags
    return "-i" in flags or "--in-place" in flags


def _subprocess_seq_effect(
    elts: Sequence[ast.expr], call_name: str, *, in_temp: bool
) -> PythonAnalysis:
    if elts and not (isinstance(elts[0], ast.Constant) and isinstance(elts[0].value, str)):
        return PythonAnalysis(writes=True, removes=False, call_name=call_name)
    head = (
        PurePosixPath(elts[0].value).name
        if elts and isinstance(elts[0], ast.Constant) and isinstance(elts[0].value, str)
        else ""
    )
    if head == "git":
        cmds = () if in_temp else (_join_git(elts[1:]),)
        return PythonAnalysis(writes=False, removes=False, git_commands=cmds)
    if head == "sed":
        writes = _sed_writes(elts[1:])
        return PythonAnalysis(writes=writes, removes=False, call_name=call_name if writes else None)
    if head in WRITERS:
        return PythonAnalysis(writes=True, removes=head in _SUBPROCESS_REMOVES, call_name=call_name)
    if head in _SHELLS:
        cmds = tuple(
            elt.value
            for elt in elts[1:]
            if not in_temp
            and isinstance(elt, ast.Constant)
            and isinstance(elt.value, str)
            and _COMMAND_STRING.search(elt.value)
        )
        return PythonAnalysis(writes=True, removes=False, call_name=call_name, git_commands=cmds)
    return PythonAnalysis(writes=False, removes=False)


def _subprocess_str_effect(text: str, call_name: str, *, in_temp: bool) -> PythonAnalysis:
    cmds = () if in_temp or not _COMMAND_STRING.search(text) else (text,)
    words = text.split()
    head = PurePosixPath(words[0]).name if words else ""
    writes = ">" in _PLACEHOLDER.sub("", text) or head in WRITERS or head in _SHELLS
    return PythonAnalysis(
        writes=writes,
        removes=head in _SUBPROCESS_REMOVES,
        call_name=call_name if writes else None,
        git_commands=cmds,
    )


def _subprocess_effect(node: ast.Call, attr: str, temp_vars: set[str]) -> PythonAnalysis:
    call_name = f"subprocess.{attr}"
    cwd_node = _keyword(node, "cwd")
    in_temp = cwd_node is not None and _is_temp_expr(cwd_node, temp_vars)
    shell_node = _keyword(node, "shell")
    shell_true = attr in _SUBPROCESS_SHELL_CALLS or (
        shell_node is not None and _is_truthy(shell_node)
    )
    args_node = node.args[0] if node.args else _keyword(node, "args")
    if shell_true:
        if isinstance(args_node, ast.Constant) and isinstance(args_node.value, str):
            text = args_node.value
            cmds = () if in_temp or not _COMMAND_STRING.search(text) else (text,)
            removes = any(word in _SUBPROCESS_REMOVES for word in _WORD.findall(text))
            return PythonAnalysis(
                writes=True, removes=removes, call_name=call_name, git_commands=cmds
            )
        return PythonAnalysis(writes=True, removes=False, call_name=call_name)
    if isinstance(args_node, (ast.List, ast.Tuple)):
        return _subprocess_seq_effect(args_node.elts, call_name, in_temp=in_temp)
    if isinstance(args_node, ast.Constant) and isinstance(args_node.value, str):
        return _subprocess_str_effect(args_node.value, call_name, in_temp=in_temp)
    return PythonAnalysis(writes=True, removes=False, call_name=call_name)


def _os_open_writes(node: ast.Call) -> bool:
    flags_node = node.args[1] if len(node.args) >= _TWO_ARGS else _keyword(node, "flags")
    if flags_node is None:
        return True
    flags = _eval_os_flags(flags_node)
    return flags is None or bool(flags & _OS_WRITE_FLAGS)


def _os_effect(node: ast.Call, attr: str) -> PythonAnalysis:
    call_name = f"os.{attr}"
    if attr == "open":
        writes = _os_open_writes(node)
        return PythonAnalysis(writes=writes, removes=False, call_name=call_name if writes else None)
    if attr in _OS_REMOVES:
        return PythonAnalysis(writes=True, removes=True, call_name=call_name)
    if attr in _OS_WRITES:
        return PythonAnalysis(writes=True, removes=False, call_name=call_name)
    if attr in _OS_SHELLS:
        first = node.args[0] if node.args else None
        cmds = (
            (first.value,)
            if isinstance(first, ast.Constant)
            and isinstance(first.value, str)
            and _COMMAND_STRING.search(first.value)
            else ()
        )
        return PythonAnalysis(writes=True, removes=False, call_name=call_name, git_commands=cmds)
    if attr.startswith(("exec", "spawn")):
        seq = node.args[1] if len(node.args) >= _TWO_ARGS else None
        cmds = (
            (_join_git(seq.elts[1:]),)
            if isinstance(seq, (ast.List, ast.Tuple))
            and seq.elts
            and isinstance(seq.elts[0], ast.Constant)
            and isinstance(seq.elts[0].value, str)
            and PurePosixPath(seq.elts[0].value).name == "git"
            else ()
        )
        return PythonAnalysis(writes=True, removes=False, call_name=call_name, git_commands=cmds)
    return PythonAnalysis(writes=False, removes=False)


def _open_effect(node: ast.Call, mod: str | None) -> PythonAnalysis:
    if isinstance(node.func, ast.Name) or mod in _OPEN_MODULES:
        mode_node = node.args[1] if len(node.args) >= _TWO_ARGS else _keyword(node, "mode")
        if mode_node is None:
            return PythonAnalysis(writes=False, removes=False)
        writes = (
            _is_write_mode(mode_node.value)
            if isinstance(mode_node, ast.Constant) and isinstance(mode_node.value, str)
            else True
        )
        call_name = "open" if mod is None else f"{mod}.open"
        return PythonAnalysis(writes=writes, removes=False, call_name=call_name if writes else None)
    mode_kw = _keyword(node, "mode")
    mode_node = mode_kw if mode_kw is not None else (node.args[0] if node.args else None)
    if mode_node is None:
        return PythonAnalysis(writes=False, removes=False)
    if isinstance(mode_node, ast.Constant) and isinstance(mode_node.value, str):
        writes = _is_write_mode(mode_node.value)
    else:
        writes = mode_kw is not None
    return PythonAnalysis(writes=writes, removes=False, call_name="Path.open" if writes else None)


def _method_effect(node: ast.Call, mod: str | None, attr: str | None) -> PythonAnalysis:
    if isinstance(node.func, ast.Attribute):
        if attr in _METHOD_REMOVES:
            return PythonAnalysis(writes=True, removes=True, call_name=f"Path.{attr}")
        if attr == "replace" and _is_path_replace(node):
            return PythonAnalysis(writes=True, removes=True, call_name="Path.replace")
        if attr in _METHOD_WRITES:
            return PythonAnalysis(writes=True, removes=False, call_name=f"Path.{attr}")
    if mod == "fileinput" and attr is not None:
        inplace = _keyword(node, "inplace")
        if inplace is not None and _is_truthy(inplace):
            return PythonAnalysis(writes=True, removes=False, call_name=f"{mod}.{attr}")
    return PythonAnalysis(writes=False, removes=False)


def _call_effect(node: ast.Call, scope: _Scope) -> PythonAnalysis:
    mod, attr = _resolve_call(node.func, scope.modules, scope.symbols)
    if mod == "os" and attr is not None:
        return _os_effect(node, attr)
    if mod == "subprocess" and attr in _SUBPROCESS_CALLS:
        return _subprocess_effect(node, attr, scope.temp_vars)
    if mod == "shutil" and attr is not None:
        return PythonAnalysis(
            writes=True, removes=attr in _SHUTIL_REMOVES, call_name=f"shutil.{attr}"
        )
    if attr == "open":
        return _open_effect(node, mod)
    return _method_effect(node, mod, attr)


def _regex_analysis(
    program: str, specs: tuple[tuple[str, bool], ...], *, in_place: bool = False
) -> PythonAnalysis:
    compiled = _compiled(specs)
    removes = any(call.removes and call.pattern.search(program) for call in compiled)
    writes = in_place or removes or any(call.pattern.search(program) for call in compiled)
    commands = tuple(git_commands(program)) if writes else ()
    return PythonAnalysis(writes=writes, removes=removes, call_name=None, git_commands=commands)


_PYTHON_MAYBE = re.compile(
    r"\b(?:open|write(?:_text|_bytes)?|touch|chmod|chown|truncate|unlink|remove(?:dirs)?|"
    r"rename(?:s)?|replace|rmdir|symlink(?:_to)?|hardlink_to|link|system|popen|exec\w*|spawn\w*|"
    r"shutil|subprocess|fileinput|inplace|O_(?:WRONLY|RDWR|CREAT|APPEND|TRUNC)|git)\b"
)


def analyze_python(program: str) -> PythonAnalysis:
    if not _PYTHON_MAYBE.search(program):
        return PythonAnalysis(writes=False, removes=False, call_name=None, git_commands=())
    try:
        tree = ast.parse(program)
    except SyntaxError:
        return _regex_analysis(program, PYTHON_CALLS)
    modules, symbols = _imports(tree)
    scope = _Scope(modules, symbols, _temp_vars(tree))
    first_write: str | None = None
    first_remove: str | None = None
    tree_removes = False
    other_writes = False
    commands: list[str] = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        effect = _call_effect(node, scope)
        if effect.writes:
            first_write = first_write or effect.call_name
            tree_removes |= effect.call_name in _TREE_REMOVES
            other_writes |= effect.call_name not in _TREE_REMOVES
        if effect.removes and first_remove is None:
            first_remove = effect.call_name
        commands.extend(effect.git_commands)
    removes = first_remove is not None
    writes = removes or first_write is not None
    return PythonAnalysis(
        writes=writes,
        removes=removes,
        call_name=first_remove or first_write,
        git_commands=tuple(commands),
        removes_tree=tree_removes and not other_writes,
    )


@dataclass(frozen=True, slots=True)
class Interpreter:
    name: re.Pattern[str]
    program: re.Pattern[str]
    calls: tuple[tuple[str, bool], ...]
    value_flags: frozenset[str] = frozenset()
    in_place: re.Pattern[str] = _NEVER
    stdin: bool = True
    ast_python: bool = False


INTERPRETERS = (
    Interpreter(
        name=re.compile(r"python(?:\d+(?:\.\d+)*)?"),
        program=re.compile(r"-[BbdEiIOPqRsSuvx]*c(?P<code>.*)", re.DOTALL),
        calls=PYTHON_CALLS,
        value_flags=frozenset({"-W", "-X"}),
        ast_python=True,
    ),
    Interpreter(
        name=re.compile(r"node(?:js)?"),
        program=re.compile(r"(?:-[a-z]*[ep]|--eval|--print)(?:=(?P<code>.*))?", re.DOTALL),
        calls=NODE_CALLS,
        value_flags=frozenset(
            {"-r", "--require", "--import", "--loader", "-C", "--conditions", "--input-type"}
        ),
    ),
    Interpreter(
        name=re.compile(r"bun"),
        program=re.compile(r"(?:-[ep]|--eval|--print)(?:=(?P<code>.*))?", re.DOTALL),
        calls=NODE_CALLS,
        stdin=False,
    ),
    Interpreter(
        name=re.compile(r"deno"),
        program=re.compile(r"(?P<code>)eval"),
        calls=NODE_CALLS,
        value_flags=frozenset({"--ext", "--config", "-c", "--import-map"}),
        stdin=False,
    ),
    Interpreter(
        name=re.compile(r"perl"),
        program=re.compile(rf"-[{_PERL_SIMPLE}]*[eE](?P<code>.*)", re.DOTALL),
        calls=PERL_CALLS,
        value_flags=frozenset({"-I"}),
        in_place=re.compile(rf"-[{_PERL_SIMPLE}]*i"),
    ),
    Interpreter(
        name=re.compile(r"ruby"),
        program=re.compile(rf"-[{_RUBY_SIMPLE}i]*e(?P<code>.*)", re.DOTALL),
        calls=RUBY_CALLS,
        value_flags=frozenset({"-I", "-r"}),
        in_place=re.compile(rf"-[{_RUBY_SIMPLE}]*i"),
    ),
)


@dataclass(frozen=True, slots=True)
class Invocation:
    name: str
    interpreter: Interpreter
    programs: tuple[str, ...]
    reads_stdin: bool
    in_place: bool

    def analyze(self, program: str) -> PythonAnalysis:
        if self.interpreter.ast_python:
            return analyze_python(program)
        return _regex_analysis(program, self.interpreter.calls, in_place=self.in_place)

    def writes(self, program: str) -> bool:
        return self.analyze(program).writes

    def removes(self, program: str) -> bool:
        return self.analyze(program).removes


@dataclass(slots=True)
class _Walk:
    interpreter: Interpreter
    programs: list[str] = field(default_factory=list)
    operands: list[str] = field(default_factory=list)
    in_place: bool = False
    awaiting: bool = False
    skipping: bool = False

    def take(self, arg: str) -> None:
        introduces = self.interpreter.program.fullmatch(arg)
        if self.skipping:
            self.skipping = False
        elif arg in self.interpreter.value_flags:
            self.skipping = True
        elif introduces:
            code = introduces.group("code")
            self.programs += [code] if code else []
            self.awaiting = self.awaiting or not code
        elif arg.startswith("-") and arg != "-":
            self.in_place = self.in_place or self.interpreter.in_place.match(arg) is not None
        elif self.awaiting:
            self.programs.append(arg)
            self.awaiting = False
        else:
            self.operands.append(arg)

    def reads_stdin(self) -> bool:
        bare = not self.operands or self.operands[0] == "-"
        return self.interpreter.stdin and not self.programs and not self.awaiting and bare


def invocation(head: str, args: Sequence[str]) -> Invocation | None:
    interpreter = next((row for row in INTERPRETERS if row.name.fullmatch(head)), None)
    if interpreter is None:
        return None
    walk = _Walk(interpreter)
    for arg in args:
        walk.take(arg)
    return Invocation(head, interpreter, tuple(walk.programs), walk.reads_stdin(), walk.in_place)


def _dot_is_string_op(program: str, start: int, end: int) -> bool:
    return bool(_DOT_STR_BEFORE.search(program[:start]) or _DOT_STR_AFTER.match(program[end:]))


def _is_command_text(text: str) -> bool:
    if ">" in _PLACEHOLDER.sub("", text):
        return True
    return any(word in WRITERS for word in _WORD.findall(text))


def _literal_words(text: str, *, allow_dot: bool = False) -> list[str]:
    words: list[str] = []
    for match in _WORD.finditer(text):
        word = match.group(0)
        if not word.strip("/"):
            continue
        if word == "." and not allow_dot:
            continue
        words.append(word)
    return words


def _dot_vars(tree: ast.AST) -> set[str]:
    return {
        node.targets[0].id
        for node in ast.walk(tree)
        if isinstance(node, ast.Assign)
        and len(node.targets) == 1
        and isinstance(node.targets[0], ast.Name)
        and isinstance(node.value, ast.Constant)
        and node.value.value == "."
    }


def _contains_dot(node: ast.expr, dot_vars: set[str]) -> bool:
    if isinstance(node, ast.Constant):
        return node.value == "."
    if isinstance(node, ast.Name):
        return node.id in dot_vars
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        return any(_contains_dot(elt, dot_vars) for elt in node.elts)
    return False


def _is_path_call(node: ast.Call, modules: dict[str, str], symbols: dict[str, str]) -> bool:
    mod, attr = _resolve_call(node.func, modules, symbols)
    if mod in _PATH_MODULES or attr in _PATH_FUNCTIONS:
        return True
    return attr == "replace" and _is_path_replace(node)


def _has_dot_operand(tree: ast.AST, modules: dict[str, str], symbols: dict[str, str]) -> bool:
    dot_vars = _dot_vars(tree)
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call) or not _is_path_call(node, modules, symbols):
            continue
        values = [*node.args, *(kw.value for kw in node.keywords)]
        if any(_contains_dot(value, dot_vars) for value in values):
            return True
    return False


def _ast_named_paths(tree: ast.AST) -> list[str]:
    modules, symbols = _imports(tree)
    found: list[str] = []

    def visit(node: ast.AST, *, in_fstring: bool = False) -> None:
        if isinstance(node, ast.JoinedStr):
            for child in ast.iter_child_nodes(node):
                visit(child, in_fstring=True)
            return
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            text = node.value
            if text != ".":
                allow_dot = not in_fstring and _is_command_text(text)
                found.append(text)
                found.extend(_literal_words(text, allow_dot=allow_dot))
            return
        for child in ast.iter_child_nodes(node):
            visit(child, in_fstring=in_fstring)

    visit(tree)
    if _has_dot_operand(tree, modules, symbols):
        found.append(".")
    return list(dict.fromkeys(word for word in found if word))


def _regex_named_paths(program: str) -> list[str]:
    found: list[str] = []
    for literal in _LITERAL.finditer(program):
        text = next(group for group in literal.groups() if group is not None)
        if text == "." and _dot_is_string_op(program, literal.start(), literal.end()):
            continue
        found += [text, *_literal_words(text, allow_dot=_is_command_text(text))]
    return list(dict.fromkeys(word for word in found if word))


def named_paths(program: str) -> list[str]:
    try:
        tree = ast.parse(program)
    except SyntaxError:
        return _regex_named_paths(program)
    return _ast_named_paths(tree)


def written_names(program: str) -> list[str]:
    found: list[str] = []
    for literal in _LITERAL.finditer(program):
        text = next(group for group in literal.groups() if group is not None)
        words = [word for word in _WORD.findall(text) if word.strip("/")]
        command = ">" in _PLACEHOLDER.sub("", text) or bool(words and words[0] in WRITERS)
        found += [text, *(words if command else [])]
    return list(dict.fromkeys(word for word in found if word))


def git_commands(program: str) -> list[str]:
    commands = [
        text
        for literal in _LITERAL.finditer(program)
        for text in [next(group for group in literal.groups() if group is not None)]
        if _COMMAND_STRING.search(text)
    ]
    for argv in _ARGV.finditer(program):
        words = [
            next((group for group in (item["a"], item["b"]) if group is not None), UNKNOWN)
            for item in _ARGV_ITEM.finditer(_ARGS_OPTION.sub("", argv["rest"]))
        ]
        if words:
            commands.append(shlex.join(["git", *words]).replace(f"'{UNKNOWN}'", UNKNOWN))
    return commands


def detail(name: str, path: str, group: str, *, call: str | None = None) -> str:
    base = f"an inline {name} program names {path} ({group}) and writes files. {ADVICE}"
    return f"{base} (trigger: {call})" if call else base
