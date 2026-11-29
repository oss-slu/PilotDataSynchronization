"""Pilot metadata, and the snapshot of it each Flight was flown with (#291).

The relay writes two files beside the telemetry:

- ``pilots.csv``: one row per Pilot, their metadata as it is now.
- ``flights.csv``: one row per Flight, with a snapshot of the pilot's metadata
  taken when the Flight started. Editing a pilot later never rewrites it.

Join metadata onto Samples by ``flight_id`` through ``flights.csv``, not by
``pilot_id`` through ``pilots.csv``, so each Flight carries the metadata it was
flown with. Column definitions are in ``docs/telemetry_schema.md`` section 4b.
"""

from __future__ import annotations

from pathlib import Path

import pandas as pd

from pilot_inference.paths import DATA_DIR

PILOTS_CSV = DATA_DIR / "pilots.csv"
FLIGHTS_CSV = DATA_DIR / "flights.csv"

# The Pilot metadata copied into each Flight's row when it started.
SNAPSHOT_COLUMNS = ["certification_level", "flight_hours", "pilot_rating"]

PILOTS_COLUMNS = ["pilot_id", *SNAPSHOT_COLUMNS]
FLIGHTS_COLUMNS = [
    "flight_id",
    "pilot_id",
    "mode",
    "started_at",
    "brief",
    *SNAPSHOT_COLUMNS,
]


def _read_csv(path: Path, columns: list[str]) -> pd.DataFrame:
    """Read a relay CSV with every column as text except ``flight_hours``.

    Only an empty cell is missing; text such as "NA" is kept as written. A
    missing, empty or whitespace-only file has no rows, as the relay treats it.
    """
    if not path.exists() or not path.read_text(encoding="utf-8").strip():
        return pd.DataFrame(columns=columns)
    dtype = {column: str for column in columns}
    dtype["flight_hours"] = float
    return pd.read_csv(
        path,
        usecols=columns,
        dtype=dtype,
        keep_default_na=False,
        na_values=[""],
    )[columns]


def load_pilots(path: Path = PILOTS_CSV) -> pd.DataFrame:
    """Every pilot's current metadata. A missing file means no pilots."""
    return _read_csv(path, PILOTS_COLUMNS)


def load_flights(path: Path = FLIGHTS_CSV) -> pd.DataFrame:
    """Every Flight with its metadata snapshot. A missing file means no Flights.

    Ids stay text, ``flight_hours`` is a float, and a blank cell is missing
    (NaN).
    """
    return _read_csv(path, FLIGHTS_COLUMNS)


def _as_text(ids: pd.Series) -> pd.Series:
    """``ids`` as strings, leaving missing values missing."""
    return ids.astype(str).where(ids.notna())


def attach_flight_metadata(samples: pd.DataFrame, flights: pd.DataFrame) -> pd.DataFrame:
    """``samples`` with each Flight's mode, start, Brief and metadata snapshot added.

    Every Sample is kept, in its original order. A Flight with no row in
    ``flights``, or a blank snapshot, gets NaN rather than being dropped.

    Ids are compared as text, and the returned frame carries the text versions of
    ``flight_id`` and ``pilot_id``; ``samples`` itself is not changed. An id read
    as a number has already lost its leading zeros (``"007"`` becomes ``7``), so
    read telemetry ids as text (``dtype=str``) to keep them joinable.

    Raises ``ValueError`` if ``samples`` has no ``flight_id`` or ``pilot_id``
    column, if a Flight appears twice in ``flights``, or if a Sample's
    ``pilot_id`` differs from the ``pilot_id`` on its Flight's row.
    """
    if "flight_id" not in samples.columns:
        raise ValueError(
            "The samples have no flight_id column, so there is no Flight to join "
            "metadata by. They may predate flight ids (#211)."
        )
    if "pilot_id" not in samples.columns:
        raise ValueError(
            "The samples have no pilot_id column, so each Sample's pilot cannot be "
            "checked against its Flight."
        )
    samples = samples.assign(
        flight_id=_as_text(samples["flight_id"]), pilot_id=_as_text(samples["pilot_id"])
    )

    duplicated = sorted(flights.loc[flights["flight_id"].duplicated(), "flight_id"].unique())
    if duplicated:
        raise ValueError(f"These Flights have more than one row in flights: {duplicated}")

    flight_pilot = samples["flight_id"].map(flights.set_index("flight_id")["pilot_id"])
    # A Flight with no row has no pilot to disagree with.
    disagree = flight_pilot.notna() & (samples["pilot_id"] != flight_pilot)
    if disagree.any():
        mismatched = sorted(samples.loc[disagree, "flight_id"].unique())
        raise ValueError(
            f"Samples whose pilot_id differs from their Flight's row: {mismatched}"
        )

    metadata = flights.drop(columns=["pilot_id"])
    return samples.merge(metadata, on="flight_id", how="left")


def flights_missing_metadata(samples: pd.DataFrame) -> list[str]:
    """Sorted ids of the Flights in ``samples`` that have no metadata snapshot.

    ``samples`` is the result of ``attach_flight_metadata``. A Flight has no
    snapshot when all of its ``SNAPSHOT_COLUMNS`` are missing.
    """
    blank = samples[SNAPSHOT_COLUMNS].isna().all(axis=1)
    return sorted(samples.loc[blank, "flight_id"].dropna().unique())
