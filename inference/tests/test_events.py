"""
The JSON event contract between a listener and the relay that runs it (docs/adr/0005).

Console text is written for a person, and whoever rewords a print statement is
working here, not in the relay's Rust tests. These tests fail on this side
instead.
"""

from pathlib import Path

import numpy as np
import pytest

from pilot_inference.events import EVENT_KINDS, PROTOCOL_VERSION, emit, encode
from tests.listener_contract import contract_events
from tests.listener_contract import strict_json as strict_loads


def decode(kind, **fields):
    return strict_loads(encode(kind, **fields))


def test_every_event_carries_its_kind_and_the_protocol_version():
    payload = decode("status", given=1)
    assert payload["event"] == "status"
    assert payload["v"] == PROTOCOL_VERSION == 1


def test_an_unknown_kind_is_refused_where_it_is_written():
    with pytest.raises(ValueError, match="Unknown event kind"):
        encode("nonsense", given=1)


def test_the_relay_is_tested_against_every_kind():
    """docs/listener_events.jsonl is what the relay's tests parse."""
    assert {line["event"] for line in contract_events()} == set(EVENT_KINDS)


def test_every_contract_line_is_what_encode_writes():
    for line in contract_events():
        fields = {name: value for name, value in line.items() if name not in ("event", "v")}
        assert strict_loads(encode(line["event"], **fields)) == line


def test_numpy_scalars_arrive_as_plain_numbers():
    """pandas hands back numpy types, and plain json refuses some of them."""
    payload = decode("status", scored_seconds=np.float64(42.5), group=np.int64(2))
    assert payload["scored_seconds"] == 42.5
    assert payload["group"] == 2


def test_a_path_arrives_as_a_string():
    payload = decode("started", csv=Path("data") / "live.csv")
    assert payload["csv"].endswith("live.csv")


def test_a_value_not_yet_computed_is_null_not_nan():
    """JSON has no NaN. Python would write it anyway, and the relay would drop the line."""
    line = encode(
        "status",
        scored_seconds=float("nan"),
        features={"altitude": {"std": np.float64("nan"), "abs_bias": 1.5}},
        settling=[float("inf")],
    )
    payload = strict_loads(line)
    assert payload["scored_seconds"] is None
    assert payload["features"]["altitude"] == {"std": None, "abs_bias": 1.5}
    assert payload["settling"] == [None]


def test_nested_values_are_kept():
    payload = decode("status", features={"altitude": {"std": 1.5, "abs_bias": 0.5}})
    assert payload["features"]["altitude"]["std"] == 1.5


def test_each_event_is_one_line_so_a_reader_can_split_on_newlines():
    line = encode("cohort", description="two\nlines")
    assert "\n" not in line
    assert strict_loads(line)["description"] == "two\nlines"


def test_emit_writes_one_line_to_stdout(capsys):
    emit("stopped", scored_seconds=12.0, given=3)
    out = capsys.readouterr().out
    assert out.endswith("\n")
    assert out.count("\n") == 1
    payload = strict_loads(out)
    assert payload["event"] == "stopped"
    assert payload["given"] == 3
