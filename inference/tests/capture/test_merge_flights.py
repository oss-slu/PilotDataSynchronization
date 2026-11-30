"""Rebuilding all_flights.csv from the per-Flight files (#290)."""

import pytest

from pilot_inference.capture.data_logger import CSV_FIELDS, TELEMETRY_FIELDS, WEATHER_FIELDS
from pilot_inference.capture.merge_flights import main, merge_flights

HEADER = "timestamp,pilot_id,flight_id,altitude\n"
F1 = HEADER + "2026-11-29T20:05:00.000Z,007,F1,1200.50\n2026-11-29T20:05:00.050Z,007,F1,1201.00\n"
F2 = HEADER + "2026-11-29T21:00:00.000Z,P02,F2,900\n"


def make_flights(tmp_path):
    flights = tmp_path / "flights"
    flights.mkdir()
    (flights / "F2.csv").write_text(F2, encoding="utf-8")
    (flights / "F1.csv").write_text(F1, encoding="utf-8")
    # The logger's output log sits beside its CSV and is not a Flight.
    (flights / "F1.log").write_text("Listening for relay telemetry\n", encoding="utf-8")
    return flights


def test_every_flight_is_stacked_under_one_header_exactly_as_written(tmp_path):
    flights = make_flights(tmp_path)
    output = tmp_path / "all_flights.csv"

    written = merge_flights(flights, output)

    assert written == 3
    # File-name order, one header, values untouched ("007" and "1200.50").
    assert output.read_text(encoding="utf-8").splitlines() == [
        "timestamp,pilot_id,flight_id,altitude",
        "2026-11-29T20:05:00.000Z,007,F1,1200.50",
        "2026-11-29T20:05:00.050Z,007,F1,1201.00",
        "2026-11-29T21:00:00.000Z,P02,F2,900",
    ]


def test_the_per_flight_files_are_left_untouched(tmp_path):
    flights = make_flights(tmp_path)

    merge_flights(flights, tmp_path / "all_flights.csv")

    assert (flights / "F1.csv").read_text(encoding="utf-8") == F1
    assert (flights / "F2.csv").read_text(encoding="utf-8") == F2
    assert sorted(p.name for p in flights.iterdir()) == ["F1.csv", "F1.log", "F2.csv"]


def test_rebuilding_replaces_the_merged_file_rather_than_adding_to_it(tmp_path):
    flights = make_flights(tmp_path)
    output = tmp_path / "all_flights.csv"

    merge_flights(flights, output)
    merge_flights(flights, output)

    assert len(output.read_text(encoding="utf-8").splitlines()) == 4


def test_a_flight_with_different_columns_is_an_error_and_the_old_merge_survives(tmp_path):
    flights = make_flights(tmp_path)
    output = tmp_path / "all_flights.csv"
    output.write_text("previous merge\n", encoding="utf-8")
    (flights / "F3.csv").write_text("timestamp,altitude\nx,1\n", encoding="utf-8")

    with pytest.raises(ValueError, match="F3.csv"):
        merge_flights(flights, output)

    assert output.read_text(encoding="utf-8") == "previous merge\n"


def test_no_flights_is_an_error_and_writes_nothing(tmp_path):
    output = tmp_path / "all_flights.csv"
    (tmp_path / "flights").mkdir()

    with pytest.raises(ValueError, match="[Nn]o Flights"):
        merge_flights(tmp_path / "flights", output)
    with pytest.raises(ValueError, match="[Nn]o Flights"):
        merge_flights(tmp_path / "missing", output)

    assert not output.exists()


def test_the_command_line_merges_data_flights_into_all_flights(tmp_path, monkeypatch, capsys):
    from pilot_inference.capture import merge_flights as module

    flights = make_flights(tmp_path)
    output = tmp_path / "all_flights.csv"
    monkeypatch.setattr(module, "FLIGHTS_DIR", flights)
    monkeypatch.setattr(module, "ALL_FLIGHTS_CSV", output)

    main([])

    assert len(output.read_text(encoding="utf-8").splitlines()) == 4
    assert "3" in capsys.readouterr().out


# Paths from the command line would let a caller write anywhere (SonarCloud
# S8707, path traversal). The relay's button needs only the fixed data/
# folders, so the command line takes no paths at all.
@pytest.mark.parametrize(
    "argv",
    [["--output", "elsewhere.csv"], ["--flights-dir", "elsewhere"]],
)
def test_the_command_line_takes_no_paths(argv):
    with pytest.raises(SystemExit) as exit_info:
        main(argv)

    assert exit_info.value.code == 2


# --- Flights logged before Weather (#292) ------------------------------------


BEFORE_WEATHER = ",".join(["timestamp", "pilot_id", "flight_id", *TELEMETRY_FIELDS])
WITH_WEATHER = ",".join(CSV_FIELDS)
OLD_ROW = "2026-11-01T10:00:00.000Z,P01,OLD," + ",".join(["1.000000"] * len(TELEMETRY_FIELDS))
NEW_ROW = (
    "2026-12-01T10:00:00.000Z,P02,NEW,"
    + ",".join(["1.000000"] * len(TELEMETRY_FIELDS))
    + ","
    + ",".join(["2.000000"] * len(WEATHER_FIELDS))
)


def write_flight(flights, name: str, header: str, row: str) -> None:
    (flights / name).write_text(f"{header}\n{row}\n", encoding="utf-8")


@pytest.mark.parametrize(
    "old_name, new_name",
    [("A_old.csv", "B_new.csv"), ("B_old.csv", "A_new.csv")],
    ids=["older-flight-first", "newer-flight-first"],
)
def test_a_flight_logged_before_weather_is_merged_with_blank_weather(tmp_path, old_name, new_name):
    flights = tmp_path / "flights"
    flights.mkdir()
    write_flight(flights, old_name, BEFORE_WEATHER, OLD_ROW)
    write_flight(flights, new_name, WITH_WEATHER, NEW_ROW)
    output = tmp_path / "all_flights.csv"

    written = merge_flights(flights, output)

    assert written == 2
    lines = output.read_text(encoding="utf-8").splitlines()
    assert lines[0] == WITH_WEATHER
    assert OLD_ROW + "," * len(WEATHER_FIELDS) in lines[1:]
    assert NEW_ROW in lines[1:]


def test_flights_all_logged_before_weather_merge_as_they_are(tmp_path):
    """Nothing in them has weather, so no weather columns are made up."""
    flights = tmp_path / "flights"
    flights.mkdir()
    write_flight(flights, "A.csv", BEFORE_WEATHER, OLD_ROW)
    write_flight(flights, "B.csv", BEFORE_WEATHER, OLD_ROW.replace("OLD", "OLD2"))
    output = tmp_path / "all_flights.csv"

    merge_flights(flights, output)

    lines = output.read_text(encoding="utf-8").splitlines()
    assert lines[0] == BEFORE_WEATHER
    assert lines[1] == OLD_ROW


def test_a_flight_missing_other_columns_than_weather_is_still_an_error(tmp_path):
    flights = tmp_path / "flights"
    flights.mkdir()
    write_flight(flights, "A.csv", WITH_WEATHER, NEW_ROW)
    no_g_force = ",".join(["timestamp", "pilot_id", "flight_id", *TELEMETRY_FIELDS[:-1]])
    write_flight(flights, "B.csv", no_g_force, OLD_ROW.rsplit(",", 1)[0])

    with pytest.raises(ValueError, match="B.csv"):
        merge_flights(flights, tmp_path / "all_flights.csv")
