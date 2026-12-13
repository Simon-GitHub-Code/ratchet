import os
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]


def find_ratchet_bin() -> Path:
    configured = os.environ.get("RATCHET_BIN", "").strip()
    if configured:
        candidate = Path(configured)
        if candidate.is_file():
            return candidate
    for candidate in (ROOT / "target/release/ratchet", ROOT / "target/debug/ratchet"):
        if candidate.is_file():
            return candidate
    msg = "compiled ratchet binary not found; build with `just rust-build` or set RATCHET_BIN"
    raise AssertionError(msg)


@pytest.fixture(autouse=True)
def isolated_git_config(
    tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch
) -> None:
    empty = tmp_path_factory.mktemp("gitconfig") / "config"
    empty.write_text("", encoding="utf-8")
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(empty))
    monkeypatch.setenv("GIT_CONFIG_SYSTEM", str(empty))
    monkeypatch.delenv("GIT_CONFIG_COUNT", raising=False)
    monkeypatch.delenv("RATCHET_HOOK_PROBE", raising=False)


@pytest.fixture(scope="session")
def ratchet_bin() -> Path:
    return find_ratchet_bin()
