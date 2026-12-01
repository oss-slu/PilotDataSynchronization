#!/usr/bin/env python3
"""Collect relay telemetry packets and append to CSV."""

from __future__ import annotations

import argparse
import csv
import math
import os
import socket
import threading
from collections.abc import Iterator
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path

from pilot_inference.console import commands
from pilot_inference.paths import DATA_DIR


EVENT_TO_COLUMN = {
    "AltitudeSync": "altitude",
    "HeadingSync": "heading",
    "VerticalVelocitySync": "vertical_speed",
    "AirspeedSync": "velocity",
    "RollSync": "roll",
    "PitchSync": "pitch",
    "YawSync": "yaw",
    "GForceSync": "g_force",
}

# The telemetry the plugin sends, one value per column.
TELEMETRY_FIELDS = [
    "altitude",
    "heading",
    "vertical_speed",
    "velocity",
    "roll",
    "pitch",
    "yaw",
    "g_force",
]

# X-Plane's own weather, sent once per Sample in one WeatherSync entry of 12
# values (see GLOSSARY.md, "Weather"). The units are in the names and in
# docs/telemetry_schema.md. The order is a wire contract with
# xplane_plugin/include/weather.h (DATAREFS) and relay/src/update.rs
# (WEATHER_XML_FIELDS). 0 is a real value (calm wind, clear sky), and a value
# X-Plane could not read arrives as NaN, so a missing one is told apart from 0.
WEATHER_EVENT = "WeatherSync"
WEATHER_FIELDS = [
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

# pilot_id and flight_id identify who flew and which flight, so samples can be
# grouped per pilot and joined to pilot metadata. Both are constant for a
# flight, so they are recorded here rather than sent through the 20 Hz stream.
# The weather columns come last, and are blank for a plugin that sends none
# (one older than #292).
CSV_FIELDS = ["timestamp", "pilot_id", "flight_id", *TELEMETRY_FIELDS, *WEATHER_FIELDS]

DEFAULT_PILOT_ID = "unknown"

# A session file of its own, not the committed raw_flight_data.csv: that one was
# logged before these columns existed, and before the #196 unit fix, so appending
# to it would both misalign the header and mix two scales in one file. Copy this
# file over raw_flight_data.csv to feed it into pilot_inference.event_classification.label_generator.
DEFAULT_CSV_NAME = "session_flight_data.csv"

# On Windows, Ctrl+C is not delivered while a socket call blocks, so a logger
# waiting for the relay, or for its next packet, could not be stopped. Waiting in
# slices this long gives Python a chance to see Ctrl+C, or a stop typed at the
# console, between them.
WAKE_INTERVAL = 0.5

STOP_HINT = "Type q then Enter to stop."


@dataclass
class SampleBuffer:
    values: dict[str, float] = field(default_factory=dict)

    def reset(self) -> None:
        self.values.clear()

    def update(self, event_name: str, value: float | tuple[float, ...]) -> None:
        if event_name == WEATHER_EVENT:
            # The plugin sends weather first, so it is what tells us a new
            # Sample begins. Anything held is a Sample cut short.
            self.reset()
            self.values.update(zip(WEATHER_FIELDS, value))
            return

        column = EVENT_TO_COLUMN.get(event_name)
        if column is None:
            return

        # AltitudeSync begins a new Sample only for a plugin that sends no
        # weather, or after a Sample cut short. When weather has just arrived
        # it must not wipe it, so only flight values count as "already begun".
        if event_name == "AltitudeSync" and any(f in self.values for f in TELEMETRY_FIELDS):
            self.reset()

        self.values[column] = value

    def is_complete(self) -> bool:
        # Weather is optional: an older plugin sends none.
        return all(field in self.values for field in TELEMETRY_FIELDS)

    def to_row(self, pilot_id: str, flight_id: str) -> dict[str, str]:
        row = {
            "timestamp": datetime.now(timezone.utc).isoformat(timespec="milliseconds"),
            "pilot_id": pilot_id,
            "flight_id": flight_id,
        }
        for field in TELEMETRY_FIELDS:
            row[field] = f"{self.values[field]:.6f}"
        for field in WEATHER_FIELDS:
            # Blank, never "nan" or "0", for weather that was not sent or not
            # readable: 0 is a real value.
            value = self.values.get(field)
            row[field] = "" if value is None or math.isnan(value) else f"{value:.6f}"
        return row


def new_flight_id() -> str:
    """A flight id for one relay connection, when the caller does not supply one."""
    return datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def ensure_csv(csv_path: Path, fields: list[str] = CSV_FIELDS) -> None:
    csv_path.parent.mkdir(parents=True, exist_ok=True)
    if csv_path.exists() and csv_path.stat().st_size > 0:
        with csv_path.open("r", newline="", encoding="utf-8") as handle:
            header = next(csv.reader(handle), [])
        if header != fields:
            raise ValueError(
                f"{csv_path} has columns {header}, but these rows have {fields}. "
                "Appending would misalign the rows. Pass --csv with a new path, or move "
                "the old file aside."
            )
        return
    with csv_path.open("a", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        handle.flush()
        os.fsync(handle.fileno())


def parse_packet(line: str) -> tuple[str, float | tuple[float, ...]] | None:
    """
    One relay entry as (event name, value), or None for anything else.

    A flight entry gives its pilot reading as a float. A WeatherSync entry
    gives its 12 values as a tuple, in WEATHER_FIELDS order, with NaN for a
    value X-Plane could not read. A WeatherSync with any other count of
    values, or one that does not parse, is dropped: values out of step with
    the columns would land in the wrong ones.
    """
    parts = line.strip().split(";")
    if len(parts) < 10 or parts[0] != "E" or parts[2] != "PilotDataSync":
        return None

    event_name = parts[7]
    if event_name == WEATHER_EVENT:
        raw = parts[8:]
        if len(raw) != len(WEATHER_FIELDS):
            return None
        try:
            return event_name, tuple(float(v) for v in raw)
        except ValueError:
            return None
    if event_name not in EVENT_TO_COLUMN:
        return None

    # Each entry carries two values, FlightModel* then Pilot*. The dataset is
    # defined as pilot-side instrument readings, carrying simulated sensor
    # error rather than the aircraft's true state (see GLOSSARY.md, "Pilot
    # reading"), so the second one is the one to record. Before #184 the relay
    # sent the pilot value in both slots, which made the first slot look
    # correct; it carries the flightmodel value now.
    try:
        value = float(parts[9])
    except ValueError:
        return None

    return event_name, value


def append_row(csv_path: Path, row: dict[str, str]) -> None:
    with csv_path.open("a", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=CSV_FIELDS)
        writer.writerow(row)
        handle.flush()
        os.fsync(handle.fileno())


def read_lines(conn: socket.socket, stop: threading.Event | None = None) -> Iterator[str]:
    """
    Yield each line the relay sends until it disconnects or `stop` is set,
    staying stoppable with Ctrl+C. A line cut off by a stop is dropped.
    """
    stop = stop or threading.Event()
    # Not conn.makefile(): a file over a socket is unusable after one timeout.
    conn.settimeout(WAKE_INTERVAL)
    pending = b""
    while not stop.is_set():
        try:
            chunk = conn.recv(4096)
        except socket.timeout:
            continue
        if not chunk:
            # The relay's last line may have no newline. A line a stop cuts off
            # is dropped instead, since "1.03" cut to "1." would still parse.
            if pending:
                yield pending.decode("utf-8", errors="replace")
            return
        pending += chunk
        *lines, pending = pending.split(b"\n")
        for line in lines:
            yield line.decode("utf-8", errors="replace")


def handle_connection(
    conn: socket.socket,
    csv_path: Path,
    pilot_id: str,
    flight_id: str,
    stop: threading.Event | None = None,
) -> None:
    """Write a row per complete sample until the relay disconnects or `stop` is set."""
    sample = SampleBuffer()
    with conn:
        for raw_line in read_lines(conn, stop):
            parsed = parse_packet(raw_line)
            if parsed is None:
                continue

            event_name, value = parsed
            sample.update(event_name, value)

            if sample.is_complete():
                append_row(csv_path, sample.to_row(pilot_id, flight_id))
                sample.reset()


def listen(host: str, port: int) -> socket.socket:
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((host, port))
    server.listen()
    server.settimeout(WAKE_INTERVAL)
    return server


def open_logger(host: str, port: int, csv_path: Path, pilot_id: str) -> socket.socket:
    """The listening socket, once the CSV is ready, with what it will log printed."""
    ensure_csv(csv_path)
    server = listen(host, port)
    print(f"Listening for relay telemetry on {host}:{port}")
    print(f"Writing CSV rows to {csv_path}")
    print(f"Pilot id: {pilot_id}")
    if pilot_id == DEFAULT_PILOT_ID:
        print("Pass --pilot-id to label these rows, or they cannot be grouped per pilot.")
    return server


def accept_connections(
    server: socket.socket,
    csv_path: Path,
    pilot_id: str,
    flight_id: str | None,
    stop: threading.Event,
) -> None:
    """Log one relay connection after another until `stop` is set."""
    while not stop.is_set():
        try:
            conn, addr = server.accept()
        except socket.timeout:
            continue
        # Each connection is one flight unless the caller named one.
        connection_flight_id = flight_id or new_flight_id()
        print(f"Relay connected from {addr[0]}:{addr[1]}, flight id {connection_flight_id}")
        try:
            handle_connection(conn, csv_path, pilot_id, connection_flight_id, stop)
        except ConnectionError:
            pass
        finally:
            print("Relay disconnected")


def serve(
    host: str,
    port: int,
    csv_path: Path,
    pilot_id: str = DEFAULT_PILOT_ID,
    flight_id: str | None = None,
    stop: threading.Event | None = None,
) -> None:
    """Log relay connections until `stop` is set, or forever without one."""
    with open_logger(host, port, csv_path, pilot_id) as server:
        accept_connections(server, csv_path, pilot_id, flight_id, stop or threading.Event())


def wait_until_stopped(logger: threading.Thread) -> None:
    """
    Until q and Enter. With no console, as when the relay window starts the
    logger, nobody can type q, so until the logger ends some other way.
    """
    try:
        for _ in commands():
            print(STOP_HINT)
    except EOFError:
        while logger.is_alive():
            logger.join(WAKE_INTERVAL)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Collect relay telemetry into CSV.")
    parser.add_argument("--host", default="127.0.0.1", help="Host interface to bind.")
    parser.add_argument("--port", type=int, default=5001, help="TCP port for the relay connection.")
    parser.add_argument(
        "--csv",
        type=Path,
        default=DATA_DIR / DEFAULT_CSV_NAME,
        help="Output CSV path.",
    )
    parser.add_argument(
        "--pilot-id",
        default=DEFAULT_PILOT_ID,
        help="Identifier for the pilot flying, written to every row.",
    )
    parser.add_argument(
        "--flight-id",
        default=None,
        help="Identifier for this flight. Defaults to a UTC timestamp per relay connection.",
    )
    return parser


def main() -> None:
    args = build_parser().parse_args()
    stop = threading.Event()
    # Opened here rather than on the logger's thread, so a bad --csv or a
    # failed bind ends the program with its error.
    with open_logger(args.host, args.port, args.csv, args.pilot_id) as server:
        print(STOP_HINT)
        logger = threading.Thread(
            target=accept_connections,
            args=(server, args.csv, args.pilot_id, args.flight_id, stop),
        )
        logger.start()
        try:
            wait_until_stopped(logger)
        except KeyboardInterrupt:
            pass
        finally:
            # Every row is written as it arrives, so once the logger ends nothing is left to write.
            stop.set()
            logger.join()
    print("Stopped")


if __name__ == "__main__":
    main()
