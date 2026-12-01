# The live groups sidecar talks to the relay over its standard streams

ADR 0004 left open how the sidecar tells the relay a **Pilot**'s **Performance group**. The relay starts the sidecar (`pilot_inference.performance.live_groups`) as a child process, as it already starts the capture logger (#290). With `--json` the sidecar writes one JSON object per line to its stdout and nothing else there, and the relay reads them. The relay sends commands the other way on the sidecar's stdin, as the lines an **Instructor** would type at its console: Enter as an **Instruction** is given, `q` to stop. A **Callout** (#294) adds `hold` at its first keystroke, `callout <time> <text>` when it is submitted, then `confirm` or `dismiss`; the sidecar answers with a `proposed` or `not_understood` event. The sidecar writes events in `inference/pilot_inference/events.py`, and the relay reads them in `relay/src/events.rs`. Both are tested against `docs/listener_events.jsonl`, one line per shape of event: the relay's tests parse every line, and the Python tests fail if the sidecar writes an event matching none of them. The relay starts reading and writing the pipes with Live groups mode in the relay window (#293).

## Considered Options

- **Read the console text.** Rejected. Console lines are written for a person, and whoever rewords one is working in Python and will not run the relay's Rust tests.
- **Send the group back over the Mirror socket.** Rejected. The mirror is a one-way, best-effort copy written by its own thread so that it can never hold up iMotions (ADR 0003). Reading replies on it would add a second job to that thread, and the mirror is only reconnected by hand.
- **A second socket, or a file the relay polls.** Rejected. A socket is another port to choose and keep free, and the status is not in any file the sidecar writes.
- **The child's stdin and stdout (chosen).** The relay already holds the child process, so the pipes come with it and need no port. Either end closing tells the other that its peer has gone.

## Consequences

- Under `--json`, stdout carries events only. Anything else the sidecar has to say, such as warnings, tracebacks or uv's own progress, goes to stderr.
- Every event carries `event` (its kind) and `v` (the protocol version). A reader ignores a kind it does not know, and fills a field that is missing with its default, so adding a kind or a field is not a breaking change. Changing what a field means, or removing one, bumps `v`.
- JSON has no NaN, so a value not yet computed, such as a factor with nothing scored, is sent as `null`.
- The sidecar flushes after every line, because Python block-buffers a piped stdout. The relay must keep reading the pipe, on a thread of its own, or the sidecar blocks once the pipe fills.
- Unlike the events, the commands have no shared contract file: they are tested on each side (`test_live_groups.py` sends them, `menu.rs` tests check what the relay sends).
- The commands in are the console's own, so the same sidecar still runs by hand in a terminal without `--json`, and its console text is unchanged.
- The capture logger does not report events yet. The relay counts its CSV rows instead (#290), and it can adopt the same events later.
