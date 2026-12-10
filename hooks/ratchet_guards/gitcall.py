from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

_GLOBAL_VALUES = frozenset({"-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"})
_SHORT_VALUES = ("-C", "-c")
_CONFIG_VALUES = frozenset({"-c", "--config-env"})
_REPOSITORIES = frozenset({"--git-dir", "--work-tree", "--namespace"})


@dataclass(frozen=True, slots=True)
class Invocation:
    cwd: Path
    configs: tuple[str, ...]
    subcommand: str
    args: tuple[str, ...]
    redirected: bool = False


def _option_value(option: str, rest: list[str]) -> tuple[str, str] | None:
    if option.startswith("--"):
        name, equals, value = option.partition("=")
        if equals:
            return name, value
    elif option[:2] in _SHORT_VALUES and len(option) > len("-C"):
        return option[:2], option[len("-C") :]
    if option in _GLOBAL_VALUES and rest:
        return option, rest.pop(0)
    return None


def invocation(words: Sequence[str], cwd: Path) -> Invocation:
    configs: list[str] = []
    rest = list(words[1:])
    redirected = False
    while rest and rest[0].startswith("-"):
        option = rest.pop(0)
        redirected = redirected or option.partition("=")[0] in _REPOSITORIES
        parsed = _option_value(option, rest)
        if parsed is not None:
            name, value = parsed
            if name == "-C":
                cwd = cwd / value
            elif name in _CONFIG_VALUES:
                configs.append(value)
    subcommand = rest.pop(0) if rest else ""
    return Invocation(cwd, tuple(configs), subcommand, tuple(rest), redirected)
