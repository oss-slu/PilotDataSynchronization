"""
Rebuild one CSV of every Flight's Samples from the per-Flight files (#290).

Capture mode writes each Flight to ``data/flights/<flight_id>.csv``. This
stacks them under one header into ``data/all_flights.csv``, one file of every
Flight for the clustering. Nothing reads it by default yet: pass its path to
``performance.compute_features --input``. The per-Flight files are never changed, so rebuilding is
always safe. Pilot metadata is deliberately not joined in: it checks the
groups after they form and must not shape them (docs/adr/0001); use
``pilot_inference.pilot_metadata.attach_flight_metadata`` when you need it.

Usage (from inference/, after uv sync):
    uv run python -m pilot_inference.capture.merge_flights
"""

from __future__ import annotations

import argparse
import contextlib
import os
import sys
import tempfile
from pathlib import Path

from pilot_inference.paths import DATA_DIR

FLIGHTS_DIR = DATA_DIR / "flights"
ALL_FLIGHTS_CSV = DATA_DIR / "all_flights.csv"

NEWLINE = chr(10)


def _flight_files(flights_dir: Path) -> list[Path]:
    """The ``*.csv`` files directly in ``flights_dir``, in file-name order."""
    if not flights_dir.is_dir():
        return []
    return sorted((p for p in flights_dir.glob("*.csv") if p.is_file()), key=lambda p: p.name)


def _read_lines(path: Path) -> list[str]:
    """The non-blank lines of ``path`` as written, whatever its line endings."""
    # Universal newlines turn CRLF into LF. Splitting on LF alone, not
    # str.splitlines, keeps other characters a quoted field might hold from
    # breaking a row.
    with path.open(encoding="utf-8-sig") as file:
        return [line for line in file.read().split(NEWLINE) if line.strip()]


def merge_flights(flights_dir: Path = FLIGHTS_DIR, output: Path = ALL_FLIGHTS_CSV) -> int:
    """Write every ``*.csv`` in ``flights_dir`` to ``output`` under one header.

    Returns the number of Samples written. Values are copied as written, not
    parsed. Raises ValueError, leaving ``output`` as it was, when there are no
    Flights or a Flight's columns differ from the others'.
    """
    files = _flight_files(flights_dir)
    if not files:
        raise ValueError(f"No Flights: no *.csv files in {flights_dir}")

    header = None
    rows: list[str] = []
    for path in files:
        lines = _read_lines(path)
        if not lines:
            raise ValueError(f"{path.name} is empty: it has no header line")
        if header is None:
            header = lines[0]
        elif lines[0] != header:
            raise ValueError(
                f"{path.name} has different columns from {files[0].name}: "
                f"{lines[0]!r} instead of {header!r}"
            )
        rows.extend(lines[1:])

    # Everything is valid. Write beside the output, then swap it in, so a
    # failure never leaves a half-written or missing merge.
    output.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(dir=output.parent, prefix=output.name + ".", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline=NEWLINE) as file:
            file.write(header + NEWLINE)
            file.writelines(row + NEWLINE for row in rows)
        os.replace(temp_name, output)
    except BaseException:
        with contextlib.suppress(OSError):
            os.remove(temp_name)
        raise
    return len(rows)


def main(argv=None) -> None:
    # No path options: the command line only ever merges the fixed data/
    # folders, so it cannot be pointed at other files to read or overwrite.
    parser = argparse.ArgumentParser(
        description="Merge data/flights/*.csv into data/all_flights.csv."
    )
    parser.parse_args(argv)

    try:
        samples = merge_flights(FLIGHTS_DIR, ALL_FLIGHTS_CSV)
    except ValueError as error:
        print(error, file=sys.stderr)
        raise SystemExit(1) from error
    flights = len(_flight_files(FLIGHTS_DIR))
    print(f"Wrote {samples} Samples from {flights} Flights to {ALL_FLIGHTS_CSV}")


if __name__ == "__main__":
    main()
