//! The start menu, the Pilot and Flight screens, and Capture mode (#290).
//!
//! The relay window opens on a start menu where a Pilot is picked or added.
//! From the main window the Instructor edits that pilot's Pilot metadata,
//! starts a new Flight, or merges every Flight into one file. Starting a Flight
//! in Capture mode records it in `flights.csv` and starts the capture logger as
//! a child process. The existing connection controls keep working alongside.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::Task;

use crate::launch::{
    self, Launcher, ProcessLauncher, ProcessState, RunningProcess, SampleCounter,
};
use crate::pilots::{FlightMode, Pilot, PilotMetadata, PilotStore};
use crate::{Message, State};

/// How often the Samples are recounted and the mirror is retried.
const POLL_EVERY: Duration = Duration::from_secs(1);

/// Shown when a screen needs a pilot and none is selected.
const NO_PILOT: &str = "No pilot is selected.";

/// Which screen the menu part of the window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    StartMenu,
    PilotForm,
    Main,
    NewFlight,
    Capturing,
}

/// The New pilot / Edit Pilot metadata form, as typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PilotForm {
    /// Editing an existing pilot: the id is fixed.
    pub editing: bool,
    pub pilot_id: String,
    pub certification_level: String,
    pub flight_hours: String,
    pub pilot_rating: String,
}

/// Whether it is time to do something done about once a second.
fn due(last: Option<Instant>, now: Instant) -> bool {
    last.map_or(true, |t| now.duration_since(t) >= POLL_EVERY)
}

/// Pointing the mirror at the logger. The logger takes a few seconds to start
/// under uv, so the relay retries about once a second until it is listening.
pub(crate) struct MirrorRetry {
    /// The port the logger listens on.
    pub port: u16,
    last_attempt: Option<Instant>,
    /// A failed attempt is logged once per capture, not once a second.
    failure_logged: bool,
    /// The mirror has reached the logger at least once.
    connected_once: bool,
}

impl MirrorRetry {
    fn new(port: u16) -> Self {
        MirrorRetry {
            port,
            last_attempt: None,
            failure_logged: false,
            connected_once: false,
        }
    }

    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn due(&self, now: Instant) -> bool {
        due(self.last_attempt, now)
    }

    fn note_attempt(&mut self, now: Instant) {
        self.last_attempt = Some(now);
    }

    /// Record a failed attempt. True the first time, when it is worth a line.
    fn note_failure(&mut self) -> bool {
        !std::mem::replace(&mut self.failure_logged, true)
    }

    fn note_connected(&mut self) {
        self.connected_once = true;
    }

    /// Refused attempts are expected until the mirror has connected once.
    fn waiting(&self) -> bool {
        !self.connected_once
    }
}

/// A Flight being captured.
pub(crate) struct FlightCapture {
    pub flight_id: String,
    pub csv: PathBuf,
    pub log: PathBuf,
    /// Samples in the CSV so far, recounted about once a second.
    pub samples: usize,
    pub process: Box<dyn RunningProcess>,
    counter: SampleCounter,
    last_counted: Option<Instant>,
    pub mirror: MirrorRetry,
}

/// The merge, while it is running.
pub(crate) struct RunningMerge {
    pub process: Box<dyn RunningProcess>,
    /// Where it writes its output, to point at if it fails.
    log: PathBuf,
    /// The file it rebuilds.
    output: PathBuf,
}

pub(crate) struct Menu {
    pub screen: Screen,
    /// The `inference/` folder, or why it could not be found.
    pub inference_dir: Result<PathBuf, String>,
    /// Every pilot in `pilots.csv`, sorted by id.
    pub pilots: Vec<Pilot>,
    /// The pilot picked on the start menu, before Continue.
    pub picked_pilot: Option<String>,
    /// The pilot the window is working for, after Continue or saving a new one.
    pub current_pilot: Option<String>,
    pub pilot_form: PilotForm,
    pub flight_id_field: String,
    pub capture: Option<FlightCapture>,
    pub merge: Option<RunningMerge>,
    /// The last problem, shown on the current screen. Cleared by the next
    /// successful action.
    pub error: Option<String>,
    pub launcher: Box<dyn Launcher>,
}

impl Menu {
    /// A menu on the start screen, with the pilots loaded from
    /// `<inference>/data/pilots.csv`. A missing `inference/` or an unreadable
    /// file becomes `error`, not a panic.
    pub fn new(inference_dir: Result<PathBuf, String>, launcher: Box<dyn Launcher>) -> Self {
        let mut menu = Menu {
            inference_dir,
            launcher,
            ..Menu::default()
        };
        match &menu.inference_dir {
            Ok(_) => menu.reload_pilots(),
            Err(why) => menu.error = Some(why.clone()),
        }
        menu
    }

    /// Show `screen`, with no problem from the last one.
    fn go_to(&mut self, screen: Screen) {
        self.screen = screen;
        self.error = None;
    }

    /// The store over `<inference>/data`, if `inference/` was found.
    pub fn store(&self) -> Option<PilotStore> {
        self.inference_dir
            .as_ref()
            .ok()
            .map(|dir| PilotStore::new(launch::data_dir(dir)))
    }

    /// Re-read `pilots.csv`. A failure becomes `error` and leaves the list as
    /// it was.
    fn reload_pilots(&mut self) {
        let Some(store) = self.store() else {
            return;
        };
        match store.pilots() {
            Ok(pilots) => self.pilots = pilots,
            Err(e) => self.error = Some(format!("Could not read the pilots: {e:#}")),
        }
    }

    /// The store, or the reason there is none, as a message to show.
    fn store_or_error(&self) -> Result<PilotStore, String> {
        self.store().ok_or_else(|| match &self.inference_dir {
            Err(why) => why.clone(),
            Ok(_) => "inference/ is not available".to_string(),
        })
    }

    /// Validate and save the Pilot form. Nothing is written unless it all
    /// checks out.
    fn save_form(&mut self) -> Result<(), String> {
        let store = self.store_or_error()?;
        let form = &self.pilot_form;
        let pilot_id = form.pilot_id.trim().to_string();
        if pilot_id.is_empty() {
            return Err("Enter a pilot ID.".to_string());
        }
        let hours = form.flight_hours.trim();
        let flight_hours = if hours.is_empty() {
            None
        } else {
            let value = hours
                .parse::<f64>()
                .map_err(|_| format!("Flight hours {hours:?} is not a number."))?;
            Some(value)
        };
        if !form.editing {
            // "p01" next to "P01" is a typo, not a second pilot.
            let existing = store
                .pilots()
                .map_err(|e| format!("Could not read the pilots: {e:#}"))?
                .into_iter()
                .find(|p| p.pilot_id.eq_ignore_ascii_case(&pilot_id));
            if let Some(existing) = existing {
                return Err(format!("A pilot with ID {} already exists.", existing.pilot_id));
            }
        }
        let pilot = Pilot {
            pilot_id: pilot_id.clone(),
            metadata: PilotMetadata {
                certification_level: form.certification_level.clone(),
                flight_hours,
                pilot_rating: form.pilot_rating.clone(),
            },
        };
        store
            .save_pilot(&pilot)
            .map_err(|e| format!("Could not save the pilot: {e:#}"))?;
        self.reload_pilots();
        self.current_pilot = Some(pilot_id);
        Ok(())
    }
}

/// No `inference/` yet and nothing loaded: what `State::default` starts with,
/// before `main` looks for `inference/`.
impl Default for Menu {
    fn default() -> Self {
        Menu {
            screen: Screen::StartMenu,
            inference_dir: Err("inference/ has not been looked for yet".to_string()),
            pilots: Vec::new(),
            picked_pilot: None,
            current_pilot: None,
            pilot_form: PilotForm::default(),
            flight_id_field: String::new(),
            capture: None,
            merge: None,
            error: None,
            launcher: Box::new(ProcessLauncher),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum MenuMessage {
    // Start menu
    PilotPicked(String),
    Continue,
    NewPilot,
    // Pilot form
    PilotFormId(String),
    PilotFormCertification(String),
    PilotFormHours(String),
    PilotFormRating(String),
    SavePilot,
    CancelForm,
    // Main window
    EditPilot,
    ChangePilot,
    NewFlight,
    MergeFlights,
    // New flight and Capture mode
    FlightIdChanged(String),
    StartCapture,
    StopCapture,
}

pub(crate) fn update(state: &mut State, message: MenuMessage) -> Task<Message> {
    let menu = &mut state.menu;
    match message {
        MenuMessage::PilotPicked(id) => menu.picked_pilot = Some(id),
        MenuMessage::Continue => match menu.picked_pilot.clone() {
            Some(id) => {
                menu.current_pilot = Some(id);
                menu.go_to(Screen::Main);
            }
            None => menu.error = Some("Pick a pilot, or add a new one.".to_string()),
        },
        MenuMessage::NewPilot => {
            menu.pilot_form = PilotForm::default();
            menu.go_to(Screen::PilotForm);
        }
        MenuMessage::PilotFormId(id) => {
            if !menu.pilot_form.editing {
                menu.pilot_form.pilot_id = id;
            }
        }
        MenuMessage::PilotFormCertification(value) => menu.pilot_form.certification_level = value,
        MenuMessage::PilotFormHours(value) => menu.pilot_form.flight_hours = value,
        MenuMessage::PilotFormRating(value) => menu.pilot_form.pilot_rating = value,
        MenuMessage::SavePilot => match menu.save_form() {
            Ok(()) => menu.go_to(Screen::Main),
            Err(message) => menu.error = Some(message),
        },
        MenuMessage::CancelForm => {
            let back = if menu.current_pilot.is_some() {
                Screen::Main
            } else {
                Screen::StartMenu
            };
            menu.go_to(back);
        }
        MenuMessage::EditPilot => edit_pilot(menu),
        MenuMessage::ChangePilot => {
            menu.picked_pilot = menu.current_pilot.clone();
            menu.go_to(Screen::StartMenu);
        }
        MenuMessage::NewFlight => match menu.current_pilot.clone() {
            Some(pilot) => {
                menu.flight_id_field =
                    launch::suggest_flight_id(&pilot, chrono::Local::now().naive_local());
                menu.go_to(Screen::NewFlight);
            }
            None => menu.error = Some(NO_PILOT.to_string()),
        },
        MenuMessage::FlightIdChanged(id) => menu.flight_id_field = id,
        MenuMessage::StartCapture => {
            if let Err(message) = start_capture(state) {
                state.menu.error = Some(message);
            }
        }
        MenuMessage::StopCapture => stop_capture(state),
        MenuMessage::MergeFlights => {
            if menu.merge.is_none() {
                menu.error = start_merge(menu).err();
            }
        }
    }
    Task::none()
}

/// Start the capture logger for the Flight named in the form, record the
/// Flight, and connect the streams. On `Err` the Instructor stays on the New
/// flight screen and nothing is recorded.
fn start_capture(state: &mut State) -> Result<(), String> {
    let menu = &state.menu;
    let flight_id = menu.flight_id_field.trim().to_string();
    launch::validate_flight_id(&flight_id).map_err(|e| e.to_string())?;
    let store = menu.store_or_error()?;
    let inference_dir = menu.inference_dir.clone()?;
    let pilot_id = menu.current_pilot.clone().ok_or_else(|| NO_PILOT.to_string())?;

    let flights = store
        .flights()
        .map_err(|e| format!("Could not read the Flights: {e:#}"))?;
    if flights.iter().any(|f| f.flight_id == flight_id) {
        return Err(format!("A Flight with ID {flight_id} already exists."));
    }
    // The logger appends, so an old file would collect a second Flight's
    // Samples even when flights.csv has no row for it.
    let csv = launch::flight_csv_path(&inference_dir, &flight_id);
    if csv.exists() {
        return Err(format!(
            "A file for Flight {flight_id} already exists: {}",
            csv.display()
        ));
    }
    let port = launch::logger_port(&state.mirror_addr_field).map_err(|e| e.to_string())?;

    let spec = launch::capture_command(&inference_dir, &pilot_id, &flight_id, port);
    let mut process = state.menu.launcher.launch(&spec).map_err(launch_error)?;

    // Only a logger that is really running gets a row in flights.csv.
    if let Err(e) = store.start_flight(
        &flight_id,
        &pilot_id,
        FlightMode::Capture,
        None,
        &chrono::Local::now().to_rfc3339(),
    ) {
        process.kill();
        return Err(format!("Could not record the Flight: {e:#}"));
    }

    state.menu.capture = Some(FlightCapture {
        flight_id: flight_id.clone(),
        csv: csv.clone(),
        log: spec.log,
        samples: 0,
        process,
        counter: SampleCounter::new(csv.clone()),
        last_counted: None,
        mirror: MirrorRetry::new(port),
    });
    state.menu.go_to(Screen::Capturing);
    state.log_event(format!(
        "Capture started for Flight {flight_id}, writing {}",
        csv.display()
    ));
    connect_streams(state, port);
    Ok(())
}

/// Connect the streams the way the buttons do. Problems here are logged and do
/// not undo the Flight.
fn connect_streams(state: &mut State, port: u16) {
    if state.tcp_thread_handle.is_none() && !state.tcp_addr_field.trim().is_empty() {
        let address = state.tcp_addr_field.clone();
        crate::update::connect_tcp_with_validation_and_save(state, address);
    }
    if state.tcp_thread_handle.is_none() {
        // Polling hooks the mirror up as soon as TCP is connected.
        state.log_event(
            "Enter the iMotions address (or the mock server's) and press Connect TCP; \
             the mirror will reach the logger once TCP is connected."
                .to_string(),
        );
        return;
    }
    state.log_event(format!("Waiting for the logger on port {port}…"));
    try_mirror(state);
}

/// Point the mirror at the capture's logger. A failure is logged once per
/// capture, so retrying does not fill the event log.
fn try_mirror(state: &mut State) {
    let Some(capture) = state.menu.capture.as_mut() else {
        return;
    };
    capture.mirror.note_attempt(Instant::now());
    let address = capture.mirror.address();
    if let Err(e) = state.mirror_connect(address) {
        if let Some(capture) = state.menu.capture.as_mut() {
            if capture.mirror.note_failure() {
                state.log_event(format!("Mirror connect failed: {e}"));
            }
        }
    }
}

/// Let go of the mirror, logging a failure.
fn release_mirror(state: &mut State) {
    if let Err(e) = state.mirror_disconnect() {
        state.log_event(format!("Mirror disconnect failed: {e}"));
    }
}

/// The message to show when `uv` could not be started.
fn launch_error(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "uv was not found on PATH. Install uv (see the README), then try again.".to_string()
    } else {
        format!("Could not start uv: {e}")
    }
}

/// An exit code for a message; `None` means it ended without one.
fn describe_exit(code: Option<i32>) -> String {
    code.map_or("none".to_string(), |c| c.to_string())
}

/// Start the merge. The caller checks that none is running.
fn start_merge(menu: &mut Menu) -> Result<(), String> {
    let inference_dir = menu.inference_dir.clone()?;
    let spec = launch::merge_command(&inference_dir);
    let process = menu.launcher.launch(&spec).map_err(launch_error)?;
    menu.merge = Some(RunningMerge {
        process,
        log: spec.log,
        output: launch::all_flights_csv(&inference_dir),
    });
    Ok(())
}

/// Is a capture running whose mirror has not reached the logger yet? Refused
/// connection attempts are expected then, so the GUI does not log each one.
pub(crate) fn waiting_for_logger(state: &State) -> bool {
    state.menu.capture.as_ref().is_some_and(|c| c.mirror.waiting())
}

/// The mirror reached the logger: from now on its disconnects are news.
pub(crate) fn note_mirror_connected(state: &mut State) {
    if let Some(capture) = state.menu.capture.as_mut() {
        capture.mirror.note_connected();
    }
}

/// Stop the running capture: end the logger, let go of the mirror, and go
/// back to the main window. The iMotions TCP connection stays up.
fn stop_capture(state: &mut State) {
    let Some(mut capture) = state.menu.capture.take() else {
        return;
    };
    capture.process.kill();
    release_mirror(state);
    let samples = capture.counter.count();
    state.log_event(format!(
        "Capture stopped for Flight {}: {samples} Samples in {}",
        capture.flight_id,
        capture.csv.display()
    ));
    state.menu.go_to(Screen::Main);
}

/// Open the Pilot form on the current pilot's stored metadata.
fn edit_pilot(menu: &mut Menu) {
    let Some(id) = menu.current_pilot.clone() else {
        menu.error = Some(NO_PILOT.to_string());
        return;
    };
    let stored = menu.store_or_error().and_then(|store| {
        store
            .pilot(&id)
            .map_err(|e| format!("Could not read the pilots: {e:#}"))
    });
    match stored {
        Ok(pilot) => {
            // A pilot with no row yet (picked, never saved) starts blank.
            let metadata = pilot.map(|p| p.metadata).unwrap_or_default();
            menu.pilot_form = PilotForm {
                editing: true,
                pilot_id: id,
                certification_level: metadata.certification_level,
                flight_hours: metadata.flight_hours.map(|h| h.to_string()).unwrap_or_default(),
                pilot_rating: metadata.pilot_rating,
            };
            menu.go_to(Screen::PilotForm);
        }
        Err(message) => menu.error = Some(message),
    }
}

/// Called on every GUI update: notices a logger or merge that has exited,
/// recounts the Flight's Samples about once a second, and retries the mirror
/// until the logger is listening.
pub(crate) fn poll(state: &mut State) {
    poll_merge(state);
    poll_capture(state);
}

/// Notice that the merge has finished, and say how it went.
fn poll_merge(state: &mut State) {
    let Some(merge) = state.menu.merge.as_mut() else {
        return;
    };
    let ProcessState::Exited(code) = merge.process.state() else {
        return;
    };
    let (log, output) = (merge.log.clone(), merge.output.clone());
    state.menu.merge = None;
    if code == Some(0) {
        state.menu.error = None;
        state.log_event(format!("Merged every Flight into {}", output.display()));
    } else {
        let message = format!(
            "The merge failed (exit code {}). See {}",
            describe_exit(code),
            log.display()
        );
        state.log_event(message.clone());
        state.menu.error = Some(message);
    }
}

fn poll_capture(state: &mut State) {
    let Some(capture) = state.menu.capture.as_mut() else {
        return;
    };
    if let ProcessState::Exited(code) = capture.process.state() {
        logger_exited(state, code);
        return;
    }

    let now = Instant::now();
    if due(capture.last_counted, now) {
        capture.samples = capture.counter.count();
        capture.last_counted = Some(now);
    }
    // The logger takes a few seconds to start under uv.
    let retry = capture.mirror.due(now);
    if retry && state.tcp_thread_handle.is_some() && !state.mirror_connected {
        try_mirror(state);
    }
}

/// The logger ended without being asked to: end the Flight and point at its log.
fn logger_exited(state: &mut State, code: Option<i32>) {
    let Some(capture) = state.menu.capture.take() else {
        return;
    };
    release_mirror(state);
    let message = format!(
        "The logger for Flight {} stopped on its own (exit code {}). See {}",
        capture.flight_id,
        describe_exit(code),
        capture.log.display()
    );
    state.log_event(message.clone());
    state.menu.go_to(Screen::Main);
    state.menu.error = Some(message);
}

/// Called when the window closes: ends every child the relay started, so no
/// logger is left running with nothing to feed it.
pub(crate) fn shutdown(state: &mut State) {
    if let Some(capture) = state.menu.capture.as_mut() {
        capture.process.kill();
    }
    if let Some(merge) = state.menu.merge.as_mut() {
        merge.process.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::CommandSpec;
    use crate::pilots::PilotMetadata;
    use crate::update::update as gui_update;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    // --- A fake process boundary --------------------------------------------

    #[derive(Debug, Default)]
    struct FakeProcessState {
        exit: Option<Option<i32>>,
        killed: bool,
    }

    struct FakeProcess(Arc<Mutex<FakeProcessState>>);

    impl RunningProcess for FakeProcess {
        fn state(&mut self) -> ProcessState {
            match self.0.lock().unwrap().exit {
                None => ProcessState::Running,
                Some(code) => ProcessState::Exited(code),
            }
        }
        fn kill(&mut self) {
            let mut process = self.0.lock().unwrap();
            process.killed = true;
            process.exit.get_or_insert(None);
        }
    }

    type Launched = Arc<Mutex<Vec<(CommandSpec, Arc<Mutex<FakeProcessState>>)>>>;

    /// Records what was launched and hands back processes the test controls.
    #[derive(Clone, Default)]
    struct FakeLauncher {
        launched: Launched,
        fail_with: Option<std::io::ErrorKind>,
    }

    impl Launcher for FakeLauncher {
        fn launch(&mut self, spec: &CommandSpec) -> std::io::Result<Box<dyn RunningProcess>> {
            if let Some(kind) = self.fail_with {
                return Err(std::io::Error::from(kind));
            }
            let process = Arc::new(Mutex::new(FakeProcessState::default()));
            self.launched.lock().unwrap().push((spec.clone(), process.clone()));
            Ok(Box::new(FakeProcess(process)))
        }
    }

    // --- Helpers ------------------------------------------------------------

    /// A fresh `inference/` folder with a pyproject.toml, as the relay finds it.
    fn temp_inference() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir()
            .join(format!(
                "relay-menu-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ))
            .join("inference");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pyproject.toml"), "[project]\n").unwrap();
        dir
    }

    fn store_at(inference: &Path) -> PilotStore {
        PilotStore::new(inference.join("data"))
    }

    fn save(inference: &Path, id: &str, certification: &str, hours: Option<f64>) {
        store_at(inference)
            .save_pilot(&Pilot {
                pilot_id: id.to_string(),
                metadata: PilotMetadata {
                    certification_level: certification.to_string(),
                    flight_hours: hours,
                    pilot_rating: String::new(),
                },
            })
            .unwrap();
    }

    fn state_at(inference: &Path, launcher: &FakeLauncher) -> State {
        State {
            menu: Menu::new(Ok(inference.to_path_buf()), Box::new(launcher.clone())),
            ..State::default()
        }
    }

    fn send(state: &mut State, message: MenuMessage) {
        let _ = gui_update(state, Message::Menu(message));
    }

    fn ids(state: &State) -> Vec<String> {
        state.menu.pilots.iter().map(|p| p.pilot_id.clone()).collect()
    }

    // --- Slice 3: the start menu and the Pilot form --------------------------

    #[test]
    fn the_start_menu_lists_saved_pilots_and_continue_needs_one_picked() {
        let inference = temp_inference();
        save(&inference, "P02", "Student", None);
        save(&inference, "P01", "Private", Some(100.0));
        let mut state = state_at(&inference, &FakeLauncher::default());

        assert_eq!(state.menu.screen, Screen::StartMenu);
        assert_eq!(ids(&state), vec!["P01", "P02"]);

        send(&mut state, MenuMessage::Continue);
        assert_eq!(state.menu.screen, Screen::StartMenu);
        assert!(state.menu.error.is_some(), "Continue with no pilot should say why");

        send(&mut state, MenuMessage::PilotPicked("P02".into()));
        send(&mut state, MenuMessage::Continue);
        assert_eq!(state.menu.screen, Screen::Main);
        assert_eq!(state.menu.current_pilot.as_deref(), Some("P02"));
        assert_eq!(state.menu.error, None);
    }

    #[test]
    fn a_new_pilot_is_saved_with_their_metadata_and_becomes_current() {
        let inference = temp_inference();
        let mut state = state_at(&inference, &FakeLauncher::default());

        send(&mut state, MenuMessage::NewPilot);
        assert_eq!(state.menu.screen, Screen::PilotForm);
        send(&mut state, MenuMessage::PilotFormId(" P03 ".into()));
        send(&mut state, MenuMessage::PilotFormCertification("Private".into()));
        send(&mut state, MenuMessage::PilotFormHours("120.5".into()));
        send(&mut state, MenuMessage::PilotFormRating("Instrument".into()));
        send(&mut state, MenuMessage::SavePilot);

        assert_eq!(state.menu.screen, Screen::Main);
        assert_eq!(state.menu.current_pilot.as_deref(), Some("P03"));
        assert_eq!(ids(&state), vec!["P03"]);
        assert_eq!(
            store_at(&inference).pilot("P03").unwrap().map(|p| p.metadata),
            Some(PilotMetadata {
                certification_level: "Private".into(),
                flight_hours: Some(120.5),
                pilot_rating: "Instrument".into(),
            })
        );
    }

    // A typo on the start menu must not quietly overwrite someone else.
    #[test]
    fn a_new_pilot_cannot_reuse_an_id_or_have_unreadable_hours() {
        let inference = temp_inference();
        save(&inference, "P01", "Private", Some(100.0));
        let mut state = state_at(&inference, &FakeLauncher::default());

        send(&mut state, MenuMessage::NewPilot);
        send(&mut state, MenuMessage::PilotFormId("P01".into()));
        send(&mut state, MenuMessage::PilotFormCertification("Student".into()));
        send(&mut state, MenuMessage::SavePilot);
        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("P01"), "{error:?}");
        assert_eq!(state.menu.screen, Screen::PilotForm);

        send(&mut state, MenuMessage::PilotFormId("P09".into()));
        send(&mut state, MenuMessage::PilotFormHours("lots".into()));
        send(&mut state, MenuMessage::SavePilot);
        assert!(state.menu.error.is_some());
        assert_eq!(state.menu.screen, Screen::PilotForm);

        // Neither attempt wrote anything.
        assert_eq!(
            store_at(&inference).pilot("P01").unwrap().unwrap().metadata.certification_level,
            "Private"
        );
        assert_eq!(store_at(&inference).pilot("P09").unwrap(), None);
    }

    #[test]
    fn editing_a_pilot_starts_from_their_metadata_and_keeps_their_id() {
        let inference = temp_inference();
        save(&inference, "P01", "Private", Some(100.0));
        let mut state = state_at(&inference, &FakeLauncher::default());
        send(&mut state, MenuMessage::PilotPicked("P01".into()));
        send(&mut state, MenuMessage::Continue);

        send(&mut state, MenuMessage::EditPilot);
        assert_eq!(state.menu.screen, Screen::PilotForm);
        assert_eq!(
            state.menu.pilot_form,
            PilotForm {
                editing: true,
                pilot_id: "P01".into(),
                certification_level: "Private".into(),
                flight_hours: "100".into(),
                pilot_rating: String::new(),
            }
        );

        send(&mut state, MenuMessage::PilotFormId("P99".into())); // ignored
        send(&mut state, MenuMessage::PilotFormCertification("Commercial".into()));
        send(&mut state, MenuMessage::SavePilot);

        assert_eq!(state.menu.screen, Screen::Main);
        assert_eq!(state.menu.current_pilot.as_deref(), Some("P01"));
        assert_eq!(ids(&state), vec!["P01"]);
        assert_eq!(
            store_at(&inference).pilot("P01").unwrap().unwrap().metadata.certification_level,
            "Commercial"
        );
    }

    #[test]
    fn cancelling_the_form_goes_back_without_saving() {
        let inference = temp_inference();
        let mut state = state_at(&inference, &FakeLauncher::default());

        send(&mut state, MenuMessage::NewPilot);
        send(&mut state, MenuMessage::PilotFormId("P05".into()));
        send(&mut state, MenuMessage::CancelForm);

        // No pilot chosen yet, so back to the start menu.
        assert_eq!(state.menu.screen, Screen::StartMenu);
        assert_eq!(store_at(&inference).pilots().unwrap(), vec![]);
    }

    #[test]
    fn without_inference_the_start_menu_says_why_and_saves_nothing() {
        let mut state = State {
            menu: Menu::new(
                Err("inference/ was not found beside relay.exe".to_string()),
                Box::new(FakeLauncher::default()),
            ),
            ..State::default()
        };

        assert!(state
            .menu
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("inference/ was not found"));
        assert!(state.menu.pilots.is_empty());

        send(&mut state, MenuMessage::NewPilot);
        send(&mut state, MenuMessage::PilotFormId("P01".into()));
        send(&mut state, MenuMessage::SavePilot);
        assert!(state.menu.error.is_some());
        assert_ne!(state.menu.screen, Screen::Main);
    }

    // --- Slice 4: New flight and Capture mode ---------------------------------

    use crate::launch::{capture_command, flight_csv_path, validate_flight_id, DEFAULT_LOGGER_PORT};
    use crate::pilots::FlightMode;

    /// On the main window for P01, who has metadata.
    fn at_main(inference: &Path, launcher: &FakeLauncher) -> State {
        save(inference, "P01", "Private", Some(100.0));
        let mut state = state_at(inference, launcher);
        send(&mut state, MenuMessage::PilotPicked("P01".into()));
        send(&mut state, MenuMessage::Continue);
        state
    }

    fn start(state: &mut State, flight_id: &str) {
        send(state, MenuMessage::NewFlight);
        send(state, MenuMessage::FlightIdChanged(flight_id.into()));
        send(state, MenuMessage::StartCapture);
    }

    fn launched_count(launcher: &FakeLauncher) -> usize {
        launcher.launched.lock().unwrap().len()
    }

    #[test]
    fn a_new_flight_offers_an_id_and_starting_it_records_it_and_runs_the_logger() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);

        send(&mut state, MenuMessage::NewFlight);
        assert_eq!(state.menu.screen, Screen::NewFlight);
        let offered = state.menu.flight_id_field.clone();
        assert!(offered.starts_with("P01-"), "{offered:?}");
        assert!(validate_flight_id(&offered).is_ok(), "{offered:?}");

        send(&mut state, MenuMessage::FlightIdChanged(" F1 ".into()));
        send(&mut state, MenuMessage::StartCapture);

        assert_eq!(state.menu.screen, Screen::Capturing);
        assert_eq!(state.menu.error, None);
        assert_eq!(
            launcher.launched.lock().unwrap()[0].0,
            capture_command(&inference, "P01", "F1", DEFAULT_LOGGER_PORT)
        );
        let flights = store_at(&inference).flights().unwrap();
        assert_eq!(flights.len(), 1);
        assert_eq!(flights[0].flight_id, "F1");
        assert_eq!(flights[0].pilot_id, "P01");
        assert_eq!(flights[0].mode, FlightMode::Capture);
        assert_eq!(
            flights[0].metadata.as_ref().map(|m| m.certification_level.as_str()),
            Some("Private")
        );
        let capture = state.menu.capture.as_ref().expect("no capture running");
        assert_eq!(capture.flight_id, "F1");
        assert_eq!(capture.csv, flight_csv_path(&inference, "F1"));
    }

    #[test]
    fn the_logger_listens_on_the_port_in_the_mirror_box() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        state.mirror_addr_field = "127.0.0.1:6123".into();

        start(&mut state, "F1");

        assert_eq!(
            launcher.launched.lock().unwrap()[0].0,
            capture_command(&inference, "P01", "F1", 6123)
        );
    }

    #[test]
    fn a_bad_or_reused_flight_id_starts_nothing() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);

        start(&mut state, "a/b");
        assert!(state.menu.error.is_some());
        assert_eq!(state.menu.screen, Screen::NewFlight);
        assert_eq!(launched_count(&launcher), 0);
        assert_eq!(store_at(&inference).flights().unwrap(), vec![]);

        // F1 already flown: a second F1 would merge two Flights into one id.
        store_at(&inference)
            .start_flight("F1", "P01", FlightMode::Capture, None, "2026-11-29T14:05:00-06:00")
            .unwrap();
        start(&mut state, "F1");
        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("F1"), "{error:?}");
        assert_eq!(state.menu.screen, Screen::NewFlight);
        assert_eq!(launched_count(&launcher), 0);
        assert_eq!(store_at(&inference).flights().unwrap().len(), 1);
    }

    #[test]
    fn when_uv_cannot_be_started_the_flight_is_not_recorded_and_the_error_says_uv() {
        let inference = temp_inference();
        let launcher = FakeLauncher {
            fail_with: Some(std::io::ErrorKind::NotFound),
            ..FakeLauncher::default()
        };
        let mut state = at_main(&inference, &launcher);

        start(&mut state, "F1");

        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("uv"), "{error:?}");
        assert_eq!(state.menu.screen, Screen::NewFlight);
        assert!(state.menu.capture.is_none());
        assert_eq!(store_at(&inference).flights().unwrap(), vec![]);
    }

    /// The fake process behind the n-th launch.
    fn process(launcher: &FakeLauncher, n: usize) -> Arc<Mutex<FakeProcessState>> {
        launcher.launched.lock().unwrap()[n].1.clone()
    }

    /// Sends GUI updates until `condition` holds, for up to about five seconds.
    fn poll_until(state: &mut State, mut condition: impl FnMut(&State) -> bool) -> bool {
        for _ in 0..500 {
            let _ = gui_update(state, Message::Update);
            if condition(state) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn stop_ends_the_logger_and_returns_to_the_main_window() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        start(&mut state, "F1");

        send(&mut state, MenuMessage::StopCapture);

        assert!(process(&launcher, 0).lock().unwrap().killed);
        assert_eq!(state.menu.screen, Screen::Main);
        assert!(state.menu.capture.is_none());
        assert!(
            state.event_log.iter().any(|e| e.contains("F1") && e.contains("stop")),
            "{:?}",
            state.event_log
        );
    }

    #[test]
    fn a_logger_that_exits_on_its_own_ends_the_flight_and_points_at_its_log() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        start(&mut state, "F1");

        process(&launcher, 0).lock().unwrap().exit = Some(Some(1));
        let _ = gui_update(&mut state, Message::Update);

        assert_eq!(state.menu.screen, Screen::Main);
        assert!(state.menu.capture.is_none());
        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("F1.log"), "should point at the log: {error:?}");
    }

    #[test]
    fn samples_written_so_far_are_counted() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        start(&mut state, "F1");

        let csv = flight_csv_path(&inference, "F1");
        std::fs::create_dir_all(csv.parent().unwrap()).unwrap();
        std::fs::write(&csv, "timestamp,pilot_id\na,P01\nb,P01\n").unwrap();

        assert!(poll_until(&mut state, |s| {
            s.menu.capture.as_ref().map(|c| c.samples) == Some(2)
        }));
    }

    #[test]
    fn closing_the_window_ends_a_running_logger() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        start(&mut state, "F1");

        let _ = gui_update(&mut state, Message::WindowCloseRequest(iced::window::Id::unique()));

        assert!(process(&launcher, 0).lock().unwrap().killed);
    }

    // The logger takes a few seconds to start under uv, so the first mirror
    // connect can fail. The relay keeps trying while the Flight runs.
    #[test]
    fn the_mirror_reaches_the_logger_once_it_is_listening() {
        use std::net::TcpListener;

        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);

        // Stand-ins: iMotions listening now, the logger not yet.
        let imotions = TcpListener::bind("127.0.0.1:0").unwrap();
        state.tcp_addr_field = imotions.local_addr().unwrap().to_string();
        let logger_port = {
            let probe = TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        state.mirror_addr_field = format!("127.0.0.1:{logger_port}");

        start(&mut state, "F1");
        assert_eq!(state.menu.screen, Screen::Capturing);
        assert!(poll_until(&mut state, |s| s.is_tcp_connected()), "iMotions never connected");
        assert!(!state.mirror_connected);

        // Now the logger comes up.
        let _logger = TcpListener::bind(("127.0.0.1", logger_port)).unwrap();
        assert!(
            poll_until(&mut state, |s| s.mirror_connected),
            "the mirror never reached the logger: {:?}",
            state.event_log
        );

        send(&mut state, MenuMessage::StopCapture);
        let _ = state.tcp_disconnect();
    }

    // The window shows only the newest few events. Waiting a few seconds for
    // uv to bring the logger up must not push everything else out of view.
    #[test]
    fn waiting_for_the_logger_does_not_flood_the_event_log() {
        use std::net::TcpListener;

        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        let imotions = TcpListener::bind("127.0.0.1:0").unwrap();
        state.tcp_addr_field = imotions.local_addr().unwrap().to_string();
        let logger_port = {
            let probe = TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        state.mirror_addr_field = format!("127.0.0.1:{logger_port}");

        start(&mut state, "F1");
        assert!(poll_until(&mut state, |s| s.is_tcp_connected()));
        let before = state.event_log.len();
        // About three seconds of refused retries.
        for _ in 0..300 {
            let _ = gui_update(&mut state, Message::Update);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let mirror_lines = state
            .event_log
            .iter()
            .skip(before)
            .filter(|e| e.to_lowercase().contains("mirror"))
            .count();
        assert!(
            mirror_lines <= 1,
            "{mirror_lines} mirror lines while waiting: {:?}",
            state.event_log
        );

        send(&mut state, MenuMessage::StopCapture);
        let _ = state.tcp_disconnect();
    }

    // --- Slice 5: merging every Flight -----------------------------------------

    use crate::launch::merge_command;

    #[test]
    fn merge_runs_once_at_a_time_and_says_when_it_is_done() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);

        send(&mut state, MenuMessage::MergeFlights);
        send(&mut state, MenuMessage::MergeFlights); // still running: ignored

        assert_eq!(launched_count(&launcher), 1);
        assert_eq!(launcher.launched.lock().unwrap()[0].0, merge_command(&inference));
        assert!(state.menu.merge.is_some());

        process(&launcher, 0).lock().unwrap().exit = Some(Some(0));
        let _ = gui_update(&mut state, Message::Update);

        assert!(state.menu.merge.is_none());
        assert_eq!(state.menu.error, None);
        assert!(
            state.event_log.iter().any(|e| e.contains("all_flights.csv")),
            "{:?}",
            state.event_log
        );
    }

    #[test]
    fn a_failed_merge_points_at_its_log() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);

        send(&mut state, MenuMessage::MergeFlights);
        process(&launcher, 0).lock().unwrap().exit = Some(Some(1));
        let _ = gui_update(&mut state, Message::Update);

        assert!(state.menu.merge.is_none());
        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("merge_flights.log"), "{error:?}");
    }

    // --- Review fixes ----------------------------------------------------------

    // The start menu exists so a typo cannot make a second pilot; "p01" next
    // to "P01" is exactly that typo.
    #[test]
    fn a_new_pilot_id_differing_only_in_case_is_refused() {
        let inference = temp_inference();
        save(&inference, "P01", "Private", Some(100.0));
        let mut state = state_at(&inference, &FakeLauncher::default());

        send(&mut state, MenuMessage::NewPilot);
        send(&mut state, MenuMessage::PilotFormId("p01".into()));
        send(&mut state, MenuMessage::SavePilot);

        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("P01"), "should name the existing pilot: {error:?}");
        assert_eq!(state.menu.screen, Screen::PilotForm);
        assert_eq!(store_at(&inference).pilot("p01").unwrap(), None);
    }

    // The logger appends, so reusing a Flight's file would add a second
    // Flight's Samples to it, even when flights.csv has no row for it.
    #[test]
    fn a_flight_id_whose_file_already_exists_is_refused() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        let csv = flight_csv_path(&inference, "F1");
        std::fs::create_dir_all(csv.parent().unwrap()).unwrap();
        std::fs::write(&csv, "timestamp,pilot_id\na,P01\n").unwrap();

        start(&mut state, "F1");

        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("F1"), "{error:?}");
        assert_eq!(state.menu.screen, Screen::NewFlight);
        assert_eq!(launched_count(&launcher), 0);
        assert_eq!(store_at(&inference).flights().unwrap(), vec![]);
    }

    // With no iMotions address the logger starts but nothing feeds it. Say
    // so, and hook the mirror up as soon as TCP is connected by hand.
    #[test]
    fn without_an_imotions_address_the_window_says_so_and_connects_later() {
        use std::net::TcpListener;

        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main(&inference, &launcher);
        let logger = TcpListener::bind("127.0.0.1:0").unwrap();
        state.mirror_addr_field = logger.local_addr().unwrap().to_string();

        start(&mut state, "F1");

        assert_eq!(state.menu.screen, Screen::Capturing);
        assert!(
            state.event_log.iter().any(|e| e.contains("Connect TCP")),
            "should tell the Instructor to connect TCP: {:?}",
            state.event_log
        );

        // The Instructor presses Connect TCP (here, to a stand-in iMotions).
        let imotions = TcpListener::bind("127.0.0.1:0").unwrap();
        state.tcp_addr_field = imotions.local_addr().unwrap().to_string();
        let _ = gui_update(&mut state, Message::ConnectTcp);

        assert!(
            poll_until(&mut state, |s| s.mirror_connected),
            "the mirror never reached the logger: {:?}",
            state.event_log
        );
        send(&mut state, MenuMessage::StopCapture);
        let _ = state.tcp_disconnect();
    }
}
