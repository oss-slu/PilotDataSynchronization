# Inference

This directory holds the Python side of the project: collecting telemetry from the relay, and
forming **performance groups** of pilots from how far they deviate from their targets (see
`GLOSSARY.md`). The older flight event classification pipeline (a rule-based labeler and a Random
Forest) is kept in its own folder, **out of scope** for the client's request; see
[Out of scope: event classification](#out-of-scope-event-classification).

## Layout

```
inference/
  pyproject.toml, uv.lock
  briefs/                       instructions with targets, for flights we fly ourselves
  data/                         input and output CSVs (not code)
    prepared/                   train/test splits written by event_classification
  models/                       trained models (not tracked; train_model.py writes them)
  pilot_inference/              the package
    angles.py                   wrapped angular difference, shared
    paths.py                    where data/ and models/ are
    pilot_metadata.py           reads pilots.csv and flights.csv, joins each Flight's metadata onto Samples
    capture/                    data_logger.py, replay.py, merge_flights.py (rebuilds data/all_flights.csv)
    performance/                features, clustering, synthetic pilots, live groups and their CLIs
    event_classification/       OUT OF SCOPE: labeler, Random Forest, evaluation
  tests/                        mirrors pilot_inference/
```

## Prerequisites

**Supported Python version: 3.11 or newer** (matches `.python-version`)

Using [uv](https://docs.astral.sh/uv/) (recommended):

```
cd inference
uv sync
```

`uv sync` reads `pyproject.toml` / `uv.lock`, creates `inference/.venv` and installs the
`pilot_inference` package into it in editable mode, so `python -m pilot_inference...` works from
any directory. Prefix commands with `uv run` (from the project root, add `--project inference`),
or activate `inference/.venv` and run `python` directly.

Or with a plain virtual environment, from the project root:

```
python -m venv .venv

# Windows
.venv\Scripts\activate

# macOS/Linux
source .venv/bin/activate

python -m pip install -e inference
```

The plain-venv install does not include pytest; add it with `python -m pip install pytest`.

Use `python`, not `python3`: a Windows venv only contains `python.exe` (no `python3.exe`), so
`python3 -m pip` would fall through to a system Python instead of the activated venv.

## Commands

Run every command from `inference/` with `uv run` (or with the virtual environment activated).
Relative paths such as `--input` resolve against the current directory; the defaults always
resolve against `inference/data/`, wherever you run from.

```
# Capture: collect data from the relay (leave running while flying/simulating)
uv run python -m pilot_inference.capture.data_logger --port 5001 --pilot-id pilot-07 --flight-id 2026-10-12-leg1

# Performance groups, without hardware
uv run python -m pilot_inference.performance.generate_synthetic_pilots
uv run python -m pilot_inference.performance.compare_feature_sets
uv run python -m pilot_inference.performance.compute_features --input data/synthetic_pilot_telemetry.csv
uv run python -m pilot_inference.performance.cluster_pilots
uv run python -m pilot_inference.performance.cluster_pilots --k 3 --truth data/synthetic_pilot_tiers.csv

# Live groups during a flight (replaces the capture logger for that flight)
uv run python -m pilot_inference.performance.live_groups --brief briefs/example_level_holds.csv --pilot-id pilot-07
```

`--pilot-id` labels every row so samples can be grouped per pilot and joined to pilot metadata.
Without it the rows are written as "unknown". `--flight-id` is optional, but pass it for a real
session: without it each relay connection gets its own generated id, so a reconnect mid-flight
splits one flight into two. The logger writes `data/session_flight_data.csv`. Each row also
carries X-Plane's own weather (`wind_speed_ms` ... `rain_ratio`, the `WEATHER_FIELDS` in
`data_logger.py`, units in `docs/telemetry_schema.md`), blank when the plugin sent none or could not
read a value; 0 is a real value, never a stand-in for a missing one. A session file logged before
#292 has no weather columns, so the logger refuses to append to it: move it aside first. The same
goes for `live_groups`' `data/live_flight_data.csv`.

Type `q` and Enter to stop the logger, whether or not the relay is connected. It ends the relay
connection and closes the file; every complete sample is already on disk, since each row is
written as it arrives. Ctrl+C works too. Started with no console, as the relay window starts it,
the logger keeps logging until it is stopped from outside.

Point the relay at this listener with `Connect TCP`, or, when iMotions is recording the same
flight, with `Connect mirror` so both receive the stream (see the root README). A mirror reader
must keep reading: if it stops while it does slow work it loses copies, and then the mirror
itself, which does not reconnect on its own.

## Performance groups

| Step | Module                                            | Purpose                                                                                      | Input                                                                               | Output                                                                                  |
| ---- | ------------------------------------------------- | -------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| 1    | `pilot_inference.capture.data_logger`             | Collects live telemetry from the relay over TCP, tagged with `pilot_id` and `flight_id`      | Telemetry socket stream                                                             | `data/session_flight_data.csv`                                                          |
| 2a   | `pilot_inference.performance.generate_synthetic_pilots` | (Optional, no hardware needed) Generates synthetic pilots in 3 hidden skill tiers, with targets | none                                                                                | `data/synthetic_pilot_telemetry.csv`, `data/synthetic_pilot_tiers.csv`                  |
| 2    | `pilot_inference.performance.compute_features`    | Computes deviation features per flight and per pilot from telemetry that carries targets      | Telemetry CSV with `pilot_id`, `flight_id` and `target_*` columns (only 2a produces these today) | `data/flight_features.csv`, `data/pilot_features.csv`                                   |
| 3    | `pilot_inference.performance.cluster_pilots`      | Sweeps k, or with `--k` forms performance groups                                              | `data/pilot_features.csv`                                                           | Sweep: console only. `--k`: `data/pilot_clusters.csv`, `data/group_centres.csv`          |

### Deviation features

`pilot_inference.performance.compute_features` turns telemetry that carries targets into deviation
features per flight and per pilot (see `docs/telemetry_schema.md` section 5). The input needs
`pilot_id`, `flight_id`, the four actual values and `target_altitude`, `target_heading`,
`target_vertical_speed` and `target_airspeed`, in post-#196 units. The committed CSVs lack these
columns; until real flights carry them, use `generate_synthetic_pilots` (step 2a).

```
uv run python -m pilot_inference.performance.compute_features --input <telemetry_with_targets.csv>
```

Outputs `data/flight_features.csv` and `data/pilot_features.csv`, in raw units. Per metric
(altitude, heading, vertical speed, airspeed) it gives `_mad` (mean absolute deviation), `_std`
(standard deviation of the signed deviation), `_bias` (mean signed deviation) and `_abs_bias` (the
absolute value of each flight's `_bias`, averaged per pilot, so flights on opposite sides of the
target do not cancel). Clustering uses `_std` and `_abs_bias`. The flight file also has
`_rows_used`, the samples that had a valid deviation; the pilot file has a `flights` count
instead.

A flight with no valid target for a metric gets NaN for it and a warning, and its other metrics
are kept. A pilot's feature averages over the flights that have it; a pilot with none gets NaN and
a warning. Rows with a null `pilot_id` or `flight_id` raise an error.

### Pilots good at one factor and poor at another

By default every metric of a pilot stays inside that pilot's tier: the per-metric ranges of
adjacent tiers do not overlap, so a pilot who is tier 1 on altitude and tier 3 on heading cannot
be generated. `--mixed-share` takes one or two metrics of a share of pilots from a different
tier:

```bash
uv run python -m pilot_inference.performance.generate_synthetic_pilots --mixed-share 0.2
```

The default is 0, so existing cohorts and the ADR 0002 numbers are unchanged. `truth` gains
`mixed_metrics`, the count taken from elsewhere. The pilot's tier in `truth` is still its main
tier, the one the other metrics come from, so `--truth` is unaffected.

Mixing makes the cohort much harder to recover. Mean adjusted Rand index against the hidden tier,
k = 3, 15 pilots, seeds 0 to 11:

| Mixed share | 0 | 0.2 | 0.33 | 0.5 | 1.0 |
| --- | --- | --- | --- | --- | --- |
| Recovery | 0.78 | 0.57 | 0.36 | 0.18 | 0.08 |

Past about a fifth, the hidden tier stops being a coherent label: a pilot drawn half from tier 1
and half from tier 3 is not really in either. So small shares test mixed pilots usefully, and
large ones mostly measure the label falling apart. `test_clustering.py` keeps the unmixed bar and
adds a separate, looser one at a fifth.

### Steady pilots versus wobbly ones

By default a synthetic pilot's steady bias and its wobble come from one scale, so they rise and
fall together and a pilot who sits 200 ft low while flying smoothly cannot be generated.
`--independent-share` draws them separately for a share of pilots:

```bash
uv run python -m pilot_inference.performance.generate_synthetic_pilots --independent-share 0.5
```

The default is 0, so existing cohorts and the numbers in ADR 0002 are unchanged. `truth` gains a
`bias_over_wobble` column: 1.0 for a pilot with shared scales, above 1 for steadily off target,
below 1 for on target but oscillating. It is the generator's own number rather than one derived
from the telemetry, so a measurement using it is not circular.

`pilot_inference.performance.compare_feature_sets` uses that to test the claim ADR 0002 could only
argue structurally — that `mad` alone cannot tell those two pilots apart:

```bash
uv run python -m pilot_inference.performance.compare_feature_sets
```

It prints two comparisons. Tier recovery, which cannot settle the question because both kinds of
pilot share a tier; and the same two feature sets scored on steady-versus-oscillating *within* a
tier, which can. See ADR 0002's Evidence section for the result. Reproducing the whole Evidence
table, every feature set and both scales, is #231.

### Forming the groups

`pilot_inference.performance.cluster_pilots` groups pilots with KMeans on `std` and `|bias|` for
each metric, log-scaled and then standardized over the cohort (`docs/adr/0002`). Pilot metadata is
not an input; compare it against the groups afterwards (`docs/adr/0001`). Any pilot with a NaN
feature stops the run with an error naming the pilot and metric.

The script never picks k. Run it once without `--k` to print, for k = 2 to min(6, pilots // 3):

- `silhouette`: how cohesive and separated the groups are, from -1 to 1
- `stability`: mean adjusted Rand index between the full fit and refits on random 80% subsamples
  of pilots; 1 means the same groups every time

Then rerun with the chosen `--k`, which must be one of the swept values (so at least 6 pilots, and
3 or more per group on average). It writes each pilot's group and each group's centre, as the mean
of its members in raw units (ft, deg, ft/min, kts). For synthetic pilots, `--truth` also prints
the adjusted Rand index against the hidden tiers; the file must list each pilot once. The
synthetic tiers overlap, so this is below 1: the default seed gives 0.79, and generator seeds 0 to
11 range from 0.37 to 1.00.

### Live groups

`pilot_inference.performance.live_groups` is the sidecar from `docs/adr/0004`. It listens where
the capture logger would (port 5001, the relay's mirror suggestion) and prints, every 5 seconds,
the pilot's deviation features so far and the nearest performance group. Use it instead of the
logger for that flight: it writes the same columns plus the `target_*` columns to
`data/live_flight_data.csv`, and each instruction with its time to
`data/live_flight_data_instructions.csv`. Both files are appended to, like the logger's session
file, so one file can hold several flights and pilots. Running `compute_features` on it gives each
flight the features the console showed for it in `flight_features.csv`; the per-pilot features
average a pilot's flights.

The client's targets are not available yet, so live groups work on flights we fly ourselves,
where we are the instructor:

1. Write a brief: a CSV with an `instruction` column and a target per factor (`heading`,
   `altitude`, `airspeed`, `vertical_speed`), one row per instruction in order.
   `briefs/example_level_holds.csv` is four level holds. The first instruction sets all four
   targets; after that a blank cell keeps the target from the instruction before, as a real
   "turn right heading 360" keeps the altitude. Headings are magnetic, as the X-Plane heading
   indicator and the plugin show them.
2. Start `live_groups` with the brief and a `--pilot-id`, then press `Connect mirror` in the relay
   (or `Connect TCP` with no iMotions). It replaces the capture logger for the flight, so stop
   `data_logger` first; if the port is still taken, `live_groups` says so and exits.
3. Press Enter at the moment each instruction is spoken. The targets it changes are not scored
   for 30 seconds (`--settle`), so the turn or level-off does not count; targets it leaves alone,
   or restates at the same value, are scored throughout, so altitude lost in a turn counts.
   Type `q` and Enter to stop. The sidecar ends the relay connection, writes every sample it
   already received, then closes its files.
4. If the sidecar stops mid-flight, start it again with the same `--flight-id`, brief and
   `--settle`. It finds that flight's instructions in `data/live_flight_data_instructions.csv`,
   restores the targets of the last one at the time it was given (so a settle window still
   running carries on), says which instruction it resumed after, and shows the next. The
   console's scored time starts again from zero, but the CSV keeps one `flight_id`, so
   `compute_features` afterwards scores the whole flight. A brief whose instructions or targets
   differ from the logged ones is refused.

Instead of Enter, the Instructor can type what was said as a Callout (terms in `GLOSSARY.md`):
`callout turn right heading three six zero` (an ISO time may follow `callout` when it was spoken
earlier; without one it is now). The sidecar reads the heading, altitude and airspeed in it and
says whether they match the Brief's next instruction. `confirm` gives the instruction, timed when
it was spoken, with its settle window from then; a Callout that does not match is an Off-Brief
Instruction, which takes the next Brief step's place (never as a flight's first instruction).
`dismiss` changes nothing, and a Callout naming no target proposes nothing. `hold` keeps samples
from being scored or written until `confirm`, `dismiss`, Enter, or `--hold-limit` seconds (60) have
passed, so they are scored against the right instruction. A Callout confirmed after its hold ran out
cannot correct the samples already scored, so those stay judged against the earlier instruction.
Every instruction, proposal, dismissal and hold is also written in words to stderr, which the relay
keeps in the Flight's `.log`. The instructions CSV gains `callout` and
`off_brief` columns; one from before #294 has a different header, so move it aside.

The relay window runs this sidecar itself in Live groups mode (see the root README), writing
`data/live_flights/<flight id>.csv` per Flight; the steps above are for running it by hand.

With `--json`, stdout carries one JSON event per line and nothing else, for the relay that
runs the sidecar; the console text is unchanged without it. Besides the Brief's progress, the
events carry what the relay window draws: the reference cohort's pilots on a 2D map (`cohort`,
a PCA of the same scaled deviation features the groups are fitted on), the live pilot's place
on it (`status`, once every factor has something scored), and the Targets in force
(`instruction`, `resumed`). The events are written by
`pilot_inference/events.py`, and both sides are tested against `docs/listener_events.jsonl`, so
change that file when an event changes (see `docs/adr/0005`).

The sidecar is used on Windows, the lab machine's OS. It also stops cleanly on Linux and macOS,
where closing a listening socket alone does not wake a waiting `accept()`, so stopping before a
relay connects would otherwise hang. That case was checked under WSL; the tests run on Windows.

No group is shown until every factor has 60 seconds scored (`--min-scored`). Once one is, it
stays shown while a later instruction's factors settle, since the others are still scored. The
groups are fitted once at start-up on a reference cohort of 15 synthetic pilots with k = 3, and
the live pilot is placed in the nearest one without refitting, so the group numbers do not change
during the flight. The cohort is
synthetic, so the group demonstrates the pipeline; it does not measure the pilot against real
pilots.

To try it without X-Plane, replay a synthetic flight the cohort does not contain (another seed),
using its targets as a one-instruction brief:

```
uv run python -c "from pilot_inference.performance.generate_synthetic_pilots import generate_pilots; generate_pilots(3, seed=7)[0].to_csv('data/replay_pilots.csv', index=False)"
uv run python -m pilot_inference.capture.replay --input data/replay_pilots.csv --flight P03-F1 --brief-out briefs/replay.csv
uv run python -m pilot_inference.performance.live_groups --brief briefs/replay.csv --settle 0
# in a second terminal, then press Enter in the first
uv run python -m pilot_inference.capture.replay --input data/replay_pilots.csv --flight P03-F1
```

`replay` sends a telemetry CSV in the relay's packet format at 20 Hz (`--hz`), so either listener
reads it like a live flight. It needs a single flight, so pick one with `--flight`. A row with
the weather columns is sent with a `WeatherSync` entry first, a blank cell as missing; a CSV without
them sends none, as an older plugin does.

## Tests

```
uv sync              # installs pytest from the dev group
uv run pytest
```

`tests/` mirrors the package: `tests/capture/` (the logger and replay), `tests/performance/`
(deviation features, the synthetic pilot generator, performance groups including recovering the
synthetic tiers end to end, and live groups from replayed packets to a saved CSV), `tests/event_classification/` (the labeler's heading change), `tests/test_angles.py`
for the angle helper, and `tests/test_pilot_metadata.py` for the Pilot metadata join. `tests/fixtures/`
holds `pilots.csv` and `flights.csv` as the relay writes them; the relay's own tests check it writes
exactly those files, so they are the contract between the two sides.

## Out of scope: event classification

`pilot_inference/event_classification/` holds a rule-based labeler and a Random Forest that predict
one of 13 flight event labels (`TAXI`, `TAKEOFF`, `CRUISE`, `APPROACH`, `LANDING`, turns,
speed/altitude extremes, high-g events, and normal flight) for every sample. The client has not
asked for this; it is kept apart so it does not get in the way of the performance groups. Flight
segmentation is later work: the client segments flights by hand today, and detecting
instructions automatically (for example from audio) would replace that.

| Step | Module                                                   | Purpose                                                                                                                                 | Input                                          | Output                                                                       |
| ---- | -------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- | ---------------------------------------------------------------------------- |
| 1    | `pilot_inference.event_classification.generate_balanced_data` | (Optional, no hardware needed) Generates synthetic, class-balanced flight data                                                    | none                                           | `data/synthetic_flight_data.csv`                                             |
| 2    | `pilot_inference.event_classification.label_generator`   | Applies rule-based thresholds (altitude, speed, vertical speed, roll, g-force, heading change) to assign one of 13 labels per row        | `data/raw_flight_data.csv`                     | `data/labeled_flight_data.csv`                                               |
| 3    | `pilot_inference.event_classification.validate_labels`   | Sanity-checks the labeled dataset: required columns, valid label set, data ranges, spot-checks, and label distribution                  | `data/labeled_flight_data.csv`                 | Console report only (exit code 0/1)                                          |
| 4    | `pilot_inference.event_classification.prepare_data`      | (Optional) Cleans, median-fills, standardizes, and splits the labeled data into train/test CSVs, independent of training               | `data/labeled_flight_data.csv`                 | `data/prepared/*.csv`, `label_mapping.json`, `scaler_params.json`            |
| 5    | `pilot_inference.event_classification.train_model`       | Trains a Random Forest classifier (80/20 stratified split) and reports accuracy/precision/recall                                        | `data/labeled_flight_data.csv`                 | `models/bestModel.pkl`, `data/prepared/test.csv`                             |
| 6    | `pilot_inference.event_classification.evaluate_model`    | Loads the trained model, runs inference, and (if ground-truth labels are present) evaluates it                                          | Trained model + held-out test data (see below) | `predictions_output.csv`, `evaluation_metrics.json` (in `inference/`)        |

```
uv run python -m pilot_inference.event_classification.generate_balanced_data  # optional
uv run python -m pilot_inference.event_classification.label_generator
uv run python -m pilot_inference.event_classification.validate_labels
uv run python -m pilot_inference.event_classification.prepare_data            # optional
uv run python -m pilot_inference.event_classification.train_model
uv run python -m pilot_inference.event_classification.evaluate_model
```

### Which data the committed files come from

The committed `data/labeled_flight_data.csv` has 16,604 rows across 9 event classes and was
labeled from **`data/raw_flight_data_updated.csv`**. `label_generator` reads
`data/raw_flight_data.csv` (597 rows, 2 classes), so running it as documented **overwrites the
committed labeled file** with a much smaller one. Restore it with
`git checkout -- data/labeled_flight_data.csv`, or copy `raw_flight_data_updated.csv` over
`raw_flight_data.csv` first. Both raw files, and the labeled one, predate the `pilot_id` /
`flight_id` columns and the #196 unit fix (see `docs/telemetry_schema.md`).

`data/synthetic_flight_data.csv` (step 1) and `data/session_flight_data.csv` (capture) are not
read automatically: copy or rename the one you want to `data/raw_flight_data.csv` first.

### Step 4 and steps 5/6 are independent

`train_model` reads directly from `data/labeled_flight_data.csv`; it does **not** consume
`prepare_data`'s output. Run `prepare_data` only if you need a separately scaled/split copy of the
data (e.g. for a different model or notebook). `train_model` does write its own held-out 20% split
to `data/prepared/test.csv`, which `evaluate_model` reads first. This is a different file from
`prepare_data`'s `data/prepared/test_processed.csv`.

### Event labels

**Flight phases**

- `TAXI`: Ground operations (altitude < 50ft, speed < 30 knots)
- `TAKEOFF`: Transition from ground to air (low altitude, climbing, 50-100 knots)
- `CRUISE`: Steady flight at altitude (altitude > 3000ft, stable vertical speed)
- `APPROACH`: Descending for landing (500-3000ft, descending)
- `LANDING`: Final approach and touchdown (altitude < 500ft, descending)

**Maneuver events**

- `TURN_LEFT`: Left turn (roll < -5° or heading change < -3°/s)
- `TURN_RIGHT`: Right turn (roll > 5° or heading change > 3°/s)

**Speed events**

- `HIGH_SPEED`: Velocity > 200 knots
- `LOW_SPEED`: Velocity < 60 knots (while airborne)

**Altitude events**

- `HIGH_ALTITUDE`: Altitude > 10,000 feet
- `LOW_ALTITUDE`: Altitude < 1,000 feet (while airborne)

**Special events**

- `HIGH_G_FORCE`: G-force > 1.5g
- `NORMAL_FLIGHT`: Default steady flight (none of the above conditions)

See `FlightEventLabeler.label_row()` in `label_generator.py` for the exact priority order and
thresholds.

### Model details

`train_model` trains a `RandomForestClassifier` on 8 input features (`altitude`, `heading`,
`vertical_speed`, `velocity`, `roll`, `pitch`, `yaw`, `g_force`) against the `event_label` target,
with an 80/20 stratified train/test split. When run, it loads the labeled dataset, displays the
class distribution, splits into train/test sets, saves the held-out test split to
`data/prepared/test.csv`, trains the model, displays feature importance, evaluates on the test
set, prints accuracy/precision/recall, and saves the trained model.

Model parameters:

- `n_estimators`: 100 trees
- `max_depth`: None (unlimited depth)
- `min_samples_split`: 2
- `min_samples_leaf`: 1
- `random_state`: 42 (for reproducibility, both for the model and the train/test split)

`models/bestModel.pkl` is generated, so it is not tracked in git; run `train_model` to create it,
and load it with `joblib.load()`. The altitude and velocity it learns from are mis-scaled (see
`docs/telemetry_schema.md`), so it will not be right on current telemetry.

`evaluate_model` loads `models/bestModel.pkl`. It looks for test data in this order:
`data/prepared/test.csv` (the held-out split `train_model` saves, which the model never trained
on), then `data/labeled_flight_data.csv` (fallback; this is the full dataset the model _did_ train
on, so metrics from this fallback measure memorization, not generalization), then
`inference/labeled_flight_data.csv`. Run `train_model` before `evaluate_model` so the held-out
split exists and the first candidate is used.

## Troubleshooting

- **`ModuleNotFoundError: No module named 'pilot_inference'`**: the package is not installed in
  the environment you are running. Run `uv sync` in `inference/`, or `python -m pip install -e
  inference` in a plain venv. Check you are using that environment's `python`.
- **`ValueError: ... has columns [...], but this logger writes [...]` from `data_logger`**: `--csv`
  points at a CSV written before `pilot_id` and `flight_id` existed, such as the committed
  `data/raw_flight_data.csv`. Appending would misalign every row, so the logger stops. Pass a new
  path, or move the old file aside. This is why the logger writes its own session file by default:
  the committed CSVs predate both columns and the #196 unit fix, so appending to one would also
  mix two scales in a single file.
- **`FileNotFoundError` for `raw_flight_data.csv` in `label_generator`**: neither capture nor
  `generate_balanced_data` overwrites the committed `raw_flight_data.csv`. Copy or rename the file
  you want (see "Which data the committed files come from") before running the labeler.
- **`ValueError: Missing required columns` in `label_generator`, `validate_labels`, or
  `prepare_data`**: the input CSV is missing one of `altitude`, `velocity`, `vertical_speed`,
  `heading`, `roll`, `g_force` (and `pitch`/`yaw`/`event_label` for later steps). Check the header
  row of your CSV against `CSV_FIELDS` in `pilot_inference/capture/data_logger.py`.
- **`validate_labels` reports "Negative velocity values found" or missing label categories**: this
  is expected with small or synthetic datasets that don't exercise every flight phase. It's a
  warning, not a hard failure; `validate_labels` still exits 0 as long as required columns and
  label formatting are valid.
- **`FileNotFoundError: No model files found` in `evaluate_model`**: run `train_model` first to
  produce `models/bestModel.pkl`.
- **`uv run` uses the wrong Python or the wrong project**: run `uv` commands from inside
  `inference/` (where `pyproject.toml` lives), or pass `--project inference` from the repository
  root.
