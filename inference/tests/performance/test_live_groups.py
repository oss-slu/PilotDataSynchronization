"""The live sidecar end to end: relay packets in, samples with targets and a group out."""

import csv
import queue
import re
import socket
import threading
import time
from datetime import datetime, timedelta, timezone

import pandas as pd
import pytest

from pilot_inference.capture.replay import replay
from pilot_inference.events import encode
from pilot_inference.performance.features import METRICS, compute_features
from pilot_inference.performance.live import LIVE_CSV_FIELDS, Instruction, LiveFlight, load_brief
from pilot_inference.performance.live_groups import (
    INSTRUCTION_FIELDS,
    RelayListener,
    STOP,
    CsvLog,
    instruction_row,
    instructions_path,
    main,
    now,
    record_samples,
    reference_cohort,
    status_line,
    status_payload,
)
from tests.listener_contract import assert_in_contract, strict_json

T0 = datetime(2026, 10, 26, 15, 0, tzinfo=timezone.utc)
HOLD = {"altitude": 3000.0, "heading": 270.0, "vertical_speed": 0.0, "airspeed": 100.0}


def at(seconds: float) -> datetime:
    return T0 + timedelta(seconds=seconds)


def wobbly_flight(n: int) -> pd.DataFrame:
    """n samples at 20 Hz wobbling round HOLD, with a heading that crosses north."""
    i = pd.Series(range(n), dtype=float)
    return pd.DataFrame(
        {
            "altitude": 3000.0 + 20.0 * (i % 7 - 3),
            "heading": (270.0 + 3.0 * (i % 5 - 2)) % 360.0,
            "vertical_speed": 50.0 * (i % 3 - 1),
            "velocity": 100.0 + (i % 4 - 1.5),
        }
    )


@pytest.fixture(scope="module")
def reference():
    groups, _ = reference_cohort(n_pilots=15, k=3, seed=0)
    return groups


def listening_socket() -> socket.socket:
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.bind(("127.0.0.1", 0))
    server.listen()
    return server


def test_replayed_packets_arrive_as_samples():
    samples: queue.Queue = queue.Queue()
    listener = RelayListener(listening_socket(), samples)
    listener.start()
    flight = wobbly_flight(25)

    replay(flight, "127.0.0.1", listener.port, hz=0)

    received = [samples.get(timeout=5) for _ in range(len(flight))]
    listener.close()
    assert [values["altitude"] for values, _ in received] == pytest.approx(flight["altitude"].tolist())
    assert [values["velocity"] for values, _ in received] == pytest.approx(flight["velocity"].tolist())
    # Columns the CSV lacks are sent as zero, so every sample is complete.
    assert all(values["g_force"] == 0.0 for values, _ in received)


def test_saved_flight_gives_the_live_features_offline(tmp_path):
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", dict(HOLD, heading=360.0))]
    flight = LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=2))
    log = CsvLog(tmp_path / "live.csv", LIVE_CSV_FIELDS)
    samples: queue.Queue = queue.Queue()
    recorder = threading.Thread(
        target=record_samples, args=(samples, flight, threading.Lock(), log), daemon=True
    )
    recorder.start()

    telemetry = wobbly_flight(200)
    telemetry[["roll", "pitch", "yaw", "g_force"]] = 0.0
    flight.instruct(at(0))
    for i, values in enumerate(telemetry.to_dict("records")):
        if i == 100:
            flight.instruct(at(i * 0.05))
        samples.put((values, at(i * 0.05)))
    samples.put(STOP)
    recorder.join(timeout=5)
    log.close()

    saved = pd.read_csv(tmp_path / "live.csv")
    assert list(saved.columns) == LIVE_CSV_FIELDS
    assert len(saved) == 200
    # Settling rows are saved with blank targets, so offline scoring skips them too.
    assert saved["target_heading"].isna().sum() == 2 * 40
    _, offline = compute_features(saved)
    live = flight.pilot_features()
    columns = [f"{m}_{s}" for m in METRICS for s in ("mad", "std", "bias", "abs_bias")]
    pd.testing.assert_frame_equal(offline[columns], live[columns], check_exact=False)


def test_status_waits_for_the_first_instruction(reference):
    flight = LiveFlight([Instruction("hold", dict(HOLD))], "p1", "f1")
    assert "Waiting for the first instruction" in status_line(flight, reference, 60, at(0))


def test_status_says_settling_until_scoring_starts(reference):
    flight = LiveFlight([Instruction("hold", dict(HOLD))], "p1", "f1", settle=timedelta(seconds=30))
    flight.instruct(at(0))
    line = status_line(flight, reference, 60, at(10))
    assert "instruction 1/1 (settling)" in line
    assert "nothing scored yet" in line


def test_status_names_a_group_only_after_enough_scored_time(reference):
    flight = LiveFlight([Instruction("hold", dict(HOLD))], "p1", "f1", settle=timedelta(0))
    flight.instruct(at(0))
    telemetry = wobbly_flight(2000)
    telemetry[["roll", "pitch", "yaw", "g_force"]] = 0.0
    rows = telemetry.to_dict("records")
    for i, values in enumerate(rows[:400]):
        flight.add_sample(values, at(i * 0.05))
    assert "provisional" in status_line(flight, reference, 60, at(20))

    for i, values in enumerate(rows[400:], start=400):
        flight.add_sample(values, at(i * 0.05))
    line = status_line(flight, reference, 60, at(100))
    expected = reference.assign(flight.pilot_features())["group"].iloc[0]
    assert f"group {expected} |" in line


def test_instructions_are_logged_with_their_targets(tmp_path):
    flight = LiveFlight([Instruction("hold 270", dict(HOLD))], "p1", "f1")
    instruction = flight.instruct(at(0))
    row = instruction_row(flight, instruction, at(0))
    assert row["number"] == 1
    assert row["instruction"] == "hold 270"
    assert row["target_heading"] == 270.0
    assert instructions_path(tmp_path / "live.csv").name == "live_instructions.csv"


def test_a_busy_port_stops_before_anything_is_written(tmp_path):
    # Held the way the capture logger holds it.
    occupant = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    occupant.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    occupant.bind(("127.0.0.1", 0))
    occupant.listen()
    port = occupant.getsockname()[1]
    brief = tmp_path / "brief.csv"
    brief.write_text("instruction,heading,altitude,airspeed,vertical_speed\nhold,270,3000,100,0\n")
    csv_path = tmp_path / "live.csv"

    with pytest.raises(SystemExit) as stopped:
        main(["--brief", str(brief), "--port", str(port), "--csv", str(csv_path)])
    occupant.close()

    assert f"Port {port}" in str(stopped.value)
    assert "data_logger" in str(stopped.value)
    assert not csv_path.exists()
    assert not instructions_path(csv_path).exists()


def test_a_garbled_connection_does_not_stop_the_next_one():
    samples: queue.Queue = queue.Queue()
    listener = RelayListener(listening_socket(), samples)
    listener.start()
    port = listener.port

    with socket.create_connection(("127.0.0.1", port)) as garbled:
        garbled.sendall(b"\xff\xfe not utf-8\r\n")
    replay(wobbly_flight(3), "127.0.0.1", port, hz=0)

    received = [samples.get(timeout=5) for _ in range(3)]
    listener.close()
    assert len(received) == 3


def test_status_names_the_factors_still_settling(reference):
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", {"heading": 360.0})]
    flight = LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=10))
    flight.instruct(at(0))
    flight.instruct(at(20))
    line = status_line(flight, reference, 60, at(25))
    assert "instruction 2/2 (settling heading)" in line


def test_a_logged_instruction_carries_its_unchanged_targets(tmp_path):
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", {"heading": 360.0})]
    flight = LiveFlight(brief, "p1", "f1")
    flight.instruct(at(0))
    turn = flight.instruct(at(20))
    row = instruction_row(flight, turn, at(20))
    assert row["target_heading"] == 360.0
    assert row["target_altitude"] == 3000.0


def log_flight(log: CsvLog, flight: LiveFlight, telemetry: pd.DataFrame) -> None:
    flight.instruct(at(0))
    for i, values in enumerate(telemetry.to_dict("records")):
        log.write(flight.add_sample(values, at(i * 0.05)))


def test_an_appended_csv_still_gives_each_flight_its_live_features(tmp_path):
    telemetry = wobbly_flight(120)
    telemetry[["roll", "pitch", "yaw", "g_force"]] = 0.0
    log = CsvLog(tmp_path / "live.csv", LIVE_CSV_FIELDS)
    earlier = LiveFlight([Instruction("hold", dict(HOLD, altitude=2000.0))], "p1", "f1", timedelta(0))
    log_flight(log, earlier, telemetry)
    later = LiveFlight([Instruction("hold", dict(HOLD))], "p1", "f2", timedelta(0))
    log_flight(log, later, telemetry)
    log.close()

    offline, _ = compute_features(pd.read_csv(tmp_path / "live.csv"))
    columns = [f"{m}_{s}" for m in METRICS for s in ("mad", "std", "bias", "abs_bias")]
    # The pilot's offline features average both flights; the flight's own row is the live one.
    pd.testing.assert_frame_equal(
        offline.loc[offline["flight_id"] == "f2", columns].reset_index(drop=True),
        later.pilot_features()[columns],
        check_exact=False,
    )


def test_a_group_stays_named_while_one_factor_settles(reference):
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", {"heading": 360.0})]
    flight = LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=30))
    flight.instruct(at(0))
    # 100 s of flying, 70 s of it scored once the first settle window ends.
    telemetry = wobbly_flight(2000)
    telemetry[["roll", "pitch", "yaw", "g_force"]] = 0.0
    for i, values in enumerate(telemetry.to_dict("records")):
        flight.add_sample(values, at(i * 0.05))
    flight.instruct(at(100))
    line = status_line(flight, reference, 60, at(105))
    assert "(settling heading)" in line
    assert "provisional" not in line
    assert "group " in line


def test_closing_the_listener_stops_a_connected_relay():
    samples: queue.Queue = queue.Queue()
    listener = RelayListener(listening_socket(), samples)
    listener.start()

    def stream_until_cut_off():
        try:
            replay(wobbly_flight(100_000), "127.0.0.1", listener.port, 200)
        except ConnectionError:
            pass  # what the relay sees when the sidecar closes

    relay = threading.Thread(target=stream_until_cut_off, daemon=True)
    relay.start()
    samples.get(timeout=5)  # the relay is connected and streaming

    listener.close()
    queued = samples.qsize()
    relay.join(timeout=5)
    # Nothing arrives once close() returns, even though the relay was still sending.
    assert samples.qsize() == queued
    assert not relay.is_alive()


def test_closing_the_listener_with_no_relay_returns():
    listener = RelayListener(listening_socket(), queue.Queue())
    listener.start()
    closer = threading.Thread(target=listener.close, daemon=True)
    closer.start()
    closer.join(timeout=5)
    assert not closer.is_alive()


FOUR_STEP_BRIEF = """instruction,heading,altitude,airspeed,vertical_speed
hold 270,270,3000,100,0
climb 4000,,4000,,
turn 360,360,,,
descend 3000,,3000,,
"""


def flown_halfway(tmp_path, flight_id="f1"):
    """A brief of four and an instructions file holding the first two, the second given 10 s ago."""
    brief_path = tmp_path / "brief.csv"
    brief_path.write_text(FOUR_STEP_BRIEF)
    csv_path = tmp_path / "live.csv"
    flight = LiveFlight(load_brief(brief_path), "p1", flight_id)
    log = CsvLog(instructions_path(csv_path), INSTRUCTION_FIELDS)
    for seconds_ago in (60, 10):
        given_at = now() - timedelta(seconds=seconds_ago)
        log.write(instruction_row(flight, flight.instruct(given_at), given_at))
    log.close()
    return brief_path, csv_path


def run_live_groups(monkeypatch, brief_path, csv_path, flight_id, typed, *extra):
    """main() with `typed` as the lines entered at the console; a callable is called for its line."""
    lines = iter(typed)

    def read():
        line = next(lines)
        return line() if callable(line) else line

    monkeypatch.setattr("builtins.input", read)
    main(["--brief", str(brief_path), "--port", "0", "--csv", str(csv_path),
          "--pilot-id", "p1", "--flight-id", flight_id, "--interval", "3600", *extra])


def logged_instructions(csv_path, flight_id):
    with instructions_path(csv_path).open(newline="", encoding="utf-8") as handle:
        return [row for row in csv.DictReader(handle) if row["flight_id"] == flight_id]


def test_a_restart_with_the_same_flight_id_resumes_the_brief(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["", "q"])

    out = capsys.readouterr().out
    assert "Resuming flight f1 after instruction 2/4: climb 4000" in out
    # The climb's settle window, 30 s from 10 s ago, is still running.
    assert re.search(r"altitude scored again in (19|20)s", out)
    assert out.index("next: turn 360") < out.index("Instruction 3/4 given")
    rows = logged_instructions(csv_path, "f1")
    assert [row["number"] for row in rows] == ["1", "2", "3"]
    assert rows[2]["instruction"] == "turn 360"
    # The turn keeps the climb's altitude and the first instruction's airspeed.
    assert rows[2]["target_heading"] == "360.000000"
    assert rows[2]["target_altitude"] == "4000.000000"
    assert rows[2]["target_airspeed"] == "100.000000"


def test_a_new_flight_id_starts_the_brief_from_the_top(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", ["", "q"])

    out = capsys.readouterr().out
    assert "Resuming" not in out
    assert "next: hold 270" in out
    assert [row["instruction"] for row in logged_instructions(csv_path, "f2")] == ["hold 270"]
    assert len(logged_instructions(csv_path, "f1")) == 2


def test_resuming_with_a_different_brief_is_refused(tmp_path, monkeypatch):
    brief_path, csv_path = flown_halfway(tmp_path)
    brief_path.write_text(FOUR_STEP_BRIEF.replace("climb 4000,,4000", "climb 5000,,5000"))

    with pytest.raises(SystemExit) as refused:
        run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["q"])

    assert "f1" in str(refused.value)
    assert "climb 4000" in str(refused.value)
    assert len(logged_instructions(csv_path, "f1")) == 2


def test_resuming_with_a_brief_whose_targets_changed_is_refused(tmp_path, monkeypatch):
    brief_path, csv_path = flown_halfway(tmp_path)
    brief_path.write_text(FOUR_STEP_BRIEF.replace("climb 4000,,4000", "climb 4000,,4500"))

    with pytest.raises(SystemExit) as refused:
        run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["q"])

    assert "altitude" in str(refused.value)
    assert len(logged_instructions(csv_path, "f1")) == 2


# --- The status as data (docs/adr/0005) -------------------------------------
#
# status_payload is what both the console line and the relay's window are made
# from, so the two cannot drift apart.


def decoded(payload: dict) -> dict:
    """The payload as the relay receives it, in a shape the relay is tested against."""
    event = strict_json(encode("status", at=now().isoformat(), **payload))
    assert_in_contract(event)
    return event


def test_the_status_waits_for_the_first_instruction(reference):
    flight = LiveFlight([Instruction("hold", dict(HOLD))], "p1", "f1")
    payload = decoded(status_payload(flight, reference, 60, at(0)))
    assert payload["state"] == "waiting"
    assert (payload["given"], payload["total"]) == (0, 1)


def test_the_status_names_every_factor_settling_before_anything_is_scored(reference):
    flight = LiveFlight([Instruction("hold", dict(HOLD))], "p1", "f1", settle=timedelta(seconds=30))
    flight.instruct(at(0))
    payload = decoded(status_payload(flight, reference, 60, at(10)))
    assert payload["state"] == "nothing_scored"
    assert (payload["given"], payload["total"]) == (1, 1)
    assert sorted(payload["settling"]) == sorted(METRICS)
    assert payload["settling_all"] is True
    assert payload["group"] is None
    assert payload["position"] is None


def test_the_status_names_only_the_factors_still_settling(reference):
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", {"heading": 360.0})]
    flight = LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=10))
    flight.instruct(at(0))
    flight.instruct(at(20))
    payload = decoded(status_payload(flight, reference, 60, at(25)))
    assert payload["settling"] == ["heading"]
    assert payload["settling_all"] is False


def test_the_status_gives_a_group_only_after_enough_scored_time(reference):
    flight = LiveFlight([Instruction("hold", dict(HOLD))], "p1", "f1", settle=timedelta(0))
    flight.instruct(at(0))
    telemetry = wobbly_flight(2000)
    telemetry[["roll", "pitch", "yaw", "g_force"]] = 0.0
    rows = telemetry.to_dict("records")
    for i, values in enumerate(rows[:400]):
        flight.add_sample(values, at(i * 0.05))

    early = decoded(status_payload(flight, reference, 60, at(20)))
    assert early["state"] == "scoring"
    assert early["provisional"] is True
    assert early["group"] is None
    assert early["min_scored"] == 60
    assert 15 < early["scored_seconds"] < 25
    assert set(early["features"]) == set(METRICS)
    assert set(early["features"]["altitude"]) == {"std", "abs_bias"}
    # Every factor has something scored, so the pilot is on the map before a group is named.
    drawn = reference.position(flight.pilot_features())
    assert early["position"] == {
        "x": pytest.approx(drawn["x"].iloc[0]),
        "y": pytest.approx(drawn["y"].iloc[0]),
    }

    for i, values in enumerate(rows[400:], start=400):
        flight.add_sample(values, at(i * 0.05))
    late = decoded(status_payload(flight, reference, 60, at(100)))
    pilots = flight.pilot_features()
    assert late["provisional"] is False
    assert late["group"] == int(reference.assign(pilots)["group"].iloc[0])
    assert late["features"]["altitude"]["std"] == pytest.approx(pilots["altitude_std"].iloc[0])
    assert late["features"]["heading"]["abs_bias"] == pytest.approx(
        pilots["heading_abs_bias"].iloc[0]
    )


def test_a_factor_with_nothing_scored_is_null_and_keeps_the_group_provisional(reference):
    # The turn comes just before the hold's settle window ends, so heading has
    # settled ever since while the other factors have scored for 29 s.
    brief = [Instruction("hold 270", dict(HOLD)), Instruction("turn 360", {"heading": 360.0})]
    flight = LiveFlight(brief, "p1", "f1", settle=timedelta(seconds=30))
    flight.instruct(at(0))
    flight.instruct(at(29))
    telemetry = wobbly_flight(1180)
    telemetry[["roll", "pitch", "yaw", "g_force"]] = 0.0
    for i, values in enumerate(telemetry.to_dict("records")):
        flight.add_sample(values, at(i * 0.05))

    payload = decoded(status_payload(flight, reference, 20, at(59)))
    assert payload["features"]["altitude"]["std"] is not None
    assert payload["features"]["heading"] == {"std": None, "abs_bias": None}
    assert payload["provisional"] is True
    assert payload["group"] is None
    assert payload["position"] is None


# --- --json: what the relay reads (docs/adr/0005) ---------------------------


def events(out: str) -> list[dict]:
    """Every stdout line as an event. Fails on any line that is not one the relay is tested against."""
    parsed = [strict_json(line) for line in out.splitlines()]
    for event in parsed:
        assert isinstance(event, dict) and "event" in event and event["v"] == 1, event
        assert_in_contract(event)
    return parsed


def kinds(parsed: list[dict]) -> list[str]:
    return [event["event"] for event in parsed]


def only(parsed: list[dict], kind: str) -> dict:
    matching = [event for event in parsed if event["event"] == kind]
    assert len(matching) == 1, kinds(parsed)
    return matching[0]


def test_with_json_stdout_carries_events_and_nothing_else(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", ["", "q"], "--json")

    parsed = events(capsys.readouterr().out)
    assert kinds(parsed) == ["fitting", "cohort", "started", "instruction", "stopped"]


def test_the_started_event_says_where_the_relay_should_mirror_to(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", ["q"], "--json")

    started = only(events(capsys.readouterr().out), "started")
    # --port 0 lets the system choose, so the event must carry the port it chose.
    assert started["port"] > 0
    assert started["pilot_id"] == "p1"
    assert started["flight_id"] == "f2"
    assert started["csv"] == str(csv_path)
    assert started["instructions_csv"] == str(instructions_path(csv_path))
    assert started["total"] == 4
    assert started["next"] == "hold 270"
    assert started["unnamed_pilot"] is False


def test_the_cohort_events_say_how_the_groups_were_fitted(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", ["q"], "--json")

    parsed = events(capsys.readouterr().out)
    fitting = only(parsed, "fitting")
    assert (fitting["k"], fitting["cohort_pilots"], fitting["seed"]) == (3, 15, 0)
    cohort = only(parsed, "cohort")
    assert 0 <= cohort["agreement"] <= 1
    assert "group 0" in cohort["description"]
    # The group map: every synthetic pilot of the reference cohort, with its group.
    reference, _ = reference_cohort(n_pilots=15, k=3, seed=0)
    expected = reference.map()
    assert [p["pilot_id"] for p in cohort["pilots"]] == expected["pilot_id"].tolist()
    assert [p["group"] for p in cohort["pilots"]] == expected["group"].tolist()
    assert [p["x"] for p in cohort["pilots"]] == pytest.approx(expected["x"].tolist())
    assert [p["y"] for p in cohort["pilots"]] == pytest.approx(expected["y"].tolist())


def test_an_instruction_event_says_what_was_given_and_what_is_next(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", ["", "q"], "--json")

    given = only(events(capsys.readouterr().out), "instruction")
    assert (given["given"], given["total"]) == (1, 4)
    assert given["text"] == "hold 270"
    assert given["next"] == "climb 4000"
    # The first instruction sets every target, so every factor settles for the default 30 s.
    assert given["settling"] == {metric: 30 for metric in METRICS}
    assert given["targets"] == {
        "altitude": 3000.0, "heading": 270.0, "vertical_speed": 0.0, "airspeed": 100.0
    }


def test_a_resumed_flight_says_where_it_carries_on(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["", "q"], "--json")

    parsed = events(capsys.readouterr().out)
    assert kinds(parsed) == ["fitting", "cohort", "started", "resumed", "instruction", "stopped"]
    resumed = only(parsed, "resumed")
    assert (resumed["given"], resumed["total"]) == (2, 4)
    assert resumed["text"] == "climb 4000"
    assert resumed["next"] == "turn 360"
    # The climb's settle window, 30 s from 10 s ago, is still running.
    assert set(resumed["settling"]) == {"altitude"}
    assert resumed["settling"]["altitude"] in (19, 20)
    # The Targets in force: the climb's altitude, the rest carried over from the hold.
    assert resumed["targets"] == {
        "altitude": 4000.0, "heading": 270.0, "vertical_speed": 0.0, "airspeed": 100.0
    }
    given = only(parsed, "instruction")
    assert (given["given"], given["text"], given["next"]) == (3, "turn 360", "descend 3000")
    assert given["targets"]["heading"] == 360.0
    assert given["targets"]["altitude"] == 4000.0


def test_running_out_of_brief_is_reported_and_is_not_an_error(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["", "", "", "q"], "--json")

    parsed = events(capsys.readouterr().out)
    assert kinds(parsed)[-3:] == ["instruction", "exhausted", "stopped"]
    assert [e["next"] for e in parsed if e["event"] == "instruction"] == ["descend 3000", None]
    assert "error" not in kinds(parsed)
    stopped = only(parsed, "stopped")
    assert stopped["given"] == 4
    assert stopped["scored_seconds"] == 0


def test_a_refused_resume_is_an_error_event_and_still_exits(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)
    brief_path.write_text(FOUR_STEP_BRIEF.replace("climb 4000,,4000", "climb 5000,,5000"))

    with pytest.raises(SystemExit) as refused:
        run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["q"], "--json")

    assert refused.value.code not in (0, None)
    error = only(events(capsys.readouterr().out), "error")
    assert "climb 4000" in error["message"]


def test_a_busy_port_is_an_error_event_and_still_exits(tmp_path, capsys):
    occupant = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    occupant.bind(("127.0.0.1", 0))
    occupant.listen()
    port = occupant.getsockname()[1]
    brief = tmp_path / "brief.csv"
    brief.write_text("instruction,heading,altitude,airspeed,vertical_speed\nhold,270,3000,100,0\n")

    with pytest.raises(SystemExit):
        main(["--brief", str(brief), "--port", str(port), "--csv", str(tmp_path / "live.csv"),
              "--json"])
    occupant.close()

    error = only(events(capsys.readouterr().out), "error")
    assert f"Port {port}" in error["message"]


def test_the_relay_connecting_and_leaving_are_events(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)
    seen: list[dict] = []

    def wait_for(predicate) -> None:
        deadline = time.monotonic() + 5
        while not any(predicate(e) for e in seen):
            assert time.monotonic() < deadline, kinds(seen)
            time.sleep(0.02)
            seen.extend(events(capsys.readouterr().out))

    def connect_and_leave() -> str:
        """Connect as the relay's mirror does, then disconnect, before typing q."""
        seen.extend(events(capsys.readouterr().out))
        port = only(seen, "started")["port"]
        relay = socket.create_connection(("127.0.0.1", port))
        wait_for(lambda e: e["event"] == "relay" and e["state"] == "connected")
        relay.close()
        wait_for(lambda e: e["event"] == "relay" and e["state"] == "disconnected")
        return "q"

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", [connect_and_leave], "--json")

    seen.extend(events(capsys.readouterr().out))
    assert [e["state"] for e in seen if e["event"] == "relay"] == ["connected", "disconnected"]
    connected = next(e for e in seen if e["event"] == "relay")
    assert connected["address"].startswith("127.0.0.1:")
    assert kinds(seen)[-1] == "stopped"


def test_without_json_the_console_reads_as_before(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", ["", "q"])

    out = capsys.readouterr().out
    assert not any(line.startswith("{") for line in out.splitlines())
    assert "Fitting 3 groups on 15 synthetic pilots (seed 0)..." in out
    assert "Pilot p1, flight f2" in out
    assert "Instruction 1/4 given: hold 270" in out
    assert "Stopped. 0s scored over 1 instruction(s)." in out


# --- Callouts over --json (#294) ----------------------------------------------
#
# The relay sends a typed Callout on stdin as `callout <time> <text>`, where the
# time is when it started being spoken, then `confirm` or `dismiss`. `hold` at
# the Callout's start keeps Samples from being scored until it is confirmed or
# dismissed, so a backdated Instruction is scored exactly. Terms: GLOSSARY.md.


def spoken(seconds_ago: float = 0.0) -> str:
    return (now() - timedelta(seconds=seconds_ago)).isoformat(timespec="milliseconds")


def test_a_matching_callout_is_proposed_then_given_when_it_was_spoken(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)
    when = spoken(5)
    callout = "fly heading two seven zero, maintain three thousand"

    run_live_groups(
        monkeypatch, brief_path, csv_path, "f2", [f"callout {when} {callout}", "confirm", "q"], "--json"
    )

    parsed = events(capsys.readouterr().out)
    assert kinds(parsed) == ["fitting", "cohort", "started", "proposed", "instruction", "stopped"]
    proposed = only(parsed, "proposed")
    assert proposed["callout"] == callout
    assert proposed["at"] == when
    assert proposed["targets"] == {"heading": 270.0, "altitude": 3000.0}
    assert proposed["matches"] is True
    assert proposed["text"] == "hold 270"
    assert proposed["can_confirm"] is True
    given = only(parsed, "instruction")
    assert (given["given"], given["text"]) == (1, "hold 270")
    assert given["callout"] == callout
    assert given["off_brief"] is False
    # Settling since the words, 5 s ago, not since the confirm.
    assert all(seconds in (25, 26) for seconds in given["settling"].values()), given["settling"]
    row = logged_instructions(csv_path, "f2")[0]
    assert row["timestamp"] == when
    assert row["callout"] == callout
    assert row["off_brief"] == "false"


def test_an_off_brief_callout_is_given_in_place_of_the_next_step(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f1",
        [f"callout {spoken()} turn left heading two five zero", "confirm", "q"],
        "--json",
    )

    parsed = events(capsys.readouterr().out)
    proposed = only(parsed, "proposed")
    assert proposed["matches"] is False
    assert proposed["text"] == "turn left heading two five zero"
    assert proposed["next"] == "turn 360"
    given = only(parsed, "instruction")
    assert (given["given"], given["off_brief"]) == (3, True)
    assert given["text"] == "turn left heading two five zero"
    # The climb's altitude carries over; the Brief moves past the turn it replaced.
    assert given["targets"]["heading"] == 250.0
    assert given["targets"]["altitude"] == 4000.0
    assert given["next"] == "descend 3000"
    row = logged_instructions(csv_path, "f1")[2]
    assert row["instruction"] == "turn left heading two five zero"
    assert row["callout"] == "turn left heading two five zero"
    assert row["off_brief"] == "true"
    assert row["target_heading"] == "250.000000"


def test_a_callout_naming_no_target_is_not_understood(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f1", [f"callout {spoken()} roger", "q"], "--json")

    parsed = events(capsys.readouterr().out)
    assert only(parsed, "not_understood")["callout"] == "roger"
    assert "proposed" not in kinds(parsed)
    assert "instruction" not in kinds(parsed)


def test_a_callout_without_a_time_was_spoken_now(tmp_path, monkeypatch, capsys):
    """Typed at the console by hand, a Callout needs no time."""
    brief_path, csv_path = flown_halfway(tmp_path)
    before = now()

    run_live_groups(
        monkeypatch, brief_path, csv_path, "f1", ["callout turn left heading two five zero", "q"], "--json"
    )

    proposed = only(events(capsys.readouterr().out), "proposed")
    assert proposed["callout"] == "turn left heading two five zero"
    assert before <= datetime.fromisoformat(proposed["at"]) <= now()


def test_a_dismissed_callout_gives_nothing(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f1",
        [f"callout {spoken()} turn left heading two five zero", "dismiss", "confirm", "q"],
        "--json",
    )

    parsed = events(capsys.readouterr().out)
    assert "proposed" in kinds(parsed)
    assert "instruction" not in kinds(parsed)
    assert len(logged_instructions(csv_path, "f1")) == 2


def test_the_first_instruction_cannot_be_an_off_brief_callout(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f2",
        [f"callout {spoken()} turn left heading two five zero", "confirm", "q"],
        "--json",
    )

    parsed = events(capsys.readouterr().out)
    assert only(parsed, "proposed")["can_confirm"] is False
    assert "instruction" not in kinds(parsed)
    assert logged_instructions(csv_path, "f2") == []


def test_the_button_records_no_callout(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(monkeypatch, brief_path, csv_path, "f2", ["", "q"], "--json")

    given = only(events(capsys.readouterr().out), "instruction")
    assert given["callout"] is None
    assert given["off_brief"] is False
    row = logged_instructions(csv_path, "f2")[0]
    assert (row["callout"], row["off_brief"]) == ("", "false")


def test_a_restart_replays_an_off_brief_instruction_as_logged(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)
    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f1",
        [f"callout {spoken()} turn left heading two five zero", "confirm", "q"],
        "--json",
    )
    capsys.readouterr()

    run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["", "q"], "--json")

    parsed = events(capsys.readouterr().out)
    resumed = only(parsed, "resumed")
    assert (resumed["given"], resumed["text"]) == (3, "turn left heading two five zero")
    assert resumed["targets"]["heading"] == 250.0
    given = only(parsed, "instruction")
    assert (given["given"], given["text"]) == (4, "descend 3000")


# Holding Samples while a Callout waits.


def data_rows(csv_path) -> list[dict]:
    with csv_path.open(newline="", encoding="utf-8") as handle:
        return list(csv.DictReader(handle))


def wait_for_rows(csv_path, count: int) -> list[dict]:
    deadline = time.monotonic() + 10
    while len(rows := data_rows(csv_path)) < count:
        assert time.monotonic() < deadline, f"{len(rows)} of {count} rows written"
        time.sleep(0.05)
    return rows


class Sidecar:
    """The events a running main() has written so far, read as lines are typed."""

    def __init__(self, capsys):
        self.capsys = capsys
        self.seen: list[dict] = []

    def read(self) -> list[dict]:
        self.seen.extend(events(self.capsys.readouterr().out))
        return self.seen

    def port(self) -> int:
        return only(self.read(), "started")["port"]


def test_samples_wait_while_a_callout_does_and_are_scored_against_it(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)
    sidecar = Sidecar(capsys)
    started_speaking = {}

    def hold() -> str:
        started_speaking["at"] = spoken()
        return "hold"

    def fly_while_typing() -> str:
        replay(wobbly_flight(20), "127.0.0.1", sidecar.port(), hz=0)
        time.sleep(0.5)
        assert data_rows(csv_path) == [], "Samples were scored while the Callout waited"
        return f"callout {started_speaking['at']} turn right heading three six zero"

    def written() -> str:
        wait_for_rows(csv_path, 20)
        return "q"

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f2",
        ["", hold, fly_while_typing, "confirm", written],
        "--json",
        "--settle",
        "0",
    )

    rows = data_rows(csv_path)
    assert len(rows) == 20
    # Flown after the words, so judged against the turn they asked for, not heading 270.
    assert {row["target_heading"] for row in rows} == {"360.000000"}


def test_dismissing_releases_the_held_samples_against_the_instruction_in_force(
    tmp_path, monkeypatch, capsys
):
    brief_path, csv_path = flown_halfway(tmp_path)
    sidecar = Sidecar(capsys)

    def fly_while_typing() -> str:
        replay(wobbly_flight(20), "127.0.0.1", sidecar.port(), hz=0)
        time.sleep(0.5)
        assert data_rows(csv_path) == []
        return f"callout {spoken()} turn right heading three six zero"

    def written() -> str:
        wait_for_rows(csv_path, 20)
        return "q"

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f2",
        ["", "hold", fly_while_typing, "dismiss", written],
        "--json",
        "--settle",
        "0",
    )

    assert {row["target_heading"] for row in data_rows(csv_path)} == {"270.000000"}


def test_a_hold_ends_by_itself_after_the_limit(tmp_path, monkeypatch, capsys):
    """A Callout started and forgotten must not pause scoring for the rest of the Flight."""
    brief_path, csv_path = flown_halfway(tmp_path)
    sidecar = Sidecar(capsys)

    def fly() -> str:
        replay(wobbly_flight(20), "127.0.0.1", sidecar.port(), hz=0)
        wait_for_rows(csv_path, 20)
        return "q"

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f2",
        ["", "hold", fly],
        "--json",
        "--settle",
        "0",
        "--hold-limit",
        "0.5",
    )

    assert {row["target_heading"] for row in data_rows(csv_path)} == {"270.000000"}


def test_a_callout_typed_before_the_last_instruction_is_logged_after_it(tmp_path, monkeypatch, capsys):
    """Typing began, Give instruction was pressed, then the Callout was confirmed."""
    brief_path, csv_path = flown_halfway(tmp_path)
    typing_began = spoken(2)

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f2",
        ["", f"callout {typing_began} turn left heading two five zero", "confirm", "q"],
        "--json",
    )

    first, second = logged_instructions(csv_path, "f2")
    # The instructions file stays in the order they took effect.
    assert datetime.fromisoformat(second["timestamp"]) >= datetime.fromisoformat(first["timestamp"])


# The Flight's log: stderr, which the relay writes to <flight id>.log. Target
# changes are kept there in words, for whoever reads the log by hand later.


def stderr_lines(capsys) -> list[str]:
    return capsys.readouterr().err.splitlines()


def line_with(lines: list[str], *parts: str) -> str:
    matching = [line for line in lines if all(part in line for part in parts)]
    assert matching, f"no log line with {parts}:\n" + "\n".join(lines)
    return matching[0]


def test_the_log_says_which_targets_each_instruction_changed(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f1",
        [f"callout {spoken(1)} turn left heading two five zero", "confirm", "", "q"],
        "--json",
    )

    lines = stderr_lines(capsys)
    off_brief = line_with(lines, "Instruction 3/4", "turn left heading two five zero", "Off-Brief")
    assert "heading 270 -> 250" in off_brief
    assert "altitude" not in off_brief, "only what changed"
    assert '"turn left heading two five zero"' in off_brief, "the Callout as typed"
    button = line_with(lines, "Instruction 4/4", "descend 3000")
    assert "altitude 4000 -> 3000" in button
    assert "Off-Brief" not in button
    # Each line says when it was written.
    assert off_brief.startswith("[")


def test_the_log_keeps_proposals_dismissals_and_holds(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f1",
        [
            "hold",
            f"callout {spoken()} roger",
            f"callout {spoken()} turn left heading two five zero",
            "dismiss",
            "q",
        ],
        "--json",
    )

    lines = stderr_lines(capsys)
    line_with(lines, "Holding Samples")
    line_with(lines, "Not understood", '"roger"')
    line_with(lines, "Proposed", '"turn left heading two five zero"', "Off-Brief")
    line_with(lines, "Dismissed", '"turn left heading two five zero"')
    line_with(lines, "Released")


def test_the_log_says_when_a_hold_ran_out(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)

    def wait_past_the_limit() -> str:
        time.sleep(0.8)
        return "q"

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f1",
        ["hold", wait_past_the_limit],
        "--json",
        "--hold-limit",
        "0.3",
    )

    line_with(stderr_lines(capsys), "Released", "limit")


def test_the_log_keeps_when_a_late_callout_was_spoken_and_when_it_took_effect(
    tmp_path, monkeypatch, capsys
):
    brief_path, csv_path = flown_halfway(tmp_path)
    typing_began = spoken(2)

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f2",
        ["", f"callout {typing_began} turn left heading two five zero", "confirm", "q"],
        "--json",
    )

    given = logged_instructions(csv_path, "f2")[1]["timestamp"]
    line = line_with(stderr_lines(capsys), "Instruction 2/4")
    local = lambda iso: datetime.fromisoformat(iso).astimezone().strftime("%H:%M:%S")
    assert f"spoken {local(typing_began)}" in line
    assert f"given from {local(given)}" in line


def test_a_callout_not_understood_stops_holding_the_samples(tmp_path, monkeypatch, capsys):
    """Nothing is left to confirm or dismiss, so scoring must not wait for the hold limit."""
    brief_path, csv_path = flown_halfway(tmp_path)
    sidecar = Sidecar(capsys)

    def fly() -> str:
        replay(wobbly_flight(20), "127.0.0.1", sidecar.port(), hz=0)
        wait_for_rows(csv_path, 20)
        return "q"

    run_live_groups(
        monkeypatch,
        brief_path,
        csv_path,
        "f2",
        ["", "hold", f"callout {spoken()} roger", fly],
        "--json",
        "--settle",
        "0",
    )

    assert len(data_rows(csv_path)) == 20


def test_the_log_says_when_stopping_released_a_hold(tmp_path, monkeypatch, capsys):
    brief_path, csv_path = flown_halfway(tmp_path)
    port = {}

    def fly_while_typing() -> str:
        port["n"] = only(events(capsys.readouterr().out), "started")["port"]
        replay(wobbly_flight(5), "127.0.0.1", port["n"], hz=0)
        time.sleep(0.5)
        return "q"

    run_live_groups(
        monkeypatch, brief_path, csv_path, "f2", ["", "hold", fly_while_typing], "--json"
    )

    line_with(stderr_lines(capsys), "Released 5 held Samples")
    assert len(data_rows(csv_path)) == 5


def test_an_instructions_file_from_before_callouts_is_refused_with_a_remedy(tmp_path, monkeypatch):
    brief_path = tmp_path / "brief.csv"
    brief_path.write_text(FOUR_STEP_BRIEF)
    csv_path = tmp_path / "live.csv"
    old_columns = [c for c in INSTRUCTION_FIELDS if c not in ("callout", "off_brief")]
    instructions_path(csv_path).write_text(",".join(old_columns) + "\n", encoding="utf-8")

    with pytest.raises(SystemExit) as refused:
        run_live_groups(monkeypatch, brief_path, csv_path, "f1", ["q"])

    message = str(refused.value)
    assert str(instructions_path(csv_path)) in message
    assert "callout" in message
