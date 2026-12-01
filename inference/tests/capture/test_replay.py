import math

import pandas as pd
import pytest

from pilot_inference.capture import data_logger
from pilot_inference.capture.replay import brief_for, packets_for_row, select_flight

ROW = {"altitude": 3000.5, "heading": 271.25, "vertical_speed": -40.0, "velocity": 99.5}


def test_packets_follow_the_relay_order():
    events = [packet.split(";")[7] for packet in packets_for_row(ROW)]
    assert events == [
        "AltitudeSync",
        "AirspeedSync",
        "VerticalVelocitySync",
        "HeadingSync",
        "RollSync",
        "PitchSync",
        "YawSync",
        "GForceSync",
    ]


def test_packets_read_back_as_one_complete_sample():
    sample = data_logger.SampleBuffer()
    for packet in packets_for_row(ROW):
        sample.update(*data_logger.parse_packet(packet))
    assert sample.is_complete()
    assert {k: sample.values[k] for k in ROW} == ROW
    assert sample.values["roll"] == 0.0


def flights():
    return pd.DataFrame(
        {
            "flight_id": ["A", "A", "B"],
            "altitude": [1.0, 2.0, 3.0],
            "target_altitude": [3000.0, 3000.0, 2000.0],
            "target_heading": [90.0, 90.0, 90.0],
            "target_vertical_speed": [0.0, 0.0, 0.0],
            "target_airspeed": [100.0, 100.0, 100.0],
        }
    )


def test_several_flights_need_one_picked():
    with pytest.raises(ValueError, match="--flight"):
        select_flight(flights(), None)
    assert select_flight(flights(), "B")["altitude"].tolist() == [3.0]


def test_an_unknown_flight_is_refused():
    with pytest.raises(ValueError, match="'C'"):
        select_flight(flights(), "C")


def test_brief_holds_a_flights_constant_targets():
    brief = brief_for(select_flight(flights(), "A"))
    assert brief.iloc[0][["altitude", "heading", "vertical_speed", "airspeed"]].tolist() == [
        3000.0,
        90.0,
        0.0,
        100.0,
    ]


def test_brief_is_refused_when_targets_change():
    with pytest.raises(ValueError, match="target_altitude"):
        brief_for(flights())


def test_a_flight_cannot_be_picked_from_a_csv_without_flight_ids():
    with pytest.raises(ValueError, match="flight_id"):
        select_flight(pd.DataFrame({"altitude": [1.0, 2.0]}), "A")


# --- Weather (#292) ------------------------------------------------------------


WEATHER_ROW = {
    "wind_speed_ms": 5.5,
    "wind_direction_degt": 270.0,
    "visibility_m": 16000.0,
    "temperature_c": 14.5,
    "sealevel_pressure_inhg": 29.92,
    "cloud_coverage_0": 0.0,
    "cloud_coverage_1": 2.0,
    "cloud_coverage_2": 4.0,
    "cloud_base_m_0": 900.0,
    "cloud_base_m_1": 1500.0,
    "cloud_base_m_2": 3000.0,
    "rain_ratio": 0.25,
}


def test_a_row_with_weather_sends_it_first_as_the_relay_does():
    packets = packets_for_row({**ROW, **WEATHER_ROW})

    assert [packet.split(";")[7] for packet in packets] == [
        "WeatherSync",
        "AltitudeSync",
        "AirspeedSync",
        "VerticalVelocitySync",
        "HeadingSync",
        "RollSync",
        "PitchSync",
        "YawSync",
        "GForceSync",
    ]


def test_replayed_weather_reads_back_into_its_columns():
    sample = data_logger.SampleBuffer()
    for packet in packets_for_row({**ROW, **WEATHER_ROW}):
        sample.update(*data_logger.parse_packet(packet))

    assert sample.is_complete()
    assert {k: sample.values[k] for k in WEATHER_ROW} == WEATHER_ROW


def test_a_blank_weather_cell_is_replayed_as_missing_not_zero():
    """pandas reads a blank cell as NaN; it must arrive as NaN, as the plugin sends a missing value."""
    row = {**ROW, **WEATHER_ROW, "temperature_c": float("nan")}

    sample = data_logger.SampleBuffer()
    for packet in packets_for_row(row):
        sample.update(*data_logger.parse_packet(packet))

    assert math.isnan(sample.values["temperature_c"])
    assert sample.values["visibility_m"] == 16000.0


def test_a_csv_without_weather_sends_none_like_an_older_plugin():
    """Unlike missing telemetry, missing weather is not sent as 0: 0 is real weather."""
    packets = packets_for_row(ROW)

    assert all(packet.split(";")[7] != "WeatherSync" for packet in packets)
