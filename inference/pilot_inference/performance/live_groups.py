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

Press Enter as each instruction is spoken, and type q then Enter to stop.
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
import threading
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
    load_brief,
)

INSTRUCTION_FIELDS = [
    "timestamp",
    "pilot_id",
    "flight_id",
    "number",
    "instruction",
    *[TARGET_COLUMN[metric] for metric in METRICS],
]

UNITS = {"altitude": "ft", "heading": "deg", "vertical_speed": "ft/min", "airspeed": "kts"}

# Port 5001 is what the relay's mirror box suggests. This replaces the capture
# logger for a live flight, since it writes the same columns and more.
DEFAULT_PORT = 5001


def now() -> datetime:
    return datetime.now(timezone.utc)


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


def record_samples(
    samples: queue.Queue, flight: LiveFlight, lock: threading.Lock, log: CsvLog
) -> None:
    """Score and write each sample as it comes off the queue, until STOP."""
    while True:
        item = samples.get()
        if item is STOP:
            return
        values, at = item
        with lock:
            row = flight.add_sample(values, at)
        log.write(row)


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

    def instruction(self, *, given, total, text, settling, next_text, targets):
        print(f"Instruction {given}/{total} given: {text}")
        if not settling:
            print("  no target changed, so nothing settles")
        self._settling(settling)
        self._next(next_text)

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

    def instruction(self, *, given, total, text, settling, next_text, targets):
        emit(
            "instruction",
            given=given,
            total=total,
            text=text,
            next=next_text,
            settling=_whole_seconds(settling),
            targets=targets,
        )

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
    return {
        "timestamp": at.isoformat(timespec="milliseconds"),
        "pilot_id": flight.pilot_id,
        "flight_id": flight.flight_id,
        "number": flight.given,
        "instruction": instruction.text,
        # The targets in force after it, so a turn's row still shows the altitude it keeps.
        **{TARGET_COLUMN[metric]: value for metric, value in flight.current_targets.items()},
    }


def instructions_path(csv_path: Path) -> Path:
    return csv_path.with_name(f"{csv_path.stem}_instructions.csv")


def resume(flight: LiveFlight, path: Path) -> None:
    """
    Give `flight` again the instructions already logged for it in `path`, at
    the times they were given, so a restarted sidecar carries on with the
    targets in force and any settle window still running.

    Exits if they are not the start of `flight`'s brief, since a restart with
    another brief would score the flight against the wrong targets.
    """
    if not path.exists():
        return
    with path.open(newline="", encoding="utf-8") as handle:
        logged = [row for row in csv.DictReader(handle) if row["flight_id"] == flight.flight_id]
    remedy = "Pass the brief that flight was flown with, or a new --flight-id."
    for row in logged:
        number = flight.given + 1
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
        flight.instruct(datetime.fromisoformat(row["timestamp"]))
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

    recorder = threading.Thread(
        target=record_samples, args=(samples, flight, lock, samples_log), daemon=True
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

    try:
        for _ in commands():
            at = now()
            with lock:
                instruction = flight.instruct(at)
                if instruction is not None:
                    row = instruction_row(flight, instruction, at)
                    settling = flight.settling(at)
                    targets = dict(flight.current_targets)
            if instruction is None:
                reporter.exhausted()
                continue
            instructions_log.write(row)
            reporter.instruction(
                given=flight.given,
                total=len(brief),
                text=instruction.text,
                settling=settling,
                next_text=next_instruction(flight),
                targets=targets,
            )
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
