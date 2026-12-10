from __future__ import annotations

import functools
import re
from dataclasses import dataclass
from typing import TYPE_CHECKING, NamedTuple

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

    from gatelib import Want

EMPTY_BODIES = {"none", "n/a", "na", "tbd", "todo", "-", "?"}
MIN_BODY = 20
TABLE_ROW = re.compile(r"^\|\s*([^|]+?)\s*\|\s*([^|]*?)\s*\|")
RULE_CELL = re.compile(r"(:?)-+(:?)")
SECTION_START = "## "
HEADING = re.compile(r"^(#{1,6}) ")
FENCE_OPEN = re.compile(r"^ {0,3}(`{3,}|~{3,})")
MAX_FENCE_INDENT = 3
MIN_WIDTH = 3
MIN_TABLE_LINES = 2
MIN_PAIR_CELLS = 2


def strip_comment(line: str) -> str:
    text = line.rstrip()
    while text.endswith("-->"):
        start = text.rfind("<!--", 0, len(text) - 3)
        if start < 0 or "-->" in text[start + 4 : -3]:
            break
        text = text[:start].rstrip()
    return text


def _fence_mask(lines: Sequence[str]) -> tuple[bool, ...]:
    masked = [False] * len(lines)
    fence: str | None = None
    opened = 0
    for index, line in enumerate(lines):
        if fence is None:
            if match := FENCE_OPEN.match(line):
                fence = match.group(1)
                opened = index
        else:
            stripped = line.lstrip(" ")
            if (
                len(line) - len(stripped) <= MAX_FENCE_INDENT
                and stripped.startswith(fence)
                and not stripped.lstrip(fence[0]).strip()
            ):
                for pos in range(opened, index + 1):
                    masked[pos] = True
                fence = None
    return tuple(masked)


def _heading_level(line: str) -> int:
    match = HEADING.match(line)
    return len(match.group(1)) if match else 0


@functools.lru_cache(maxsize=64)
def _parsed(text: str) -> tuple[tuple[str, ...], dict[str, tuple[int, ...]], tuple[bool, ...]]:
    lines = tuple(text.split("\n"))
    fenced = _fence_mask(lines)
    by_heading: dict[str, list[int]] = {}
    for index, line in enumerate(lines):
        if not fenced[index] and HEADING.match(line):
            by_heading.setdefault(strip_comment(line), []).append(index)
    return lines, {heading: tuple(indices) for heading, indices in by_heading.items()}, fenced


def _headings_at(lines: Sequence[str], heading: str, fenced: Sequence[bool]) -> list[int]:
    return [i for i, line in enumerate(lines) if not fenced[i] and strip_comment(line) == heading]


def has_section(text: str, heading: str) -> bool:
    return heading in _parsed(text)[1]


def section(text: str, heading: str) -> str:
    lines, index, fenced = _parsed(text)
    bodies = [
        "\n".join(lines[at + 1 : _section_end(lines, at, fenced)]) for at in index.get(heading, ())
    ]
    return "".join(f"\n{body}" for body in bodies)


def empty_body(text: str, heading: str) -> bool:
    body = section(text, heading).strip()
    return body.lower().rstrip(".") in EMPTY_BODIES or len(body) < MIN_BODY


def table_cells(body: str) -> list[tuple[str, str]]:
    lines = body.splitlines()
    fenced = _fence_mask(lines)
    parsed = [
        _cells(line) if not fenced[i] and line.startswith("|") else None
        for i, line in enumerate(lines)
    ]
    rows = [
        row if row is not None and len(row) >= MIN_PAIR_CELLS and row[0] else None for row in parsed
    ]
    rules = [row is not None and set(row[0]) <= set("-: ") for row in rows]
    return [
        (row[0], row[1])
        for i, row in enumerate(rows)
        if row is not None and not rules[i] and not (i + 1 < len(rules) and rules[i + 1])
    ]


@dataclass(frozen=True)
class Table:
    header: tuple[str, ...]
    aligns: tuple[str, ...]
    rows: tuple[tuple[str, ...], ...]
    first: int
    last: int
    lines: tuple[str, ...]

    @property
    def padded(self) -> bool:
        return tuple(self.render(self.rows)) == self.lines

    def render(self, rows: Sequence[Sequence[str]]) -> list[str]:
        columns = range(len(self.header))
        widths = [
            max(MIN_WIDTH, len(self.header[i]), *(len(row[i]) for row in rows)) for i in columns
        ]

        def line(cells: Sequence[str]) -> str:
            fitted = (_fit(cell, widths[i], self.aligns[i]) for i, cell in enumerate(cells))
            return "| " + " | ".join(fitted) + " |"

        rule = "| " + " | ".join(_rule(self.aligns[i], widths[i]) for i in columns) + " |"
        return [line(self.header), rule, *map(line, rows)]


def _rule(align: str, width: int) -> str:
    left = ":" if align in {"left", "center"} else ""
    right = ":" if align in {"right", "center"} else ""
    return left + "-" * (width - len(left) - len(right)) + right


def _fit(cell: str, width: int, align: str) -> str:
    spare = width - len(cell)
    if align == "right":
        return " " * spare + cell
    if align == "center":
        return " " * (spare // 2) + cell + " " * (spare - spare // 2)
    return cell + " " * spare


def _cells(line: str) -> tuple[str, ...]:
    inner = line.strip().removeprefix("|").removesuffix("|")
    cells: list[str] = []
    start = 0
    in_code = False
    index = 0
    while index < len(inner):
        char = inner[index]
        if char == "`":
            in_code = not in_code
        elif char == "\\" and not in_code and index + 1 < len(inner):
            index += 1
        elif char == "|" and not in_code:
            cells.append(inner[start:index].strip())
            start = index + 1
        index += 1
    cells.append(inner[start:].strip())
    return tuple(cells)


def _clean(line: str) -> bool:
    text = line.strip()
    return len(text) > 1 and text.startswith("|") and text.endswith("|") and text[-2] != "\\"


def _align(rule: re.Match[str]) -> str:
    left, right = rule.groups()
    if left and right:
        return "center"
    return "left" if left else "right" if right else "none"


def _heading_at(lines: Sequence[str], heading: str, fenced: Sequence[bool]) -> int | None:
    return next(iter(_headings_at(lines, heading, fenced)), None)


def _section_end(lines: Sequence[str], heading_index: int, fenced: Sequence[bool]) -> int:
    level = _heading_level(lines[heading_index])
    for i in range(heading_index + 1, len(lines)):
        if fenced[i]:
            continue
        other = _heading_level(lines[i])
        if 2 <= other <= level:  # noqa: PLR2004 # -- level-1 headings do not close level-2 sections
            return i
    return len(lines)


def _table_at(lines: Sequence[str], first: int, end: int) -> Table | None:
    last = first
    while last < end and lines[last].startswith("|"):
        last += 1
    block = lines[first:last]
    split = [_cells(line) for line in block]
    if len(block) < MIN_TABLE_LINES or not all(map(_clean, block)):
        return None
    rules = [RULE_CELL.fullmatch(cell) for cell in split[1]]
    if any(len(row) != len(split[0]) for row in split) or not all(rules):
        return None
    aligns = tuple(_align(rule) for rule in rules if rule)
    return Table(split[0], aligns, tuple(split[2:]), first, last, tuple(block))


def table(text: str, heading: str) -> Table | None:
    lines, index, fenced = _parsed(text)
    for at in index.get(heading, ()):
        end = _section_end(lines, at, fenced)
        first = next(
            (i for i in range(at + 1, end) if not fenced[i] and lines[i].startswith("|")), None
        )
        if first is not None:
            return _table_at(lines, first, end)
    return None


def tables(text: str, heading: str) -> list[Table]:
    lines, index, fenced = _parsed(text)
    found: list[Table] = []
    for at in index.get(heading, ()):
        end = _section_end(lines, at, fenced)
        line = at + 1
        while line < end:
            if fenced[line] or not lines[line].startswith("|"):
                line += 1
                continue
            made = _table_at(lines, line, end)
            found += [made] if made else []
            while line < end and not fenced[line] and lines[line].startswith("|"):
                line += 1
    return found


BULLET = re.compile(r"^- ([^:\n]+):[ \t]*(.*?)[ \t]*$", re.MULTILINE)
TICKED = re.compile(r"`([^`\n]+)`")


def bullets(body: str) -> dict[str, str]:
    lines = body.split("\n")
    fenced = _fence_mask(lines)
    plain = "\n".join(line for line, inside in zip(lines, fenced, strict=True) if not inside)
    found: dict[str, str] = {}
    for label, value in BULLET.findall(plain):
        found.setdefault(label.strip(), strip_comment(value))
    return found


def ticked(cell: str) -> list[str]:
    return [item.strip() for item in TICKED.findall(cell) if item.strip()]


def padded(text: str, heading: str) -> str:
    found = table(text, heading)
    if found is None:
        return text
    lines = text.split("\n")
    lines[found.first : found.last] = found.render(found.rows)
    return "\n".join(lines)


def padded_tables(text: str) -> str:
    lines = text.split("\n")
    fenced = _fence_mask(lines)
    at = 0
    while at < len(lines):
        if fenced[at] or not lines[at].startswith("|"):
            at += 1
            continue
        found = _table_at(lines, at, len(lines))
        if found:
            lines[found.first : found.last] = found.render(found.rows)
            at = found.last
            continue
        while at < len(lines) and not fenced[at] and lines[at].startswith("|"):
            at += 1
    return "\n".join(lines)


class _Neighbour(NamedTuple):
    beside: int
    after: bool


def _place(keys: Sequence[str], key: str, rank: Mapping[str, int]) -> _Neighbour | None:
    mine = rank[key]
    present = [(rank[k], i) for i, k in enumerate(keys) if k in rank]
    below = max(((r, i) for r, i in present if r < mine), default=None)
    if below is not None:
        return _Neighbour(below[1], after=True)
    above = min(((r, i) for r, i in present if r > mine), default=None)
    return None if above is None else _Neighbour(above[1], after=False)


def _ranks(template_order: Sequence[str], key: str) -> dict[str, int]:
    if key not in template_order:
        message = f"{key!r} is not in the template's order {tuple(template_order)!r}"
        raise ValueError(message)
    return {name: place for place, name in enumerate(template_order)}


def with_row(heading: str, row: str, template_order: Sequence[str]) -> Want:
    new = _cells(row)
    rank = _ranks(template_order, new[0])

    def want(current: str | None) -> str:
        text = str(current or "")
        found = table(text, heading)
        if found is None or len(found.header) != len(new):
            return text
        keys = [cells[0] for cells in found.rows]
        if new[0] in keys:
            return text
        place = _place(keys, new[0], rank)
        index = 0 if place is None else place.beside + place.after
        lines = text.split("\n")
        if found.padded:
            rows = [*found.rows[:index], new, *found.rows[index:]]
            lines[found.first : found.last] = found.render(rows)
        else:
            lines.insert(found.first + 2 + index, row)
        return "\n".join(lines)

    return want


def with_cell(heading: str, key: str, *, column: int, value: str) -> Want:
    def want(current: str | None) -> str:
        text = str(current or "")
        found = table(text, heading)
        keys = [cells[0] for cells in found.rows] if found else []
        if found is None or key not in keys:
            return text
        index = keys.index(key)
        cells = list(found.rows[index])
        cells[column] = value
        lines = text.split("\n")
        if found.padded:
            rows = [*found.rows[:index], tuple(cells), *found.rows[index + 1 :]]
            lines[found.first : found.last] = found.render(rows)
        else:
            lines[found.first + 2 + index] = "| " + " | ".join(cells) + " |"
        return "\n".join(lines)

    return want


def with_section(heading: str, block: str, template_order: Sequence[str]) -> Want:
    rank = _ranks(template_order, heading)
    lines_of_block = block.rstrip("\n").split("\n")
    if lines_of_block[0] != heading:
        message = f"the block must start with its heading {heading!r}"
        raise ValueError(message)

    def want(current: str | None) -> str:
        text = str(current or "")
        if not text.strip():
            return block.rstrip("\n") + "\n"
        lines = text.split("\n")
        fenced = _fence_mask(lines)
        at = {
            name: i
            for name in template_order
            if (i := _heading_at(lines, name, fenced)) is not None
        }
        if heading in at:
            return text
        keys = sorted(at, key=at.__getitem__)
        place = _place(keys, heading, rank)
        if place is not None and not place.after:
            start = at[keys[place.beside]]
            blank = [""] if start and lines[start - 1].strip() else []
            lines[start:start] = [*blank, *lines_of_block, ""]
            return "\n".join(lines)
        end = len(lines) if place is None else _section_end(lines, at[keys[place.beside]], fenced)
        while not lines[end - 1].strip():
            end -= 1
        lines[end:end] = ["", *lines_of_block]
        return "\n".join(lines)

    return want
