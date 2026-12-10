from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import PurePosixPath

from ratchet_guards.options import NO_VALUES, Options, Spec, scan

_COPY = Spec("tSmog", frozenset({"--target-directory"}))
_MOVE = Spec("tS", frozenset({"--target-directory"}))
_REMOVE = Spec("s")
_RECURSIVE_SHORTEST = len("--rec")
_IN_PLACE = Spec("efl", frozenset({"--expression", "--file"}))
_CURL = Spec(
    "oHdFuAebmTXwDEKCr",
    frozenset({"--output", "--output-dir", "--header", "--data", "--data-raw", "--data-binary"})
    | frozenset({"--form", "--user", "--user-agent", "--referer", "--cookie", "--max-time"})
    | frozenset({"--request", "--write-out", "--dump-header", "--config", "--url", "--proxy"}),
)
_CURL_REMOTE_NAME = frozenset({"-O", "--remote-name", "--remote-name-all"})
_WGET = Spec(
    "OPoaUteT",
    frozenset({"--output-document", "--directory-prefix", "--output-file", "--append-output"})
    | frozenset({"--header", "--user-agent", "--post-data", "--post-file", "--timeout", "--tries"}),
)
_AWK = Spec(
    "FfveiEl",
    frozenset(
        {"--field-separator", "--file", "--assign", "--source", "--include", "--exec", "--load"}
    ),
)
_AWK_PROGRAM = frozenset({"-f", "--file", "-e", "--source", "-E", "--exec"})
_TAR = Spec(
    "fCT",
    frozenset({"--file", "--directory", "--files-from", "--exclude", "--strip-components"}),
)
_TAR_EXTRACT = frozenset({"-x", "--extract", "--get"})
_TAR_CREATE = frozenset({"-c", "--create", "-r", "--append", "-u", "--update"})
_TAR_STDOUT = frozenset({"-O", "--to-stdout"})
_UNZIP = Spec("d")
_UNZIP_READ_ONLY = frozenset({"-l", "-Z", "-t", "-p", "-c", "-v"})
_PATCH = Spec(
    "pdiroFVBzY",
    frozenset({"--strip", "--directory", "--input", "--reject-file", "--output", "--fuzz"})
    | frozenset({"--version-control", "--prefix", "--suffix", "--read-only"}),
)
_PATCH_OUTPUTS = ("-o", "--output", "-r", "--reject-file")


@dataclass(frozen=True, slots=True)
class Touched:
    written: tuple[str, ...] = ()
    removed: tuple[str, ...] = ()


def _flag_values(args: Sequence[str], short: str, long: str) -> list[str]:
    found: list[str] = []
    items = iter(args)
    letter = short[1]
    for arg in items:
        if arg == "--":
            break
        if arg in {short, long}:
            found.append(next(items, ""))
        elif arg.startswith(f"{long}="):
            found.append(arg.partition("=")[2])
        elif arg.startswith("-") and not arg.startswith("--") and letter in arg[1:]:
            after = arg.partition(letter)[2]
            found.append(after or next(items, ""))
    return found


def _url_name(url: str) -> str:
    bare = url.split("?", 1)[0].split("#", 1)[0].rstrip("/")
    return PurePosixPath(bare).name


def _in_directory(directory: str | None, path: str) -> str:
    if not directory or PurePosixPath(path).is_absolute():
        return path
    return str(PurePosixPath(directory, path))


def _tee(args: Sequence[str]) -> Touched:
    return Touched(written=scan(args, NO_VALUES).operands)


def _copy_targets(options: Options) -> tuple[list[str], list[str]]:
    operands = list(options.operands)
    directory = options.values.get("-t") or options.values.get("--target-directory")
    if directory is not None:
        return [directory], operands
    if len(operands) < 2:  # noqa: PLR2004 # -- a copy needs a source and a destination
        return operands, []
    return operands[-1:], operands[:-1]


def _joined(destination: str, sources: Sequence[str]) -> tuple[str, ...]:
    names = (PurePosixPath(source).name for source in sources)
    return (destination, *(str(PurePosixPath(destination) / name) for name in names if name))


def _copy(args: Sequence[str]) -> Touched:
    destinations, sources = _copy_targets(scan(args, _COPY))
    written = tuple(path for target in destinations for path in _joined(target, sources))
    return Touched(written=written)


def _move(args: Sequence[str]) -> Touched:
    destinations, sources = _copy_targets(scan(args, _MOVE))
    written = tuple(path for target in destinations for path in _joined(target, sources))
    return Touched(written=written, removed=tuple(sources))


def _remove(args: Sequence[str]) -> Touched:
    return Touched(removed=scan(args, _REMOVE).operands)


def _in_place(args: Sequence[str]) -> Touched:
    options = scan(args, _IN_PLACE)
    in_place = "-i" in options.flags or "--in-place" in options.flags
    return Touched(written=options.operands if in_place else ())


def _modes(args: Sequence[str]) -> Touched:
    options = scan(args, NO_VALUES)
    recursive = "-R" in options.flags or any(
        len(flag) >= _RECURSIVE_SHORTEST and "--recursive".startswith(flag)
        for flag in options.flags
    )
    if recursive:
        return Touched(removed=options.operands)
    return Touched(written=options.operands)


def _dd(args: Sequence[str]) -> Touched:
    return Touched(written=tuple(arg.removeprefix("of=") for arg in args if arg.startswith("of=")))


def _curl(args: Sequence[str]) -> Touched:
    options = scan(args, _CURL)
    directory = options.values.get("--output-dir")
    outputs = [v for v in _flag_values(args, "-o", "--output") if v and v != "-"]
    if options.flags & _CURL_REMOTE_NAME:
        outputs += [name for url in options.operands if (name := _url_name(url))]
    return Touched(written=tuple(_in_directory(directory, path) for path in outputs))


def _wget(args: Sequence[str]) -> Touched:
    options = scan(args, _WGET)
    if "--spider" in options.flags:
        return Touched()
    explicit = _flag_values(args, "-O", "--output-document")
    if explicit:
        return Touched(written=tuple(v for v in explicit if v and v != "-"))
    directory = options.values.get("-P") or options.values.get("--directory-prefix")
    names = [name for url in options.operands if (name := _url_name(url))]
    return Touched(written=_joined(directory, names) if directory else tuple(names))


def _awk(args: Sequence[str]) -> Touched:
    includes = _flag_values(args, "-i", "--include")
    if not any(PurePosixPath(value).stem == "inplace" for value in includes):
        return Touched()
    options = scan(args, _AWK)
    files = options.operands if options.flags & _AWK_PROGRAM else options.operands[1:]
    return Touched(written=files)


def _tar(args: Sequence[str]) -> Touched:
    normalised = [f"-{args[0]}", *args[1:]] if args and not args[0].startswith("-") else list(args)
    options = scan(normalised, _TAR)
    if options.flags & _TAR_EXTRACT:
        if options.flags & _TAR_STDOUT:
            return Touched()
        directory = options.values.get("-C") or options.values.get("--directory")
        if options.operands:
            return Touched(removed=tuple(_in_directory(directory, p) for p in options.operands))
        return Touched(removed=(directory or ".",))
    if options.flags & _TAR_CREATE:
        archive = options.values.get("-f") or options.values.get("--file")
        return Touched(written=(archive,) if archive and archive != "-" else ())
    return Touched()


def _unzip(args: Sequence[str]) -> Touched:
    options = scan(args, _UNZIP)
    if options.flags & _UNZIP_READ_ONLY:
        return Touched()
    directory = options.values.get("-d")
    before_exclude = list(args[: args.index("-x")]) if "-x" in args else list(args)
    members = scan(before_exclude, _UNZIP).operands[1:]
    if members:
        return Touched(removed=tuple(_in_directory(directory, item) for item in members))
    return Touched(removed=(directory or ".",))


def _patch(args: Sequence[str]) -> Touched:
    options = scan(args, _PATCH)
    if "--dry-run" in options.flags:
        return Touched()
    directory = options.values.get("-d") or options.values.get("--directory")
    written = [v for key in _PATCH_OUTPUTS if (v := options.values.get(key)) and v != "-"]
    if options.operands:
        written.append(_in_directory(directory, options.operands[0]))
        return Touched(written=tuple(written))
    return Touched(written=tuple(written), removed=(directory or ".",))


WRITERS: dict[str, Callable[[Sequence[str]], Touched]] = {
    "tee": _tee,
    "sponge": _tee,
    "cp": _copy,
    "install": _copy,
    "ln": _copy,
    "rsync": _copy,
    "mv": _move,
    "rm": _remove,
    "rmdir": _remove,
    "unlink": _remove,
    "shred": _remove,
    "truncate": _remove,
    "sed": _in_place,
    "perl": _in_place,
    "ruby": _in_place,
    "dd": _dd,
    "chmod": _modes,
    "chown": _modes,
    "chgrp": _modes,
    "curl": _curl,
    "wget": _wget,
    "awk": _awk,
    "gawk": _awk,
    "tar": _tar,
    "unzip": _unzip,
    "patch": _patch,
}


def touched(head: str, args: Sequence[str]) -> Touched:
    writer = WRITERS.get(head)
    return Touched() if writer is None else writer(args)
