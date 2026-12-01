"""Tests for the telemetry logger's CSV output, including pilot and flight ids."""

import csv
import math
import socket
import subprocess
import sys
import textwrap
import threading
import time

import pytest

from pilot_inference.capture import data_logger
from pilot_inference.paths import DATA_DIR


EVENT_ORDER = [
    ("AltitudeSync", 1200.0),
    ("HeadingSync", 90.5),
    ("VerticalVelocitySync", 450.0),
    ("AirspeedSync", 135.2),
    ("RollSync", 2.1),
    ("PitchSync", -1.4),
    ("YawSync", 91.0),
    ("GForceSync", 1.03),
]


def packet(event: str, value: float) -> str:
    return f"E;1;PilotDataSync;;;;;{event};{value};{value}\r\n"


def test_parse_packet_takes_the_pilot_half_not_the_flightmodel_half():
    """
    #184: each entry carries FlightModel* then Pilot*. The dataset is defined
    as pilot-side instrument readings, so the second value is the one logged.
    The helper above sends the same number twice, as a pre-#184 relay did, so
    it cannot tell the two apart -- this uses values that differ.
    """
    line = "E;1;PilotDataSync;;;;;AltitudeSync;1000.0;1234.5\r\n"
    assert data_logger.parse_packet(line) == ("AltitudeSync", 1234.5)


def test_parse_packet_rejects_an_entry_missing_the_pilot_half():
    """A truncated entry is dropped rather than logged as flightmodel data."""
    assert data_logger.parse_packet("E;1;PilotDataSync;;;;;AltitudeSync;1000.0\r\n") is None


def test_csv_fields_start_with_identity_columns():
    assert data_logger.CSV_FIELDS[:3] == ["timestamp", "pilot_id", "flight_id"]
    assert data_logger.CSV_FIELDS[3:] == [*data_logger.TELEMETRY_FIELDS, *data_logger.WEATHER_FIELDS]


def test_sample_is_complete_ignores_identity_columns():
    sample = data_logger.SampleBuffer()
    for event, value in EVENT_ORDER:
        sample.update(event, value)
    assert sample.is_complete()

    row = sample.to_row("p1", "f1")
    assert row["pilot_id"] == "p1"
    assert row["flight_id"] == "f1"
    assert set(row) == set(data_logger.CSV_FIELDS)


def test_header_is_written_once(tmp_path):
    csv_path = tmp_path / "telemetry.csv"
    data_logger.ensure_csv(csv_path)
    data_logger.ensure_csv(csv_path)
    assert csv_path.read_text(encoding="utf-8").strip() == ",".join(data_logger.CSV_FIELDS)


def test_appending_to_an_older_csv_is_refused(tmp_path):
    csv_path = tmp_path / "old.csv"
    csv_path.write_text("timestamp,altitude,heading\n", encoding="utf-8")
    with pytest.raises(ValueError) as err:
        data_logger.ensure_csv(csv_path)
    assert "--csv" in str(err.value)


def test_default_output_is_a_session_file_not_a_committed_csv():
    default = data_logger.build_parser().parse_args([]).csv
    assert default == DATA_DIR / data_logger.DEFAULT_CSV_NAME
    # The committed CSVs were logged before pilot_id and flight_id existed, so a
    # default pointing at one makes the documented command fail on a fresh clone.
    assert default.name not in {"raw_flight_data.csv", "raw_flight_data_updated.csv"}


def test_flight_id_is_generated_when_not_supplied():
    generated = data_logger.new_flight_id()
    assert generated.endswith("Z")
    assert len(generated) == len("20260101T000000Z")


def test_logged_rows_carry_the_ids(tmp_path):
    csv_path = tmp_path / "telemetry.csv"
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    port = listener.getsockname()[1]

    def serve_once():
        conn, _ = listener.accept()
        data_logger.ensure_csv(csv_path)
        data_logger.handle_connection(conn, csv_path, "pilot-7", "flight-3")

    server = threading.Thread(target=serve_once, daemon=True)
    server.start()

    with socket.create_connection(("127.0.0.1", port), timeout=5) as client:
        for _ in range(2):
            for event, value in EVENT_ORDER:
                client.sendall(packet(event, value).encode("ascii"))
    server.join(timeout=5)
    listener.close()

    with csv_path.open(newline="", encoding="utf-8") as handle:
        rows = list(csv.DictReader(handle))

    assert len(rows) == 2
    for row in rows:
        assert row["pilot_id"] == "pilot-7"
        assert row["flight_id"] == "flight-3"
        assert row["altitude"] == "1200.000000"
        assert row["g_force"] == "1.030000"


def test_a_pause_and_a_split_line_still_log_rows(tmp_path, monkeypatch):
    """The waits that keep Ctrl+C working must not end the flight or lose data."""
    monkeypatch.setattr(data_logger, "WAKE_INTERVAL", 0.05)
    csv_path = tmp_path / "telemetry.csv"
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    port = listener.getsockname()[1]

    def serve_once():
        conn, _ = listener.accept()
        data_logger.ensure_csv(csv_path)
        data_logger.handle_connection(conn, csv_path, "pilot-7", "flight-3")

    server = threading.Thread(target=serve_once, daemon=True)
    server.start()

    stream = "".join(packet(event, value) for event, value in EVENT_ORDER).encode("ascii")
    middle = len(stream) // 2 + 3  # inside a packet, not on a line break
    with socket.create_connection(("127.0.0.1", port), timeout=5) as client:
        client.sendall(stream[:middle])
        time.sleep(0.3)  # several wake intervals with nothing arriving
        client.sendall(stream[middle:])
    server.join(timeout=5)
    listener.close()

    with csv_path.open(newline="", encoding="utf-8") as handle:
        rows = list(csv.DictReader(handle))
    assert len(rows) == 1
    assert rows[0]["altitude"] == "1200.000000"
    assert rows[0]["g_force"] == "1.030000"


# Runs serve() in a child process and signals Ctrl+C to its main thread 1 s in,
# the way the console does. On Windows a blocked socket call used to swallow it
# and the logger could only be closed with its window.
CTRL_C_CHILD = textwrap.dedent(
    """
    import _thread, socket, sys, tempfile, threading
    from pathlib import Path
    from pilot_inference.capture import data_logger

    port = int(sys.argv[1])
    relay_connects = sys.argv[2] == "connected"

    def silent_relay():
        # Connects, then sends nothing: a relay with no simulator behind it.
        while True:
            try:
                held.append(socket.create_connection(("127.0.0.1", port), timeout=1))
                return
            except OSError:
                pass

    held = []
    if relay_connects:
        threading.Thread(target=silent_relay, daemon=True).start()
    threading.Timer(1.0, _thread.interrupt_main).start()
    try:
        data_logger.serve("127.0.0.1", port, Path(tempfile.mkdtemp()) / "t.csv")
    except KeyboardInterrupt:
        sys.exit(0)
    """
)


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


@pytest.mark.parametrize("relay", ["not connected", "connected"])
def test_ctrl_c_stops_the_logger_while_it_waits(relay):
    child = subprocess.run(
        [sys.executable, "-c", CTRL_C_CHILD, str(free_port()), relay],
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert child.returncode == 0, child.stderr


class LoggerProcess:
    """data_logger run the way the lab runs it: its own process, typed at on stdin."""

    def __init__(self, csv_path, port):
        self.process = subprocess.Popen(
            [sys.executable, "-u", "-m", "pilot_inference.capture.data_logger",
             "--port", str(port), "--csv", str(csv_path), "--flight-id", "flight-3"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        self.lines: list[str] = []
        self._reader = threading.Thread(target=self._read, daemon=True)
        self._reader.start()

    def _read(self):
        for line in self.process.stdout:
            self.lines.append(line)

    def wait_for(self, text: str, timeout: float = 10) -> None:
        deadline = time.monotonic() + timeout
        while not any(text in line for line in self.lines):
            if time.monotonic() > deadline or self.process.poll() is not None:
                self.process.kill()
                raise AssertionError(f"never printed {text!r}:\n{''.join(self.lines)}")
            time.sleep(0.05)

    def type(self, text: str) -> None:
        self.process.stdin.write(text)
        self.process.stdin.flush()

    def wait(self, timeout: float = 10) -> int:
        try:
            code = self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            raise AssertionError(f"still running after q:\n{''.join(self.lines)}")
        self._reader.join(timeout=5)
        return code


def test_q_stops_the_logger_while_it_waits_for_the_relay(tmp_path):
    logger = LoggerProcess(tmp_path / "t.csv", free_port())
    logger.wait_for("Listening")
    logger.type("q\n")
    assert logger.wait() == 0, "".join(logger.lines)
    assert any("Stopped" in line for line in logger.lines)


def test_q_stops_the_logger_mid_stream_without_losing_a_row(tmp_path):
    csv_path = tmp_path / "t.csv"
    port = free_port()
    logger = LoggerProcess(csv_path, port)
    logger.wait_for("Listening")
    sample = "".join(packet(event, value) for event, value in EVENT_ORDER).encode("ascii")
    sent = []
    closed = threading.Event()

    def stream():
        # A relay at 20 Hz that keeps sending until the logger hangs up.
        with socket.create_connection(("127.0.0.1", port), timeout=5) as relay:
            try:
                while True:
                    relay.sendall(sample)
                    sent.append(time.monotonic())
                    time.sleep(0.05)
            except OSError:
                closed.set()

    threading.Thread(target=stream, daemon=True).start()
    logger.wait_for("Relay connected")
    time.sleep(1.0)
    sent_well_before_q = len(sent)
    time.sleep(0.5)
    logger.type("q\n")

    assert logger.wait() == 0, "".join(logger.lines)
    assert closed.wait(5), "the logger did not end the relay connection"
    with csv_path.open(newline="", encoding="utf-8") as handle:
        rows = list(csv.DictReader(handle))
    assert sent_well_before_q <= len(rows) <= len(sent)
    assert all(row["altitude"] == "1200.000000" and row["g_force"] == "1.030000" for row in rows)
    assert all(row["flight_id"] == "flight-3" for row in rows)


def test_with_no_console_the_logger_keeps_logging(tmp_path):
    """The relay window starts the logger with stdin closed; that must not stop it."""
    csv_path = tmp_path / "t.csv"
    port = free_port()
    logger = LoggerProcess(csv_path, port)
    logger.wait_for("Listening")
    logger.process.stdin.close()
    time.sleep(1.0)
    try:
        assert logger.process.poll() is None, "".join(logger.lines)
        with socket.create_connection(("127.0.0.1", port), timeout=5) as relay:
            relay.sendall("".join(packet(e, v) for e, v in EVENT_ORDER).encode("ascii"))
        logger.wait_for("Relay disconnected")
        with csv_path.open(newline="", encoding="utf-8") as handle:
            assert len(list(csv.DictReader(handle))) == 1
    finally:
        logger.process.kill()
        logger.process.wait(timeout=5)


# --- Weather with every Sample (#292) ---------------------------------------

# One WeatherSync entry's 12 values, in the plugin's order (weather.h): wind
# speed m/s, wind direction deg true, visibility m, temperature C, sea-level
# pressure inHg, cloud coverage layers 0..2, cloud base m MSL layers 0..2, rain.
# Layer 0's coverage is 0 (clear): a real value, not a missing one.
WEATHER = [5.5, 270.0, 16000.0, 14.5, 29.92, 0.0, 2.0, 4.0, 900.0, 1500.0, 3000.0, 0.25]


def weather_packet(values) -> str:
    return "E;1;PilotDataSync;;;;;WeatherSync;" + ";".join(str(v) for v in values) + "\r\n"


def flight_packets() -> list[str]:
    return [packet(event, value) for event, value in EVENT_ORDER]


def logged_rows(tmp_path, lines: list[str]) -> list[dict]:
    """What the logger writes for one relay connection that sends `lines` then closes."""
    csv_path = tmp_path / "telemetry.csv"
    data_logger.ensure_csv(csv_path)
    ours, relay = socket.socketpair()
    with relay:
        relay.sendall("".join(lines).encode("ascii"))
    data_logger.handle_connection(ours, csv_path, "p1", "f1")
    with csv_path.open(newline="", encoding="utf-8") as handle:
        return list(csv.DictReader(handle))


def test_weather_columns_carry_their_units_in_the_plugins_order():
    assert data_logger.WEATHER_FIELDS == [
        "wind_speed_ms",
        "wind_direction_degt",
        "visibility_m",
        "temperature_c",
        "sealevel_pressure_inhg",
        "cloud_coverage_0",
        "cloud_coverage_1",
        "cloud_coverage_2",
        "cloud_base_m_0",
        "cloud_base_m_1",
        "cloud_base_m_2",
        "rain_ratio",
    ]


def test_parse_packet_reads_all_twelve_weather_values():
    assert data_logger.parse_packet(weather_packet(WEATHER)) == ("WeatherSync", tuple(WEATHER))


def test_parse_packet_reads_a_missing_weather_value_as_nan():
    """The plugin sends NaN for a weather dataref X-Plane did not find; Rust prints it "NaN"."""
    values = list(WEATHER)
    values[3] = "NaN"

    event, parsed = data_logger.parse_packet(weather_packet(values))

    assert event == "WeatherSync"
    assert math.isnan(parsed[3])
    assert [v for i, v in enumerate(parsed) if i != 3] == [v for i, v in enumerate(WEATHER) if i != 3]


@pytest.mark.parametrize("count", [11, 13])
def test_parse_packet_rejects_a_weather_entry_with_the_wrong_count(count):
    """Values out of step with the columns would land in the wrong ones, so the entry is dropped."""
    values = (WEATHER * 2)[:count]
    assert data_logger.parse_packet(weather_packet(values)) is None


def test_weather_sent_with_a_sample_is_logged_with_it(tmp_path):
    rows = logged_rows(tmp_path, [weather_packet(WEATHER), *flight_packets()])

    assert len(rows) == 1
    row = rows[0]
    assert row["altitude"] == "1200.000000"
    assert row["g_force"] == "1.030000"
    assert row["wind_speed_ms"] == "5.500000"
    assert row["wind_direction_degt"] == "270.000000"
    assert row["sealevel_pressure_inhg"] == "29.920000"
    assert row["cloud_base_m_2"] == "3000.000000"
    assert row["rain_ratio"] == "0.250000"
    # Clear sky is a value of 0, written as one.
    assert row["cloud_coverage_0"] == "0.000000"


def test_a_plugin_that_sends_no_weather_still_logs_rows_with_weather_blank(tmp_path):
    """An older plugin sends only the flight values. Its rows must still be written."""
    rows = logged_rows(tmp_path, [*flight_packets(), *flight_packets()])

    assert len(rows) == 2
    for row in rows:
        assert row["altitude"] == "1200.000000"
        assert all(row[column] == "" for column in data_logger.WEATHER_FIELDS), row


def test_a_missing_weather_value_is_a_blank_cell_not_zero_or_nan(tmp_path):
    """0 is real weather, and "nan" is not a value; a missing value is an empty cell."""
    values = list(WEATHER)
    values[3] = "NaN"  # temperature

    rows = logged_rows(tmp_path, [weather_packet(values), *flight_packets()])

    assert rows[0]["temperature_c"] == ""
    assert rows[0]["visibility_m"] == "16000.000000"


def test_weather_does_not_carry_over_to_a_sample_sent_without_it(tmp_path):
    rows = logged_rows(tmp_path, [weather_packet(WEATHER), *flight_packets(), *flight_packets()])

    assert len(rows) == 2
    assert rows[0]["wind_speed_ms"] == "5.500000"
    assert all(rows[1][column] == "" for column in data_logger.WEATHER_FIELDS), rows[1]


def test_a_sample_cut_short_is_dropped_and_the_next_keeps_its_own_weather(tmp_path):
    """A WeatherSync starts a new Sample, so a half-sent one never lends its values."""
    first = list(WEATHER)
    second = [9.0, *WEATHER[1:]]
    cut_short = [weather_packet(first), *flight_packets()[:3]]

    rows = logged_rows(tmp_path, [*cut_short, weather_packet(second), *flight_packets()])

    assert len(rows) == 1
    assert rows[0]["wind_speed_ms"] == "9.000000"
