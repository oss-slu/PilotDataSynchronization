# Lab PC setup and checks

For whoever sets up the lab PC (X-Plane 11, the relay, and the Python side all run on it). Do the setup once per release; tick the checks the first time, and copy what you find into the PR named beside each one.

Terms such as **Flight**, **Brief**, **Callout** and **Sample** are defined in [GLOSSARY.md](../GLOSSARY.md).

## Before you start

- The release must include what you are checking. `v0.2.0` has the Weather but not Live groups mode; use the first release after #303 (and #294 for Callouts) merged.
- The PC needs internet access once, for the first `uv sync`.

## 1. Install

- [ ] Download `PilotDataSync.xpl` and `relay.exe` from the same release on the [Releases page](https://github.com/oss-slu/PilotDataSynchronization/releases). Always replace both together: an older relay given the newer plugin's Samples silently drops the Weather.
- [ ] Put the plugin at `X-Plane 11/Resources/plugins/PilotDataSync/win_x64/PilotDataSync.xpl`, replacing the old one.
- [ ] Update the repo checkout to the release's tag (`git fetch --tags` then `git checkout <tag>`). The release does not ship `inference/`, and the relay looks for it beside `relay.exe` or in a folder above it, so an old checkout means old Python.
- [ ] Check `uv --version` works in a new terminal (install uv if not; see `inference/README.md`).
- [ ] Run `cd inference` then `uv sync` once. The relay starts the Python side with `uv run`, which would otherwise install everything during the first Flight.

## 2. Move old data aside

Their columns changed (Weather, #292; Callouts, #294), so the Python side refuses to append to them and says so.

- [ ] Move `inference/data/session_flight_data.csv` and `inference/data/live_flight_data.csv` (and `live_flight_data_instructions.csv`) into a dated folder, if they exist.
- Nothing else: `pilots.csv`, `flights.csv`, `data/flights/` and `data/live_flights/` keep working.

## 3. iMotions

- [ ] In the relay, `Open XML Download Menu` then `Generate XML File`, and import the new `iMotions.xml` into iMotions. It now declares the `WeatherSync` sample.

## 4. Checks

Start in this order: iMotions, then the relay, then X-Plane.

**Weather (#299)**
- [ ] X-Plane's `Log.txt` has no `Weather dataref not found` lines.
- [ ] Set a known weather in X-Plane and compare it with the `[PDS PLUGIN] Send ->` line in `Log.txt`: wind in m/s, cloud coverage 0–4, and which cloud layer index is the lowest.
- [ ] iMotions accepts the `WeatherSync` entries.

**Capture mode (unchanged, check it still works)**
- [ ] New flight, Capture, Start flight: Samples are counted and `inference/data/flights/<flight id>.csv` fills. Stop ends it.

**Live groups mode (#301)**
- [ ] New flight, Live groups, pick `example_level_holds`, Start flight. "Fitting the reference cohort…" gives way to the group map.
- [ ] Fly (or use the replay instead of X-Plane). Give instruction updates the Instruction and Targets; once enough is scored, the dot moves on the map and a group is named.
- [ ] Stop ends the Flight without an error, and `inference/data/live_flights/` has `<flight id>.csv`, `<flight id>_instructions.csv` and `<flight id>.log`.

**Callouts (#294)**
- [ ] During a Live groups Flight, type the next Instruction as you would say it (for example "climb and maintain four thousand") and press Enter. The panel shows the Targets and "Matches the Brief"; Confirm gives it.
- [ ] Type something that does not match the Brief; it shows as Off-Brief. Dismiss drops it and nothing changes.
- [ ] Type "roger": it shows as not understood.
- [ ] `<flight id>.log` has a line for each Instruction with the Targets it changed (`heading 270 -> 360`), and for each proposal and dismissal.

**Load**
- [ ] With a Live groups Flight running, X-Plane's frame rate is not noticeably worse than with Capture mode.

## If something fails

Note what you did, what you saw, and attach the Flight's `.log` and X-Plane's `Log.txt` to the PR named beside the check.
