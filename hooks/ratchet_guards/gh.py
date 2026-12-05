import re
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path

from ratchet_guards.context import Context, Guard
from ratchet_guards.options import Spec, scan
from ratchet_guards.refs import MAIN_BRANCHES
from ratchet_guards.verdict import UNADOPTED, Verdict

_REPO_FLAGS = frozenset({"-R", "--repo", "--hostname"})
_LABEL_WRITES = frozenset({"create", "edit", "delete", "clone"})
_FORCE = frozenset({"-f", "--force"})
_LABEL_CREATE = Spec("Rcd", _REPO_FLAGS | {"--color", "--description"})
LABELS_RECORD = Path("docs/agents/triage-labels.md")
BINDING_RECORD = Path("docs/process/binding.md")
_TRACKER_COLUMN = "label in our tracker"
_ROLE_COLUMN = "label in mattpocock/skills"
READY_ROLE = "ready-for-agent"
_LABEL_FLAGS = frozenset({"--add-label", "--label", "-l"})
_TITLE_FLAGS = frozenset({"--title", "-t"})
_PR_TYPES = (
    "build",
    "chore",
    "ci",
    "docs",
    "feat",
    "fix",
    "perf",
    "refactor",
    "revert",
    "style",
    "test",
)
_PR_SUBJECT = re.compile(rf"^(?:{'|'.join(_PR_TYPES)})(?:\([a-z0-9][a-z0-9/._-]*\))?!?: \S.*$")
_PR_MAX_SUBJECT = 72
_SHELL_EXPANSION = re.compile(r"\$[\w({]")
_LABEL_APPLIERS = frozenset(
    {("issue", "edit"), ("issue", "create"), ("pr", "edit"), ("pr", "create")}
)
_RULE_CELLS = frozenset("-: ")
_COMMANDS = {
    ("pr", "merge"): "merge-pr",
    ("repo", "edit"): "repo-settings",
    ("repo", "delete"): "repo-settings",
    ("repo", "rename"): "repo-settings",
    ("repo", "archive"): "repo-settings",
    ("repo", "unarchive"): "repo-settings",
    ("secret", "set"): "repo-settings",
    ("secret", "delete"): "repo-settings",
    ("secret", "remove"): "repo-settings",
    ("variable", "set"): "repo-settings",
    ("variable", "delete"): "repo-settings",
    ("workflow", "disable"): "repo-settings",
    ("run", "delete"): "workflow-runs",
    ("run", "cancel"): "workflow-runs",
}
_API = Spec(
    "XfFHqtp",
    frozenset(
        {"--method", "--field", "--raw-field", "--header", "--input", "--jq", "--template"}
        | {"--preview", "--hostname", "--cache"}
    ),
)
_API_VALUES = _API.long_values | {f"-{letter}" for letter in _API.short_values}
_BODY_FLAGS = frozenset({"-f", "-F", "--field", "--raw-field", "--input"})
_PROTECTION = re.compile(r"branches/[^/\s]+/protection|rulesets?\b|branchprotectionrule")
_MERGE_ENDPOINT = re.compile(r"pulls/\d+/merge/?$")
_MERGE_MUTATION = re.compile(r"mergepullrequest|enablepullrequestautomerge|mergebranch")
_LABELS = re.compile(r"(^|/)labels(/|$)")
_REPOSITORY = re.compile(r"^/?repos/[^/]+/[^/]+/?$")
_SETTINGS = re.compile(r"actions/(secrets|variables|permissions)|actions/workflows/.+/disable")
_RUN_CANCEL = re.compile(r"actions/runs/.*cancel/?$")
_DEFAULT_NAMES = "|".join(sorted(MAIN_BRANCHES))
_REFS_ENDPOINT = re.compile(r"/git/refs(/|$)")
_DEFAULT_REF = re.compile(rf"\b(heads|tags)/({_DEFAULT_NAMES})(?![\w./-])")
_RELEASES_ENDPOINT = re.compile(r"/releases(/\d+)?/?$")
_DEFAULT_TAG = re.compile(rf"\btag_name=({_DEFAULT_NAMES})(?![\w./-])")
_REF_MUTATION = re.compile(r"\b(createref|updaterefs?|deleteref|createcommitonbranch)\b")
_BRANCH_MERGE = re.compile(r"/merges/?$")
_CONTENTS_ENDPOINT = re.compile(r"/contents/")
_OTHER_BRANCH = re.compile(rf"\bbranch=(?!({_DEFAULT_NAMES})(\s|$))\S")
_BODY_FILE = "--input"
_TYPED_FIELDS = ("-F", "--field")
_FROM_FILE = re.compile(r"^[^=]+=@")
_GRAPHQL = re.compile(r"(^|/)graphql/?$")
_INLINE_QUERY = "`gh api graphql -f query='…'`"
_RELEASE_CREATE = ("release", "create")
_READ_GROUPS = frozenset({"pr", "issue", "run", "repo", "release", "workflow"})
_READS = frozenset({"view", "list", "status", "diff", "checks"})


def _operands(words: Sequence[str]) -> list[str]:
    operands: list[str] = []
    remaining = iter(words)
    for word in remaining:
        if word in _REPO_FLAGS:
            next(remaining, None)
        elif not word.startswith("-"):
            operands.append(word)
    return operands


def _method(values: dict[str, str], flags: frozenset[str]) -> str:
    method = values.get("-X") or values.get("--method")
    if method:
        return method.upper()
    return "POST" if flags & _BODY_FLAGS else "GET"


@dataclass(frozen=True, slots=True)
class _Call:
    endpoint: str
    method: str
    text: str
    unread_body: bool = False

    @property
    def writes(self) -> bool:
        return self.method != "GET"


def _writes_default_ref(call: _Call) -> bool:
    if _REF_MUTATION.search(call.text):
        return True
    if not call.writes:
        return False
    if _REFS_ENDPOINT.search(call.endpoint):
        return _BODY_FILE in call.text or bool(_DEFAULT_REF.search(call.text))
    return bool(_RELEASES_ENDPOINT.search(call.endpoint) and _DEFAULT_TAG.search(call.text))


def _commits_to_default(call: _Call) -> bool:
    writes = call.writes and bool(_CONTENTS_ENDPOINT.search(call.endpoint))
    return writes and not _OTHER_BRANCH.search(call.text)


_API_RULES: list[tuple[str, Callable[[_Call], bool]]] = [
    ("branch-protection", lambda c: bool(_PROTECTION.search(c.endpoint + " " + c.text))),
    (
        "merge-pr",
        lambda c: bool(
            (c.writes and (_MERGE_ENDPOINT.search(c.endpoint) or _BRANCH_MERGE.search(c.endpoint)))
            or _MERGE_MUTATION.search(c.text)
        ),
    ),
    ("default-ref", _writes_default_ref),
    ("push-main", _commits_to_default),
    (
        "workflow-runs",
        lambda c: (
            "actions/runs" in c.endpoint
            and (c.method == "DELETE" or bool(_RUN_CANCEL.search(c.endpoint)))
        ),
    ),
    ("labels", lambda c: c.writes and bool(_LABELS.search(c.endpoint))),
    (
        "repo-settings",
        lambda c: c.writes and bool(_REPOSITORY.search(c.endpoint) or _SETTINGS.search(c.endpoint)),
    ),
    ("unread-query", lambda c: c.unread_body and bool(_GRAPHQL.search(c.endpoint))),
]


def _api_rule(call: _Call) -> str | None:
    return next((rule for rule, fires in _API_RULES if fires(call)), None)


def _verdicts(rule: str | None, detail: str, *, context: Context, guard: Guard) -> list[Verdict]:
    if rule is None:
        return []
    if rule in UNADOPTED:
        return [guard.merging(rule, detail, context.cwd)]
    return [Verdict(rule, detail)]


def _api(args: Sequence[str], context: Context, guard: Guard) -> list[Verdict]:
    options = scan(args, _API)
    if not options.operands:
        return []
    endpoint = options.operands[0].lower()
    method = _method(options.values, options.flags)
    text = " ".join(args).lower()
    unread = _BODY_FILE in options.flags or _field_from_a_file(args)
    rule = _api_rule(_Call(endpoint, method, text, unread))
    detail = f"gh api {method} {endpoint}"
    if rule == "unread-query":
        detail += f", on the command line {_INLINE_QUERY}"
    return _verdicts(rule, detail, context=context, guard=guard)


def _field_from_a_file(args: Sequence[str]) -> bool:
    words = iter(args)
    for word in words:
        name, equals, joined = word.partition("=")
        if word in _TYPED_FIELDS:
            value = next(words, "")
        elif name == _TYPED_FIELDS[1] and equals:
            value = joined
        elif word.startswith(_TYPED_FIELDS[0]):
            value = word.removeprefix(_TYPED_FIELDS[0])
        else:
            if word in _API_VALUES:
                next(words, None)
            continue
        if _FROM_FILE.match(value):
            return True
    return False


def _cells(line: str) -> list[str]:
    return [cell.strip().strip("`").strip() for cell in line.strip().strip("|").split("|")]


def listed_labels(record: str) -> frozenset[str]:
    column: int | None = None
    labels: set[str] = set()
    for line in record.splitlines():
        if not line.lstrip().startswith("|"):
            continue
        cells = _cells(line)
        if column is None:
            headers = [cell.lower() for cell in cells]
            column = headers.index(_TRACKER_COLUMN) if _TRACKER_COLUMN in headers else None
        elif column < len(cells) and not set(cells[column]) <= _RULE_CELLS:
            labels.add(cells[column])
    return frozenset(labels)


def label_for_role(record: str, role: str) -> str | None:
    columns: dict[str, int] = {}
    for line in record.splitlines():
        if not line.lstrip().startswith("|"):
            continue
        cells = _cells(line)
        if not columns:
            columns = {cell.lower(): index for index, cell in enumerate(cells)}
            continue
        role_at, tracker_at = columns.get(_ROLE_COLUMN), columns.get(_TRACKER_COLUMN)
        if role_at is None or tracker_at is None or max(role_at, tracker_at) >= len(cells):
            continue
        if cells[role_at] == role and cells[tracker_at]:
            return cells[tracker_at]
    return None


def _record(context: Context, guard: Guard, path: Path = LABELS_RECORD) -> str | None:
    filesystem = guard.locator.filesystem
    root = filesystem.checkout(filesystem.canonical(context.cwd))
    return None if root is None else filesystem.read_text(root / path)


def _binds_commits(context: Context, guard: Guard) -> bool:
    binding = _record(context, guard, BINDING_RECORD)
    return binding is not None and "| commits |" in binding


def _recorded(name: str, context: Context, guard: Guard) -> bool:
    record = _record(context, guard)
    return record is not None and name in listed_labels(record)


def ready_label(context: Context, guard: Guard) -> str:
    record = _record(context, guard)
    label = None if record is None else label_for_role(record, READY_ROLE)
    return label or READY_ROLE


def applied_labels(words: Sequence[str]) -> list[str]:
    labels: list[str] = []
    remaining = iter(words)
    for word in remaining:
        flag, equals, inline = word.partition("=")
        if flag in _LABEL_FLAGS:
            value = inline if equals else next(remaining, "")
            labels.extend(part.strip() for part in value.split(",") if part.strip())
    return labels


def _applies_ready_label(words: Sequence[str], context: Context, guard: Guard) -> str | None:
    label = ready_label(context, guard)
    return label if label in applied_labels(words) else None


def pr_title_of(words: Sequence[str]) -> str | None:
    remaining = iter(words)
    for word in remaining:
        flag, equals, inline = word.partition("=")
        if flag in _TITLE_FLAGS:
            return inline if equals else next(remaining, None)
    return None


def _bad_pr_title(words: Sequence[str]) -> str | None:
    title = pr_title_of(words)
    if title is None or _SHELL_EXPANSION.search(title):
        return None
    stripped = title.strip()
    if len(stripped) > _PR_MAX_SUBJECT:
        return f"{len(stripped)} chars (max {_PR_MAX_SUBJECT}): '{stripped[:30]}...'"
    if not _PR_SUBJECT.match(stripped):
        return f"'{stripped}' is not `type(scope): summary`"
    if stripped.endswith("."):
        return f"'{stripped}' ends with a full stop"
    return None


def _label_create(words: Sequence[str], context: Context, guard: Guard) -> bool:
    options = scan(words[1:], _LABEL_CREATE)
    names = options.operands[2:]
    if len(names) != 1 or options.flags & (_REPO_FLAGS | _FORCE):
        return False
    return _recorded(names[0], context, guard)


def keeps_remote(words: Sequence[str]) -> bool:
    group, action, *_ = [*_operands(words[1:]), "", ""]
    return group in _READ_GROUPS and action in _READS


def check(words: Sequence[str], context: Context, guard: Guard) -> list[Verdict]:
    operands = _operands(words[1:])
    if not operands:
        return []
    group = operands[0]
    if group == "api":
        return _api(words[words.index("api") + 1 :], context, guard)
    action = operands[1] if len(operands) > 1 else ""
    if group == "label":
        rule = "labels" if action in _LABEL_WRITES else None
        if action == "create" and _label_create(words, context, guard):
            rule = None
    elif (group, action) in _LABEL_APPLIERS:
        verdicts: list[Verdict] = []
        label = _applies_ready_label(words, context, guard)
        if label is not None:
            verdicts.append(Verdict("agent-ready-label", f"gh {group} {action} {label}"))
        if group == "pr" and _binds_commits(context, guard):
            bad_title = _bad_pr_title(words)
            if bad_title is not None:
                verdicts.append(Verdict("pr-title", f"gh {group} {action} --title ({bad_title})"))
        return verdicts
    elif (group, action) == _RELEASE_CREATE and operands[2:3] and operands[2] in MAIN_BRANCHES:
        rule = "default-ref"
    else:
        rule = _COMMANDS.get((group, action))
    return _verdicts(rule, f"gh {group} {action}", context=context, guard=guard)
