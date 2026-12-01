"""
The events the relay is tested against, shared by both sides (docs/adr/0005).

`docs/listener_events.jsonl` holds one line per shape of event the sidecar
writes. The relay's tests parse every line of it, and these helpers fail a
Python test when the sidecar writes an event whose fields match none of them,
so a field renamed here cannot pass both suites unnoticed.
"""

from __future__ import annotations

import json
from pathlib import Path

CONTRACT = Path(__file__).resolve().parents[2] / "docs" / "listener_events.jsonl"


def strict_json(line: str):
    """json.loads that refuses NaN and Infinity, as the relay's reader does."""

    def refuse(constant):
        raise ValueError(f"{constant} is not JSON")

    return json.loads(line, parse_constant=refuse)


def contract_events() -> list[dict]:
    return [strict_json(line) for line in CONTRACT.read_text(encoding="utf-8").splitlines()]


def assert_in_contract(event: dict) -> None:
    """`event`'s fields are exactly those of a line of the same kind in the contract."""
    shapes = [set(line) for line in contract_events() if line["event"] == event["event"]]
    assert set(event) in shapes, (
        f"{event['event']} event with fields {sorted(event)} matches no line of {CONTRACT.name}; "
        "change both sides together"
    )
