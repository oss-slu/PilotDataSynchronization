"""
Show a pilot's performance group while they fly (docs/adr/0004).

Listens for the relay's mirror (or Connect TCP), assembles samples the way the
capture logger does, attaches the brief's targets as the operator marks each
instruction, and writes every sample to CSV. Every few seconds it prints the
pilot's deviation features and the nearest group of a reference cohort. The
cohort is synthetic until real pilots have targets, so the group demonstrates
the pipeline rather than measures the pilot.

Usage (from inference/, after uv sync):
    uv run python -m pilot_inference.performance.live_groups --brief briefs/example_level_holds.csv --pilot-id pilot-07

Press Enter as each instruction is spoken, and type q then Enter to stop. To give one from
what was said instead, type `callout <text>`: the sidecar reads it, says whether it matches the
brief's next instruction, and `confirm` gives it (`dismiss` drops it). `hold` keeps samples from
being scored until then (#294).
Started again with the same --flight-id, it carries on that flight's brief from
the last instruction logged for it.

With --json, stdout carries one JSON event per line and nothing else, for the
relay that runs this (docs/adr/0005); the console text is unchanged without it.
"""

from __future__ import annotations

import argparse
import csv
import math
import os
import queue
import socket
import sys
import threading
import time
import warnings
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pandas as pd

from pilot_inference.capture.data_logger import (
    DEFAULT_PILOT_ID,
    SampleBuffer,
    ensure_csv,
    new_flight_id,
    parse_packet,
)
from pilot_inference.console import commands
from pilot_inference.events import emit
from pilot_inference.paths import DATA_DIR
from pilot_inference.performance.clustering import (
    FEATURE_COLUMNS,
    CohortGroups,
    fit_reference,
    truth_agreement,
)
from pilot_inference.performance.features import METRICS, TARGET_COLUMN, compute_features
from pilot_inference.performance.generate_synthetic_pilots import generate_pilots
from pilot_inference.performance.live import (
    DEFAULT_SETTLE,
    LIVE_CSV_FIELDS,
    Instruction,
    LiveFlight,
    _changed,
    load_brief,
)

INSTRUCTION_FIELDS = [
    "timestamp",
    "pilot_id",
    "flight_id",
    "number",
    "instruction",
    *[TARGET_COLUMN[metric] for metric in METRICS],
    # What the Instructor said, blank for the button, and whether it replaced a Brief step.
    "callout",
    "off_brief",
]

UNITS = {"altitude": "ft", "heading": "deg", "vertical_speed": "ft/min", "airspeed": "kts"}

# Port 5001 is what the relay's mirror box suggests. This replaces the capture
# logger for a live flight, since it writes the same columns and more.
DEFAULT_PORT = 5001

# How long samples may be held back for a Callout that is never confirmed or dismissed.
DEFAULT_HOLD_LIMIT = 60.0


def now() -> datetime:
    return datetime.now(timezone.utc)


def log(message: str) -> None:
    """
    One timestamped line on stderr. The relay writes the sidecar's stderr to the
    Flight's <flight id>.log, which people read by hand when debugging, so what
    happened to the Flight (Instructions, Proposed Instructions, holds) goes
    here in words. Stderr, not stdout: with --json stdout carries events only.
    """
    print(f"[{now().astimezone():%Y-%m-%d %H:%M:%S}] {message}", file=sys.stderr)


def describe_target_changes(before: dict[str, float], after: dict[str, float]) -> str:
    """
    The Targets that changed, as `heading 270 -> 250` joined by commas. With
    nothing before (the first Instruction) every Target is listed as `heading 270`.
    """
    parts = []
    for metric in METRICS:
        if metric not in after:
            continue
        if metric not in before:
            parts.append(f"{metric} {after[metric]:g}")
        elif _changed(metric, before[metric], after[metric]):
            parts.append(f"{metric} {before[metric]:g} -> {after[metric]:g}")
    return ", ".join(parts)


def listen(host: str, port: int) -> socket.socket:
    """
    A listening socket on host:port that nothing else can share.

    On Windows SO_REUSEADDR would let this bind a port the capture logger is
    already listening on, leaving the relay to reach either one, so there the
    port is claimed exclusively instead. Elsewhere SO_REUSEADDR only allows a
    quick restart. Exits with the likely cause if the port is taken.
    """
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
        server.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
    else:
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        server.bind((host, port))
    except OSError as error:
        server.close()
        raise SystemExit(
            f"Port {port} on {host} is in use ({error.strerror}). Is data_logger or another "
            "live_groups still running? Stop it, or pass --port and point the relay's mirror there."
        ) from None
    server.listen()
    return server


def read_relay(conn: socket.socket, samples: queue.Queue) -> None:
    """
    Turn one relay connection into (values, arrival time) pairs on `samples`.

    Does nothing slower than parsing, so it keeps up with the mirror: the
    mirror drops copies, and then closes, if its reader stops reading
    (docs/adr/0003).
    """
    sample = SampleBuffer()
    with conn, conn.makefile("r", encoding="utf-8", newline="") as reader:
        for raw_line in reader:
            parsed = parse_packet(raw_line)
            if parsed is None:
                continue
            sample.update(*parsed)
            if sample.is_complete():
                samples.put((dict(sample.values), now()))
                sample.reset()


class RelayListener:
    """
    Accepts relay connections one after another on `server`, reading each into
    `samples` on a thread of its own, until closed.

    A reconnect continues the same flight, as a restarted recording does.
    """

    def __init__(self, server: socket.socket, samples: queue.Queue, reporter=None):
        self._server = server
        self._samples = samples
        self._reporter = reporter or ConsoleReporter()
        self._lock = threading.Lock()
        self._conn: socket.socket | None = None
        self._closed = False
        self._thread = threading.Thread(target=self._serve, daemon=True)

    @property
    def port(self) -> int:
        return self._server.getsockname()[1]

    def start(self) -> None:
        self._thread.start()

    def close(self) -> None:
        """
        Stop accepting, end the connection in progress and wait for the reader,
        so nothing is queued once this returns.
        """
        with self._lock:
            self._closed = True
            conn = self._conn
        # On Linux and macOS closing a listening socket does not wake a thread
        # blocked in accept(); shutting it down does. Windows raises here, and
        # close() alone is enough there.
        try:
            self._server.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self._server.close()
        if conn is not None:
            # Unblocks the reader's readline, which then ends the connection itself.
            try:
                conn.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        self._thread.join()

    def _serve(self) -> None:
        while True:
            try:
                conn, addr = self._server.accept()
            except OSError:
                return
            with self._lock:
                if self._closed:
                    conn.close()
                    return
                self._conn = conn
            self._reporter.relay("connected", address=f"{addr[0]}:{addr[1]}")
            try:
                read_relay(conn, self._samples)
            except ConnectionError:
                pass
            except (OSError, ValueError) as error:
                # Garbled bytes or a socket error end this connection, not the
                # listener: the mirror never reconnects by itself (docs/adr/0003),
                # so the next Connect mirror must still find someone listening.
                if not self._closed:
                    self._reporter.relay("failed", message=str(error))
            with self._lock:
                self._conn = None
                if self._closed:
                    return
            self._reporter.relay("disconnected")


def _cell(value) -> str:
    if isinstance(value, float):
        return "" if math.isnan(value) else f"{value:.6f}"
    return str(value)


class CsvLog:
    """Rows appended to a CSV and flushed one at a time, like the capture logger."""

    def __init__(self, path: Path, fields: list[str]):
        ensure_csv(path, fields)
        self.path = path
        self._handle = path.open("a", newline="", encoding="utf-8")
        self._writer = csv.DictWriter(self._handle, fieldnames=fields)

    def write(self, row: dict) -> None:
        self._writer.writerow({name: _cell(value) for name, value in row.items()})
        self._handle.flush()
        os.fsync(self._handle.fileno())

    def close(self) -> None:
        self._handle.close()


# Put on the sample queue to stop record_samples once everything before it is written.
STOP = None
# Put on it to make record_samples look again at its hold, which has just ended.
WAKE = object()


class SampleHold:
    """
    Samples kept back, unscored, while a Callout waits to be confirmed or dismissed.

    Scoring them against the Instruction in force would be wrong once the
    Callout is confirmed, since it is given at the moment it was spoken, before
    they arrived. Not thread-safe; callers hold the flight's lock.
    """

    def __init__(self, limit: float = DEFAULT_HOLD_LIMIT, clock=time.monotonic):
        self.limit = limit
        self._clock = clock
        self._since: float | None = None
        self._held: list[tuple[dict, datetime]] = []

    @property
    def active(self) -> bool:
        return self._since is not None

    def start(self) -> None:
        """Begin holding. Holding already, the limit still counts from when it began."""
        if self._since is None:
            self._since = self._clock()

    def stop(self) -> None:
        """End the hold. What it kept is still to be drained."""
        self._since = None

    def expired(self) -> bool:
        return self._since is not None and self._clock() - self._since >= self.limit

    def seconds_left(self) -> float | None:
        """Until the limit ends the hold, or None when not holding."""
        if self._since is None:
            return None
        return max(0.0, self.limit - (self._clock() - self._since))

    @property
    def held(self) -> int:
        """How many samples are being kept."""
        return len(self._held)

    def keep(self, item: tuple[dict, datetime]) -> None:
        self._held.append(item)

    def drain(self) -> list[tuple[dict, datetime]]:
        held, self._held = self._held, []
        return held


def record_samples(
    samples: queue.Queue,
    flight: LiveFlight,
    lock: threading.Lock,
    samples_log: CsvLog,
    hold: SampleHold | None = None,
) -> None:
    """
    Score and write each sample as it comes off the queue, until STOP.

    While `hold` is active samples are kept back; when it ends, by its limit or
    by the caller, they are scored and written first, in arrival order, against
    the instructions as they then stand.
    """
    while True:
        with lock:
            timeout = hold.seconds_left() if hold else None
        try:
            item = samples.get(timeout=timeout)
        except queue.Empty:
            # The hold's limit has passed with nothing arriving.
            item = WAKE
        with lock:
            batch = []
            if hold is not None:
                if item is not STOP and hold.active and not hold.expired():
                    if item is not WAKE:
                        hold.keep(item)
                    continue
                if hold.active and hold.expired():
                    log(f"Released {hold.held} held Samples (hold limit reached)")
                elif item is STOP and hold.held:
                    log(f"Released {hold.held} held Samples (stopping)")
                hold.stop()
                batch = hold.drain()
            if item is not STOP and item is not WAKE:
                batch.append(item)
            rows = [flight.add_sample(values, at) for values, at in batch]
        for row in rows:
            samples_log.write(row)
        if item is STOP:
            return


def reference_cohort(n_pilots: int, k: int, seed: int) -> tuple[CohortGroups, float]:
    """Synthetic pilots with their groups, and how well the groups match their hidden tiers."""
    telemetry, truth = generate_pilots(n_pilots=n_pilots, seed=seed)
    _, pilots = compute_features(telemetry)
    reference = fit_reference(pilots, k, seed)
    return reference, truth_agreement(reference.assignments, truth)


def describe_groups(reference: CohortGroups) -> str:
    """The cohort's groups as raw-unit centres, one line per group."""
    lines = []
    for centre in reference.centres.itertuples(index=False):
        parts = [
            f"{metric} std {getattr(centre, f'{metric}_std'):.1f} "
            f"|bias| {getattr(centre, f'{metric}_abs_bias'):.1f} {UNITS[metric]}"
            for metric in METRICS
        ]
        lines.append(f"  group {centre.group} ({centre.pilots} pilots): " + ", ".join(parts))
    return "\n".join(lines)


def status_payload(
    flight: LiveFlight, reference: CohortGroups, min_scored: float, at: datetime
) -> dict:
    """
    Everything a status line says, as data. `status_line` formats it and `--json`
    sends it as it is, so the console and the relay's window cannot drift apart.

    `state` is `waiting` before the first instruction, `nothing_scored` while
    no sample counts yet, and `scoring` once there are features. `group` stays
    None until enough time is scored and every feature exists; `provisional`
    says so. A feature not yet computed is NaN here and null once encoded.
    `position` is where the pilot falls on the group map once every feature
    exists, even while the group is still provisional, else None.
    """
    if flight.current is None:
        return {"state": "waiting", "given": 0, "total": len(flight.brief)}
    settling = list(flight.settling(at))
    payload = {
        "state": "nothing_scored",
        "given": flight.given,
        "total": len(flight.brief),
        "settling": settling,
        "settling_all": len(settling) == len(METRICS),
        "scored_seconds": flight.scored_seconds,
        "min_scored": min_scored,
        "provisional": True,
        "group": None,
        "features": {},
        "position": None,
    }
    with warnings.catch_warnings():
        # A metric with nothing scored yet warns; the payload already says so.
        warnings.simplefilter("ignore", UserWarning)
        pilots = flight.pilot_features()
    if pilots is None:
        return payload
    payload["state"] = "scoring"
    payload["features"] = {
        metric: {
            "std": float(pilots[f"{metric}_std"].iloc[0]),
            "abs_bias": float(pilots[f"{metric}_abs_bias"].iloc[0]),
        }
        for metric in METRICS
    }
    if pilots[FEATURE_COLUMNS].isna().to_numpy().any():
        return payload
    drawn = reference.position(pilots)
    payload["position"] = {"x": float(drawn["x"].iloc[0]), "y": float(drawn["y"].iloc[0])}
    if flight.scored_seconds >= min_scored:
        payload["provisional"] = False
        payload["group"] = int(reference.assign(pilots)["group"].iloc[0])
    return payload


def format_status(payload: dict) -> str:
    """One console line: where the brief is, how much is scored, and the group if there is one."""
    if payload["state"] == "waiting":
        return "Waiting for the first instruction. Press Enter as you give it."
    progress = f"instruction {payload['given']}/{payload['total']}"
    if payload["settling_all"]:
        progress += " (settling)"
    elif payload["settling"]:
        progress += f" (settling {', '.join(payload['settling'])})"
    if payload["state"] == "nothing_scored":
        return f"{progress}, nothing scored yet"
    scored = f"scored {payload['scored_seconds']:.0f}s"
    features = ", ".join(
        f"{metric} std {values['std']:.1f} |bias| {values['abs_bias']:.1f}"
        for metric, values in payload["features"].items()
    )
    if payload["provisional"]:
        group = f"provisional, {payload['min_scored']:.0f}s scored needed for a group"
    else:
        group = f"group {payload['group']}"
    return f"{progress}, {scored}, {group} | {features}"


def status_line(
    flight: LiveFlight, reference: CohortGroups, min_scored: float, at: datetime
) -> str:
    return format_status(status_payload(flight, reference, min_scored, at))


def _whole_seconds(settling: dict[str, float]) -> dict[str, int]:
    return {metric: math.ceil(seconds) for metric, seconds in settling.items()}


class ConsoleReporter:
    """What the listener says to someone at a terminal."""

    def fitting(self, *, k, pilots, seed):
        print(f"Fitting {k} groups on {pilots} synthetic pilots (seed {seed})...")

    def cohort(self, *, reference, agreement):
        print("Performance groups of the synthetic reference cohort (a demonstration, not a measurement):")
        print(describe_groups(reference))
        print(f"  agreement with the synthetic pilots' hidden tiers (adjusted Rand): {agreement:.2f}")

    def started(
        self, *, host, port, pilot_id, flight_id, csv, instructions_csv, brief, next_text,
        unnamed, resuming,
    ):
        print(f"Listening for the relay on {host}:{port}")
        print(f"Pilot {pilot_id}, flight {flight_id}")
        print(f"Writing samples to {csv} and instructions to {instructions_csv}")
        if unnamed:
            print("Pass --pilot-id to label these rows, or they cannot be grouped per pilot.")
        print(f"Brief: {len(brief)} instruction(s).")
        print("Press Enter as you give each one, q then Enter to stop.")
        print("Or type callout <what you said>, then confirm or dismiss; hold keeps samples unscored.")
        # A resumed flight says where it carries on first, then what is next.
        if not resuming:
            self._next(next_text)

    def resumed(self, *, flight_id, given, total, text, settling, next_text, targets):
        print(f"Resuming flight {flight_id} after instruction {given}/{total}: {text}")
        self._settling(settling)
        self._next(next_text)

    def relay(self, state, *, address="", message=""):
        if state == "connected":
            print(f"Relay connected from {address}")
        elif state == "failed":
            print(f"Relay connection failed: {message}")
        else:
            print("Relay disconnected. Press Connect mirror again to resume.")

    def status(self, payload, at):
        print(f"[{at.astimezone():%H:%M:%S}] {format_status(payload)}")

    def instruction(
        self, *, given, total, text, settling, next_text, targets, callout, off_brief
    ):
        label = "Off-Brief Instruction" if off_brief else "Instruction"
        print(f"{label} {given}/{total} given: {text}")
        if not settling:
            print("  no target changed, so nothing settles")
        self._settling(settling)
        self._next(next_text)

    def proposed(self, *, callout, at, targets, matches, text, can_confirm, next_text):
        read = ", ".join(f"{metric} {value:g}" for metric, value in targets.items())
        print(f"Callout: {callout}")
        print(f"  read as: {read}")
        if matches:
            print(f"  matches the next instruction: {text}")
        elif can_confirm:
            print(f"  does not match the next instruction ({next_text}); confirm gives it off-brief")
        else:
            print("  does not match the brief, and the first instruction must come from it; dismiss it")
        print("  confirm or dismiss?")

    def not_understood(self, callout):
        print(f"Callout not understood, no heading, altitude or airspeed in it: {callout}")

    def exhausted(self):
        print("No instructions left in the brief. The last one stays in force; q to stop.")

    def stopped(self, *, scored_seconds, given):
        print(f"Stopped. {scored_seconds:.0f}s scored over {given} instruction(s).")

    def error(self, message):
        # SystemExit prints its own message here.
        pass

    @staticmethod
    def _settling(settling):
        # Group by whole seconds left, since an earlier window may still be running.
        left = _whole_seconds(settling)
        for seconds in sorted(set(left.values()), reverse=True):
            names = ", ".join(m for m, value in left.items() if value == seconds)
            print(f"  {names} scored again in {seconds}s")

    @staticmethod
    def _next(next_text):
        if next_text is not None:
            print(f"  next: {next_text}")


class JsonReporter:
    """The same events as JSON lines for the relay (docs/adr/0005)."""

    def fitting(self, *, k, pilots, seed):
        emit("fitting", k=k, cohort_pilots=pilots, seed=seed)

    def cohort(self, *, reference, agreement):
        emit(
            "cohort",
            agreement=agreement,
            description=describe_groups(reference),
            # Plain ints and floats, so the relay's window can draw the group map.
            pilots=[
                {
                    "pilot_id": str(row.pilot_id),
                    "group": int(row.group),
                    "x": float(row.x),
                    "y": float(row.y),
                }
                for row in reference.map().itertuples(index=False)
            ],
        )

    def started(
        self, *, host, port, pilot_id, flight_id, csv, instructions_csv, brief, next_text,
        unnamed, resuming,
    ):
        emit(
            "started",
            host=host,
            port=port,
            pilot_id=pilot_id,
            flight_id=flight_id,
            csv=csv,
            instructions_csv=instructions_csv,
            total=len(brief),
            next=next_text,
            unnamed_pilot=unnamed,
        )

    def resumed(self, *, flight_id, given, total, text, settling, next_text, targets):
        # The flight id is already in `started`.
        emit(
            "resumed",
            given=given,
            total=total,
            text=text,
            next=next_text,
            settling=_whole_seconds(settling),
            targets=targets,
        )

    def relay(self, state, *, address="", message=""):
        fields = {"address": address} if address else {}
        if message:
            fields["message"] = message
        emit("relay", state=state, **fields)

    def status(self, payload, at):
        emit("status", at=at.astimezone().isoformat(), **payload)

    def instruction(
        self, *, given, total, text, settling, next_text, targets, callout, off_brief
    ):
        emit(
            "instruction",
            given=given,
            total=total,
            text=text,
            next=next_text,
            settling=_whole_seconds(settling),
            targets=targets,
            callout=callout,
            off_brief=off_brief,
        )

    def proposed(self, *, callout, at, targets, matches, text, can_confirm, next_text):
        emit(
            "proposed",
            callout=callout,
            at=at.isoformat(timespec="milliseconds"),
            targets=targets,
            matches=matches,
            text=text,
            can_confirm=can_confirm,
            next=next_text,
        )

    def not_understood(self, callout):
        emit("not_understood", callout=callout)

    def exhausted(self):
        emit("exhausted")

    def stopped(self, *, scored_seconds, given):
        emit("stopped", scored_seconds=scored_seconds, given=given)

    def error(self, message):
        emit("error", message=message)


def print_status(
    flight: LiveFlight,
    reference: CohortGroups,
    lock: threading.Lock,
    min_scored: float,
    interval: float,
    stop: threading.Event,
    reporter,
) -> None:
    while not stop.wait(interval):
        # Copy under the lock, recompute outside it, so the recorder is never held up.
        with lock:
            snapshot = flight.snapshot()
        at = now()
        reporter.status(status_payload(snapshot, reference, min_scored, at), at)


def instruction_row(flight: LiveFlight, instruction: Instruction, at: datetime) -> dict:
    """The row for the instruction `flight` has just been given, timed at `at` when it took effect."""
    return {
        "timestamp": at.isoformat(timespec="milliseconds"),
        "pilot_id": flight.pilot_id,
        "flight_id": flight.flight_id,
        "number": flight.given,
        "instruction": instruction.text,
        # The targets in force after it, so a turn's row still shows the altitude it keeps.
        **{TARGET_COLUMN[metric]: value for metric, value in flight.current_targets.items()},
        "callout": flight.current_callout or "",
        "off_brief": "true" if flight.current_off_brief else "false",
    }


def check_header(path: Path, fields: list[str]) -> None:
    """
    Exit, before anything is read or written, if `path` exists with other columns
    than this version writes. Appending would misalign its rows, and resume
    would not find the columns it reads.
    """
    if not path.exists() or path.stat().st_size == 0:
        return
    with path.open(newline="", encoding="utf-8") as handle:
        header = next(csv.reader(handle), [])
    if header == fields:
        return
    missing = [name for name in fields if name not in header]
    detail = f"is missing column(s) {', '.join(missing)}" if missing else "has other columns"
    raise SystemExit(
        f"{path} {detail}: it was written by an earlier version of live_groups. "
        "Move it aside, or pass a new --csv."
    )


def instructions_path(csv_path: Path) -> Path:
    return csv_path.with_name(f"{csv_path.stem}_instructions.csv")


def resume(flight: LiveFlight, path: Path) -> None:
    """
    Give `flight` again the instructions already logged for it in `path`, at
    the times they were given, so a restarted sidecar carries on with the
    targets in force and any settle window still running.

    An Off-Brief Instruction is replayed with the targets logged for it, as it
    took a Brief step's place live. Exits if the others are not the start of
    `flight`'s brief, since a restart with another brief would score the flight
    against the wrong targets.
    """
    if not path.exists():
        return
    with path.open(newline="", encoding="utf-8") as handle:
        logged = [row for row in csv.DictReader(handle) if row["flight_id"] == flight.flight_id]
    remedy = "Pass the brief that flight was flown with, or a new --flight-id."
    for row in logged:
        number = flight.given + 1
        callout = row["callout"] or None
        if row["off_brief"] == "true":
            if row["number"] != str(number):
                raise SystemExit(
                    f"{path} has instruction {row['number']} of flight {flight.flight_id} "
                    f"where instruction {number} is next. {remedy}"
                )
            targets = {metric: float(row[TARGET_COLUMN[metric]]) for metric in METRICS}
            flight.instruct_off_brief(
                Instruction(row["instruction"], targets),
                datetime.fromisoformat(row["timestamp"]),
                callout=callout,
            )
            continue
        if number > len(flight.brief):
            raise SystemExit(
                f"{path} has {len(logged)} instructions for flight {flight.flight_id}, but this "
                f"brief has only {len(flight.brief)}. {remedy}"
            )
        expected = flight.brief[number - 1].text
        if row["number"] != str(number) or row["instruction"] != expected:
            raise SystemExit(
                f"{path} has instruction {row['number']} of flight {flight.flight_id} as "
                f"{row['instruction']!r}, but instruction {number} of this brief is {expected!r}. "
                f"{remedy}"
            )
        flight.instruct(datetime.fromisoformat(row["timestamp"]), callout=callout)
        # Same words, different numbers: the brief was edited since the flight began.
        for metric, target in flight.current_targets.items():
            logged_target = float(row[TARGET_COLUMN[metric]])
            if not math.isclose(target, logged_target, abs_tol=1e-6):
                raise SystemExit(
                    f"{path} has instruction {number} of flight {flight.flight_id} leaving "
                    f"{metric} at {logged_target:g}, but this brief leaves it at {target:g}. "
                    f"{remedy}"
                )


def next_instruction(flight: LiveFlight) -> str | None:
    """The first instruction not yet given, or None when the brief is used up."""
    return flight.brief[flight.given].text if flight.given < len(flight.brief) else None


def read_callout(rest: str) -> tuple[str, datetime]:
    """
    A `callout` command's text and when it was spoken: the first word, if it is
    an ISO time, else now. The relay sends the time of the first keystroke; typed
    by hand it can be left out.
    """
    first, _, remainder = rest.partition(" ")
    try:
        spoken = datetime.fromisoformat(first)
    except ValueError:
        return rest.strip(), now()
    # A time with no offset is the console's own clock.
    return remainder.strip(), spoken if spoken.tzinfo else spoken.astimezone()


class Session:
    """
    What the lines typed at the console, or sent by the relay, do to the flight:
    an empty line gives the Brief's next instruction now; `callout`, `confirm`
    and `dismiss` give one from what was said; `hold` keeps samples unscored
    until the Callout is decided.
    """

    def __init__(self, flight, lock, hold, samples, instructions_log, reporter):
        self.flight = flight
        self.lock = lock
        self.hold = hold
        self.samples = samples
        self.instructions_log = instructions_log
        self.reporter = reporter

    def handle(self, line: str) -> None:
        command, _, rest = line.partition(" ")
        command = command.lower()
        if command == "":
            self.give_next()
        elif command == "hold":
            with self.lock:
                holding = self.hold.active
                self.hold.start()
            if not holding:
                log("Holding Samples until the Callout is decided")
                # The recorder may be waiting with no timeout; have it count the limit from now.
                self.samples.put(WAKE)
        elif command == "callout":
            self.propose(*read_callout(rest))
        elif command == "confirm":
            self.confirm()
        elif command == "dismiss":
            self.dismiss()
        else:
            # Not stdout: with --json it carries events only (docs/adr/0005).
            print(f"Unknown command {line!r}. Enter, callout, confirm, dismiss, hold or q.", file=sys.stderr)

    def release_hold(self) -> None:
        """End the hold, if any; the recorder then scores what it kept."""
        with self.lock:
            was_holding = self.hold.active
            held = self.hold.held
            self.hold.stop()
        if was_holding:
            log(f"Released {held} held Samples")
            self.samples.put(WAKE)

    def give_next(self) -> None:
        at = now()
        with self.lock:
            instruction = self.flight.instruct(at)
            # Whatever waited was read against the Brief's old next step.
            self.flight.dismiss()
            given = self._given(instruction) if instruction is not None else None
        self.release_hold()
        if given is None:
            self.reporter.exhausted()
            return
        self._report(*given)

    def propose(self, callout: str, spoken: datetime) -> None:
        with self.lock:
            proposal = self.flight.propose(callout, spoken)
        if proposal is None:
            log(f"Not understood: \"{callout}\"")
            # Nothing is left to confirm or dismiss, so scoring must not wait for the limit.
            self.release_hold()
            self.reporter.not_understood(callout)
            return
        read = "matches the Brief" if proposal.matches else "Off-Brief"
        log(f"Proposed: \"{proposal.callout}\", {read}")
        self.reporter.proposed(
            callout=proposal.callout,
            at=proposal.at,
            targets=proposal.named,
            matches=proposal.matches,
            text=proposal.instruction.text,
            can_confirm=proposal.can_confirm,
            next_text=next_instruction(self.flight),
        )

    def confirm(self) -> None:
        with self.lock:
            proposal = self.flight.pending
            instruction = self.flight.confirm()
            # Timed when it was spoken, so its settle window starts there.
            given = self._given(instruction, proposal.at) if instruction is not None else None
            decided = self.flight.pending is None
        # One that cannot be confirmed waits, still held, to be dismissed.
        if decided:
            self.release_hold()
        if given is not None:
            self._report(*given)

    def dismiss(self) -> None:
        with self.lock:
            dropped = self.flight.pending
            self.flight.dismiss()
        if dropped is not None:
            # Dismissed proposals go to the log, not the CSV or the relay.
            log(f"Dismissed: \"{dropped.callout}\"")
        self.release_hold()

    def _given(
        self, instruction: Instruction, spoken: datetime | None = None
    ) -> tuple[dict, dict, str]:
        """
        The instructions CSV row, report fields and log line for what was just
        given; hold the lock.
        """
        flight = self.flight
        # current_at, not the Proposed Instruction's time: a Callout's time can be clamped later.
        row = instruction_row(flight, instruction, flight.current_at)
        # Settling is read now: a Callout's window began when it was spoken, and part has gone.
        report = dict(
            given=flight.given,
            total=len(flight.brief),
            text=instruction.text,
            settling=flight.settling(now()),
            next_text=next_instruction(flight),
            targets=dict(flight.current_targets),
            callout=flight.current_callout,
            off_brief=flight.current_off_brief,
        )
        message = f"Instruction {flight.given}/{len(flight.brief)}: {instruction.text}"
        if flight.current_off_brief:
            message += ", Off-Brief"
        if flight.current_callout is not None:
            # `spoken` is when it was said; it took effect no earlier than the instruction before it.
            message += (
                f", Callout \"{flight.current_callout}\" spoken {spoken.astimezone():%H:%M:%S}"
                f", given from {flight.current_at.astimezone():%H:%M:%S}"
            )
        changes = describe_target_changes(flight.previous_targets, flight.current_targets)
        if changes:
            message += f", {changes}"
        return row, report, message

    def _report(self, row: dict, report: dict, message: str) -> None:
        self.instructions_log.write(row)
        log(message)
        self.reporter.instruction(**report)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument(
        "--brief", type=Path, required=True, help="Brief CSV: instruction plus one target per factor"
    )
    parser.add_argument("--host", default="127.0.0.1", help="Host interface to bind")
    parser.add_argument(
        "--port", type=int, default=DEFAULT_PORT, help="TCP port the relay connects to"
    )
    parser.add_argument("--pilot-id", default=DEFAULT_PILOT_ID, help="Identifier for the pilot flying")
    parser.add_argument(
        "--flight-id", default=None, help="Identifier for this flight; defaults to the start time"
    )
    parser.add_argument(
        "--csv",
        type=Path,
        default=DATA_DIR / "live_flight_data.csv",
        help="Samples with targets; instructions go to <name>_instructions.csv beside it",
    )
    parser.add_argument(
        "--settle",
        type=float,
        default=DEFAULT_SETTLE.total_seconds(),
        help="Seconds after each instruction that are not scored",
    )
    parser.add_argument(
        "--min-scored", type=float, default=60.0, help="Scored seconds before naming a group"
    )
    parser.add_argument("--interval", type=float, default=5.0, help="Seconds between status lines")
    parser.add_argument(
        "--hold-limit",
        type=float,
        default=DEFAULT_HOLD_LIMIT,
        help="Seconds after `hold` that samples are kept back unscored if the Callout is neither "
        "confirmed nor dismissed",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Write one JSON event per line to stdout instead of console text, for the relay "
        "(docs/adr/0005)",
    )
    parser.add_argument("--k", type=int, default=3, help="Number of performance groups")
    parser.add_argument("--seed", type=int, default=0, help="Seed for the synthetic reference cohort")
    parser.add_argument(
        "--cohort-pilots", type=int, default=15, help="Synthetic pilots in the reference cohort"
    )
    return parser


def main(argv=None) -> None:
    args = build_parser().parse_args(argv)
    reporter = JsonReporter() if args.json else ConsoleReporter()
    try:
        brief = load_brief(args.brief)
        flight = LiveFlight(
            brief,
            args.pilot_id,
            args.flight_id or new_flight_id(),
            settle=timedelta(seconds=args.settle),
        )
        check_header(args.csv, LIVE_CSV_FIELDS)
        check_header(instructions_path(args.csv), INSTRUCTION_FIELDS)
        # A generated flight id is new, so only a named one can have been started before.
        if args.flight_id:
            resume(flight, instructions_path(args.csv))
        # Before the cohort fit and the CSVs, so a taken port or the wrong brief
        # fails at once and leaves nothing behind.
        server = listen(args.host, args.port)
    except SystemExit as refused:
        # The exit message goes to stderr, and the relay reads stdout.
        if refused.code not in (0, None):
            reporter.error(str(refused.code))
        raise

    reporter.fitting(k=args.k, pilots=args.cohort_pilots, seed=args.seed)
    reference, agreement = reference_cohort(args.cohort_pilots, args.k, args.seed)
    reporter.cohort(reference=reference, agreement=agreement)

    samples_log = CsvLog(args.csv, LIVE_CSV_FIELDS)
    instructions_log = CsvLog(instructions_path(args.csv), INSTRUCTION_FIELDS)
    lock = threading.Lock()
    stop = threading.Event()
    samples: queue.Queue = queue.Queue()

    hold = SampleHold(args.hold_limit)
    recorder = threading.Thread(
        target=record_samples, args=(samples, flight, lock, samples_log, hold), daemon=True
    )
    listener = RelayListener(server, samples, reporter)
    listener.start()
    threads = [
        recorder,
        threading.Thread(
            target=print_status,
            args=(flight, reference, lock, args.min_scored, args.interval, stop, reporter),
            daemon=True,
        ),
    ]
    for thread in threads:
        thread.start()

    resuming = flight.current is not None
    reporter.started(
        host=args.host,
        # --port 0 lets the system choose, so report the port it chose.
        port=listener.port,
        pilot_id=flight.pilot_id,
        flight_id=flight.flight_id,
        csv=args.csv,
        instructions_csv=instructions_log.path,
        brief=brief,
        next_text=next_instruction(flight),
        unnamed=flight.pilot_id == DEFAULT_PILOT_ID,
        resuming=resuming,
    )
    if resuming:
        reporter.resumed(
            flight_id=flight.flight_id,
            given=flight.given,
            total=len(brief),
            text=flight.current.text,
            settling=flight.settling(now()),
            next_text=next_instruction(flight),
            targets=dict(flight.current_targets),
        )

    session = Session(flight, lock, hold, samples, instructions_log, reporter)
    try:
        for line in commands():
            session.handle(line)
    except (EOFError, KeyboardInterrupt):
        pass
    finally:
        stop.set()
        # Stop the reader first, so nothing is queued after STOP; then write out
        # everything it queued before closing the files.
        listener.close()
        samples.put(STOP)
        recorder.join()
        samples_log.close()
        instructions_log.close()
        with lock:
            reporter.stopped(scored_seconds=flight.scored_seconds, given=flight.given)


if __name__ == "__main__":
    main()
