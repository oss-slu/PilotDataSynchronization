"""
One JSON object per line on stdout, for the relay that runs a listener (docs/adr/0005).

Console text is written for a person, and whoever rewords a print statement is
working here, not in the relay's Rust tests. So with `--json` a listener writes
events here and nothing else to stdout, `tests/test_events.py` fails if the
shape changes, and the relay reads them in `relay/src/events.rs`.

Without `--json` nothing in this module is used and the console text is unchanged.
"""

from __future__ import annotations

import json
import math
import sys
from typing import Any

# Bumped when a field changes meaning or disappears. Adding a kind or a field is
# not a breaking change: the reader ignores a kind it does not know and defaults
# a field that is missing.
PROTOCOL_VERSION = 1

EVENT_KINDS = (
    "fitting",
    "cohort",
    "started",
    "resumed",
    "relay",
    "status",
    "instruction",
    "proposed",
    "not_understood",
    "exhausted",
    "stopped",
    "error",
)


def _plain(value: Any) -> Any:
    """
    `value` made of what JSON can carry, recursively.

    pandas hands back numpy scalars, which `json` refuses, and a Path is not
    JSON either. JSON has no NaN or infinity, and Python would write them as
    bare words that the relay's reader rejects, so each becomes null. This is
    done here, not in `default=`: np.float64 is a float subclass, so `json`
    never offers it to `default`.
    """
    if isinstance(value, dict):
        return {str(key): _plain(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_plain(item) for item in value]
    if hasattr(value, "item"):
        value = value.item()
    if isinstance(value, float):
        return value if math.isfinite(value) else None
    if value is None or isinstance(value, (bool, int, str)):
        return value
    return str(value)


def encode(kind: str, **fields: Any) -> str:
    """The line for one event, without writing it, so tests can read it without capturing stdout."""
    if kind not in EVENT_KINDS:
        raise ValueError(f"Unknown event kind {kind!r}. Add it to EVENT_KINDS.")
    payload = {"event": kind, "v": PROTOCOL_VERSION, **fields}
    return json.dumps(_plain(payload), allow_nan=False)


def emit(kind: str, **fields: Any) -> None:
    """
    Write one event and flush it.

    Python block-buffers a piped stdout, so without the flush the relay would
    see nothing for kilobytes at a time.
    """
    sys.stdout.write(encode(kind, **fields) + "\n")
    sys.stdout.flush()
