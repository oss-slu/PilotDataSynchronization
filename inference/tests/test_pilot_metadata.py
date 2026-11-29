"""Joining the relay's per-Flight metadata snapshot onto Samples (#291)."""

import math
from pathlib import Path

import pandas as pd
import pytest

from pilot_inference import pilot_metadata
from pilot_inference.pilot_metadata import (
    FLIGHTS_COLUMNS,
    attach_flight_metadata,
    flights_missing_metadata,
    load_flights,
    load_pilots,
)

# Written by the relay's tests too: the contract between the two sides.
FIXTURES = Path(__file__).parent / "fixtures"

FLIGHTS_CSV_TEXT = (
    "flight_id,pilot_id,mode,started_at,brief,certification_level,flight_hours,pilot_rating\n"
    "F1,007,capture,2026-11-29T14:05:00-06:00,,Private,100,\n"
    'F2,007,live_groups,2026-11-29T15:00:00-06:00,level_hold,"Private, instrument",250.5,Instrument\n'
    "F3,P02,capture,2026-11-29T16:00:00-06:00,,,,\n"
)


def write_flights(tmp_path):
    path = tmp_path / "flights.csv"
    path.write_text(FLIGHTS_CSV_TEXT, encoding="utf-8")
    return path


def samples(rows):
    """Samples with only the columns the join cares about, plus one value."""
    return pd.DataFrame(rows, columns=["pilot_id", "flight_id", "altitude"])


def test_a_missing_flights_file_means_no_flights(tmp_path):
    flights = load_flights(tmp_path / "flights.csv")

    assert len(flights) == 0
    assert list(flights.columns) == FLIGHTS_COLUMNS


def test_flights_keep_ids_as_text_and_blanks_as_missing(tmp_path):
    flights = load_flights(write_flights(tmp_path))

    assert list(flights["flight_id"]) == ["F1", "F2", "F3"]
    # "007" must not become the number 7, or it no longer joins.
    assert list(flights["pilot_id"]) == ["007", "007", "P02"]
    assert list(flights["flight_hours"])[:2] == [100.0, 250.5]
    assert flights.loc[1, "certification_level"] == "Private, instrument"
    assert flights.loc[1, "brief"] == "level_hold"
    assert pd.isna(flights.loc[0, "brief"])
    assert pd.isna(flights.loc[2, "certification_level"])
    assert math.isnan(flights.loc[2, "flight_hours"])


def test_every_sample_is_kept_and_gets_its_flights_snapshot(tmp_path):
    flights = load_flights(write_flights(tmp_path))
    rows = samples(
        [
            ["007", "F2", 1000.0],
            ["P02", "F3", 1100.0],  # Flight with a blank snapshot
            ["007", "F1", 1200.0],
            ["P09", "F9", 1300.0],  # Flight the relay never recorded
            ["007", "F2", 1400.0],
        ]
    )

    joined = attach_flight_metadata(rows, flights)

    # Nothing dropped, nothing reordered, nothing duplicated.
    assert list(joined["altitude"]) == [1000.0, 1100.0, 1200.0, 1300.0, 1400.0]
    assert list(joined["pilot_id"]) == ["007", "P02", "007", "P09", "007"]
    assert list(joined["mode"])[:3] == ["live_groups", "capture", "capture"]
    assert joined.loc[0, "certification_level"] == "Private, instrument"
    assert joined.loc[0, "flight_hours"] == 250.5
    assert joined.loc[2, "certification_level"] == "Private"
    assert joined.loc[2, "flight_hours"] == 100.0
    # The gaps stay visible as missing values.
    for row in (1, 3):
        for column in pilot_metadata.SNAPSHOT_COLUMNS:
            assert pd.isna(joined.loc[row, column]), (row, column)
    assert pd.isna(joined.loc[3, "mode"])


def test_flights_without_a_snapshot_are_listed_once_each(tmp_path):
    flights = load_flights(write_flights(tmp_path))
    rows = samples(
        [
            ["P09", "F9", 1.0],
            ["007", "F1", 2.0],
            ["P02", "F3", 3.0],
            ["P09", "F9", 4.0],
            ["P02", "F3", 5.0],
        ]
    )

    joined = attach_flight_metadata(rows, flights)

    assert flights_missing_metadata(joined) == ["F3", "F9"]


def test_a_sample_whose_pilot_disagrees_with_its_flight_is_an_error(tmp_path):
    flights = load_flights(write_flights(tmp_path))
    rows = samples([["007", "F1", 1.0], ["P02", "F1", 2.0]])

    with pytest.raises(ValueError, match="F1"):
        attach_flight_metadata(rows, flights)


def test_samples_without_flight_ids_are_an_error_that_says_so(tmp_path):
    flights = load_flights(write_flights(tmp_path))
    # Data logged before flight ids existed (#211) has no flight_id column.
    rows = pd.DataFrame([["007", 1.0]], columns=["pilot_id", "altitude"])

    with pytest.raises(ValueError, match="flight_id"):
        attach_flight_metadata(rows, flights)


def test_a_flight_recorded_twice_is_an_error_not_duplicated_samples(tmp_path):
    path = tmp_path / "flights.csv"
    path.write_text(
        FLIGHTS_CSV_TEXT + "F1,007,capture,2026-11-29T17:00:00-06:00,,Student,5,\n",
        encoding="utf-8",
    )
    flights = load_flights(path)

    with pytest.raises(ValueError, match="F1"):
        attach_flight_metadata(samples([["007", "F1", 1.0]]), flights)


def test_an_empty_file_means_no_rows_as_it_does_for_the_relay(tmp_path):
    (tmp_path / "flights.csv").write_text("", encoding="utf-8")
    (tmp_path / "pilots.csv").write_text("", encoding="utf-8")

    assert list(load_flights(tmp_path / "flights.csv").columns) == FLIGHTS_COLUMNS
    assert len(load_flights(tmp_path / "flights.csv")) == 0
    assert len(load_pilots(tmp_path / "pilots.csv")) == 0


def test_samples_read_with_numeric_ids_still_join(tmp_path):
    path = tmp_path / "flights.csv"
    path.write_text(
        ",".join(FLIGHTS_COLUMNS) + "\n11,7,capture,2026-11-29T14:05:00-06:00,,Private,100,\n",
        encoding="utf-8",
    )
    # A plain pd.read_csv of the telemetry turns ids like these into numbers.
    rows = pd.DataFrame({"pilot_id": [7, 7], "flight_id": [11, 11], "altitude": [1.0, 2.0]})

    joined = attach_flight_metadata(rows, load_flights(path))

    assert list(joined["certification_level"]) == ["Private", "Private"]
    assert list(joined["altitude"]) == [1.0, 2.0]


def test_samples_without_pilot_ids_are_an_error_that_says_so(tmp_path):
    flights = load_flights(write_flights(tmp_path))
    rows = pd.DataFrame([["F1", 1.0]], columns=["flight_id", "altitude"])

    with pytest.raises(ValueError, match="pilot_id"):
        attach_flight_metadata(rows, flights)


def test_reads_the_files_the_relay_writes():
    flights = load_flights(FIXTURES / "flights.csv")
    pilots = load_pilots(FIXTURES / "pilots.csv")

    assert list(pilots["pilot_id"]) == ["007"]
    assert pilots.loc[0, "pilot_rating"] == 'said "IFR"'
    assert list(flights["flight_id"]) == ["F1", "F2"]
    assert list(flights["mode"]) == ["capture", "live_groups"]
    assert flights.loc[0, "certification_level"] == "Private, instrument"
    assert flights.loc[0, "flight_hours"] == 250.5
    assert flights.loc[0, "pilot_rating"] == 'said "IFR"'
    # P02 had no metadata when F2 started.
    assert pd.isna(flights.loc[1, "certification_level"])
    assert math.isnan(flights.loc[1, "flight_hours"])
