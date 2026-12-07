from __future__ import annotations

import re
from dataclasses import dataclass

import markdown_text

SECTION = "## Off-CI suites"
COLUMNS = ("Suite", "Entry point", "Why off-CI", "Excluded from CI by")
SPEED_SECTION = "## Speed"
BENCHMARK_RUNNER = "Benchmark runner"
NONE_PREFIX = "none:"
MIN_REASON = 10
OFF_CI_TIER = "off-ci"
HARDWARE_TIMED = frozenset({"perf", "load"})
CI_TIER_VARS = (
    "tier0_gates",
    "tier0_tree_gates",
    "tier0_staged_gates",
    "tier1_gates",
    "tier2_gates",
    "push_gates",
    "tier1_sharded",
    "tier2_sharded",
)
CI_TIER_RECIPES = ("tier0", "tier0-tree", "tier1", "tier2")
CI_WORKFLOWS = ("ci.yml", "deep.yml")
JUST_RECIPE = re.compile(r"^just\s+@?([A-Za-z_][\w-]*)(?:\s|$)")


@dataclass(frozen=True)
class Suite:
    name: str
    command: str
    recipe: str
    why: str
    excluded_by: str


def parse(binding: str | None) -> tuple[list[Suite] | None, list[str]]:
    if binding is None or not markdown_text.has_section(binding, SECTION):
        return None, [f"has no '{SECTION}' section"]
    found = [t for t in markdown_text.tables(binding, SECTION) if t.header == COLUMNS]
    if not found:
        return None, [f"'{SECTION}' lacks its table with the columns {' | '.join(COLUMNS)}"]
    rows = found[0].rows
    if not rows:
        return None, [
            f"'{SECTION}' table has no rows; name each off-CI suite or write `none: <reason>`"
        ]
    suites: list[Suite] = []
    problems: list[str] = []
    seen_names: set[str] = set()
    seen_recipes: set[str] = set()
    for row in rows:
        if any(cell.startswith("<") for cell in row):
            problems.append("the Off-CI suites table still has the template's placeholder row")
            continue
        plain = row[0].strip("` ")
        if plain.lower().startswith(NONE_PREFIX):
            if len(plain[len(NONE_PREFIX) :].strip()) < MIN_REASON:
                problems.append("an Off-CI suites row says none with no reason: say why")
            continue
        suite = _suite(row, seen_names=seen_names, seen_recipes=seen_recipes, problems=problems)
        if suite is not None:
            suites.append(suite)
            seen_names.add(suite.name)
            seen_recipes.add(suite.recipe)
    return (None if problems else suites), problems


def _suite(
    row: tuple[str, ...],
    *,
    seen_names: set[str],
    seen_recipes: set[str],
    problems: list[str],
) -> Suite | None:
    name_cell, entry_cell, why_cell, excluded_cell = row
    name = name_cell.strip("` ")
    ticked = markdown_text.ticked(entry_cell)
    match = JUST_RECIPE.match(ticked[0]) if len(ticked) == 1 else None
    recipe = match.group(1) if match is not None else ""
    why, excluded = why_cell.strip(), excluded_cell.strip()
    checks = (
        (not name, "an Off-CI suites row has an empty Suite name"),
        (name in seen_names, f"the Off-CI suites table names '{name}' more than once"),
        (
            not recipe,
            f"the Off-CI suites row '{name}' needs one backticked `just <recipe>` Entry point",
        ),
        (
            recipe in seen_recipes,
            f"the Off-CI suites table names the recipe `{recipe}` more than once",
        ),
        (
            len(why) < MIN_REASON,
            (
                f"the Off-CI suites row '{name}' needs a concrete Why off-CI reason"
                f" ({MIN_REASON}+ characters)"
            ),
        ),
        (
            len(excluded) < MIN_REASON,
            (
                f"the Off-CI suites row '{name}' needs a concrete Excluded from CI by mechanism"
                f" ({MIN_REASON}+ characters)"
            ),
        ),
    )
    failure = next((message for failed, message in checks if failed), None)
    if failure is not None:
        problems.append(failure)
        return None
    return Suite(name, ticked[0], recipe, why, excluded)


def benchmark_runner(binding: str) -> str | None:
    value = markdown_text.bullets(markdown_text.section(binding, SPEED_SECTION)).get(
        BENCHMARK_RUNNER, ""
    )
    cleaned = value.strip()
    if not cleaned or cleaned.startswith("<") or cleaned.lower().startswith("none"):
        return None
    return cleaned


def benchmark_runner_problems(binding: str) -> list[str]:
    value = markdown_text.bullets(markdown_text.section(binding, SPEED_SECTION)).get(
        BENCHMARK_RUNNER, ""
    )
    cleaned = value.strip()
    if cleaned.lower().startswith("none") and (
        not cleaned.lower().startswith(NONE_PREFIX)
        or len(cleaned[len(NONE_PREFIX) :].strip()) < MIN_REASON
    ):
        message = (
            f"the Speed section's '- {BENCHMARK_RUNNER}:' line says `none` with no reason:"
            " write `none: <reason>`, or name the dedicated benchmark runner"
        )
        return [message]
    return []


def workflow_invokes(content: str, recipe: str) -> bool:
    return bool(re.search(rf"\bjust\s+(?:ci-job\s+)?{re.escape(recipe)}(?![\w-])", content))
