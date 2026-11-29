//! Starting the Python listeners from the relay window (#290).
//!
//! The relay finds `inference/`, builds the `uv` command for a listener, and
//! starts it as a child process. The relay must outlive every listener it
//! starts: stopping one never restarts the relay, because the plugin cannot
//! reconnect to a relay that has restarted.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use chrono::NaiveDateTime;

/// The port the capture logger listens on when the mirror box is empty. Same
/// default as `data_logger.py` and `MIRROR_ADDR_HINT`.
pub(crate) const DEFAULT_LOGGER_PORT: u16 = 5001;

/// A listener to start: what to run, where, and where its output goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Working directory: the `inference/` folder, so `uv` finds the project.
    pub cwd: PathBuf,
    /// stdout and stderr both go here, so a listener that dies leaves a trace
    /// and a full pipe can never block it.
    pub log: PathBuf,
}

/// Find the `inference/` project, looking beside `relay.exe` and then in each
/// folder above it, so both a release folder and a repo checkout
/// (`relay/target/release/relay.exe`) work. Only a folder holding a
/// `pyproject.toml` counts. The error names where it looked.
pub(crate) fn find_inference_dir(exe: &Path) -> Result<PathBuf> {
    let start = exe.parent();
    let mut searched = Vec::new();
    for dir in start.into_iter().flat_map(Path::ancestors) {
        let candidate = dir.join("inference");
        if candidate.join("pyproject.toml").is_file() {
            return Ok(candidate);
        }
        searched.push(dir.display().to_string());
    }
    bail!(
        "inference/ (a folder holding pyproject.toml) was not found beside {} or in any folder above it; searched: {}",
        exe.display(),
        searched.join(", ")
    )
}

/// The folder the Python side reads and writes its data in.
pub(crate) fn data_dir(inference_dir: &Path) -> PathBuf {
    inference_dir.join("data")
}

/// The folder holding one CSV and one log per Flight.
pub(crate) fn flights_dir(inference_dir: &Path) -> PathBuf {
    data_dir(inference_dir).join("flights")
}

/// What the merge rebuilds from every per-Flight file.
pub(crate) fn all_flights_csv(inference_dir: &Path) -> PathBuf {
    data_dir(inference_dir).join("all_flights.csv")
}

/// Where Capture mode writes one Flight's Samples.
pub(crate) fn flight_csv_path(inference_dir: &Path, flight_id: &str) -> PathBuf {
    flights_dir(inference_dir).join(format!("{flight_id}.csv"))
}

/// The capture logger for one Flight, listening for the mirror on `port`.
pub(crate) fn capture_command(
    inference_dir: &Path,
    pilot_id: &str,
    flight_id: &str,
    port: u16,
) -> CommandSpec {
    let csv = flight_csv_path(inference_dir, flight_id);
    let port = port.to_string();
    let csv_arg = csv.to_string_lossy();
    let args = [
        "run",
        "python",
        "-m",
        "pilot_inference.capture.data_logger",
        "--port",
        port.as_str(),
        "--csv",
        csv_arg.as_ref(),
        "--pilot-id",
        pilot_id,
        "--flight-id",
        flight_id,
    ];
    CommandSpec {
        program: "uv".to_string(),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: inference_dir.to_path_buf(),
        log: csv.with_extension("log"),
    }
}

/// Rebuild `data/all_flights.csv` from every per-Flight file.
pub(crate) fn merge_command(inference_dir: &Path) -> CommandSpec {
    let args = ["run", "python", "-m", "pilot_inference.capture.merge_flights"];
    CommandSpec {
        program: "uv".to_string(),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: inference_dir.to_path_buf(),
        log: data_dir(inference_dir).join("merge_flights.log"),
    }
}

/// A Flight ID to offer: `<pilot>-<YYYYMMDD>-<HHMMSS>`, with anything a file
/// name cannot hold replaced by `_`.
pub(crate) fn suggest_flight_id(pilot_id: &str, at: NaiveDateTime) -> String {
    let mut pilot: String = pilot_id
        .chars()
        .map(|c| if is_id_char(c) { c } else { '_' })
        .collect();
    if pilot.starts_with('.') {
        pilot.replace_range(..1, "_");
    }
    format!("{pilot}-{}", at.format("%Y%m%d-%H%M%S"))
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// A Flight ID names a file, so only letters, digits, `-`, `_` and `.` are
/// allowed, and it may not start with `.`.
pub(crate) fn validate_flight_id(flight_id: &str) -> Result<()> {
    if flight_id.is_empty() {
        bail!("the Flight ID is empty");
    }
    if flight_id.starts_with('.') {
        bail!("the Flight ID {flight_id:?} may not start with '.'");
    }
    if let Some(bad) = flight_id.chars().find(|&c| !is_id_char(c)) {
        bail!(
            "the Flight ID {flight_id:?} has {bad:?}; use only letters, digits, '-', '_' and '.'"
        );
    }
    Ok(())
}

/// The port the logger should listen on, from the mirror address box.
///
/// Capture mode starts the logger on this PC, so the address must be a loopback
/// one. Logging on a second PC stays manual (#264).
pub(crate) fn logger_port(mirror_field: &str) -> Result<u16> {
    let field = mirror_field.trim();
    if field.is_empty() {
        return Ok(DEFAULT_LOGGER_PORT);
    }
    let addr = field
        .parse::<SocketAddr>()
        .map_err(|e| anyhow!("the mirror address {field:?} is not host:port: {e}"))?;
    if !addr.ip().is_loopback() {
        bail!(
            "the mirror address {field:?} is not on this PC: Capture mode runs the logger here, \
             so use 127.0.0.1 (to log on a second PC, start the logger there by hand)"
        );
    }
    Ok(addr.port())
}

/// Counts a Flight's Samples as the logger writes them: complete lines after
/// the header. It reads only what was added since the last count, so a long
/// Flight costs no more each second than a short one. A last line without its
/// newline is a row still being written and is not counted yet.
pub(crate) struct SampleCounter {
    csv: PathBuf,
    /// How far into the file has been counted.
    offset: u64,
    /// Newlines in everything before `offset`, the header's included.
    newlines: usize,
}

impl SampleCounter {
    pub fn new(csv: PathBuf) -> Self {
        SampleCounter {
            csv,
            offset: 0,
            newlines: 0,
        }
    }

    /// Samples in the file now. No file yet means none.
    pub fn count(&mut self) -> usize {
        use std::io::{Read, Seek, SeekFrom};

        let Ok(mut file) = std::fs::File::open(&self.csv) else {
            return 0;
        };
        // A file shorter than what was counted is a different file: start over.
        if file.metadata().map_or(false, |m| m.len() < self.offset) {
            self.offset = 0;
            self.newlines = 0;
        }
        if file.seek(SeekFrom::Start(self.offset)).is_ok() {
            let mut new = Vec::new();
            if file.read_to_end(&mut new).is_ok() {
                self.newlines += new.iter().filter(|&&b| b == b'\n').count();
                self.offset += new.len() as u64;
            }
        }
        self.newlines.saturating_sub(1)
    }
}

/// Whether a child process is still going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessState {
    Running,
    /// It has ended. The code is `None` if it was ended without one (killed).
    Exited(Option<i32>),
}

/// A child process the relay started.
pub(crate) trait RunningProcess {
    fn state(&mut self) -> ProcessState;
    /// End it now. Does nothing if it has already exited.
    fn kill(&mut self);
}

/// Starts child processes. The relay uses [`ProcessLauncher`]; tests swap in
/// a fake so no real `uv` is needed.
pub(crate) trait Launcher {
    fn launch(&mut self, spec: &CommandSpec) -> std::io::Result<Box<dyn RunningProcess>>;
}

/// Starts real processes, with stdout and stderr appended to the spec's log
/// (its folder is created if missing).
pub(crate) struct ProcessLauncher;

impl Launcher for ProcessLauncher {
    fn launch(&mut self, spec: &CommandSpec) -> std::io::Result<Box<dyn RunningProcess>> {
        if let Some(parent) = spec.log.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&spec.log)?;
        let log_for_stderr = log.try_clone()?;
        let mut command = std::process::Command::new(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log))
            .stderr(std::process::Stdio::from(log_for_stderr));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: no console window for the logger.
            command.creation_flags(0x0800_0000);
        }
        Ok(Box::new(ChildProcess(command.spawn()?)))
    }
}

/// A real child process.
struct ChildProcess(std::process::Child);

impl RunningProcess for ChildProcess {
    fn state(&mut self) -> ProcessState {
        match self.0.try_wait() {
            Ok(Some(status)) => ProcessState::Exited(status.code()),
            Ok(None) => ProcessState::Running,
            Err(_) => ProcessState::Exited(None),
        }
    }

    fn kill(&mut self) {
        // On Windows `uv` does not pass the kill on to the python it starts, so
        // end the whole tree.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &self.0.id().to_string(), "/T", "/F"])
                .creation_flags(0x0800_0000)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "relay-launch-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_project(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("pyproject.toml"), "[project]\n").unwrap();
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn finds_inference_beside_the_relay() {
        let root = temp_dir();
        make_project(&root.join("inference"));

        let found = find_inference_dir(&root.join("relay.exe")).unwrap();

        assert_eq!(found, root.join("inference"));
    }

    #[test]
    fn finds_inference_from_a_repo_build_folder() {
        let root = temp_dir();
        make_project(&root.join("inference"));
        let exe = root.join("relay").join("target").join("release").join("relay.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();

        assert_eq!(find_inference_dir(&exe).unwrap(), root.join("inference"));
    }

    #[test]
    fn an_inference_folder_without_a_project_is_passed_over() {
        let root = temp_dir();
        make_project(&root.join("inference"));
        let exe_dir = root.join("build");
        fs::create_dir_all(exe_dir.join("inference")).unwrap(); // no pyproject.toml

        let found = find_inference_dir(&exe_dir.join("relay.exe")).unwrap();

        assert_eq!(found, root.join("inference"));
    }

    #[test]
    fn not_finding_inference_says_where_it_looked() {
        let root = temp_dir();
        let exe_dir = root.join("somewhere");
        fs::create_dir_all(&exe_dir).unwrap();

        let err = find_inference_dir(&exe_dir.join("relay.exe")).unwrap_err();
        let message = err.to_string();

        assert!(message.contains("inference"), "{message}");
        assert!(
            message.contains(&exe_dir.display().to_string()),
            "should name the relay's own folder: {message}"
        );
    }

    #[test]
    fn the_capture_command_runs_the_logger_for_this_flight() {
        let inference = PathBuf::from("C:/lab/inference");

        let spec = capture_command(&inference, "P01", "P01-20261129-140509", 5002);

        let csv = inference.join("data").join("flights").join("P01-20261129-140509.csv");
        assert_eq!(spec.program, "uv");
        assert_eq!(
            spec.args,
            vec![
                "run".to_string(),
                "python".to_string(),
                "-m".to_string(),
                "pilot_inference.capture.data_logger".to_string(),
                "--port".to_string(),
                "5002".to_string(),
                "--csv".to_string(),
                csv.to_string_lossy().into_owned(),
                "--pilot-id".to_string(),
                "P01".to_string(),
                "--flight-id".to_string(),
                "P01-20261129-140509".to_string(),
            ]
        );
        assert_eq!(spec.cwd, inference);
        assert_eq!(
            spec.log,
            inference.join("data").join("flights").join("P01-20261129-140509.log")
        );
        assert_eq!(flight_csv_path(&inference, "P01-20261129-140509"), csv);
    }

    #[test]
    fn the_merge_command_rebuilds_all_flights() {
        let inference = PathBuf::from("C:/lab/inference");

        let spec = merge_command(&inference);

        assert_eq!(spec.program, "uv");
        assert_eq!(
            spec.args,
            strings(&["run", "python", "-m", "pilot_inference.capture.merge_flights"])
        );
        assert_eq!(spec.cwd, inference);
        assert_eq!(spec.log, inference.join("data").join("merge_flights.log"));
    }

    #[test]
    fn the_suggested_flight_id_is_pilot_date_time_and_a_valid_id() {
        let at = NaiveDate::from_ymd_opt(2026, 11, 29)
            .unwrap()
            .and_hms_opt(14, 5, 9)
            .unwrap();

        assert_eq!(suggest_flight_id("P01", at), "P01-20261129-140509");
        let awkward = suggest_flight_id("Jane Doe/2", at);
        assert_eq!(awkward, "Jane_Doe_2-20261129-140509");
        assert!(validate_flight_id(&awkward).is_ok());
    }

    #[test]
    fn flight_ids_must_be_safe_file_names() {
        for good in ["P01-20261129-140509", "F_1.a", "7"] {
            assert!(validate_flight_id(good).is_ok(), "{good:?} was refused");
        }
        for bad in ["", "  ", "a/b", "a\\b", "..", "../x", ".hidden", "a b", "F1:2"] {
            assert!(validate_flight_id(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn the_logger_port_comes_from_the_mirror_box() {
        assert_eq!(logger_port("").unwrap(), DEFAULT_LOGGER_PORT);
        assert_eq!(logger_port("   ").unwrap(), DEFAULT_LOGGER_PORT);
        assert_eq!(logger_port("127.0.0.1:6000").unwrap(), 6000);
        assert_eq!(logger_port(" 127.0.0.1:6001 ").unwrap(), 6001);
        assert!(logger_port("nonsense").is_err());
    }

    // Capture mode starts the logger on this PC, so a mirror box naming
    // another machine would start a logger nothing feeds. Logging on a second
    // PC stays manual (#264).
    #[test]
    fn the_logger_runs_on_this_pc_so_a_remote_address_is_refused() {
        assert_eq!(logger_port("[::1]:6002").unwrap(), 6002);
        let err = logger_port("10.0.0.5:5001").unwrap_err().to_string();
        assert!(err.contains("10.0.0.5"), "{err}");
    }

    fn append(path: &Path, text: &str) {
        use std::io::Write;
        let mut file = fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn samples_are_counted_as_they_are_written_without_the_header() {
        let dir = temp_dir();
        let csv = dir.join("F1.csv");
        let mut counter = SampleCounter::new(csv.clone());
        assert_eq!(counter.count(), 0, "no file yet");

        append(&csv, "timestamp,pilot_id\r\n");
        assert_eq!(counter.count(), 0);

        append(&csv, "a,P01\r\nb,P01\r\nc,P01\r\n");
        assert_eq!(counter.count(), 3);

        // A row still being written is not counted until it is finished.
        append(&csv, "d,P0");
        assert_eq!(counter.count(), 3);
        append(&csv, "1\r\ne,P01\r\n");
        assert_eq!(counter.count(), 5);
        assert_eq!(counter.count(), 5, "counting again adds nothing");

        // A fresh counter over the same file agrees.
        assert_eq!(SampleCounter::new(csv).count(), 5);
    }

    #[test]
    fn a_header_split_across_writes_is_still_not_a_sample() {
        let dir = temp_dir();
        let csv = dir.join("F1.csv");
        let mut counter = SampleCounter::new(csv.clone());

        append(&csv, "timestamp,pil");
        assert_eq!(counter.count(), 0);
        append(&csv, "ot_id\na,P01\n");
        assert_eq!(counter.count(), 1);
    }
}
