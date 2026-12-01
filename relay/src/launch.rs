//! Starting the Python listeners from the relay window (#290).
//!
//! The relay finds `inference/`, builds the `uv` command for a listener, and
//! starts it as a child process. The relay must outlive every listener it
//! starts: stopping one never restarts the relay, because the plugin cannot
//! reconnect to a relay that has restarted.

use std::io::{self, BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use chrono::NaiveDateTime;

use crate::events::{self, ListenerEvent};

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

/// The folder holding one CSV and one log per Live groups Flight.
pub(crate) fn live_flights_dir(inference_dir: &Path) -> PathBuf {
    data_dir(inference_dir).join("live_flights")
}

/// Where Live groups mode writes one Flight's Samples.
pub(crate) fn live_flight_csv_path(inference_dir: &Path, flight_id: &str) -> PathBuf {
    live_flights_dir(inference_dir).join(format!("{flight_id}.csv"))
}

/// The folder of Briefs, one CSV of Instructions each.
fn briefs_dir(inference_dir: &Path) -> PathBuf {
    inference_dir.join("briefs")
}

/// The Briefs on offer: the file names, without `.csv`, of every CSV in
/// `<inference>/briefs/`, sorted. No folder means none.
pub(crate) fn list_briefs(inference_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(briefs_dir(inference_dir)) else {
        return Vec::new();
    };
    let mut briefs: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        })
        .filter_map(|path| Some(path.file_stem()?.to_string_lossy().into_owned()))
        .collect();
    briefs.sort();
    briefs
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

/// The live groups sidecar for one Flight: it listens for the mirror on
/// `port`, plays the named Brief, and with `--json` reports on stdout (ADR 0005).
pub(crate) fn live_groups_command(
    inference_dir: &Path,
    pilot_id: &str,
    flight_id: &str,
    brief: &str,
    port: u16,
) -> CommandSpec {
    let csv = live_flight_csv_path(inference_dir, flight_id);
    let brief_path = briefs_dir(inference_dir).join(format!("{brief}.csv"));
    let port = port.to_string();
    let csv_arg = csv.to_string_lossy();
    let brief_arg = brief_path.to_string_lossy();
    let args = [
        "run",
        "python",
        "-m",
        "pilot_inference.performance.live_groups",
        "--brief",
        brief_arg.as_ref(),
        "--port",
        port.as_str(),
        "--csv",
        csv_arg.as_ref(),
        "--pilot-id",
        pilot_id,
        "--flight-id",
        flight_id,
        "--json",
    ];
    CommandSpec {
        program: "uv".to_string(),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: inference_dir.to_path_buf(),
        // stderr, and any stdout line that is not an event, go here.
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

/// A child process the relay talks to in both directions: the live groups
/// sidecar (ADR 0005).
pub(crate) trait Sidecar: RunningProcess {
    /// Write one line to its stdin, as the Instructor would type it.
    fn send(&mut self, line: &str) -> io::Result<()>;
    /// The events it has written since the last call. Everything it wrote
    /// before exiting is still delivered after it has exited.
    fn take_events(&mut self) -> Vec<ListenerEvent>;
}

/// Starts child processes. The relay uses [`ProcessLauncher`]; tests swap in
/// a fake so no real `uv` is needed.
pub(crate) trait Launcher {
    fn launch(&mut self, spec: &CommandSpec) -> io::Result<Box<dyn RunningProcess>>;
    fn launch_sidecar(&mut self, spec: &CommandSpec) -> io::Result<Box<dyn Sidecar>>;
}

/// Starts real processes, with stdout and stderr appended to the spec's log
/// (its folder is created if missing).
pub(crate) struct ProcessLauncher;

/// Open the spec's log for appending, creating its folder.
fn open_log(spec: &CommandSpec) -> io::Result<std::fs::File> {
    if let Some(parent) = spec.log.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&spec.log)
}

/// The command for `spec`, with no console window on Windows.
fn command_for(spec: &CommandSpec) -> std::process::Command {
    let mut command = std::process::Command::new(&spec.program);
    command.args(&spec.args).current_dir(&spec.cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window for the child.
        command.creation_flags(0x0800_0000);
    }
    command
}

impl Launcher for ProcessLauncher {
    fn launch(&mut self, spec: &CommandSpec) -> io::Result<Box<dyn RunningProcess>> {
        let log = open_log(spec)?;
        let log_for_stderr = log.try_clone()?;
        let mut command = command_for(spec);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log))
            .stderr(std::process::Stdio::from(log_for_stderr));
        Ok(Box::new(ChildProcess(command.spawn()?)))
    }

    fn launch_sidecar(&mut self, spec: &CommandSpec) -> io::Result<Box<dyn Sidecar>> {
        let log = open_log(spec)?;
        let log_for_stderr = log.try_clone()?;
        let mut command = command_for(spec);
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::from(log_for_stderr));
        let mut child = command.spawn()?;
        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            let mut process = ChildProcess(child);
            process.kill();
            return Err(io::Error::new(io::ErrorKind::Other, "no stdout pipe"));
        };
        let (sender, events) = channel();
        let reader_done = Arc::new(AtomicBool::new(false));
        let done = reader_done.clone();
        let reader = std::thread::spawn(move || {
            read_sidecar_output(stdout, log, sender);
            done.store(true, Ordering::SeqCst);
        });
        Ok(Box::new(ChildSidecar {
            process: ChildProcess(child),
            stdin,
            events,
            reader_done,
            reader: Some(reader),
            drained: false,
        }))
    }
}

/// Read the sidecar's stdout until it closes. The relay must keep reading, or
/// the sidecar blocks once the pipe fills (ADR 0005). Each event goes to
/// `events`; every other line, such as uv chatter or a traceback, is appended
/// to the log.
fn read_sidecar_output(
    stdout: impl io::Read,
    mut log: std::fs::File,
    events: Sender<ListenerEvent>,
) {
    let mut reader = io::BufReader::new(stdout);
    let mut line = Vec::new();
    let mut version_reported = false;
    loop {
        line.clear();
        // Bytes, not `read_line`, so one line that is not UTF-8 cannot stop
        // the reading.
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            continue;
        }
        match events::parse_event(text) {
            Some(event) => {
                if !version_reported {
                    if let Some(version) = events::protocol_version(text)
                        .filter(|&v| v != events::PROTOCOL_VERSION)
                    {
                        version_reported = true;
                        let _ = events.send(ListenerEvent::UnexpectedVersion { version });
                    }
                }
                let _ = events.send(event);
            }
            None => {
                let _ = writeln!(log, "{text}");
            }
        }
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

/// How long to wait, once the sidecar has exited, for the reader to deliver
/// what the sidecar wrote last.
const READER_DRAIN: Duration = Duration::from_millis(500);

/// A real sidecar: a child process with its stdin and stdout piped.
struct ChildSidecar {
    process: ChildProcess,
    stdin: Option<std::process::ChildStdin>,
    events: Receiver<ListenerEvent>,
    reader_done: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    /// The reader has been given its time after the exit.
    drained: bool,
}

impl RunningProcess for ChildSidecar {
    fn state(&mut self) -> ProcessState {
        let state = self.process.state();
        if matches!(state, ProcessState::Exited(_)) && !self.drained {
            // The pipe closes with the process, but the reader may still be
            // passing on its last lines. Let it finish, so the caller sees
            // every event before it sees the exit.
            self.drained = true;
            let deadline = Instant::now() + READER_DRAIN;
            while !self.reader_done.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if self.reader_done.load(Ordering::SeqCst) {
                if let Some(reader) = self.reader.take() {
                    let _ = reader.join();
                }
            }
        }
        state
    }

    fn kill(&mut self) {
        self.process.kill();
    }
}

impl Sidecar for ChildSidecar {
    fn send(&mut self, line: &str) -> io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, "the sidecar's stdin is closed")
        })?;
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    fn take_events(&mut self) -> Vec<ListenerEvent> {
        self.events.try_iter().collect()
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

    // --- Live groups mode (#293) ---------------------------------------------

    #[test]
    fn the_live_groups_command_runs_the_sidecar_for_this_flight_with_json() {
        let inference = PathBuf::from("C:/lab/inference");

        let spec = live_groups_command(&inference, "P01", "P01-20261201-100000", "level_holds", 5002);

        let csv = inference
            .join("data")
            .join("live_flights")
            .join("P01-20261201-100000.csv");
        let brief = inference.join("briefs").join("level_holds.csv");
        assert_eq!(spec.program, "uv");
        assert_eq!(
            spec.args,
            vec![
                "run".to_string(),
                "python".to_string(),
                "-m".to_string(),
                "pilot_inference.performance.live_groups".to_string(),
                "--brief".to_string(),
                brief.to_string_lossy().into_owned(),
                "--port".to_string(),
                "5002".to_string(),
                "--csv".to_string(),
                csv.to_string_lossy().into_owned(),
                "--pilot-id".to_string(),
                "P01".to_string(),
                "--flight-id".to_string(),
                "P01-20261201-100000".to_string(),
                "--json".to_string(),
            ]
        );
        assert_eq!(spec.cwd, inference);
        // stderr, and any stdout line that is not an event, go here.
        assert_eq!(spec.log, csv.with_extension("log"));
        assert_eq!(live_flight_csv_path(&inference, "P01-20261201-100000"), csv);
    }

    #[test]
    fn the_briefs_offered_are_the_csv_files_in_the_briefs_folder() {
        let inference = temp_dir().join("inference");
        let briefs = inference.join("briefs");
        fs::create_dir_all(&briefs).unwrap();
        fs::write(briefs.join("turns.csv"), "instruction\n").unwrap();
        fs::write(briefs.join("level_holds.csv"), "instruction\n").unwrap();
        fs::write(briefs.join("notes.txt"), "not a brief\n").unwrap();

        assert_eq!(list_briefs(&inference), strings(&["level_holds", "turns"]));
    }

    #[test]
    fn no_briefs_folder_offers_no_briefs() {
        let inference = temp_dir().join("inference");
        fs::create_dir_all(&inference).unwrap();

        assert_eq!(list_briefs(&inference), Vec::<String>::new());
    }

    /// A real child process standing in for the sidecar: it writes a line that
    /// is not an event, then an event, echoes the first line it reads back as
    /// an event, and exits.
    #[test]
    fn a_real_sidecar_reports_events_takes_lines_and_logs_everything_else() {
        let dir = temp_dir();
        let script = r#"
import json, sys
print("uv says hello", flush=True)
print(json.dumps({"event": "exhausted", "v": 1}), flush=True)
line = sys.stdin.readline().strip()
print(json.dumps({"event": "error", "v": 1, "message": "got " + line}), flush=True)
print("to stderr", file=sys.stderr, flush=True)
"#;
        let spec = CommandSpec {
            program: "python".to_string(),
            args: strings(&["-c", script]),
            cwd: dir.clone(),
            log: dir.join("sidecar.log"),
        };

        let mut sidecar = ProcessLauncher.launch_sidecar(&spec).expect("python starts");
        let mut events = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while events.is_empty() && std::time::Instant::now() < deadline {
            events.extend(sidecar.take_events());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(events, vec![crate::events::ListenerEvent::Exhausted]);

        sidecar.send("Instruction").unwrap();
        while sidecar.state() == ProcessState::Running && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(sidecar.state(), ProcessState::Exited(Some(0)));
        // Everything written before the exit is still delivered.
        // Generous, because a loaded machine can be slow to drain the pipe.
        let mut rest = Vec::new();
        let drained_by = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rest.is_empty() && std::time::Instant::now() < drained_by {
            rest.extend(sidecar.take_events());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            rest,
            vec![crate::events::ListenerEvent::Error {
                message: "got Instruction".to_string()
            }]
        );

        let log = fs::read_to_string(&spec.log).unwrap();
        assert!(log.contains("uv says hello"), "{log}");
        assert!(log.contains("to stderr"), "{log}");
        assert!(!log.contains("\"exhausted\""), "events are not logged: {log}");
    }
}
