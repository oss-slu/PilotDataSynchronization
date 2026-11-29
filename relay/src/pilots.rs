//! Pilot metadata, and the record of each Flight with the metadata it was flown
//! with (#291).
//!
//! Two CSV files in one folder, read by the Python side to join metadata onto
//! the Samples (`inference/pilot_inference/pilot_metadata.py`):
//!
//! - `pilots.csv`: one row per Pilot, the metadata as it is now.
//! - `flights.csv`: one row per Flight, with a snapshot of the pilot's metadata
//!   taken when the Flight started. Editing a pilot later never rewrites it, so
//!   updated metadata applies to new Flights only.

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};

pub(crate) const PILOTS_FILE: &str = "pilots.csv";
pub(crate) const FLIGHTS_FILE: &str = "flights.csv";

/// Column order of `pilots.csv`. Field definitions are in
/// `docs/telemetry_schema.md` section 4b.
pub(crate) const PILOTS_HEADER: [&str; 4] =
    ["pilot_id", "certification_level", "flight_hours", "pilot_rating"];

/// Column order of `flights.csv`. The last three are the snapshot.
pub(crate) const FLIGHTS_HEADER: [&str; 8] = [
    "flight_id",
    "pilot_id",
    "mode",
    "started_at",
    "brief",
    "certification_level",
    "flight_hours",
    "pilot_rating",
];

/// Facts about a pilot that are not telemetry. Certification level and pilot
/// rating are free text until the client settles their categories (#214).
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct PilotMetadata {
    pub certification_level: String,
    pub flight_hours: Option<f64>,
    pub pilot_rating: String,
}

impl PilotMetadata {
    /// From the three columns `certification_level`, `flight_hours`,
    /// `pilot_rating`, as they sit in both files.
    fn from_fields(fields: &[String]) -> Result<Self> {
        let [certification_level, flight_hours, pilot_rating] = fields else {
            bail!("expected 3 metadata fields, found {}", fields.len());
        };
        Ok(PilotMetadata {
            certification_level: certification_level.clone(),
            flight_hours: parse_hours(flight_hours)?,
            pilot_rating: pilot_rating.clone(),
        })
    }

    /// The three columns, in file order.
    fn to_fields(&self) -> [String; 3] {
        [
            self.certification_level.clone(),
            hours_field(self.flight_hours),
            self.pilot_rating.clone(),
        ]
    }

    /// A Flight's snapshot columns: all blank means the pilot had no metadata.
    fn snapshot_from_fields(fields: &[String]) -> Result<Option<Self>> {
        if fields.iter().all(|f| f.is_empty()) {
            Ok(None)
        } else {
            Self::from_fields(fields).map(Some)
        }
    }

    /// The snapshot columns of a Flight: blank when there is no metadata.
    fn snapshot_to_fields(metadata: Option<&Self>) -> [String; 3] {
        match metadata {
            Some(m) => m.to_fields(),
            None => Default::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pilot {
    pub pilot_id: String,
    pub metadata: PilotMetadata,
}

/// How a Flight is run. Chosen when it starts and fixed for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlightMode {
    Capture,
    LiveGroups,
}

impl FlightMode {
    /// The value written to the `mode` column.
    pub fn as_str(self) -> &'static str {
        match self {
            FlightMode::Capture => "capture",
            FlightMode::LiveGroups => "live_groups",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "capture" => Ok(FlightMode::Capture),
            "live_groups" => Ok(FlightMode::LiveGroups),
            other => Err(anyhow!("unknown flight mode {other:?}")),
        }
    }
}

/// One row of `flights.csv`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FlightRecord {
    pub flight_id: String,
    pub pilot_id: String,
    pub mode: FlightMode,
    /// RFC 3339, as the caller passed it.
    pub started_at: String,
    pub brief: Option<String>,
    /// The pilot's metadata when the Flight started. `None` when the pilot had
    /// none then, written as blank columns so the gap stays visible.
    pub metadata: Option<PilotMetadata>,
}

/// `pilots.csv` and `flights.csv` in one folder.
pub(crate) struct PilotStore {
    dir: PathBuf,
}

impl PilotStore {
    /// A store over `dir`. Nothing is read or created until it is used.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        PilotStore { dir: dir.into() }
    }

    #[cfg(test)]
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Every pilot, sorted by `pilot_id`. No file yet means no pilots.
    pub fn pilots(&self) -> Result<Vec<Pilot>> {
        let mut pilots = self
            .read_rows(PILOTS_FILE, &PILOTS_HEADER)?
            .into_iter()
            .map(|row| {
                Ok(Pilot {
                    pilot_id: row[0].clone(),
                    metadata: PilotMetadata::from_fields(&row[1..])?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        pilots.sort_by(|a, b| a.pilot_id.cmp(&b.pilot_id));
        Ok(pilots)
    }

    /// The pilot with this id, if there is one.
    pub fn pilot(&self, pilot_id: &str) -> Result<Option<Pilot>> {
        Ok(self.pilots()?.into_iter().find(|p| p.pilot_id == pilot_id))
    }

    /// Add a pilot, or replace the one with the same id. The id is trimmed.
    /// A blank id, or hours that are negative or not finite, are refused.
    pub fn save_pilot(&self, pilot: &Pilot) -> Result<()> {
        let id = pilot.pilot_id.trim().to_string();
        if id.is_empty() {
            bail!("pilot_id is blank");
        }
        if let Some(hours) = pilot.metadata.flight_hours {
            if !hours.is_finite() || hours < 0.0 {
                bail!("flight_hours must be a finite number of 0 or more, got {hours}");
            }
        }

        let mut pilots = self.pilots()?;
        pilots.retain(|p| p.pilot_id != id);
        pilots.push(Pilot {
            pilot_id: id,
            metadata: pilot.metadata.clone(),
        });
        pilots.sort_by(|a, b| a.pilot_id.cmp(&b.pilot_id));

        let mut out = csv_line(&PILOTS_HEADER);
        for p in &pilots {
            let [certification, hours, rating] = p.metadata.to_fields();
            out.push_str(&csv_line(&[&p.pilot_id, &certification, &hours, &rating]));
        }
        self.write_file(PILOTS_FILE, &out)
    }

    /// Every Flight, in the order they were started. No file yet means none.
    pub fn flights(&self) -> Result<Vec<FlightRecord>> {
        self.read_rows(FLIGHTS_FILE, &FLIGHTS_HEADER)?
            .into_iter()
            .map(|row| {
                let metadata = PilotMetadata::snapshot_from_fields(&row[5..])?;
                Ok(FlightRecord {
                    flight_id: row[0].clone(),
                    pilot_id: row[1].clone(),
                    mode: FlightMode::parse(&row[2])?,
                    started_at: row[3].clone(),
                    brief: if row[4].is_empty() {
                        None
                    } else {
                        Some(row[4].clone())
                    },
                    metadata,
                })
            })
            .collect()
    }

    /// Record a new Flight, snapshotting the pilot's metadata as it is now.
    ///
    /// Both ids are trimmed, and the pilot is looked up by the trimmed id. A
    /// blank id, a flight id already in `flights.csv`, or `LiveGroups` without
    /// a brief are refused. A blank brief in `Capture` mode is stored as none.
    pub fn start_flight(
        &self,
        flight_id: &str,
        pilot_id: &str,
        mode: FlightMode,
        brief: Option<&str>,
        started_at: &str,
    ) -> Result<FlightRecord> {
        let flight_id = flight_id.trim();
        let pilot_id = pilot_id.trim();
        if flight_id.is_empty() {
            bail!("flight_id is blank");
        }
        if pilot_id.is_empty() {
            bail!("pilot_id is blank");
        }
        let brief = brief.map(str::trim).filter(|b| !b.is_empty());
        if mode == FlightMode::LiveGroups && brief.is_none() {
            bail!("a live_groups flight needs a brief, so its targets are known");
        }

        let started_at = started_at.trim();
        chrono::DateTime::parse_from_rfc3339(started_at)
            .map_err(|e| anyhow!("started_at {started_at:?} is not RFC 3339: {e}"))?;

        // Parsed to check the header and the ids; the file text itself is what
        // gets extended, so earlier rows keep their exact bytes.
        if self.flights()?.iter().any(|f| f.flight_id == flight_id) {
            bail!("flight_id {flight_id:?} is already in {FLIGHTS_FILE}");
        }
        let record = FlightRecord {
            flight_id: flight_id.to_string(),
            pilot_id: pilot_id.to_string(),
            mode,
            started_at: started_at.to_string(),
            brief: brief.map(str::to_string),
            metadata: self.pilot(pilot_id)?.map(|p| p.metadata),
        };

        let path = self.dir.join(FLIGHTS_FILE);
        let mut out = match fs::read_to_string(&path) {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => csv_line(&FLIGHTS_HEADER),
            Err(e) if e.kind() == ErrorKind::NotFound => csv_line(&FLIGHTS_HEADER),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        if !out.ends_with('\n') {
            out.push('\n');
        }
        let [certification, hours, rating] =
            PilotMetadata::snapshot_to_fields(record.metadata.as_ref());
        out.push_str(&csv_line(&[
            &record.flight_id,
            &record.pilot_id,
            record.mode.as_str(),
            &record.started_at,
            record.brief.as_deref().unwrap_or(""),
            &certification,
            &hours,
            &rating,
        ]));
        self.write_file(FLIGHTS_FILE, &out)?;
        Ok(record)
    }

    /// Replace `file` with `contents` in one step, so a reader never sees half
    /// a file: write a temp file beside it, then rename it over the target. The
    /// folder is created if missing. The temp file is removed on failure.
    fn write_file(&self, file: &str, contents: &str) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let path = self.dir.join(file);
        let temp = self.dir.join(format!(".{file}.tmp"));

        let written = File::create(&temp).and_then(|mut f| {
            f.write_all(contents.as_bytes())?;
            f.sync_all()
        });
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(e).with_context(|| format!("writing {}", temp.display()));
        }
        if let Err(e) = fs::rename(&temp, &path) {
            let _ = fs::remove_file(&temp);
            return Err(e).with_context(|| {
                format!(
                    "could not replace {}; the file may be open in another program",
                    path.display()
                )
            });
        }
        Ok(())
    }

    /// The data rows of `file`, after checking its header row is exactly
    /// `header` and every row has that many fields. A missing or empty file has
    /// no rows.
    fn read_rows(&self, file: &str, header: &[&str]) -> Result<Vec<Vec<String>>> {
        let path = self.dir.join(file);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let rows = parse_csv(&text).with_context(|| format!("parsing {}", path.display()))?;
        let mut rows = rows.into_iter();
        let Some(first) = rows.next() else {
            return Ok(Vec::new());
        };
        if first != header {
            bail!(
                "{}: expected the header {}, found {}",
                path.display(),
                header.join(","),
                first.join(",")
            );
        }
        rows.map(|row| {
            if row.len() == header.len() {
                Ok(row)
            } else {
                bail!(
                    "{}: expected {} fields, found {}",
                    path.display(),
                    header.len(),
                    row.len()
                )
            }
        })
        .collect()
    }
}

/// `flight_hours` as written to a CSV: Rust's `{}` of the number, blank for none.
fn hours_field(hours: Option<f64>) -> String {
    hours.map(|h| h.to_string()).unwrap_or_default()
}

fn parse_hours(field: &str) -> Result<Option<f64>> {
    if field.is_empty() {
        return Ok(None);
    }
    field
        .parse::<f64>()
        .map(Some)
        .map_err(|e| anyhow!("bad flight_hours {field:?}: {e}"))
}

/// One RFC 4180 line: fields quoted when they hold a comma, double quote, CR or
/// LF (inner quotes doubled), joined by commas, ending in `\n`.
fn csv_line(fields: &[&str]) -> String {
    let mut line = String::new();
    for (i, field) in fields.iter().enumerate() {
        if i > 0 {
            line.push(',');
        }
        if field.contains([',', '"', '\r', '\n']) {
            line.push('"');
            line.push_str(&field.replace('"', "\"\""));
            line.push('"');
        } else {
            line.push_str(field);
        }
    }
    line.push('\n');
    line
}

/// Parse CSV text into rows of fields. Handles quoted fields (embedded commas,
/// newlines and doubled quotes) and `\r\n` or `\n` line ends. Blank lines are
/// skipped.
fn parse_csv(text: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    // True once the current row has seen anything, so blank lines can be told
    // apart from a row whose only field is empty.
    let mut started = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => in_quotes = false,
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => {
                in_quotes = true;
                started = true;
            }
            '"' => bail!("unexpected quote in unquoted field"),
            ',' => {
                row.push(std::mem::take(&mut field));
                started = true;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                if started {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    started = false;
                }
            }
            _ => {
                field.push(c);
                started = true;
            }
        }
    }
    if in_quotes {
        bail!("unterminated quoted field");
    }
    if started {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const STARTED: &str = "2026-11-29T14:05:00-06:00";

    /// A store over a fresh folder that does not exist yet, so the store has
    /// to create it.
    fn temp_store() -> PilotStore {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "relay-pilots-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        PilotStore::new(dir)
    }

    fn pilot(id: &str, certification: &str, hours: Option<f64>, rating: &str) -> Pilot {
        Pilot {
            pilot_id: id.to_string(),
            metadata: PilotMetadata {
                certification_level: certification.to_string(),
                flight_hours: hours,
                pilot_rating: rating.to_string(),
            },
        }
    }

    #[test]
    fn a_store_with_no_files_has_no_pilots_and_no_flights() {
        let store = temp_store();
        assert_eq!(store.pilots().unwrap(), vec![]);
        assert_eq!(store.flights().unwrap(), vec![]);
        assert_eq!(store.pilot("P01").unwrap(), None);
    }

    #[test]
    fn a_saved_pilot_reads_back_with_commas_and_quotes_intact() {
        let store = temp_store();
        store
            .save_pilot(&pilot(" P01 ", "Private, instrument", Some(250.5), "said \"IFR\""))
            .unwrap();
        store.save_pilot(&pilot("A07", "Student", None, "")).unwrap();

        // Sorted by id, and the id trimmed on the way in.
        assert_eq!(
            store.pilots().unwrap(),
            vec![
                pilot("A07", "Student", None, ""),
                pilot("P01", "Private, instrument", Some(250.5), "said \"IFR\""),
            ]
        );
        assert_eq!(
            store.pilot("P01").unwrap(),
            Some(pilot("P01", "Private, instrument", Some(250.5), "said \"IFR\""))
        );
    }

    // The point of #291: updated metadata applies to new Flights only.
    #[test]
    fn editing_a_pilot_does_not_change_the_snapshot_of_an_earlier_flight() {
        let store = temp_store();
        store.save_pilot(&pilot("P01", "Private", Some(100.0), "")).unwrap();
        store
            .start_flight("F1", "P01", FlightMode::Capture, None, STARTED)
            .unwrap();

        store
            .save_pilot(&pilot("P01", "Commercial", Some(250.0), "Instrument"))
            .unwrap();
        let second = store
            .start_flight("F2", "P01", FlightMode::LiveGroups, Some("level_hold"), STARTED)
            .unwrap();

        let flights = store.flights().unwrap();
        assert_eq!(flights.len(), 2);
        assert_eq!(
            flights[0],
            FlightRecord {
                flight_id: "F1".to_string(),
                pilot_id: "P01".to_string(),
                mode: FlightMode::Capture,
                started_at: STARTED.to_string(),
                brief: None,
                metadata: Some(PilotMetadata {
                    certification_level: "Private".to_string(),
                    flight_hours: Some(100.0),
                    pilot_rating: String::new(),
                }),
            }
        );
        assert_eq!(flights[1], second);
        assert_eq!(
            second.metadata,
            Some(PilotMetadata {
                certification_level: "Commercial".to_string(),
                flight_hours: Some(250.0),
                pilot_rating: "Instrument".to_string(),
            })
        );
        // Only one pilot row, now the edited one.
        assert_eq!(
            store.pilots().unwrap(),
            vec![pilot("P01", "Commercial", Some(250.0), "Instrument")]
        );
    }

    fn file_text(store: &PilotStore, name: &str) -> String {
        std::fs::read_to_string(store.dir().join(name)).unwrap()
    }

    // flight_id is the join key on the Python side, so it must be unique.
    #[test]
    fn a_flight_id_already_used_is_refused_and_the_file_is_untouched() {
        let store = temp_store();
        store.save_pilot(&pilot("P01", "Private", Some(100.0), "")).unwrap();
        store
            .start_flight("F1", "P01", FlightMode::Capture, None, STARTED)
            .unwrap();
        let before = file_text(&store, FLIGHTS_FILE);

        let err = store
            .start_flight(" F1 ", "P01", FlightMode::Capture, None, STARTED)
            .unwrap_err();

        assert!(err.to_string().contains("F1"), "{err}");
        assert_eq!(file_text(&store, FLIGHTS_FILE), before);
    }

    #[test]
    fn blank_ids_negative_hours_and_live_groups_without_a_brief_are_refused() {
        let store = temp_store();

        assert!(store.save_pilot(&pilot("  ", "Private", None, "")).is_err());
        assert!(store
            .save_pilot(&pilot("P01", "Private", Some(-1.0), ""))
            .is_err());
        assert!(store
            .save_pilot(&pilot("P01", "Private", Some(f64::NAN), ""))
            .is_err());
        assert!(store
            .start_flight("", "P01", FlightMode::Capture, None, STARTED)
            .is_err());
        assert!(store
            .start_flight("F1", " ", FlightMode::Capture, None, STARTED)
            .is_err());
        // No Brief means no Targets, so nothing to score.
        assert!(store
            .start_flight("F1", "P01", FlightMode::LiveGroups, None, STARTED)
            .is_err());
        assert!(store
            .start_flight("F1", "P01", FlightMode::LiveGroups, Some("  "), STARTED)
            .is_err());

        // Nothing refused leaves anything behind.
        assert_eq!(store.pilots().unwrap(), vec![]);
        assert_eq!(store.flights().unwrap(), vec![]);
    }

    // The relay may start a Flight before the pilot has metadata (#290 can
    // ship with a plain text box). The gap is kept, not filled.
    #[test]
    fn a_flight_for_a_pilot_without_metadata_records_blank_metadata() {
        let store = temp_store();
        store.save_pilot(&pilot("P01", "Private", Some(100.0), "")).unwrap();

        let record = store
            .start_flight(" F7 ", " P02 ", FlightMode::Capture, None, STARTED)
            .unwrap();
        // Ids are trimmed, and a trimmed id still finds its pilot.
        let with_metadata = store
            .start_flight("F8", " P01 ", FlightMode::Capture, None, STARTED)
            .unwrap();

        assert_eq!(record.flight_id, "F7");
        assert_eq!(record.pilot_id, "P02");
        assert_eq!(record.metadata, None);
        assert_eq!(
            with_metadata.metadata.map(|m| m.certification_level),
            Some("Private".to_string())
        );
        assert_eq!(store.flights().unwrap()[0], record);
    }

    // A file someone edited by hand, or from another version, must not be
    // silently rewritten in the wrong shape.
    #[test]
    fn a_file_with_unexpected_columns_is_an_error_and_is_left_alone() {
        let store = temp_store();
        std::fs::create_dir_all(store.dir()).unwrap();
        // Right number of columns, wrong names: a column-count check alone
        // would let these through.
        let foreign_pilots = "pilot_id,rating,hours,licence\nP01,x,100,y\n";
        let foreign_flights = "flight_id,pilot_id,mode,start,brief,a,b,c\nF0,P01,capture,x,,,,\n";
        std::fs::write(store.dir().join(PILOTS_FILE), foreign_pilots).unwrap();
        std::fs::write(store.dir().join(FLIGHTS_FILE), foreign_flights).unwrap();

        assert!(store.pilots().is_err());
        assert!(store.flights().is_err());
        assert!(store.save_pilot(&pilot("P02", "Student", None, "")).is_err());
        assert!(store
            .start_flight("F1", "P02", FlightMode::Capture, None, STARTED)
            .is_err());

        assert_eq!(file_text(&store, PILOTS_FILE), foreign_pilots);
        assert_eq!(file_text(&store, FLIGHTS_FILE), foreign_flights);
    }

    /// Line endings aside: a Windows checkout may turn the fixtures into CRLF.
    fn lf(text: &str) -> String {
        text.replace("\r\n", "\n")
    }

    // The contract with the Python side. tests/test_pilot_metadata.py reads
    // the same two files, so a format change here must change them too.
    #[test]
    fn writes_exactly_the_files_the_python_side_reads() {
        let store = temp_store();
        store
            .save_pilot(&pilot("007", "Private, instrument", Some(250.5), "said \"IFR\""))
            .unwrap();
        store
            .start_flight("F1", "007", FlightMode::Capture, None, STARTED)
            .unwrap();
        store
            .start_flight(
                "F2",
                "P02",
                FlightMode::LiveGroups,
                Some("level_hold"),
                "2026-11-29T15:00:00-06:00",
            )
            .unwrap();

        assert_eq!(
            lf(&file_text(&store, PILOTS_FILE)),
            lf(include_str!("../../inference/tests/fixtures/pilots.csv"))
        );
        assert_eq!(
            lf(&file_text(&store, FLIGHTS_FILE)),
            lf(include_str!("../../inference/tests/fixtures/flights.csv"))
        );
    }

    // "Editing a pilot later changes pilots.csv only, never an existing
    // flights.csv row" (#291): not even its spelling, such as a hand-typed
    // 250.50 or quotes a writer would not have added.
    #[test]
    fn earlier_flight_rows_are_kept_byte_for_byte() {
        let store = temp_store();
        std::fs::create_dir_all(store.dir()).unwrap();
        let earlier = format!(
            "{}\nF0,P01,capture,{STARTED},,\"Private\",250.50,\n",
            FLIGHTS_HEADER.join(",")
        );
        std::fs::write(store.dir().join(FLIGHTS_FILE), &earlier).unwrap();

        store
            .start_flight("F1", "P01", FlightMode::Capture, None, STARTED)
            .unwrap();

        let text = file_text(&store, FLIGHTS_FILE);
        assert!(text.starts_with(&earlier), "{text:?}");
        assert_eq!(store.flights().unwrap().len(), 2);
    }

    #[test]
    fn a_start_time_that_is_not_rfc_3339_is_refused() {
        let store = temp_store();
        for bad in ["", "yesterday", "2026-11-29 14:05", "2026-11-29T14:05:00"] {
            assert!(
                store
                    .start_flight("F1", "P01", FlightMode::Capture, None, bad)
                    .is_err(),
                "{bad:?} was accepted"
            );
        }
        assert_eq!(store.flights().unwrap(), vec![]);
    }

    // Python may read while the relay writes, so files are replaced whole
    // (written beside, then renamed) and nothing is left lying around.
    #[test]
    fn writing_leaves_only_the_two_files_behind() {
        let store = temp_store();
        store.save_pilot(&pilot("P01", "Private", Some(1.0), "")).unwrap();
        store.save_pilot(&pilot("P01", "Commercial", Some(2.0), "")).unwrap();
        store
            .start_flight("F1", "P01", FlightMode::Capture, None, STARTED)
            .unwrap();
        store
            .start_flight("F2", "P01", FlightMode::Capture, None, STARTED)
            .unwrap();

        let mut names: Vec<String> = std::fs::read_dir(store.dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec![FLIGHTS_FILE.to_string(), PILOTS_FILE.to_string()]);
    }
}
