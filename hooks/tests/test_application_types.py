import re
import tomllib
from pathlib import Path

import pytest

import application_types
from application_types import Catalogue
from tests.repos import repository

Out = pytest.CaptureFixture[str]
SKILLS = Path(__file__).resolve().parents[2] / "skills"
TEMPLATE_BINDING = (SKILLS / "adopt/templates/docs/process/binding.md").read_text(encoding="utf-8")
QUESTION = re.compile(r"^\| ([^|]+?) \| ", re.MULTILINE)
SHIPPED = application_types.load()
CATALOGUE = Catalogue(
    types={"service": "answers requests", "app": "has a screen", "library": "is imported"},
    narrowed={"load": frozenset({"service"}), "a11y": frozenset({"service", "app"})},
    collections=frozenset({"tests"}),
)
ROWS = [("load", "k6"), ("a11y", "axe"), ("tests", "pytest"), ("lint", "ruff")]
ADRS = {1, 2}


def failures(types: str | None, rows: list[tuple[str, str]] | None = None) -> list[str]:
    binding = "# Binding\n\n" + ("" if types is None else f"- Application types: {types}\n")
    return list(CATALOGUE.failures(binding, ROWS if rows is None else rows, ADRS))


def bound(question: str, tool: str) -> list[tuple[str, str]]:
    return [(name, tool if name == question else cell) for name, cell in ROWS]


DEPENDED_ON_SIGNS = (
    "every repository has a README, so it would propose depended-on everywhere;"
    " with no sign ADR 0028's refuter cannot run"
)


def test_the_shipped_catalogue_names_six_types_and_only_rows_of_the_binding_template() -> None:
    rows = set(QUESTION.findall(TEMPLATE_BINDING))
    assert list(SHIPPED.types) == ["service", "web-ui", "app", "cli", "job", "library"]
    assert SHIPPED.questions <= rows, sorted(SHIPPED.questions - rows)
    for question, asked_of in SHIPPED.narrowed.items():
        assert asked_of < set(SHIPPED.types), question
    assert SHIPPED.asked_of("contract drift") == {"service"}
    assert SHIPPED.asked_of("format") == set(SHIPPED.types)
    assert {"fuzzing", "performance budget", "end to end"} <= SHIPPED.collections
    assert "contract drift" not in SHIPPED.collections


def test_the_catalogue_file_lists_each_question_once() -> None:
    data = tomllib.loads(application_types.CATALOGUE.read_text(encoding="utf-8"))
    names = [question["name"] for question in data["question"]]
    assert len(names) == len(set(names))
    keys = {
        "name",
        "applies-to",
        "collection",
        "directives",
        "proofs",
        "trigger",
        "high-consequence-trigger",
        "stakes",
    }
    assert all(set(question) <= keys for question in data["question"])
    assert {SHIPPED.trigger_problem(trigger) for trigger in SHIPPED.promoted.values()} == {None}


def test_every_proof_a_question_requires_is_described_and_every_description_is_required() -> None:
    required = {proof for proofs in SHIPPED.proofs.values() for proof in proofs}
    assert required == set(SHIPPED.meanings)
    assert SHIPPED.proofs == {
        "lint, near-all rules": ("silent-catch",),
        "strict types": ("type-escape",),
        "dependency direction": ("intra-part-cycle", "adapter-wired-outside-root"),
        "dead code and dependency hygiene": ("pass-through-wrapper",),
        "size and complexity limits": ("split-responsibility-module",),
        "no prose comments": ("prose-comment", "doc-comment"),
        "duplication": ("new-clone-introduced",),
        "hotspot complexity did not rise": ("hotspot-complexity-rose",),
        "bounded query and call amplification": ("n-plus-one-query",),
        "test doubles match real adapters": ("fake-diverges-from-adapter",),
        "no skipped or assertion-free tests": ("vacuous-or-skipped-test",),
        "documented flags and env vars match code": ("undocumented-or-stale-config-flag",),
        "crash-consistent local persistence": ("torn-write-corrupts-state",),
        "supply-chain install and integrity hygiene": ("unallowlisted-install-script",),
        "semantic and forward wire compatibility": (
            "breaking-surface-without-major",
            "unknown-field-breaks-prior-reader",
        ),
        "outbound SSRF refusal": ("ssrf-private-ip-allowed",),
        "error envelopes hide internals": ("stack-trace-leaked-in-response",),
        "client bundle within budget": ("bundle-budget-exceeded",),
        "zero console, hydration, and keyboard-trap faults": ("console-error-or-focus-trap",),
        "telemetry emitted": ("outside-the-seam",),
        "changed flags off and on": ("broken-flag-state",),
        "load smoke": ("erroring-route",),
        "deep interface conformance": ("stateful-sequence-break",),
        "fuzzing": ("guarded-crash",),
        "symbolic checking": ("related-fields",),
        "accessibility": ("forced-colors", "reduced-motion"),
        "authorization and tenant isolation": (
            "unprotected-route",
            "cross-tenant-read",
            "policy-escalation-gap",
        ),
        "sensitive data kept out of logs": ("secret-logged",),
        "execution determinism and replay": ("ambient-nondeterminism", "replay-drift"),
        "exact-value and unit safety": ("imprecise-or-untyped-quantity", "conservation-leak"),
        "differential oracle agreement": ("oracle-divergence",),
        "idempotency and concurrent write safety": (
            "duplicate-action",
            "concurrent-race",
            "isolation-anomaly",
        ),
        "fail-closed on stale or out-of-bounds input": ("stale-input-accepted", "bound-bypassed"),
        "schema and ledger integrity": ("schema-integrity", "blocking-migration"),
        "survives storage faults and aborted requests": (
            "transient-storage-fault",
            "aborted-request-leaks-lock",
        ),
        "resists adversarial resource exhaustion": ("complexity-blowup",),
        "query plan holds at scale": ("query-plan-regression",),
        "formal verification of concurrency": ("code-departs-from-model",),
        "formal verification of untrusted input": ("code-departs-from-model",),
        "formal verification of state": ("code-departs-from-model",),
        "deterministic simulation": ("clock-skew-bug", "simulated-partition-split"),
    }
    assert (
        SHIPPED.trigger_of("survives storage faults and aborted requests")
        == "life:deployed and code:stored-format"
    )
    assert (
        SHIPPED.trigger_of(
            "survives storage faults and aborted requests", application_types.HIGH_CONSEQUENCE
        )
        == "code:stored-format"
    )
    assert (
        SHIPPED.trigger_of("resists adversarial resource exhaustion")
        == "life:depended-on and code:untrusted-input"
    )
    assert (
        SHIPPED.trigger_of(
            "resists adversarial resource exhaustion", application_types.HIGH_CONSEQUENCE
        )
        == "code:untrusted-input"
    )
    assert (
        SHIPPED.trigger_of("query plan holds at scale") == "life:depended-on and code:stored-format"
    )
    assert (
        SHIPPED.trigger_of("query plan holds at scale", application_types.HIGH_CONSEQUENCE)
        == "code:stored-format"
    )
    assert SHIPPED.trigger_of("authorization and tenant isolation") == "code:access-control"
    assert (
        SHIPPED.trigger_of("sensitive data kept out of logs")
        == "code:entry-point and code:access-control"
    )
    assert SHIPPED.trigger_of("symbolic checking") == "code:untrusted-input"
    assert SHIPPED.trigger_of("formal verification") == "code:formal-model"
    assert SHIPPED.trigger_of("formal verification of concurrency") == "code:concurrency"
    assert SHIPPED.trigger_of("formal verification of untrusted input") == "code:untrusted-input"
    assert SHIPPED.trigger_of("formal verification of state") == "code:state-machine"
    assert (
        SHIPPED.trigger_of("deterministic simulation")
        == "code:scheduled-work or (code:concurrency and code:outbound-call)"
    )
    assert "deterministic simulation" in SHIPPED.collections
    assert application_types.clauses(
        "code:scheduled-work or (code:concurrency and code:outbound-call)"
    ) == [["code:scheduled-work"], ["code:concurrency", "code:outbound-call"]]
    assert application_types.code_kinds(
        "code:scheduled-work or (code:concurrency and code:outbound-call)"
    ) == ["scheduled-work", "concurrency", "outbound-call"]
    for bad_or in (
        "(code:scheduled-work",
        "code:scheduled-work)",
        "((code:scheduled-work))",
        "()",
        "code:a(b",
        "code:scheduled-work and (code:concurrency)",
        "always or code:scheduled-work",
    ):
        assert SHIPPED.trigger_problem(bad_or) is not None, bad_or
    assert set(SHIPPED.proofs) <= SHIPPED.questions
    assert Catalogue({}, {}, frozenset(), proofs={"only proofs": ("x",)}).questions == {
        "only proofs"
    }


def test_a_binding_declares_its_types_on_one_line() -> None:
    assert application_types.declared("# Binding\n") is None
    assert application_types.declared("- Application types: service, `app`\n") == ["service", "app"]
    assert application_types.declared("- Application types:\n") == []
    assert failures("service, app") == []


def test_a_missing_line_an_empty_one_and_an_unknown_type_are_red() -> None:
    known = "name one or more of service, app, library"
    assert failures(None) == [f"has no '- Application types:' line; {known}"]
    assert failures("") == [f"'- Application types:' names nothing; {known}"]
    assert failures("service, website") == [f"'- Application types:' names 'website'; {known}"]
    assert failures("<one or more of service, app>")[0].startswith("'- Application types:' names")


def test_a_missing_or_unknown_types_line_hides_no_row_that_does_not_need_it() -> None:
    dropped = [
        f"the Gates table has no '{question}' row; a row is bound or none, never dropped"
        for question in ("a11y", "load", "tests")
    ]
    rows = [("lint", "")]
    assert failures(None, rows)[1:] == [
        *dropped,
        "gate 'lint' names no tool: an empty Tool cell is an unfinished binding",
    ]
    waiting = [("a11y", "axe"), ("tests", "pytest"), ("lint", "none")]
    assert failures("website", waiting) == [
        "'- Application types:' names 'website'; name one or more of service, app, library",
        dropped[1],
    ]
    assert CATALOGUE.types_problem("- Application types: app\n") is None


def test_a_row_the_catalogue_names_is_never_dropped() -> None:
    assert failures("library", [("lint", "ruff")]) == [
        f"the Gates table has no '{question}' row; a row is bound or none, never dropped"
        for question in ("a11y", "load", "tests")
    ]


def test_an_empty_tool_cell_is_red() -> None:
    assert failures("service", bound("lint", "")) == [
        "gate 'lint' names no tool: an empty Tool cell is an unfinished binding"
    ]


def test_a_row_that_applies_needs_a_reason_and_an_adr_the_repository_holds() -> None:
    assert failures("service", bound("load", "none")) == [
        "gate 'load' is bound to none without a reason of 10+ characters"
    ]
    assert failures("service", bound("load", "none: nothing to load here")) == [
        "gate 'load' is bound to none and names no ADR that accepts the gap"
    ]
    assert failures("service", bound("load", "none: not a service")) == [
        "gate 'load' is bound to none and names no ADR that accepts the gap"
    ]
    assert failures("service", bound("load", "none: no load tool yet; ADR 0007")) == [
        "gate 'load' is bound to none under ADR 0007, which docs/adr does not hold"
    ]
    assert failures("service", bound("load", "none: no load tool yet; ADR 0002 accepts it")) == []
    assert failures("service", bound("lint", "none until a linter exists, ADR-0001")) == []
    assert failures("service", bound("lint", "nonesuch, a linter")) == []


def test_a_row_that_does_not_apply_may_say_which_type_it_is_not() -> None:
    assert failures("library", bound("load", "none: not a service")) == []
    assert failures("library", bound("a11y", "none: not an app")) == []
    assert failures("app, library", bound("load", "none: not a service")) == []
    hint = "; it is not asked of these types, so write `none: not a service`"
    assert failures("library", bound("load", "none: not an app")) == [
        f"gate 'load' is bound to none and names no ADR that accepts the gap{hint}"
    ]
    assert failures("library", bound("load", "none")) == [
        f"gate 'load' is bound to none without a reason of 10+ characters{hint}"
    ]
    assert failures("library", bound("load", "none: not a serviceable thing")) == [
        f"gate 'load' is bound to none and names no ADR that accepts the gap{hint}"
    ]
    assert failures("library", bound("load", "none: load is out of scope; ADR 0001")) == []
    assert failures("library", bound("load", "k6 anyway")) == []


def test_the_command_prints_the_types_then_the_rows_they_leave_out(capsys: Out) -> None:
    assert application_types.main(["application_types"]) == 0
    assert (
        capsys.readouterr().out.splitlines()[5]
        == "library: code other code imports; nothing to boot"
    )
    assert application_types.main(["application_types", "cli", "library"]) == 0
    lines = capsys.readouterr().out.splitlines()
    assert "contract drift: none: not a service" in lines
    assert "deep interface conformance: applies" in lines
    assert "accessibility: none: not a web-ui or an app" in lines
    assert "telemetry emitted: none: not a service, a web-ui, an app or a job" in lines
    assert len(lines) == len(SHIPPED.narrowed)
    assert application_types.main(["application_types", "website"]) == 2
    assert capsys.readouterr().out == (
        "application_types: 'website' is not one of service, web-ui, app, cli, job, library\n"
    )


def test_life_events_are_read_from_the_binding_and_default_to_none() -> None:
    assert application_types.life_events("# Binding\n") == frozenset()
    assert application_types.life_events("- Life events: none\n") == frozenset()
    assert application_types.life_events("- Life events: deployed, `depended-on`\n") == {
        "deployed",
        "depended-on",
    }


def test_an_event_owes_the_questions_whose_trigger_names_it() -> None:
    owed = SHIPPED.owed_by("deployed")
    assert "rolls back safely" in owed, "a trigger joined to a kind of code still names the event"
    assert all("life:deployed" in SHIPPED.triggers[question] for question in owed)
    assert SHIPPED.owed_by("famous") == ()


def test_the_signs_of_an_undeclared_event_are_the_first_paths_the_tree_matches(
    tmp_path: Path,
) -> None:
    binding = (
        "- Application types: cli\n- Life events: depended-on\n\n## Life event signs\n\n"
        "| Event | Paths |\n| --- | --- |\n| deployed | `launch.cfg, deploy/**` |\n"
        "| irreplaceable-data | none: nothing marks it here |\n"
    )
    files = {
        "docs/process/binding.md": binding,
        "launch.cfg": "x",
        "deploy/up.sh": "x",
        "SECURITY.md": "x",
    }
    root = repository(tmp_path / "repo", files)
    assert application_types.signs_seen(root) == {
        "deployed": {"launch.cfg": "launch.cfg", "deploy/**": "deploy/up.sh"}
    }
    assert application_types.signs_seen(tmp_path) == {}


def test_a_readme_or_a_licence_is_no_sign_of_depended_on(tmp_path: Path) -> None:
    binding = "- Application types: cli\n- Life events: deployed\n"
    files = {"docs/process/binding.md": binding, "README.md": "x", "LICENSE": "x"}
    assert "depended-on" not in application_types.signs_seen(repository(tmp_path, files))
    files["CONTRIBUTING.md"] = "x"
    assert "depended-on" in application_types.signs_seen(repository(tmp_path / "shared", files))


def test_a_missing_events_line_declares_every_event_to_a_judge() -> None:
    every = frozenset(application_types.load().events)
    assert application_types.declared_or_all("# Binding\n") == every
    assert application_types.declared_or_all("- Life events: none\n") == frozenset()
    assert application_types.declared_or_all("- Life events: deployed\n") == {"deployed"}


TRIGGERED = Catalogue(
    types={"service": "answers requests", "cli": "a command", "library": "is imported"},
    narrowed={"listen": frozenset({"service"})},
    collections=frozenset(),
    triggers={
        "listen": "code:listener",
        "restore": "life:irreplaceable-data",
        "format": "always",
        "dial": "code:outbound-call",
    },
    kinds={"listener": "a server", "outbound-call": "a call out"},
    events={"irreplaceable-data": application_types.Event("users' records", ("migrations/**",))},
)


def later(question: str, tool: str, types: str = "service") -> list[str]:
    binding = f"# Binding\n\n- Application types: {types}\n"
    rows = [(name, tool if name == question else "a tool") for name in TRIGGERED.questions]
    return list(TRIGGERED.failures(binding, rows, ADRS))


def test_the_shipped_catalogue_gives_every_question_a_trigger_it_can_fire() -> None:
    data = tomllib.loads(application_types.CATALOGUE.read_text(encoding="utf-8"))
    assert set(SHIPPED.triggers) == {question["name"] for question in data["question"]}
    assert {SHIPPED.trigger_problem(trigger) for trigger in SHIPPED.triggers.values()} == {None}
    assert SHIPPED.trigger_of("format") == "always"
    assert SHIPPED.trigger_of("rolls back safely") == "life:deployed and code:stored-format"
    assert SHIPPED.trigger_of("production answers") == "life:deployed"
    assert SHIPPED.trigger_of("incidents tighten a gate") == "always"
    assert {"deployed", "irreplaceable-data", "depended-on"} == set(SHIPPED.events)
    assert "outbound-call" in SHIPPED.kinds
    assert SHIPPED.events["irreplaceable-data"].signs == ()
    assert SHIPPED.events["deployed"].in_binding
    assert "CONTRIBUTING.md" in SHIPPED.events["depended-on"].signs, DEPENDED_ON_SIGNS
    assert "README.md" not in SHIPPED.events["depended-on"].signs, DEPENDED_ON_SIGNS


def test_a_trigger_the_catalogue_cannot_fire_is_named() -> None:
    assert SHIPPED.trigger_problem("always") is None
    assert SHIPPED.trigger_problem("code:listener") is None
    assert SHIPPED.trigger_problem("life:deployed") is None
    for wrong in ("code:nothing", "life:famous", "sometimes", "code:", "deployed"):
        assert SHIPPED.trigger_problem(wrong) == (
            f"'{wrong}' is not `always`, `code:<kind>` or `life:<event>` of this catalogue,"
            " or such parts joined by ` and `"
        )


def test_a_compound_trigger_is_valid_when_every_part_is_and_never_holds_always() -> None:
    assert SHIPPED.trigger_problem("life:deployed and code:stored-format") is None
    assert application_types.parts("life:deployed and code:listener") == [
        "life:deployed",
        "code:listener",
    ]
    assert application_types.code_kinds("life:deployed and code:listener") == ["listener"]
    assert application_types.code_kinds("life:deployed") == []
    for wrong in (
        "always and code:listener",
        "life:deployed and always",
        "life:deployed and code:nothing",
        "life:famous and code:listener",
    ):
        assert SHIPPED.trigger_problem(wrong) is not None


def test_the_kinds_a_repository_must_find_are_those_its_types_are_asked_about() -> None:
    assert TRIGGERED.kinds_asked({"service"}) == {"listener", "outbound-call"}
    assert TRIGGERED.kinds_asked({"cli"}) == {"outbound-call"}
    assert TRIGGERED.kinds_asked(set()) == set()


def test_every_code_part_of_a_compound_trigger_is_a_kind_to_find() -> None:
    both = Catalogue(
        types={"service": "answers requests", "library": "is imported"},
        narrowed={"keep": frozenset({"service"})},
        collections=frozenset(),
        triggers={"keep": "life:deployed and code:stored-format", "two": "code:a and code:b"},
        kinds={"stored-format": "a file", "a": "a", "b": "b"},
        events={"deployed": application_types.Event("reachable", ())},
    )
    assert both.kinds_asked({"service"}) == {"stored-format", "a", "b"}
    assert both.kinds_asked({"library"}) == {"a", "b"}


def test_a_compound_later_cell_must_equal_the_whole_compound() -> None:
    assert (
        SHIPPED.later_problem("rolls back safely", "life:deployed and code:stored-format") is None
    )
    assert SHIPPED.later_problem("rolls back safely", "life:deployed") == (
        "gate 'rolls back safely' says `later: life:deployed`, but its trigger is"
        " `life:deployed and code:stored-format`:"
        " write `later: life:deployed and code:stored-format`"
    )


def test_a_later_row_must_name_the_trigger_of_its_question_and_only_when_asked() -> None:
    assert later("listen", "later: code:listener") == []
    assert later("listen", "`later: code:listener`") == []
    assert later("restore", "later: life:irreplaceable-data", "cli") == []
    assert later("listen", "later: code:outbound-call") == [
        (
            "gate 'listen' says `later: code:outbound-call`, but its trigger is `code:listener`:"
            " write `later: code:listener`"
        )
    ]
    assert later("listen", "later: code:listener because") == [
        (
            "gate 'listen' says `later: code:listener because`, but its trigger is `code:listener`:"
            " write `later: code:listener`"
        )
    ]
    assert later("format", "later: code:listener") == [
        "gate 'format' says `later: code:listener`, but it is asked from the first commit: bind it"
    ]
    assert later("listen", "later: code:listener", "cli") == []


def test_a_catalogue_without_triggers_asks_every_question_always() -> None:
    plain = Catalogue({"cli": "a command"}, {}, frozenset({"tests"}))
    assert plain.trigger_of("tests") == "always"
    assert plain.questions == {"tests"}
    assert plain.kinds_asked({"cli"}) == set()
    assert application_types.dropped("tests").startswith("the Gates table has no 'tests' row")


def test_the_signs_table_is_read_and_its_faults_named() -> None:
    head = "## Life event signs\n\n| Event | Paths |\n| --- | --- |\n"
    ok = head + "| deployed | `a, b/**` |\n| irreplaceable-data | none: nothing marks it |\n"
    signs = application_types.signs_in(ok)
    assert signs is not None
    assert (signs.globs["deployed"], signs.problems) == (("a", "b/**"), ())
    assert application_types.signs_in("# B\n") is None
    bad = head + "| deployed | none: x |\n| famous | `a` |\n| deployed | `b` |\n"
    bad += "| irreplaceable-data | words |\n"
    problems = application_types.signs_in(bad)
    assert problems is not None
    assert len(problems.problems) == 5
    assert "lacks its table" in application_types.signs_in("## Life event signs\n\nx\n").problems[0]  # type: ignore[union-attr]


def test_stakes_profile_promotes_triggers_and_gates_high_stakes_questions() -> None:
    assert application_types.stakes_of("# Binding\n") == "standard"
    assert application_types.stakes_of("- Stakes: standard\n") == "standard"
    assert application_types.stakes_of("- Stakes: `high-consequence`\n") == "high-consequence"
    assert application_types.stakes_of("- Stakes: unknown\n") == "standard"
    assert application_types.stakes_problem("# Binding\n") is None
    assert application_types.stakes_problem("- Stakes: standard\n") is None
    assert application_types.stakes_problem("- Stakes: high-consequence\n") is None
    assert application_types.stakes_problem("- Stakes:\n") == (
        "'- Stakes:' names nothing; write one of standard, high-consequence"
    )
    assert application_types.stakes_problem("- Stakes: critical\n") == (
        "'- Stakes:' names 'critical'; write one of standard, high-consequence"
    )

    assert SHIPPED.trigger_of("changed-code mutation") == "code:source"
    assert SHIPPED.trigger_of("changed-code mutation", "high-consequence") == "code:source"
    assert SHIPPED.trigger_of("hotspot complexity did not rise") == "code:source"
    assert SHIPPED.trigger_of("full mutation") == "life:depended-on"
    assert SHIPPED.trigger_of("full mutation", "high-consequence") == "code:source"
    assert SHIPPED.trigger_of("rolls back safely", "high-consequence") == "code:stored-format"
    assert SHIPPED.trigger_of("sensitive data kept out of logs", "high-consequence") == (
        "code:entry-point"
    )
    assert SHIPPED.high_stakes == {
        "execution determinism and replay",
        "exact-value and unit safety",
        "differential oracle agreement",
        "idempotency and concurrent write safety",
        "fail-closed on stale or out-of-bounds input",
        "schema and ledger integrity",
    }
    assert "exact-quantity" not in SHIPPED.kinds_required({"service"}, "standard")
    assert "exact-quantity" in SHIPPED.kinds_required({"service"}, "high-consequence")

    cat = Catalogue(
        types={"service": "answers requests", "library": "is imported"},
        narrowed={"idemp": frozenset({"service"})},
        collections=frozenset(),
        triggers={"mut": "life:depended-on", "replay": "code:source", "idemp": "code:source"},
        kinds={"source": "src"},
        events={"depended-on": application_types.Event("users", ())},
        promoted={"mut": "code:source"},
        high_stakes=frozenset({"replay", "idemp"}),
    )
    assert cat.required_questions("standard") == {"mut"}
    assert cat.required_questions("high-consequence") == {"mut", "replay", "idemp"}
    assert cat.kinds_asked({"service"}, "standard") == set()
    assert cat.kinds_asked({"service"}, "high-consequence") == {"source"}

    std_binding = "- Application types: service\n- Stakes: standard\n"
    assert list(cat.failures(std_binding, [("mut", "later: life:depended-on")], ADRS)) == []
    assert (
        list(
            cat.failures(
                std_binding,
                [
                    ("mut", "later: life:depended-on"),
                    ("replay", "none: standard stakes"),
                    ("idemp", "none: not high-consequence"),
                ],
                ADRS,
            )
        )
        == []
    )
    assert list(
        cat.failures(
            std_binding,
            [("mut", "later: life:depended-on"), ("replay", "none: skipped for now")],
            ADRS,
        )
    ) == [
        (
            "gate 'replay' is bound to none and names no ADR that accepts the gap;"
            " it is asked only under high-consequence stakes, so write `none: standard stakes`"
        )
    ]
    hi_binding = "- Application types: service\n- Stakes: high-consequence\n"
    assert list(cat.failures(hi_binding, [("mut", "later: life:depended-on")], ADRS)) == [
        application_types.dropped("idemp"),
        application_types.dropped("replay"),
        (
            "gate 'mut' says `later: life:depended-on`, but its trigger is `code:source`:"
            " write `later: code:source`"
        ),
    ]
    assert list(
        cat.failures(
            hi_binding,
            [
                ("mut", "later: code:source"),
                ("replay", "none: standard stakes"),
                ("idemp", "later: code:source"),
            ],
            ADRS,
        )
    ) == ["gate 'replay' is bound to none and names no ADR that accepts the gap"]
    assert (
        list(
            cat.failures(
                hi_binding,
                [
                    ("mut", "later: code:source"),
                    ("replay", "later: code:source"),
                    ("idemp", "later: code:source"),
                ],
                ADRS,
            )
        )
        == []
    )
    hi_lib = "- Application types: library\n- Stakes: high-consequence\n"
    assert (
        list(
            cat.failures(
                hi_lib,
                [
                    ("mut", "later: code:source"),
                    ("replay", "later: code:source"),
                    ("idemp", "none: not a service"),
                ],
                ADRS,
            )
        )
        == []
    )
    bad_binding = "- Application types: service\n- Stakes: custom\n"
    assert list(cat.failures(bad_binding, [("mut", "later: life:depended-on")], ADRS)) == [
        "'- Stakes:' names 'custom'; write one of standard, high-consequence"
    ]


def test_tier1_verification_wins_questions_and_triggers() -> None:
    assert SHIPPED.trigger_of("no skipped or assertion-free tests") == "code:source"
    assert (
        SHIPPED.trigger_of("bounded query and call amplification")
        == "code:entry-point and code:stored-format"
    )
    assert SHIPPED.trigger_of("test doubles match real adapters") == "code:outbound-call"
    assert SHIPPED.trigger_of("documented flags and env vars match code") == "code:config-read"
    assert {"bounded query and call amplification", "test doubles match real adapters"} <= (
        SHIPPED.collections
    )
    assert SHIPPED.asked_of("bounded query and call amplification") == {"service", "app", "job"}
    assert SHIPPED.asked_of("test doubles match real adapters") == set(SHIPPED.types)
    assert SHIPPED.asked_of("no skipped or assertion-free tests") == set(SHIPPED.types)
    assert SHIPPED.asked_of("documented flags and env vars match code") == {
        "service",
        "app",
        "cli",
        "job",
    }


def test_high_assurance_verification_questions_and_triggers() -> None:
    assert SHIPPED.trigger_of("crash-consistent local persistence") == "code:stored-format"
    assert SHIPPED.trigger_of("supply-chain install and integrity hygiene") == "code:dependency"
    assert SHIPPED.trigger_of("semantic and forward wire compatibility") == "code:public-interface"
    assert (
        SHIPPED.trigger_of("outbound SSRF refusal") == "code:outbound-call and code:untrusted-input"
    )
    assert SHIPPED.trigger_of("error envelopes hide internals") == "code:entry-point"
    assert SHIPPED.trigger_of("client bundle within budget") == "code:user-interface"
    assert (
        SHIPPED.trigger_of("zero console, hydration, and keyboard-trap faults")
        == "code:user-interface"
    )
    assert {
        "crash-consistent local persistence",
        "outbound SSRF refusal",
        "error envelopes hide internals",
        "zero console, hydration, and keyboard-trap faults",
    } <= SHIPPED.collections
    assert SHIPPED.asked_of("crash-consistent local persistence") == set(SHIPPED.types)
    assert SHIPPED.asked_of("supply-chain install and integrity hygiene") == set(SHIPPED.types)
    assert SHIPPED.asked_of("semantic and forward wire compatibility") == set(SHIPPED.types)
    assert SHIPPED.asked_of("outbound SSRF refusal") == {"service", "app", "cli", "job"}
    assert SHIPPED.asked_of("error envelopes hide internals") == {
        "service",
        "web-ui",
        "app",
        "cli",
        "job",
    }
    assert SHIPPED.asked_of("client bundle within budget") == {"web-ui", "app"}
    assert SHIPPED.asked_of("zero console, hydration, and keyboard-trap faults") == {
        "web-ui",
        "app",
    }
