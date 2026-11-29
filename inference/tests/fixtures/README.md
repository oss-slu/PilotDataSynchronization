# Test fixtures

`pilots.csv` and `flights.csv` are the contract between the relay, which writes them, and `pilot_inference.pilot_metadata`, which reads them (#291). Both sides test against these files: `relay/src/pilots.rs` checks it writes exactly these rows, and `tests/test_pilot_metadata.py` reads them. If you change the format, change both sides in the same commit.
