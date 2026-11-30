# Telemetry Data Schema & Performance Deviation Metrics

This document is the contract for pilot telemetry data used by every downstream
script (feature engineering, deviation calculation, clustering). It reflects what
the X-Plane plugin actually emits today, plus the fields the client
(Dr. Gajapriya) has asked for that we still need to add.

Source context: the "Client Requirements Summary — Dr. Gajapriya" meeting notes
(client kickoff meeting), the plugin implementation in
[xplane_plugin/src/pilotdatasync-xp11.cpp](../xplane_plugin/src/pilotdatasync-xp11.cpp),
and the DataRef reference in [xplane_plugin/docs/key_datarefs.md](../xplane_plugin/docs/key_datarefs.md).

## 1. What the plugin outputs today

The plugin reads pilot-side cockpit DataRefs at up to 20 Hz (an X-Plane flight
loop sends one sample every 50ms, whether or not the plugin's window is shown)
and streams them through Baton → Relay → `inference/pilot_inference/capture/data_logger.py`, which
writes one CSV row per complete sample.

Current CSV output (`inference/data/session_flight_data.csv`, one file per
collection session). The CSVs committed under `inference/data/` were logged
before `pilot_id` and `flight_id` existed and do not have those two columns:

| Field | Type | Units | Source (DataRef) | Notes |
|---|---|---|---|---|
| `timestamp` | ISO-8601 string (UTC, ms precision) | — | wall-clock time at CSV write, not sim time | Set by `data_logger.py`, not the plugin |
| `pilot_id` | string | — | `--pilot-id` on `data_logger.py` | Identifies the pilot; must match the Flight's row in `flights.csv` (§4b). Defaults to `unknown` when the argument is omitted |
| `flight_id` | string | — | `--flight-id` on `data_logger.py` | One flight; the join key to Pilot metadata through `flights.csv` (§4b). Defaults to a UTC timestamp generated per relay connection |
| `altitude` | float | feet (data collected before #196 is feet × 3.28084, see below) | `sim/cockpit2/gauges/indicators/altitude_ft_pilot` | Pilot's barometric altimeter reading |
| `heading` | float | degrees magnetic | `sim/cockpit2/gauges/indicators/heading_AHARS_deg_mag_pilot` | AHARS-sourced |
| `vertical_speed` | float | feet/min | `sim/cockpit2/gauges/indicators/vvi_fpm_pilot` | Positive = climbing |
| `velocity` | float | knots (data collected before #196 is knots × 1.94384, see below) | `sim/cockpit2/gauges/indicators/airspeed_kts_pilot` | Indicated airspeed, not true airspeed |
| `roll` | float | degrees | `sim/cockpit2/gauges/indicators/roll_AHARS_deg_pilot` | |
| `pitch` | float | degrees | `sim/cockpit2/gauges/indicators/pitch_AHARS_deg_pilot` | |
| `yaw` | float | degrees | `sim/flightmodel/position/psi` | This is X-Plane's **true heading**, not a yaw angle — no pilot-side yaw DataRef exists. In committed data it tracks `heading` within a near-constant magnetic-variation offset, so it's effectively a near-duplicate of `heading` rather than independent signal |
| `g_force` | float | G | `sim/flightmodel/forces/g_nrml` | Vertical (normal) component only; horizontal/side G is read by the plugin but not sent |

Most values are pilot-side instrument readings (subject to simulated sensor
error), not the aircraft's raw physical state — see note 2 in
`key_datarefs.md`. `yaw` and `g_force` are exceptions: both come from
`sim/flightmodel/*` DataRefs rather than a pilot-side instrument.

### Weather columns (#292)

Every row also records the **Weather** X-Plane simulated at the time, after
the columns above. These are X-Plane 11 DataRefs (the lab runs X-Plane 11;
X-Plane 12 deprecated all of them and changed several units). Each column's
name carries its unit, and the plugin sends every value in the DataRef's own
unit with no conversion, so a unit mistake like the pre-#196 one can't creep
in on the way.

| Field | Type | Units | Source (DataRef) | Notes |
|---|---|---|---|---|
| `wind_speed_ms` | float | metres/second | `sim/weather/wind_speed_kt` | **Not knots**, despite the DataRef's name: X-Plane's DataRefs.txt says "this dataref is in meters/second - the dataref NAME has a bug". The effective wind at the aircraft |
| `wind_direction_degt` | float | degrees true | `sim/weather/wind_direction_degt` | Direction the wind blows from, at the aircraft. True, unlike `heading` (magnetic); `yaw` is true heading, so crosswind can be computed against it |
| `visibility_m` | float | metres | `sim/weather/visibility_reported_m` | The reported visibility, as the weather window shows it |
| `temperature_c` | float | °C | `sim/weather/temperature_ambient_c` | Outside air at the aircraft's altitude |
| `sealevel_pressure_inhg` | float | inHg | `sim/weather/barometer_sealevel_inhg` | Sea-level pressure (the altimeter setting), not the pressure at the aircraft, which mostly tracks altitude |
| `cloud_coverage_0`..`_2` | float | 0–4 | `sim/weather/cloud_coverage[0]`..`[2]` | One per cloud layer: 0 clear, 1 few, 2 scattered, 3 broken, 4 overcast |
| `cloud_base_m_0`..`_2` | float | metres MSL | `sim/weather/cloud_base_msl_m[0]`..`[2]` | Base of each cloud layer. X-Plane's docs don't say which index is the lowest layer, so layers are recorded as X-Plane numbers them |
| `rain_ratio` | float | 0–1 | `sim/weather/rain_percent` | Share of rain falling. "percent" in the name, but the value is a ratio |

Names and units are from X-Plane 11.55's DataRefs.txt and have **not yet been
checked against a running X-Plane 11** on the lab PC. Do that before relying
on them, by comparing a few values with X-Plane's weather settings.

**A missing value is an empty cell, never 0.** For weather, 0 is a real
value (calm wind, 0 °C, clear sky), so the plugin sends `NaN` for a DataRef
X-Plane did not find (unlike the flight values, see #185), logs the missing
name to Log.txt, and the logger writes the cell blank. Rows from a plugin
older than #292, which sends no weather at all, are logged with every weather
cell blank. CSVs logged before #292, including everything committed under
`inference/data/`, have no weather columns; `merge_flights` merges such a
Flight with the newer ones by leaving its weather cells blank.

### The paired wire payload (#184)

The plugin sends 16 values per sample, not 8: both halves of every value,
flightmodel first, in the order the relay turns into iMotions entries.

| position | 0, 1 | 2, 3 | 4, 5 | 6, 7 | 8, 9 | 10, 11 | 12, 13 | 14, 15 |
|---|---|---|---|---|---|---|---|---|
| value | altitude | airspeed | vertical speed | heading | roll | pitch | yaw | g force |

Each pair becomes one iMotions entry carrying two values, `FlightModel*` then
`Pilot*`, for example `E;1;PilotDataSync;;;;;AltitudeSync;1248.2;1250.5`.
`data_logger.py` records the second value, because the dataset is defined as
pilot-side readings (see GLOSSARY.md, "Pilot reading").

Note the order: vertical speed comes before heading. The older pilot-only
payload sent heading third and the relay reordered it on the way out; the
paired payload is in entry order so the relay pairs straight through.

The flightmodel half is converted into the pilot half's units in the plugin,
since `sim/flightmodel/position/elevation` is metres and
`sim/flightmodel/position/true_airspeed` is metres per second while the pilot
DataRefs are already feet and knots. Airspeed also differs in kind, not only in
sensor error: the flightmodel half is true airspeed and the pilot half is
indicated, so the gap between them grows with altitude.

`yaw` and `g_force` have no pilot-side DataRef, so both halves carry the
flightmodel value and are always equal.

**Weather follows at positions 16–27 (#292)**, so a sample is 28 values. The
12 weather values, in the order of the Weather columns table above, have no
flightmodel/pilot pair. The relay sends them as one iMotions entry of their
own, `WeatherSync`, carrying all 12 values, and sends it *before* the eight
paired entries, so a listener knows a new sample has begun. `iMotions.xml`
declares `WeatherSync` whatever the toggles are. Positions 0–15 are unchanged,
and the relay still accepts 16 values (no weather entry is sent).

**Release the plugin and relay together.** A relay older than #292 given 28
values pairs the first 16 correctly and silently drops the weather: nothing
breaks, but no weather reaches iMotions or the CSV. Regenerate `iMotions.xml`
from the new relay too, or iMotions will not accept the `WeatherSync` entry.
The logger also refuses to append to a session CSV logged before #292, since
its header has no weather columns; move the old file aside.

**Older plugins send 8 values.** The relay still accepts 8 (and 4) and fills
the flightmodel half with a copy of the pilot value, because it has nothing
else to put there. Data captured that way cannot be used to compare the two
halves, in the same way that pre-#196 data cannot be used at face value for
`altitude` and `velocity`.

**Older data has mis-scaled `altitude` and `velocity` (fixed in #196):** before
#196, the plugin multiplied `altitude_ft_pilot` (already feet) by 3.28084 and
`airspeed_kts_pilot` (already knots) by 1.94384 before sending. Data collected
with the fixed plugin is in feet and knots. The CSVs committed under
`inference/data/` were collected before the fix, so their `altitude` and
`velocity` columns, and the labels derived from them, are still scaled by
those factors. Divide `altitude` by 3.28084 and `velocity` by 1.94384, or
re-collect the data, before using it.

## 2. What the client asked for vs. what exists

The client's four flight-dynamics factors — **heading, vertical airspeed,
altitude, airspeed** — are covered by the fields above. `roll`, `pitch`,
`yaw`, and `g_force` are extra fields the plugin already emits but the client
did not ask for; keep them, since they're free and may help explain clustering
outliers, but they are not part of the deviation metric set.

## 3. Gap: no "designated" (target) values today

**This is the critical gap.** The client's performance metric is defined as
`deviation = actual − designated` (target), e.g. "plugin set to fly at
300,000 ft, actual reading is 290,000 ft." Right now:

- The plugin only reads and sends **actual** instrument values. There is no
  DataRef read, UI control, or CSV column for a *designated/target* value for
  altitude, heading, vertical speed, or airspeed.
- Nothing in `relay/` or `data_logger.py` defines or stores a target value
  either. The one exception is a flight we fly ourselves: there we are the
  instructor, and `live_groups.py` takes the targets from a **Brief** we wrote
  and writes them into its CSV (docs/adr/0004, `inference/README.md`). The
  client's own targets are still missing.

To satisfy the client's requirement, the pipeline needs a source of target
values per flight (or per flight segment), one of:

1. **Instructor/scenario-defined targets** — a target altitude/heading/speed
   assigned for a given exercise or leg, entered before or during the flight
   (e.g. via the plugin UI or a scenario config file), OR
2. **Autopilot/FMS target DataRefs** — X-Plane exposes commanded values for
   some parameters (e.g. autopilot altitude/heading bugs) that could stand in
   for "designated" values when the autopilot is being used as the reference.

Until one of these is implemented for the client's flights, `target_*`
columns in section 4 will be unpopulated (`NaN`) for her data, and deviation
can only be computed from synthetic data or from flights we brief ourselves. **Flag this to the client
directly:** ask whether "designated" means an instructor-assigned briefing
target, an autopilot bug setting, or something else, since the schema and
ingestion path differ depending on the answer.

## 4. Full schema (target state)

### 4a. Telemetry table (one row per sample)

| Field | Type | Units | Source | Status |
|---|---|---|---|---|
| `timestamp` | ISO-8601 string, UTC | — | `data_logger.py` or `live_groups.py` | exists |
| `pilot_id` | string | — | `data_logger.py` or `live_groups.py` | exists, see capture-point note below |
| `flight_id` | string | — | `data_logger.py` or `live_groups.py` | exists, see capture-point note below |
| `altitude` | float | ft MSL | plugin | exists |
| `target_altitude` | float | ft MSL | our **Brief**, via `live_groups.py`; client's source TBD (§3) | ours only; client's **missing** |
| `altitude_deviation` | float | ft | computed | derived, see §5 |
| `heading` | float | deg magnetic | plugin | exists |
| `target_heading` | float | deg magnetic | our **Brief**, via `live_groups.py`; client's source TBD | ours only; client's **missing** |
| `heading_deviation` | float | deg | computed | derived, see §5 |
| `vertical_speed` | float | ft/min | plugin | exists |
| `target_vertical_speed` | float | ft/min | our **Brief**, via `live_groups.py`; client's source TBD | ours only; client's **missing** |
| `vertical_speed_deviation` | float | ft/min | computed | derived, see §5 |
| `velocity` (airspeed) | float | kts (indicated) | plugin | exists |
| `target_airspeed` | float | kts | our **Brief**, via `live_groups.py`; client's source TBD | ours only; client's **missing** |
| `airspeed_deviation` | float | kts | computed | derived, see §5 |
| `roll` | float | deg | plugin | exists (extra, not part of deviation set) |
| `pitch` | float | deg | plugin | exists (extra) |
| `yaw` | float | deg | plugin | exists (extra); true heading, see §1 |
| `g_force` | float | G | plugin | exists (extra) |
| `wind_speed_ms` … `rain_ratio` | float | per column, see §1 Weather columns | plugin, X-Plane 11 weather | exists (#292); blank when missing |

**`pilot_id` / `flight_id` capture point:** these are captured at the logger,
not in the plugin or relay. baton's `send` takes a `CxxVector<f32>`, and the
relay emits one fixed-format iMotions event per value, so there's no slot for
a string id in the 20 Hz stream, and both ids are constant for a whole flight
anyway. `data_logger.py` takes `--pilot-id` and `--flight-id` and writes them
into every row, which leaves the plugin, baton, and relay untouched. When
`--flight-id` is omitted, a UTC timestamp is generated for each relay
connection. When `--pilot-id` is omitted, rows are written as `unknown` and
cannot be grouped per pilot. `live_groups.py`, which replaces the logger for a
flight we brief, takes the same two arguments and also writes the `target_*`
columns, blank where a target is not being scored (its **Settle window**). Its
generated flight id is one per run rather than per connection, so a mirror
reconnect continues the same flight.

### 4b. Pilot metadata (`pilots.csv` and `flights.csv`, #291)

**Pilot metadata** lives in two files in `inference/data/`, written by the
relay (`relay/src/pilots.rs`). The relay's screens that fill them in arrive
with #290; until then nothing writes them. Both are plain CSV with a header
row, written whole and then renamed into place so a reader never sees half a
file:

- **`pilots.csv`**: one row per pilot, their metadata as it is now. Editing a
  pilot replaces their row.
- **`flights.csv`**: one row per **Flight**, written when it starts, with a
  snapshot of the pilot's metadata at that moment. Editing a pilot later
  never changes it, so updated metadata applies to new Flights only.

Join metadata onto Samples by `flight_id` through `flights.csv`, not by
`pilot_id` through `pilots.csv`, so each Flight carries the metadata it was
flown with. `pilot_inference.pilot_metadata.attach_flight_metadata` does this.
It keeps every Sample, leaves the snapshot blank (NaN) for a Flight with no
metadata, and raises an error if a Sample's `pilot_id` disagrees with its
Flight's row. `flights_missing_metadata` lists the Flights with that gap.

`pilots.csv` columns:

| Field | Type | Units | Notes |
|---|---|---|---|
| `pilot_id` | string | — | unique; one row per pilot |
| `certification_level` | string (categorical) | — | e.g. Student, Private, Commercial, ATP — exact category set TBD with client |
| `flight_hours` | float | hours | total logged flight hours |
| `pilot_rating` | string or numeric | — | client mentioned "pilot rating" as distinct from certification; the client says it is the type of certification, not a performance score (see below) |

`certification_level` and `pilot_rating` are free text until the client
settles their categories. `flight_hours` is blank when unknown.

`flights.csv` columns:

| Field | Type | Notes |
| --- | --- | --- |
| `flight_id` | string | unique; the join key to the telemetry table |
| `pilot_id` | string | must match the `pilot_id` on the Flight's Samples |
| `mode` | `capture` or `live_groups` | **Capture mode** or **Live groups mode**, fixed for the Flight |
| `started_at` | RFC 3339 timestamp with offset | when the relay started the Flight |
| `brief` | string | the **Brief** flown; blank in Capture mode, required in Live groups mode |
| `certification_level`, `flight_hours`, `pilot_rating` | as in `pilots.csv` | the snapshot; all three blank when the pilot had no metadata when the Flight started |

**Answered by the client:** `pilot_rating` is the type of certification, not an
evaluative score (see [client_meeting_notes.md](client_meeting_notes.md)). It
is still unclear whether it differs from `certification_level`. The client
prioritizes `flight_hours` over certification, and agreed it is used after
clustering, not as a feature.

**Heading reference:** the client says the scenario's route headings are
**true** headings, but `heading` above is magnetic. Resolve this before
targets are populated.

## 5. Deviation formulas

Deviation is defined consistently as **actual − designated (target)** for
each metric, per the client's example (actual 290,000 ft vs. target 300,000 ft
→ deviation = −10,000 ft).

```
altitude_deviation         = altitude - target_altitude              (ft)
heading_deviation          = angular_diff(heading, target_heading)   (deg, range [-180, 180))
vertical_speed_deviation   = vertical_speed - target_vertical_speed  (ft/min)
airspeed_deviation         = velocity - target_airspeed              (kts)
```

`heading_deviation` cannot use plain subtraction because heading wraps at
360°/0° (e.g. actual 5°, target 355° should deviate by +10°, not −350°).
Use a wrapped angular difference:

```
angular_diff(actual, target) = ((actual - target + 180) mod 360) - 180
```

This formula assumes **floored modulo** (Python's `%` and `numpy.mod` both
behave this way). It does not hold as written in C++ or Rust, where `%`/`fmod`
return a negative remainder for a negative left-hand side — both the plugin
and the relay are implemented in those languages, so a direct port of this
line would be wrong there. The formula's output range is also `[-180, 180)`:
a difference of exactly +180° maps to -180°. The shared helper is
`angular_diff` in `inference/pilot_inference/angles.py`; both `performance/features.py` and
`event_classification/label_generator.py`'s `_calculate_heading_change` (a related turn-rate
quantity) call it, so they agree at that boundary. Point any new heading
computation at the helper rather than re-deriving this formula.

The airspeed columns are named `airspeed_*` to match the glossary, while the
raw telemetry column keeps its name, `velocity`.

`inference/pilot_inference/performance/features.py` summarises deviation per flight and per pilot in raw
units: mean absolute deviation (`_mad`), standard deviation of the signed
deviation (`_std`), mean signed deviation (`_bias`) and the absolute value of
each flight's `_bias` (`_abs_bias`) for each metric, plus the number of samples
used (`_rows_used`, per flight). A pilot's features are the mean of their
flights' features, with a `flights` count. `_abs_bias` is taken per flight
before the average, so a pilot 50 ft high on one flight and 50 ft low on
another has `_bias` 0 but `_abs_bias` 50. Units differ in
scale (ft vs. deg vs. kts), so scaling across pilots is done by the clustering
step, not here; do not z-score per pilot, which would erase the differences
between pilots.

## 6. Summary of gaps to flag to the client

1. **No designated/target values are currently captured** for altitude,
   heading, vertical speed, or airspeed — the single largest gap, since the
   client's entire performance metric depends on it. Need a decision on
   source (instructor-assigned scenario target vs. autopilot bug).
2. **Pilot metadata is stored but not yet collected.** `pilots.csv` and
   `flights.csv` (§4b) hold certification level, flight hours and pilot
   rating, and the relay writes them once its start menu lands (#290).
   Until then nothing fills them in.
3. **`pilot_rating` is ambiguous** — needs clarification from the client on
   whether it's a licensing rating or a performance score.
4. **`pilot_id` / `flight_id` are captured, but only if the logger is told.**
   `data_logger.py` writes both columns. Runs started without `--pilot-id`
   record `unknown`, which cannot be grouped per pilot or joined to pilot
   metadata, so the ids have to be supplied at collection time.
5. **Timestamp is wall-clock, not simulation time** — fine for a single
   continuous session, but worth noting if flights are paused/resumed.
6. **The committed `altitude` and `velocity` data is mis-scaled.** It was
   collected before the #196 fix and needs rescaling or re-collection (see §1).
7. **`yaw` is effectively a duplicate of `heading`** (true heading vs.
   magnetic heading, offset by magnetic variation) rather than independent
   signal — worth reconsidering as a model feature.
