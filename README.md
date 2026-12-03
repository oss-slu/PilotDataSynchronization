# Overview
- `xplane_plugin`: X-Plane's data extraction plugin
- `relay`: External GUI program that takes the data extracted by `xplane_plugin` and sends it to iMotions over TCP
- `baton`: C++ library for communicating with `relay`. Provides an object that handles inter-process communication (IPC) and abstracts over it for ease-of-use. Currently located in `xplane_plugin/subprojects`

Additional Components:
- `inference`: Python package for logging telemetry and forming pilot performance groups from the collected flight data

# New Contributor? Start Here

Pilot Data Synchronization spans three languages (C++, Rust, Python) and two external programs (X-Plane, iMotions). You do **not** need all of them to contribute. Pick the path that matches the part you want to work on:

| You want to work on | You need | Start with |
|---|---|---|
| ML / inference (`inference/`) | Python 3 only, no simulator | [`inference/README.md`](inference/README.md). Sample data lives in `inference/data/` |
| Relay GUI (`relay/`) | Rust | [Setup → Relay](#2-relay), then test against the [mock iMotions server](#no-imotions-use-the-mock-server) |
| X-Plane plugin / baton | Meson, Ninja, mingw-w64, Rust | [Setup → X-Plane plugin](#1-x-plane-plugin) |
| Docs / data schema | Nothing to install | [`docs/telemetry_schema.md`](docs/telemetry_schema.md) and [`GLOSSARY.md`](GLOSSARY.md) |

Then:
1. Read [`GLOSSARY.md`](GLOSSARY.md). The project uses precise terms (*telemetry*, *sample*, *relay*, *baton*), and issues and PRs are written with them.
2. Read [`CONTRIBUTING.md`](CONTRIBUTING.md) for branching and PR rules, and [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
3. Pick an open issue filtered by area label (`area:ml`, `area:relay`, `area:xplane-plugin`, `area:docs`). See [`docs/agents/triage-labels.md`](docs/agents/triage-labels.md) for what each label means. Comment on the issue before starting.
4. Stuck on setup? Check [Troubleshooting](#troubleshooting) first, then ask in the team Slack channel linked in CONTRIBUTING.md. If you hit a problem the docs didn't cover, adding it to the Troubleshooting table is a great first PR.

# Setup

Start the components in this order: iMotions (or the mock server) → relay → X-Plane. The relay is a TCP client, and any flight data that arrives before its TCP connection is up is discarded.

## Download the built files

Lab PCs do not need to build anything. Download `PilotDataSync.xpl` and `relay.exe` from the repo's [GitHub Releases page](https://github.com/oss-slu/PilotDataSynchronization/releases).

Setting up the lab PC for a new release, step by step and with what to check: [docs/lab_setup.md](docs/lab_setup.md).

- `PilotDataSync.xpl` goes into X-Plane's `Resources/plugins/PilotDataSync/win_x64/` folder. See [1. X-Plane plugin](#1-x-plane-plugin).
- `relay.exe` can live anywhere. Run it by double-clicking it. It needs no VC++ redistributable. Double-clicking it opens a console window next to the relay window, where its diagnostic messages go (see [2. Relay](#2-relay)).

> Not yet confirmed on a clean lab PC. The DLLs that `relay.exe` loads were checked, and none is part of the VC++ redistributable, but no one has run it on a PC without the redistributable installed. If you try it on one, please confirm it and delete this note.

Build from source only when you want to change the code, or while no release has been published yet. A release is published by pushing a `v*` tag, such as `v0.1.0`.

To try a branch on the lab PC before it merges, open its CI run under the repo's Actions tab. Every run keeps both files as workflow artifacts.

## Prerequisites

| Tool | Version | Needed for | Notes |
|---|---|---|---|
| [rustup](https://rustup.rs) / Rust | stable | `relay`, `baton` | On Windows also run `rustup target add x86_64-pc-windows-gnu` |
| Meson | >= 1.7.0 | `xplane_plugin` | `python -m pip install "meson>=1.7.0"` |
| Ninja | latest | `xplane_plugin` | `python -m pip install ninja` |
| Python 3 | 3.x | `inference`, and the plugin build | The plugin build uses the same Python that runs Meson |
| mingw-w64 | any version supporting C++20 | `xplane_plugin` | Needed for native Windows builds too, not only for cross-compiling |

On Windows, [docs/windows-setup.md](docs/windows-setup.md) walks through installing these tools in order, with a check after each step.
The X-Plane SDK and GoogleTest are not manual installs. Meson downloads both automatically during `meson setup`, using the `.wrap` files in `xplane_plugin/subprojects/`. A failure at that step is a network problem, not a missing folder.

## Build everything

```bash
# 1. The X-Plane plugin (this also builds baton, one of its subprojects)
cd xplane_plugin
meson setup build                                # Windows - native build, no cross-file
# meson setup --cross-file lin-to-win.ini build  # Linux / WSL2, cross-compiling to Windows
# meson setup --cross-file mac-to-win.ini build  # macOS, cross-compiling to Windows
meson compile -C build
meson test -C build

# 2. The relay
cd ../relay
cargo build

# 3. baton's own tests
cd ../xplane_plugin/subprojects/baton
cargo test
```

Every `meson compile` rebuilds baton from scratch, and baton is compiled with fat LTO, so expect roughly 30 seconds even when nothing changed.

## 1. X-Plane plugin

The build produces `xplane_plugin/build/PilotDataSync.xpl`.

Install it into your X-Plane installation using the SDK 3.0 packaging schema, `<plugin name>/<ABI>/<plugin name>.xpl`, beneath `Resources/plugins`:

```
X-Plane 11/Resources/plugins/PilotDataSync/win_x64/PilotDataSync.xpl
```

Substitute `mac_x64` or `lin_x64` for `win_x64` on those platforms. This layout is documented in `SDK/README.txt` inside the SDK that Meson downloads to `xplane_plugin/subprojects/x-plane-sdk-4.0.1/`.

> Not yet confirmed against a live installation. The path above comes from the SDK's own documentation, but no one has verified it by loading the plugin into a running copy of X-Plane. If you have one, please confirm it and delete this note.

There is nothing to configure in the plugin. It has no IP address, no port, no config file and no environment variable. It communicates only with the relay, over a local IPC socket named `baton.sock` that is hardcoded. The iMotions address is entered in the relay's window, not here.

Once X-Plane loads the plugin, it connects on its own:

- A floating window titled "Positional Flight Data" appears, showing the live values.
- baton starts automatically and begins retrying its connection to the relay.
- There is no menu item, no hotkey, and no button to press to start sending.

The plugin sends at up to 20 Hz from an X-Plane flight loop, for as long as it is enabled; at a low frame rate a send waits for the next frame, so the rate drops. The window only displays the values, so closing it, or a window that never appears, does not stop the stream. It cannot be reopened without restarting X-Plane, but nothing depends on it.

On Windows and Linux the plugin also writes to X-Plane's `Log.txt` (in the X-Plane folder). The macOS build does not.

- Every sample it sends, from the flight loop or the window's `Send Packet` button, adds a `[PDS PLUGIN] Send ->` line.
- If the window does not appear, search for `[PDS PLUGIN] Window placed at` and compare it with the `[PDS PLUGIN] Monitor ... (global)` lines after it, which use the same coordinates. X-Plane lists only the monitors it runs full-screen on there, so in windowed mode there are none. The `(OS)` lines list every monitor, in the operating system's own pixels.

baton retries the relay connection about 20 times across roughly 90 seconds, then gives up permanently. If the relay was not running during that window, disable and re-enable the plugin in X-Plane. Starting the relay afterwards will not recover the connection on its own.

## 2. Relay

Run it from a terminal:

```bash
cd relay
cargo run
```

The relay has no log panel in its window, and every diagnostic message goes to the terminal instead.

Then, in order:

1. Start iMotions, or the mock server, first, so that something is listening.
2. Launch the relay. The IPC listener that the plugin connects to starts automatically. You do not need to press `Connect IPC`. That button exists only to reconnect after you have pressed `Disconnect IPC`.
3. Type the iMotions address into the text box.
   - There is no default value. The greyed-out `<iMotions IP>:5050` is placeholder text, not a setting, and not an address that works.
   - The IP is the machine running iMotions. In the lab that is a different computer from the one running the relay, so `127.0.0.1` only applies if both are on the same machine.
   - 5050 is the port iMotions was listening on in the lab. It is a setting, not a fixed default, so check it on the machine you are using (see below).
   - A literal IP address and port are required. A host name such as `localhost:5050` is rejected.
   - Addresses that connect successfully are remembered in the `Saved IPs` dropdown (stored on Windows at `%APPDATA%\PilotDataSynchronization\relay_ips.json`).
4. Press `Connect TCP`.
5. Press `Check TCP Connection Status` to refresh the status line. It does not update by itself. This button is the only thing that changes it.
6. Start X-Plane. Flight data now flows automatically.

> The `Send Packet` button sends one test packet of zeros, for example `E;1;PilotDataSync;;;;;AltitudeSync;0;0`, and shows the time it was sent next to the button. The sample is the first dataref toggle that is enabled, so the packet always matches a `<Sample>` in the generated `iMotions.xml`. It is a connection check and needs TCP connected, not X-Plane. Avoid pressing it during a recording, since iMotions receives the zeros as a real sample. The live data stream is automatic and does not need this button.

Two more behaviors that catch people out:

- The eight dataref toggles do not affect what is sent over TCP. All eight values are always transmitted. The toggles control only which `<Sample>` entries appear in the generated `iMotions.xml`.
- Losing X-Plane also tears down the TCP connection. After restarting the simulator, press `Connect TCP` again.

### Sending to iMotions and Python at the same time

`Connect TCP` has one destination. To feed iMotions and the Python side from the same flight, use the mirror:

1. Connect TCP to iMotions as above.
2. Start the logger, which listens on port 5001 by default: `uv run python -m pilot_inference.capture.data_logger` from `inference/`.
3. Type its address, for example `127.0.0.1:5001`, into the second box and press `Connect mirror`.

Both then receive the same packets, byte for byte. The mirror's socket is written from its own thread, so the iMotions stream never waits on it: if the Python process is missing, slow or killed, copies are dropped or the mirror is closed, a line appears in the event log, and iMotions keeps recording at full rate. Reconnect it with `Connect mirror` once Python is listening again.

What the mirror does not promise is every packet. A reader that falls behind loses copies, which suits statistics over a stream and does not suit anything needing a complete record. Whatever reads this socket should keep reading it, on its own thread if it also does slow work.

Reconnecting opens a new connection, and the logger starts a new `flight_id` for each one unless you passed `--flight-id`. Pass it for a real session, or one flight will be split across two ids in the CSV.

With no iMotions to record to, skip the mirror and point `Connect TCP` straight at the logger instead. The mirror lives inside the iMotions connection, so it needs that connection first.

`Send Packet` goes to both destinations, which makes it a check of both links. It also means the logger writes a row of zeros, so avoid it mid-recording.

### Running a Flight from the window (#290)

The relay can start and stop the logger itself, so no terminal is needed. The address boxes and buttons above keep working for anyone who wants them.

1. **Pick the Pilot.** The start menu lists the pilots already recorded. `New pilot` adds one with their Pilot metadata: certification level, flight hours and pilot rating. Each pilot ID can only be added once. To change a pilot's metadata later, use `Edit pilot` in the main window. A change applies to new Flights only; earlier Flights keep the metadata they were flown with.
2. **Start a new Flight.** `New flight` suggests a Flight ID of `<pilot>-<date>-<time>`, which you can change. It may hold only letters, digits, `-`, `_` and `.`, and each ID can be used once. Starting the Flight in Capture mode:
   - records it in `inference/data/flights.csv`,
   - starts the logger, which writes `inference/data/flights/<flight id>.csv` and its output to `<flight id>.log` beside it,
   - connects TCP to the address in the iMotions box if it is not already connected, and points the mirror at the logger. It keeps retrying the mirror until the logger is listening, which takes a few seconds under `uv`.
3. **Stop.** `Stop` ends the logger and shows how many Samples were written. The iMotions connection stays up.

**Live groups mode (#293).** Choose `Live groups` on the New flight screen and pick a Brief from `inference/briefs/`. `Start flight` then records the Flight with its Brief and starts the live groups sidecar in place of the logger, writing `inference/data/live_flights/<flight id>.csv`, its Instructions to `<flight id>_instructions.csv` and its output to `<flight id>.log` beside it. The mirror is pointed at the sidecar as it is at the logger. The panel shows the Instruction in force, the next one, the Targets, the scored time and the Performance group once enough is scored, with a map of the reference cohort and the Pilot as a moving dot. Press `Give instruction` at the moment each Instruction is spoken, or type what you said into the `Callout` box and press Enter. The panel then shows the Targets read from the Callout and whether they match the Brief's next Instruction; `Confirm` gives it as if at the moment you started typing, and `Dismiss` drops it. Scoring waits while a Callout is being typed or waits for Confirm, so the Pilot's reaction is scored against the right Targets. Each Instruction, with the Targets it changed, is written in words to `<flight id>.log` (see `GLOSSARY.md` for Callout and Off-Brief Instruction). `Stop` asks the sidecar to write out its files and quit, and ends it after a grace period if it does not. The reference cohort is synthetic pilots until real pilots have Targets, so the group is a demonstration, not a measurement.

`Merge flights` rebuilds `inference/data/all_flights.csv` from every per-Flight file. The per-Flight files are never changed, so merging is always safe to repeat. Pilot metadata is not merged in, because it checks the Performance groups and must not shape them (`docs/adr/0001`). The merge's output goes to `inference/data/merge_flights.log`.

The relay looks for `inference/` beside `relay.exe` and in each folder above it, so both a repo checkout and a folder holding `relay.exe` next to `inference/` work. If it is not found, the start menu says where it looked. The relay also needs `uv` on `PATH`; if it is missing, `Start flight` says so.

Some limits:

- The logger always runs on the relay's PC. To log on a second PC (#264), start it there by hand and use `Connect mirror` as above.
- With the iMotions box empty, the logger starts but receives nothing until you press `Connect TCP`. The event log says so, and the mirror then reaches the logger by itself. With no iMotions, connect TCP to the mock server.
- Stopping the logger ends it at once, which may lose the Sample being written at that moment (#277).

## 3. iMotions

With the relay running, generate the event-source definition that iMotions needs:

1. Press `Open XML Download Menu`.
2. Leave the toggles you want enabled. All eight are on by default.
3. Press `Generate XML File`.

The file is written to your Downloads folder as `iMotions.xml` (`%USERPROFILE%\Downloads\iMotions.xml` on Windows). It contains one `<Sample>` per enabled toggle, beneath:

```xml
<EventSource Version="1" Id="PilotDataSync" Name="Positional Flight Data">
```

The `Id="PilotDataSync"` is what ties the definition to the live stream. Every packet the relay sends carries the same source name:

```
E;1;PilotDataSync;;;;;AltitudeSync;1248.2;1250.5
```

Packets are semicolon-delimited and CRLF-terminated. Two values appear because
each sample carries both a `FlightModel*` and a `Pilot*` field, in that order:
the aircraft's true state and the pilot's instrument reading, which differ by
the simulated sensor error. Anything reading the stream for pilot performance
wants the second value.

`yaw` and `g_force` are exceptions. Neither has a pilot-side DataRef, so the
plugin sends the flightmodel value in both halves and the two are always equal.

Before #184 the plugin sent the pilot half only and the relay copied it into
both fields, so the two values were always identical. A relay running against
an older plugin still behaves that way, since it has nothing else to put
there.

### Which port iMotions listens on

Read it off the iMotions machine: `Global Settings`, `API` tab, `Event Receiving`. The relay needs `Enable event reception` ticked and `Use TCP` ticked, and the port in that box is the one to type into the relay. On the lab machine it is 5050.

The same panel lists the registered event sources. Ours shows as `Id: PilotDataSync`, version 1, `Positional Flight Data`, which is what the generated `iMotions.xml` defines. If it is missing, iMotions will drop our packets.

Three other ports appear on that tab and none of them are ours: `Remote Control`, and the `Destination Server` ports under `Event Forwarding` and `Replay Event Forwarding`. Those are for iMotions sending data out, not receiving it.

> Still needs verification. How the generated `iMotions.xml` is imported into iMotions is not documented anywhere in this repository, and nobody on the team has done the import themselves. It was already registered on the lab machine. See #195.

### No iMotions? Use the mock server

`src/server/` is a minimal TCP listener you can point the relay at to watch the data stream:

```bash
cd src/server
cargo run              # listening on 127.0.0.1:9999
cargo run -- 7878      # or pick another port
```

Enter `127.0.0.1:9999` in the relay and press `Connect TCP`.

The mock server prints every packet it receives, numbered, until the relay disconnects. It does not reply to the relay.

9999 is this mock's own port, picked for local testing. It is not iMotions' port and never was.

## Verifying it works

In the relay's terminal, you should see roughly this sequence:

```
[RELAY] listening on socket: "baton.sock"
[OK] Successfully created named pipe listener
[...] TCP - Successfully connected to iMotions server.
[...] TX - packet len=50 text="E;1;PilotDataSync;;;;;AltitudeSync;1250.5;1250.5\r\n"
```

In the relay's window:

- `:) Baton Connected!`
- `TCP Connection Status: true`, after pressing `Check TCP Connection Status`.

> Expect about five seconds of zeros when the plugin first connects. baton performs a greeting handshake and then sends 15 dummy `0` values as a frequency test before real flight data begins.

## Troubleshooting

| Symptom | Cause | What to do |
|---|---|---|
| `Connect TCP` fails and the status stays `false` | Nothing is listening at that address, or the address is wrong | Read the reason in the error banner and the event log, fix the address, then press `Connect TCP` again. `Disconnect TCP` first is no longer needed |
| `:( No Baton Connection` | The plugin is not loaded or not enabled | Check `baton_debug.log` in your temp folder (`%TEMP%` on Windows). Every connection attempt is logged there |
| `:) Baton Connected!` but no data reaches the relay | An old plugin build is installed. Before #274 the plugin sent only while its window was drawn | On Windows or Linux, search X-Plane's `Log.txt` for `[PDS PLUGIN] Send ->`. If there are none, close X-Plane, rebuild the plugin and copy the new `PilotDataSync.xpl` over the installed one |
| The relay runs but never picks up the plugin | The socket is already in use. A second relay instance, or a stale `baton.sock`. The relay logs this once, then gives up silently. | `Disconnect IPC`, then `Connect IPC`. Or restart the relay |
| The plugin never connects, even after the relay is started | baton gave up after roughly 90 seconds of retries and does not re-arm | Disable and re-enable the plugin in X-Plane |
| `meson setup` fails while downloading subprojects | The X-Plane SDK and GoogleTest are fetched over the network | Check connectivity or proxy settings, then re-run `meson setup build` |
| The baton build fails with `FileNotFoundError` from `shutil.copyfile` | `script.py` could not find the files cargo was expected to produce | Check the cargo output above the error. On Windows, confirm the target is installed with `rustup target add x86_64-pc-windows-gnu` |

# Details
## High-Level View
The data flow is as follows:
- `xplane_plugin` extracts the data
- `xplane_plugin` uses the `baton` library to send the data to the `relay` program
- `relay` sends the data to iMotions
- *(optional)* `inference` can log the same TCP data stream and form pilot performance groups from it

`relay` and `baton` are developed by this team and are not external programs/libraries.

`xplane_plugin` and `relay` are top level subprojects in the repo. It is currently undecided whether `baton` will be top level or not, and so for now will be found under `xplane_plugin/subprojects/`. In the event that we begin work on Prepar3D during this iteration, we can decide if `baton` is generic enough to use for both simulators and move it to the top level, or have a `baton` version for each simulator plugin as an internal dependency.

## Data Being Sent
The system currently sends 8 flight parameters:
- altitude  
- heading  
- vertical speed  
- airspeed / velocity  
- roll  
- pitch  
- yaw  
- g-force  

These are mapped in the relay to iMotions events such as `AltitudeSync`, `RollSync`, `YawSync`, etc.

## Mid-Level View
### Why `baton`?
At the time of writing, the current version of `iceoryx2` does not support cross-language communication. Only C++-to-C++ and Rust-to-Rust communication is possible, not C++-to-Rust. `xplane_plugin` is written in C++ and `relay` is written in Rust. Thus, `iceoryx2` cannot be used to facilitate communication between `xplane_plugin` and `relay`.

However, this limitation only extends to what language the communication is compiled from. Rust-to-Rust communication where one end is compiled to a C library is valid. This is where `baton` comes in. `baton` abstracts over the finer details of `iceoryx2` communication to `relay` and is compiled to C++ despite being a Rust library. This enables the plugin (again, written in C++) to communicate with `relay` (again, written in Rust) when this otherwise would not be possible.

A secondary benefit to using Rust over C++ for `baton` is that we can leverage Rust's superior concurrency and safety guarantees. By managing the threading and communication in the Rust library and providing the plugin only a very limited interface by which it can pass in values to be sent to `relay`, we make a worthwhile exchange. We trade up-front complexity for vastly reduced need for debugging further down the line, as our code is more likely to be sound. This is an important consideration, as the project will be passed on to new students for next iteration. It is a much better use of developer time to work on developing features instead of being mired in deeply complex concurrency concerns similar to the ones that appeared during the first iteration of this project when we began.

### Recent Changes
Recent updates include non-blocking IPC handling in `baton`, improved shutdown handling (killswitch flags), and more stable relay connection management to prevent repeated connection bugs.

## Visual Overview 
### Sample Metric Graphs
Here is a link to the same metric graphs, the reason for this is so that youre able to see how the data is supposed to look, just in case you want to add to this project but you dont have access to Imotions. 
https://docs.google.com/document/d/1KRa0qkovk8kHhXT9Z3p66wXcQFLISTJb8F0M-sINLZ8/edit?usp=sharing 

### System Data Flow Diagram
For total understanding of how the data is actually being sent and where it works here is a flow diagram that shows how the data is being sent. 
https://docs.google.com/document/d/1KRa0qkovk8kHhXT9Z3p66wXcQFLISTJb8F0M-sINLZ8/edit?usp=sharing 

## Where to Go Next
Component-level detail lives next to the code it describes, so it stays in sync:

| Topic | Document |
|---|---|
| Project vocabulary | [`GLOSSARY.md`](GLOSSARY.md) |
| Telemetry fields, units and deviation metrics (the data contract) | [`docs/telemetry_schema.md`](docs/telemetry_schema.md) |
| ML: logging, performance groups | [`inference/README.md`](inference/README.md) |
| X-Plane DataRefs used by the plugin | [`xplane_plugin/docs/key_datarefs.md`](xplane_plugin/docs/key_datarefs.md) |
| Issue labels and triage | [`docs/agents/triage-labels.md`](docs/agents/triage-labels.md) |
| Product roadmap framework | [`Documents/PRODUCT_ROADMAP_FRAMEWORK.md`](Documents/PRODUCT_ROADMAP_FRAMEWORK.md) |

## Supported versions (CI + Local)

- Rust: stable (CI uses the Rust stable channel)
- Python: 3.x (latest 3 series)
- Meson: >= 1.7.0 (required by `xplane_plugin/meson.build`)
- Ninja: latest
- mingw-w64: required to build the plugin. Both natively on Windows and when cross-compiling to Windows from Linux/macOS (target `x86_64-pc-windows-gnu`)
- GoogleTest: for C++ tests (downloaded automatically by Meson)

## Local check (recommended)

A quick way to confirm your toolchain is healthy. For the full walkthrough, see [Setup](#setup) above.

1. Install rustup and ensure stable is active:
   - `rustup update`
   - `rustup default stable`
2. Install the Windows target:
   - `rustup target add x86_64-pc-windows-gnu`
3. Install meson & ninja:
   - `python -m pip install --user "meson>=1.7.0" ninja`
4. Setup and build (run from `xplane_plugin/`):
   - `cd xplane_plugin`
   - `meson setup build` on Windows. From Linux/WSL2 use `meson setup --cross-file lin-to-win.ini build`. For macOS use `meson setup --cross-file mac-to-win.ini build`
   - `meson compile -C build`
5. Run tests:
   - `meson test -C build`
   - `cd ../relay && cargo test`
   - `cd ../xplane_plugin/subprojects/baton && cargo test`

## Validation Status
- Data logging has been tested with hundreds of samples with no missing values  
- Labeling pipeline successfully processed over 16k rows, though some flight phase labels are still missing  
- Final validation still requires a full real-time flight session with X-Plane + iMotions connected  

Note: `rust-toolchain.toml` at the repository root pins the toolchain to `1.80.0`. `rustup` reads it automatically, so the first `cargo` command in a fresh clone downloads that toolchain along with the `rustfmt` and `clippy` components and the `x86_64-pc-windows-gnu` target. This applies locally and in CI. The pin is verified against the current dependencies: relay, `src/server` and baton all build and pass their tests on 1.80.0.

# Team

Pilot Data Synchronization is developed by students in Saint Louis University's [Open Source with SLU](https://oss-slu.github.io/) program for Dr. Gajapriya's aviation research lab.

**Fall 2026:** Sanjana Siddani (Tech Lead), with three developers who joined this semester. See the [contributor graph](https://github.com/oss-slu/PilotDataSynchronization/graphs/contributors).

**Previous tech lead:** Vamsi Bramhadevi.

