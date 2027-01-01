from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
PIPELINE = ROOT / "workflows" / "pipeline.js"


def _run_node(payload: dict[str, Any]) -> dict[str, Any]:
    node = shutil.which("node")
    if node is None:
        msg = "node binary not found on PATH"
        raise RuntimeError(msg)
    script = """
import { readFileSync } from 'node:fs';
const src = readFileSync(process.argv[1], 'utf8');
const start = src.indexOf('const MAX_REVIEW_ROUNDS = 3');
const end = src.indexOf('const REJUDGE =');
if (start === -1 || end === -1 || end <= start) {
  throw new Error('lane helper block not found');
}
const snippet = src.slice(start, end);
const input = JSON.parse(process.argv[2]);
const ret = '\\nreturn { MAX_REVIEW_ROUNDS, isHighRiskPath, '
  + 'selectPipelineLane, shouldContinueReviewLoop };';
const fn = new Function('fixableByReview', snippet + ret);
const isFixable = (r) =>
  Array.isArray(r?.issues) && r.issues.some((i) => i.severity === 'blocker');
const api = fn(isFixable);
if (input.mode === 'lane') {
  console.log(JSON.stringify(api.selectPipelineLane(input.ctx)));
} else if (input.mode === 'loop') {
  let rounds = 1;
  while (api.shouldContinueReviewLoop(rounds, { issues: [{ severity: 'blocker' }] })) {
    rounds += 1;
  }
  console.log(JSON.stringify({ maxReviewRounds: api.MAX_REVIEW_ROUNDS, roundsRun: rounds }));
} else {
  throw new Error('unknown mode');
}
"""
    proc = subprocess.run(  # noqa: S603 -- invokes local node on repo pipeline.js
        [node, "--input-type=module", "-e", script, str(PIPELINE), json.dumps(payload)],
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(proc.stdout)


def test_bounded_low_risk_diff_selects_fast_lane() -> None:
    res = _run_node(
        {
            "mode": "lane",
            "ctx": {
                "critic": False,
                "files": ["crates/ratchet-core/src/explain.rs"],
                "partsTouched": ["explain"],
                "locDelta": 40,
            },
        },
    )
    assert res["lane"] == "fast"
    assert res["reasons"] == []
    assert res["maxReviewRounds"] == 3


def test_high_risk_changes_always_select_full_lane() -> None:
    cases = [
        {"critic": True, "files": ["src/a.rs"]},
        {"critic": False, "files": ["hooks/ratchet-hook.sh"]},
        {"critic": False, "files": ["ratchet.toml"]},
        {"critic": False, "files": ["quality/thresholds.toml"]},
        {"critic": False, "files": ["formal/spec.tla"]},
        {"critic": False, "files": ["proofs/model.lean"]},
        {"critic": False, "files": ["migrations/0001_init.sql"]},
        {"critic": False, "files": ["api/service.proto"]},
        {"critic": False, "files": ["domain/order.rs"]},
        {"critic": False, "files": ["src/auth/token.rs"]},
        {"critic": False, "files": ["src/a.rs"], "hasFormal": True},
        {"critic": False, "files": ["src/a.rs"], "hasSchema": True},
        {"critic": False, "files": ["src/a.rs"], "hasDomain": True},
        {"critic": False, "files": ["src/a.rs"], "hasGuardEdits": True},
        {"critic": False, "files": ["src/a.rs"], "guardEdits": [{"path": "x"}]},
        {"critic": False, "files": ["src/a.rs"], "touchesUI": True},
        {"critic": False, "files": ["src/a.rs"], "partsTouched": ["a", "b"]},
        {"critic": False, "files": ["src/a.rs"], "locDelta": 250},
        {"critic": False, "files": ["src/a.rs"], "forceLane": "full"},
    ]
    for ctx in cases:
        res = _run_node({"mode": "lane", "ctx": ctx})
        assert res["lane"] == "full", f"expected full lane for {ctx}"
        assert res["reasons"], f"expected reason for {ctx}"
        assert res["maxReviewRounds"] == 3


def test_review_loop_stops_after_round_three() -> None:
    res = _run_node({"mode": "loop"})
    assert res["maxReviewRounds"] == 3
    assert res["roundsRun"] == 3
