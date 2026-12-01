//! The start menu, the Pilot and Flight screens, Capture mode (#290) and Live
//! groups mode (#293).
//!
//! The relay window opens on a start menu where a Pilot is picked or added.
//! From the main window the Instructor edits that pilot's Pilot metadata,
//! starts a new Flight, or merges every Flight into one file. Starting a Flight
//! records it in `flights.csv` and starts a child process: the capture logger
//! in Capture mode, or the live groups sidecar in Live groups mode, whose
//! events the window reads and shows (docs/adr/0005). The existing connection
//! controls keep working alongside.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::Task;

use crate::events::{ListenerEvent, MapPilot, MapPoint, Proposal, Status, PROTOCOL_VERSION};
use crate::launch::{
    self, Launcher, ProcessLauncher, ProcessState, RunningProcess, SampleCounter, Sidecar,
};
use crate::pilots::{FlightMode, Pilot, PilotMetadata, PilotStore};
use crate::{Message, State};

/// How often the Samples are recounted and the mirror is retried.
const POLL_EVERY: Duration = Duration::from_secs(1);

/// How long a sidecar is given to write its files and exit after `q` before
/// it is killed.
const STOP_GRACE: Duration = Duration::from_secs(10);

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
    LiveGroups,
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

/// Pointing the mirror at the logger or sidecar. It takes a few seconds to
/// start under uv, so the relay retries about once a second until it is
/// listening.
pub(crate) struct MirrorRetry {
    /// The port the logger or sidecar listens on.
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

/// The sidecar's own link to the relay's mirror, as it last reported it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SidecarLink {
    /// `connected`, `failed` or `disconnected`.
    pub state: String,
    /// Why it failed, if it did.
    pub message: String,
}

/// What the Live groups panel shows: everything the sidecar has reported.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct LivePanel {
    /// The reference pilots on the group map.
    pub cohort: Vec<MapPilot>,
    /// How many groups were fitted, and on how many reference pilots.
    pub fitted: Option<(u32, u32)>,
    /// How well the groups held up when refitted with other seeds.
    pub agreement: Option<f64>,
    /// Instructions given so far, and in the whole Brief.
    pub given: u32,
    pub total: u32,
    /// The text of the Instruction in force. `None` before the first.
    pub instruction: Option<String>,
    /// The Instruction that comes next. `None` once the Brief is used up.
    pub next: Option<String>,
    /// The Targets in force, by factor.
    pub targets: BTreeMap<String, f64>,
    /// Whole seconds left in each factor's settle window.
    pub settling: BTreeMap<String, u32>,
    pub status: Option<Status>,
    /// Where the pilot last was on the group map.
    pub position: Option<MapPoint>,
    pub link: Option<SidecarLink>,
    /// The sidecar said the Brief has no Instruction left.
    pub exhausted: bool,
    /// The last thing the sidecar called an error.
    pub last_error: Option<String>,
    /// The Proposed Instruction waiting to be confirmed or dismissed. Only the
    /// latest waits.
    pub proposal: Option<Proposal>,
    /// The last Callout that named no Target, until the next proposal.
    pub not_understood: Option<String>,
}

impl LivePanel {
    /// Take in one event. The return is a line for the event log, when the
    /// event is worth one.
    fn apply(&mut self, event: ListenerEvent) -> Option<String> {
        let is_instruction = matches!(event, ListenerEvent::Instruction { .. });
        match event {
            ListenerEvent::Fitting { k, cohort_pilots } => {
                self.fitted = Some((k, cohort_pilots));
            }
            ListenerEvent::Cohort {
                agreement, pilots, ..
            } => {
                self.agreement = Some(agreement);
                self.cohort = pilots;
            }
            ListenerEvent::Started { total, next, .. } => {
                self.total = total;
                self.next = next;
            }
            ListenerEvent::Resumed {
                given,
                total,
                text,
                next,
                settling,
                targets,
            }
            | ListenerEvent::Instruction {
                given,
                total,
                text,
                next,
                settling,
                targets,
                ..
            } => {
                self.given = given;
                self.total = total;
                self.instruction = Some(text);
                self.next = next;
                self.settling = settling;
                self.targets = targets;
                if is_instruction {
                    // Given, so the proposal is done with.
                    self.proposal = None;
                }
            }
            ListenerEvent::Proposed(proposal) => {
                self.not_understood = None;
                self.proposal = Some(proposal);
            }
            ListenerEvent::NotUnderstood { callout } => {
                // The newest Callout replaces the waiting one, even when it names nothing.
                self.proposal = None;
                self.not_understood = Some(callout);
            }
            ListenerEvent::Relay {
                state,
                address,
                message,
            } => {
                let line = match state.as_str() {
                    "failed" => Some(format!("The sidecar could not read the mirror: {message}")),
                    "connected" => Some(format!("The sidecar is reading the mirror ({address})")),
                    _ => None,
                };
                self.link = Some(SidecarLink { state, message });
                return line;
            }
            ListenerEvent::Status(status) => {
                if let Some(position) = status.position.clone() {
                    self.position = Some(position);
                }
                self.status = Some(status);
            }
            ListenerEvent::Exhausted => self.exhausted = true,
            ListenerEvent::Stopped {
                scored_seconds,
                given,
            } => {
                return Some(format!(
                    "The sidecar scored {scored_seconds:.0} s over {given} Instructions"
                ));
            }
            ListenerEvent::Error { message } => {
                self.last_error = Some(message.clone());
                return Some(format!("The sidecar reported an error: {message}"));
            }
            ListenerEvent::UnexpectedVersion { version } => {
                return Some(format!(
                    "The sidecar writes protocol version {version} and this relay reads \
                     {PROTOCOL_VERSION}, so some of what it reports may be missing"
                ));
            }
        }
        None
    }

    /// Every Instruction in the Brief has been given.
    pub fn brief_used_up(&self) -> bool {
        self.exhausted || (self.total > 0 && self.given >= self.total)
    }
}

/// A Flight run in Live groups mode: the sidecar, and what it has reported.
pub(crate) struct LiveGroupsFlight {
    pub flight_id: String,
    pub csv: PathBuf,
    /// Its stderr, and any stdout line that is not an event.
    pub log: PathBuf,
    pub sidecar: Box<dyn Sidecar>,
    pub mirror: MirrorRetry,
    pub panel: LivePanel,
    /// When Stop asked the sidecar to quit. `None` while it runs.
    pub stopping_since: Option<Instant>,
}

impl LiveGroupsFlight {
    pub fn stopping(&self) -> bool {
        self.stopping_since.is_some()
    }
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
    /// How the next Flight will be run, chosen on the New flight screen.
    pub flight_mode: FlightMode,
    /// The Briefs on offer in Live groups mode, read when New flight opens.
    pub briefs: Vec<String>,
    pub picked_brief: Option<String>,
    pub capture: Option<FlightCapture>,
    pub live: Option<LiveGroupsFlight>,
    /// The Callout being typed in the Live groups panel.
    pub callout_field: String,
    /// When its first keystroke came: the moment it counts as spoken. `None`
    /// while the box is blank.
    pub callout_started: Option<chrono::DateTime<chrono::Local>>,
    pub merge: Option<RunningMerge>,
    /// How long a sidecar is given to exit after Stop before it is killed.
    pub stop_grace: Duration,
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
            flight_mode: FlightMode::Capture,
            briefs: Vec::new(),
            picked_brief: None,
            capture: None,
            live: None,
            callout_field: String::new(),
            callout_started: None,
            merge: None,
            stop_grace: STOP_GRACE,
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
    // New flight, Capture mode and Live groups mode
    FlightIdChanged(String),
    ModePicked(FlightMode),
    BriefPicked(String),
    StartFlight,
    StopFlight,
    GiveInstruction,
    // Live groups panel: Callouts (#294)
    CalloutChanged(String),
    SubmitCallout,
    ConfirmProposal,
    DismissProposal,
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
                menu.briefs = menu
                    .inference_dir
                    .as_ref()
                    .map(|dir| launch::list_briefs(dir))
                    .unwrap_or_default();
                if menu.picked_brief.as_ref().is_some_and(|b| !menu.briefs.contains(b)) {
                    menu.picked_brief = None;
                }
                menu.go_to(Screen::NewFlight);
            }
            None => menu.error = Some(NO_PILOT.to_string()),
        },
        MenuMessage::FlightIdChanged(id) => menu.flight_id_field = id,
        MenuMessage::ModePicked(mode) => menu.flight_mode = mode,
        MenuMessage::BriefPicked(brief) => menu.picked_brief = Some(brief),
        MenuMessage::StartFlight => {
            let started = match state.menu.flight_mode {
                FlightMode::Capture => start_capture(state),
                FlightMode::LiveGroups => start_live_groups(state),
            };
            if let Err(message) = started {
                state.menu.error = Some(message);
            }
        }
        MenuMessage::StopFlight => {
            if state.menu.live.is_some() {
                stop_live_groups(state);
            } else {
                stop_capture(state);
            }
        }
        MenuMessage::GiveInstruction => give_instruction(state),
        MenuMessage::CalloutChanged(text) => callout_changed(state, text),
        MenuMessage::SubmitCallout => submit_callout(state),
        MenuMessage::ConfirmProposal => confirm_proposal(state),
        MenuMessage::DismissProposal => dismiss_proposal(state),
        MenuMessage::MergeFlights => {
            if menu.merge.is_none() {
                menu.error = start_merge(menu).err();
            }
        }
    }
    Task::none()
}

/// What both modes check before starting a Flight.
struct FlightPlan {
    flight_id: String,
    pilot_id: String,
    inference_dir: PathBuf,
    store: PilotStore,
    /// Where this mode writes the Flight's Samples.
    csv: PathBuf,
    /// The port the child listens on for the mirror.
    port: u16,
}

/// Check the Flight named in the form can start: a valid id, not already in
/// `flights.csv`, no file in the way, and a mirror address on this PC.
/// `csv_path` is where the mode writes its Samples.
fn plan_flight(
    state: &State,
    csv_path: fn(&std::path::Path, &str) -> PathBuf,
) -> Result<FlightPlan, String> {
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
    // The child appends, so an old file would collect a second Flight's
    // Samples even when flights.csv has no row for it.
    let csv = csv_path(&inference_dir, &flight_id);
    if csv.exists() {
        return Err(format!(
            "A file for Flight {flight_id} already exists: {}",
            csv.display()
        ));
    }
    let port = launch::logger_port(&state.mirror_addr_field).map_err(|e| e.to_string())?;
    Ok(FlightPlan {
        flight_id,
        pilot_id,
        inference_dir,
        store,
        csv,
        port,
    })
}

/// Start the capture logger for the Flight named in the form, record the
/// Flight, and connect the streams. On `Err` the Instructor stays on the New
/// flight screen and nothing is recorded.
fn start_capture(state: &mut State) -> Result<(), String> {
    let FlightPlan {
        flight_id,
        pilot_id,
        inference_dir,
        store,
        csv,
        port,
    } = plan_flight(state, launch::flight_csv_path)?;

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
    connect_streams(state, port, "logger");
    Ok(())
}

/// Start the live groups sidecar for the Flight named in the form on the
/// picked Brief, record the Flight, and connect the streams. On `Err` the
/// Instructor stays on the New flight screen and nothing is recorded.
fn start_live_groups(state: &mut State) -> Result<(), String> {
    let FlightPlan {
        flight_id,
        pilot_id,
        inference_dir,
        store,
        csv,
        port,
    } = plan_flight(state, launch::live_flight_csv_path)?;
    let brief = match state.menu.picked_brief.clone() {
        Some(brief) if state.menu.briefs.contains(&brief) => brief,
        Some(brief) => return Err(format!("The Brief {brief:?} is not in inference/briefs/.")),
        None => return Err("Pick a Brief to play.".to_string()),
    };

    let spec = launch::live_groups_command(&inference_dir, &pilot_id, &flight_id, &brief, port);
    let mut sidecar = state
        .menu
        .launcher
        .launch_sidecar(&spec)
        .map_err(launch_error)?;

    // Only a sidecar that is really running gets a row in flights.csv.
    if let Err(e) = store.start_flight(
        &flight_id,
        &pilot_id,
        FlightMode::LiveGroups,
        Some(&brief),
        &chrono::Local::now().to_rfc3339(),
    ) {
        sidecar.kill();
        return Err(format!("Could not record the Flight: {e:#}"));
    }

    state.menu.callout_field.clear();
    state.menu.callout_started = None;
    state.menu.live = Some(LiveGroupsFlight {
        flight_id: flight_id.clone(),
        csv: csv.clone(),
        log: spec.log,
        sidecar,
        mirror: MirrorRetry::new(port),
        panel: LivePanel::default(),
        stopping_since: None,
    });
    state.menu.go_to(Screen::LiveGroups);
    state.log_event(format!(
        "Live groups started for Flight {flight_id} on Brief {brief}, writing {}",
        csv.display()
    ));
    connect_streams(state, port, "sidecar");
    Ok(())
}

/// Connect the streams the way the buttons do. Problems here are logged and do
/// not undo the Flight. `what` names the child the mirror is waiting for.
fn connect_streams(state: &mut State, port: u16, what: &str) {
    if state.tcp_thread_handle.is_none() && !state.tcp_addr_field.trim().is_empty() {
        let address = state.tcp_addr_field.clone();
        crate::update::connect_tcp_with_validation_and_save(state, address);
    }
    if state.tcp_thread_handle.is_none() {
        // Polling hooks the mirror up as soon as TCP is connected.
        state.log_event(format!(
            "Enter the iMotions address (or the mock server's) and press Connect TCP; \
             the mirror will reach the {what} once TCP is connected."
        ));
        return;
    }
    state.log_event(format!("Waiting for the {what} on port {port}…"));
    try_mirror(state);
}

/// The mirror retry of whichever Flight is running.
fn mirror_of(menu: &mut Menu) -> Option<&mut MirrorRetry> {
    match (menu.capture.as_mut(), menu.live.as_mut()) {
        (Some(capture), _) => Some(&mut capture.mirror),
        (None, Some(live)) => Some(&mut live.mirror),
        (None, None) => None,
    }
}

/// Point the mirror at the running Flight's logger or sidecar. A failure is
/// logged once per Flight, so retrying does not fill the event log.
fn try_mirror(state: &mut State) {
    let Some(mirror) = mirror_of(&mut state.menu) else {
        return;
    };
    mirror.note_attempt(Instant::now());
    let address = mirror.address();
    if let Err(e) = state.mirror_connect(address) {
        if mirror_of(&mut state.menu).is_some_and(|m| m.note_failure()) {
            state.log_event(format!("Mirror connect failed: {e}"));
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

/// Is a Flight running whose mirror has not reached its logger or sidecar yet?
/// Refused connection attempts are expected then, so the GUI does not log each
/// one.
pub(crate) fn waiting_for_logger(state: &mut State) -> bool {
    mirror_of(&mut state.menu).is_some_and(|m| m.waiting())
}

/// The mirror reached the logger or sidecar: from now on its disconnects are
/// news.
pub(crate) fn note_mirror_connected(state: &mut State) {
    if let Some(mirror) = mirror_of(&mut state.menu) {
        mirror.note_connected();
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

/// Press Enter in the sidecar's console: the Instructor has just spoken the
/// next Instruction.
fn give_instruction(state: &mut State) {
    let Some(live) = state.menu.live.as_mut() else {
        return;
    };
    if live.stopping() {
        return;
    }
    if let Err(e) = live.sidecar.send("") {
        state.menu.error = Some(format!("Could not send the Instruction to the sidecar: {e}"));
    }
}

/// The sidecar of a Live groups Flight that is running, not stopping.
fn live_sidecar(state: &mut State) -> Option<&mut LiveGroupsFlight> {
    state.menu.live.as_mut().filter(|live| !live.stopping())
}

/// Send the sidecar one stdin line, showing the problem if it cannot be sent.
fn send_to_sidecar(state: &mut State, line: &str) {
    let Some(live) = live_sidecar(state) else {
        return;
    };
    if let Err(e) = live.sidecar.send(line) {
        state.menu.error = Some(format!("Could not send `{line}` to the sidecar: {e}"));
    }
}

/// The Callout box was edited. Its first keystroke is when the Callout counts
/// as spoken: the sidecar is told to `hold` the Samples then. Clearing the box
/// again without submitting abandons the Callout.
fn callout_changed(state: &mut State, text: String) {
    if live_sidecar(state).is_none() {
        return;
    }
    let was_blank = state.menu.callout_field.trim().is_empty();
    let is_blank = text.trim().is_empty();
    state.menu.callout_field = text;
    if was_blank && !is_blank {
        state.menu.callout_started = Some(chrono::Local::now());
        send_to_sidecar(state, "hold");
    } else if !was_blank && is_blank {
        state.menu.callout_started = None;
        if let Some(live) = live_sidecar(state) {
            live.panel.proposal = None;
        }
        send_to_sidecar(state, "dismiss");
    }
}

/// Send the typed Callout with the time of its first keystroke. The sidecar
/// ends the hold itself once it has answered, so no `dismiss` goes with it.
fn submit_callout(state: &mut State) {
    if live_sidecar(state).is_none() {
        return;
    }
    let text = state.menu.callout_field.trim().to_string();
    if text.is_empty() {
        return;
    }
    let started = state
        .menu
        .callout_started
        .take()
        .unwrap_or_else(chrono::Local::now);
    state.menu.callout_field.clear();
    let time = started.to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
    send_to_sidecar(state, &format!("callout {time} {text}"));
}

/// Give the Proposed Instruction, if there is one the Brief allows.
fn confirm_proposal(state: &mut State) {
    let confirmable = live_sidecar(state)
        .and_then(|live| live.panel.proposal.as_ref())
        .is_some_and(|proposal| proposal.can_confirm);
    if confirmable {
        send_to_sidecar(state, "confirm");
    }
}

/// Drop the Proposed Instruction: nothing changes and the Brief stays put.
fn dismiss_proposal(state: &mut State) {
    let Some(live) = live_sidecar(state) else {
        return;
    };
    live.panel.proposal = None;
    send_to_sidecar(state, "dismiss");
}

/// Ask the sidecar to stop. It writes its files and exits by itself, and
/// `poll` ends the Flight once it has (or kills it if it takes too long).
fn stop_live_groups(state: &mut State) {
    let Some(live) = state.menu.live.as_mut() else {
        return;
    };
    if live.stopping() {
        return;
    }
    live.stopping_since = Some(Instant::now());
    // A sidecar that is already gone cannot be told; `poll` sees it has exited.
    let _ = live.sidecar.send("q");
    let message = format!("Stopping Live groups for Flight {}", live.flight_id);
    state.log_event(message);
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
    poll_live_groups(state);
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
    retry_mirror(state, now);
}

/// The logger or sidecar takes a few seconds to start under uv: retry the
/// mirror until it is listening.
fn retry_mirror(state: &mut State, now: Instant) {
    let due = mirror_of(&mut state.menu).is_some_and(|m| m.due(now));
    if due && state.tcp_thread_handle.is_some() && !state.mirror_connected {
        try_mirror(state);
    }
}

/// Read what the sidecar has reported, and notice that it has exited.
fn poll_live_groups(state: &mut State) {
    let Some(live) = state.menu.live.as_mut() else {
        return;
    };
    let mut notes = Vec::new();
    notes.extend(
        live.sidecar
            .take_events()
            .into_iter()
            .filter_map(|event| live.panel.apply(event)),
    );
    let exited = live.sidecar.state();
    if matches!(exited, ProcessState::Exited(_)) {
        // Whatever it wrote last arrives with the exit.
        notes.extend(
            live.sidecar
                .take_events()
                .into_iter()
                .filter_map(|event| live.panel.apply(event)),
        );
    }
    for note in notes {
        state.log_event(note);
    }

    let Some(live) = state.menu.live.as_ref() else {
        return;
    };
    match (exited, live.stopping_since) {
        (ProcessState::Exited(_), Some(_)) => {
            let message = format!("Live groups stopped for Flight {}", live.flight_id);
            end_live_groups(state, message, None);
        }
        (ProcessState::Exited(code), None) => sidecar_exited(state, code),
        (ProcessState::Running, Some(since)) if since.elapsed() >= state.menu.stop_grace => {
            let message = format!(
                "Live groups for Flight {} did not stop when asked, so it was ended",
                live.flight_id
            );
            if let Some(live) = state.menu.live.as_mut() {
                live.sidecar.kill();
            }
            end_live_groups(state, message, None);
        }
        (ProcessState::Running, _) => retry_mirror(state, Instant::now()),
    }
}

/// The sidecar ended without being asked to: end the Flight, say why if it
/// said, and point at its log.
fn sidecar_exited(state: &mut State, code: Option<i32>) {
    let Some(live) = state.menu.live.as_ref() else {
        return;
    };
    let reason = live
        .panel
        .last_error
        .as_ref()
        .map_or(String::new(), |why| format!(": {why}"));
    let message = format!(
        "The Live groups sidecar for Flight {} stopped on its own (exit code {}){reason}. See {}",
        live.flight_id,
        describe_exit(code),
        live.log.display()
    );
    end_live_groups(state, message.clone(), Some(message));
}

/// The Live groups Flight is over: let go of the mirror and go back to the
/// main window. `logged` goes to the event log, `error` to the window.
fn end_live_groups(state: &mut State, logged: String, error: Option<String>) {
    state.menu.live = None;
    state.menu.callout_field.clear();
    state.menu.callout_started = None;
    release_mirror(state);
    state.log_event(logged);
    state.menu.go_to(Screen::Main);
    state.menu.error = error;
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
    if let Some(live) = state.menu.live.as_mut() {
        live.sidecar.kill();
    }
    if let Some(merge) = state.menu.merge.as_mut() {
        merge.process.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ListenerEvent;
    use crate::launch::{CommandSpec, Sidecar};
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

    /// A sidecar the test controls: it hands over the events the test queues,
    /// and keeps every line the relay sends it.
    #[derive(Debug, Default)]
    struct FakeSidecarState {
        process: FakeProcessState,
        queued: Vec<ListenerEvent>,
        sent: Vec<String>,
    }

    struct FakeSidecar(Arc<Mutex<FakeSidecarState>>);

    impl RunningProcess for FakeSidecar {
        fn state(&mut self) -> ProcessState {
            match self.0.lock().unwrap().process.exit {
                None => ProcessState::Running,
                Some(code) => ProcessState::Exited(code),
            }
        }
        fn kill(&mut self) {
            let mut sidecar = self.0.lock().unwrap();
            sidecar.process.killed = true;
            sidecar.process.exit.get_or_insert(None);
        }
    }

    impl Sidecar for FakeSidecar {
        fn send(&mut self, line: &str) -> std::io::Result<()> {
            self.0.lock().unwrap().sent.push(line.to_string());
            Ok(())
        }
        fn take_events(&mut self) -> Vec<ListenerEvent> {
            std::mem::take(&mut self.0.lock().unwrap().queued)
        }
    }

    type LaunchedSidecars = Arc<Mutex<Vec<(CommandSpec, Arc<Mutex<FakeSidecarState>>)>>>;

    /// Records what was launched and hands back processes the test controls.
    #[derive(Clone, Default)]
    struct FakeLauncher {
        launched: Launched,
        sidecars: LaunchedSidecars,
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

        fn launch_sidecar(&mut self, spec: &CommandSpec) -> std::io::Result<Box<dyn Sidecar>> {
            if let Some(kind) = self.fail_with {
                return Err(std::io::Error::from(kind));
            }
            let sidecar = Arc::new(Mutex::new(FakeSidecarState::default()));
            self.sidecars.lock().unwrap().push((spec.clone(), sidecar.clone()));
            Ok(Box::new(FakeSidecar(sidecar)))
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
        send(state, MenuMessage::StartFlight);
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
        send(&mut state, MenuMessage::StartFlight);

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

        send(&mut state, MenuMessage::StopFlight);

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

        send(&mut state, MenuMessage::StopFlight);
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

        send(&mut state, MenuMessage::StopFlight);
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
        send(&mut state, MenuMessage::StopFlight);
        let _ = state.tcp_disconnect();
    }

    // --- Live groups mode (#293) ---------------------------------------------

    use crate::events::{MapPilot, MapPoint, Status};
    use crate::launch::{live_flight_csv_path, live_groups_command};
    use std::collections::BTreeMap;

    /// On the main window for P01, with two Briefs to pick from.
    fn at_main_with_briefs(inference: &Path, launcher: &FakeLauncher) -> State {
        let briefs = inference.join("briefs");
        std::fs::create_dir_all(&briefs).unwrap();
        std::fs::write(briefs.join("level_holds.csv"), "instruction\n").unwrap();
        std::fs::write(briefs.join("turns.csv"), "instruction\n").unwrap();
        at_main(inference, launcher)
    }

    fn start_live(state: &mut State, flight_id: &str, brief: &str) {
        send(state, MenuMessage::NewFlight);
        send(state, MenuMessage::FlightIdChanged(flight_id.into()));
        send(state, MenuMessage::ModePicked(FlightMode::LiveGroups));
        send(state, MenuMessage::BriefPicked(brief.into()));
        send(state, MenuMessage::StartFlight);
    }

    fn sidecar(launcher: &FakeLauncher, n: usize) -> Arc<Mutex<FakeSidecarState>> {
        launcher.sidecars.lock().unwrap()[n].1.clone()
    }

    fn sidecar_count(launcher: &FakeLauncher) -> usize {
        launcher.sidecars.lock().unwrap().len()
    }

    /// Queue `events` from the sidecar and let the window read them.
    fn report(state: &mut State, launcher: &FakeLauncher, events: Vec<ListenerEvent>) {
        sidecar(launcher, 0).lock().unwrap().queued.extend(events);
        let _ = gui_update(state, Message::Update);
    }

    #[test]
    fn a_new_flight_offers_the_briefs_in_the_briefs_folder() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);

        send(&mut state, MenuMessage::NewFlight);

        assert_eq!(state.menu.briefs, vec!["level_holds", "turns"]);
        assert_eq!(state.menu.flight_mode, FlightMode::Capture);
    }

    #[test]
    fn live_groups_mode_needs_a_brief_and_starts_nothing_without_one() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);

        send(&mut state, MenuMessage::NewFlight);
        send(&mut state, MenuMessage::FlightIdChanged("F1".into()));
        send(&mut state, MenuMessage::ModePicked(FlightMode::LiveGroups));
        send(&mut state, MenuMessage::StartFlight);

        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("Brief"), "{error:?}");
        assert_eq!(state.menu.screen, Screen::NewFlight);
        assert_eq!(sidecar_count(&launcher), 0);
        assert_eq!(launched_count(&launcher), 0);
        assert_eq!(store_at(&inference).flights().unwrap(), vec![]);
    }

    #[test]
    fn starting_live_groups_records_the_flight_and_runs_the_sidecar_on_the_mirror_port() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        state.mirror_addr_field = "127.0.0.1:6123".into();

        start_live(&mut state, "F1", "turns");

        assert_eq!(state.menu.error, None);
        assert_eq!(state.menu.screen, Screen::LiveGroups);
        assert_eq!(launched_count(&launcher), 0, "no capture logger as well");
        assert_eq!(
            launcher.sidecars.lock().unwrap()[0].0,
            live_groups_command(&inference, "P01", "F1", "turns", 6123)
        );
        let flights = store_at(&inference).flights().unwrap();
        assert_eq!(flights.len(), 1);
        assert_eq!(flights[0].mode, FlightMode::LiveGroups);
        assert_eq!(flights[0].brief.as_deref(), Some("turns"));
        let live = state.menu.live.as_ref().expect("no Live groups flight running");
        assert_eq!(live.flight_id, "F1");
        assert_eq!(live.csv, live_flight_csv_path(&inference, "F1"));
        assert_eq!(live.mirror.port, 6123);
    }

    #[test]
    fn a_live_groups_flight_whose_file_exists_starts_nothing() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        let csv = live_flight_csv_path(&inference, "F1");
        std::fs::create_dir_all(csv.parent().unwrap()).unwrap();
        std::fs::write(&csv, "timestamp\n").unwrap();

        start_live(&mut state, "F1", "turns");

        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("F1"), "{error:?}");
        assert_eq!(sidecar_count(&launcher), 0);
        assert_eq!(store_at(&inference).flights().unwrap(), vec![]);
    }

    #[test]
    fn give_instruction_presses_enter_in_the_sidecar() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        start_live(&mut state, "F1", "turns");

        send(&mut state, MenuMessage::GiveInstruction);
        send(&mut state, MenuMessage::GiveInstruction);

        assert_eq!(sidecar(&launcher, 0).lock().unwrap().sent, vec!["", ""]);
    }

    #[test]
    fn the_panel_shows_what_the_sidecar_reports() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        start_live(&mut state, "F1", "turns");
        let map = vec![
            MapPilot {
                pilot_id: "P01".into(),
                group: 0,
                x: -1.0,
                y: 0.5,
            },
            MapPilot {
                pilot_id: "P02".into(),
                group: 1,
                x: 2.0,
                y: -0.5,
            },
        ];
        let targets: BTreeMap<String, f64> = [("heading".to_string(), 360.0)].into();

        report(
            &mut state,
            &launcher,
            vec![
                ListenerEvent::Cohort {
                    agreement: 0.8,
                    description: String::new(),
                    pilots: map.clone(),
                },
                ListenerEvent::Started {
                    port: 6123,
                    pilot_id: "P01".into(),
                    flight_id: "F1".into(),
                    csv: String::new(),
                    instructions_csv: String::new(),
                    total: 4,
                    next: Some("hold 270".into()),
                },
            ],
        );
        {
            let panel = &state.menu.live.as_ref().unwrap().panel;
            assert_eq!(panel.cohort, map);
            assert_eq!((panel.given, panel.total), (0, 4));
            assert_eq!(panel.instruction, None);
            assert_eq!(panel.next.as_deref(), Some("hold 270"));
        }

        report(
            &mut state,
            &launcher,
            vec![
                ListenerEvent::Instruction {
                    given: 1,
                    total: 4,
                    text: "turn 360".into(),
                    next: Some("descend 3000".into()),
                    settling: BTreeMap::new(),
                    targets: targets.clone(),
                    callout: None,
                    off_brief: false,
                },
                ListenerEvent::Status(Status {
                    state: "scoring".into(),
                    given: 1,
                    total: 4,
                    scored_seconds: 92.0,
                    min_scored: 60.0,
                    provisional: false,
                    group: Some(1),
                    position: Some(MapPoint { x: 0.25, y: -0.75 }),
                    ..Status::default()
                }),
            ],
        );
        let panel = &state.menu.live.as_ref().unwrap().panel;
        assert_eq!((panel.given, panel.total), (1, 4));
        assert_eq!(panel.instruction.as_deref(), Some("turn 360"));
        assert_eq!(panel.next.as_deref(), Some("descend 3000"));
        assert_eq!(panel.targets, targets);
        let status = panel.status.as_ref().expect("no status shown");
        assert_eq!(status.group, Some(1));
        assert_eq!(status.scored_seconds, 92.0);
        assert_eq!(panel.position, Some(MapPoint { x: 0.25, y: -0.75 }));
    }

    #[test]
    fn a_resumed_flight_shows_the_instruction_in_force() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        start_live(&mut state, "F1", "turns");
        let targets: BTreeMap<String, f64> = [("altitude".to_string(), 4000.0)].into();

        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Resumed {
                given: 2,
                total: 4,
                text: "climb 4000".into(),
                next: Some("turn 360".into()),
                settling: BTreeMap::new(),
                targets: targets.clone(),
            }],
        );

        let panel = &state.menu.live.as_ref().unwrap().panel;
        assert_eq!((panel.given, panel.total), (2, 4));
        assert_eq!(panel.instruction.as_deref(), Some("climb 4000"));
        assert_eq!(panel.targets, targets);
    }

    #[test]
    fn stop_asks_the_sidecar_to_quit_and_ends_the_flight_once_it_has() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        start_live(&mut state, "F1", "turns");

        send(&mut state, MenuMessage::StopFlight);
        assert_eq!(sidecar(&launcher, 0).lock().unwrap().sent, vec!["q"]);

        // It writes out its files and exits by itself: nothing is killed.
        sidecar(&launcher, 0).lock().unwrap().process.exit = Some(Some(0));
        let _ = gui_update(&mut state, Message::Update);

        assert!(!sidecar(&launcher, 0).lock().unwrap().process.killed);
        assert!(state.menu.live.is_none());
        assert_eq!(state.menu.screen, Screen::Main);
        assert_eq!(state.menu.error, None);
        assert!(
            state.event_log.iter().any(|e| e.contains("F1") && e.contains("stop")),
            "{:?}",
            state.event_log
        );
    }

    #[test]
    fn a_sidecar_that_does_not_quit_in_time_is_killed() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        state.menu.stop_grace = std::time::Duration::ZERO;
        start_live(&mut state, "F1", "turns");

        send(&mut state, MenuMessage::StopFlight);
        let _ = gui_update(&mut state, Message::Update);

        assert!(sidecar(&launcher, 0).lock().unwrap().process.killed);
        assert!(state.menu.live.is_none());
        assert_eq!(state.menu.screen, Screen::Main);
    }

    #[test]
    fn a_sidecar_that_exits_on_its_own_says_why_and_points_at_its_log() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        start_live(&mut state, "F1", "turns");

        {
            let sidecar = sidecar(&launcher, 0);
            let mut sidecar = sidecar.lock().unwrap();
            sidecar.queued.push(ListenerEvent::Error {
                message: "Port 6123 on 127.0.0.1 is in use".into(),
            });
            sidecar.process.exit = Some(Some(1));
        }
        let _ = gui_update(&mut state, Message::Update);

        assert!(state.menu.live.is_none());
        assert_eq!(state.menu.screen, Screen::Main);
        let error = state.menu.error.clone().unwrap_or_default();
        assert!(error.contains("is in use"), "the sidecar's own reason: {error:?}");
        assert!(error.contains("F1.log"), "should point at the log: {error:?}");
    }

    #[test]
    fn closing_the_window_ends_a_running_sidecar() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);
        start_live(&mut state, "F1", "turns");

        let _ = gui_update(&mut state, Message::WindowCloseRequest(iced::window::Id::unique()));

        assert!(sidecar(&launcher, 0).lock().unwrap().process.killed);
    }

    #[test]
    fn capture_mode_still_runs_the_logger_and_no_sidecar() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = at_main_with_briefs(&inference, &launcher);

        start(&mut state, "F1");

        assert_eq!(state.menu.screen, Screen::Capturing);
        assert_eq!(launched_count(&launcher), 1);
        assert_eq!(sidecar_count(&launcher), 0);
        assert!(state.menu.live.is_none());
    }

    // --- Callouts (#294) -------------------------------------------------------
    //
    // The Instructor types a Callout into the panel. Its first keystroke is when
    // it started being spoken: the relay sends `hold` then, so the sidecar keeps
    // Samples unscored until the Callout is confirmed or dismissed, and sends the
    // Callout with that time. Terms: GLOSSARY.md.

    use crate::events::Proposal;

    fn sent(launcher: &FakeLauncher) -> Vec<String> {
        sidecar(launcher, 0).lock().unwrap().sent.clone()
    }

    fn live_flight(inference: &Path, launcher: &FakeLauncher) -> State {
        let mut state = at_main_with_briefs(inference, launcher);
        start_live(&mut state, "F1", "turns");
        state
    }

    fn climb_proposal(can_confirm: bool) -> Proposal {
        Proposal {
            callout: "climb and maintain four thousand".into(),
            at: "2026-12-01T10:02:00.000-06:00".into(),
            targets: [("altitude".to_string(), 4000.0)].into(),
            matches: true,
            text: "Climb and maintain 4000".into(),
            can_confirm,
            next: Some("Turn right heading 360".into()),
        }
    }

    #[test]
    fn the_first_keystroke_of_a_callout_holds_the_samples() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);

        send(&mut state, MenuMessage::CalloutChanged("c".into()));
        send(&mut state, MenuMessage::CalloutChanged("cl".into()));
        send(&mut state, MenuMessage::CalloutChanged("climb".into()));

        assert_eq!(sent(&launcher), vec!["hold"]);
        assert_eq!(state.menu.callout_field, "climb");
    }

    #[test]
    fn a_submitted_callout_is_sent_with_the_time_typing_began() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);

        let before = chrono::Local::now();
        send(&mut state, MenuMessage::CalloutChanged("c".into()));
        let first_keystroke_done = chrono::Local::now();
        std::thread::sleep(std::time::Duration::from_millis(200));
        send(
            &mut state,
            MenuMessage::CalloutChanged("climb and maintain four thousand".into()),
        );
        send(&mut state, MenuMessage::SubmitCallout);

        let lines = sent(&launcher);
        assert_eq!(lines.len(), 2, "{lines:?}");
        let (time, callout) = lines[1]
            .strip_prefix("callout ")
            .and_then(|rest| rest.split_once(' '))
            .unwrap_or_else(|| panic!("not a callout line: {:?}", lines[1]));
        assert_eq!(callout, "climb and maintain four thousand");
        let time = chrono::DateTime::parse_from_rfc3339(time).expect("an RFC 3339 time");
        // Stamped at the first keystroke, not 200 ms later at submit.
        assert!(time >= before - chrono::Duration::milliseconds(1), "{time} < {before}");
        assert!(time <= first_keystroke_done, "{time} > {first_keystroke_done}");
        assert_eq!(state.menu.callout_field, "", "the box is ready for the next one");
    }

    #[test]
    fn the_next_callout_is_timed_from_its_own_first_keystroke() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);
        send(&mut state, MenuMessage::CalloutChanged("roger".into()));
        send(&mut state, MenuMessage::SubmitCallout);
        std::thread::sleep(std::time::Duration::from_millis(200));

        let before = chrono::Local::now();
        send(&mut state, MenuMessage::CalloutChanged("t".into()));
        send(&mut state, MenuMessage::SubmitCallout);

        let lines = sent(&launcher);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[2], "hold");
        let time = lines[3].split(' ').nth(1).unwrap();
        let time = chrono::DateTime::parse_from_rfc3339(time).unwrap();
        assert!(time >= before - chrono::Duration::milliseconds(1));
    }

    #[test]
    fn clearing_the_box_without_submitting_dismisses_the_callout() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);

        send(&mut state, MenuMessage::CalloutChanged("c".into()));
        send(&mut state, MenuMessage::CalloutChanged(String::new()));

        assert_eq!(sent(&launcher), vec!["hold", "dismiss"]);
    }

    #[test]
    fn submitting_an_empty_box_sends_nothing() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);

        send(&mut state, MenuMessage::SubmitCallout);
        send(&mut state, MenuMessage::CalloutChanged("   ".into()));
        send(&mut state, MenuMessage::SubmitCallout);

        let lines = sent(&launcher);
        assert!(lines.iter().all(|l| !l.starts_with("callout")), "{lines:?}");
    }

    #[test]
    fn a_proposal_is_shown_and_confirm_sends_confirm() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);

        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Proposed(climb_proposal(true))],
        );
        assert_eq!(
            state.menu.live.as_ref().unwrap().panel.proposal,
            Some(climb_proposal(true))
        );

        send(&mut state, MenuMessage::ConfirmProposal);
        assert_eq!(sent(&launcher), vec!["confirm"]);

        // The sidecar answers with the Instruction it gave; the proposal is done.
        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Instruction {
                given: 2,
                total: 4,
                text: "Climb and maintain 4000".into(),
                next: Some("Turn right heading 360".into()),
                settling: BTreeMap::new(),
                targets: [("altitude".to_string(), 4000.0)].into(),
                callout: Some("climb and maintain four thousand".into()),
                off_brief: false,
            }],
        );
        let panel = &state.menu.live.as_ref().unwrap().panel;
        assert_eq!(panel.proposal, None);
        assert_eq!(panel.instruction.as_deref(), Some("Climb and maintain 4000"));
    }

    #[test]
    fn dismiss_sends_dismiss_and_clears_the_proposal() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);
        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Proposed(climb_proposal(true))],
        );

        send(&mut state, MenuMessage::DismissProposal);

        assert_eq!(sent(&launcher), vec!["dismiss"]);
        assert_eq!(state.menu.live.as_ref().unwrap().panel.proposal, None);
    }

    #[test]
    fn a_proposal_that_cannot_be_confirmed_is_not_confirmed() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);
        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Proposed(climb_proposal(false))],
        );

        send(&mut state, MenuMessage::ConfirmProposal);

        assert_eq!(sent(&launcher), Vec::<String>::new());
    }

    #[test]
    fn a_callout_not_understood_is_shown_until_the_next_proposal() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);

        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::NotUnderstood {
                callout: "roger".into(),
            }],
        );
        assert_eq!(
            state.menu.live.as_ref().unwrap().panel.not_understood.as_deref(),
            Some("roger")
        );

        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Proposed(climb_proposal(true))],
        );
        assert_eq!(state.menu.live.as_ref().unwrap().panel.not_understood, None);
    }

    #[test]
    fn clearing_the_box_also_clears_the_proposal_it_dismissed() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);
        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Proposed(climb_proposal(true))],
        );

        send(&mut state, MenuMessage::CalloutChanged("t".into()));
        send(&mut state, MenuMessage::CalloutChanged(String::new()));

        // The sidecar drops it on `dismiss`, so the window must not offer to confirm it.
        assert_eq!(sent(&launcher), vec!["hold", "dismiss"]);
        assert_eq!(state.menu.live.as_ref().unwrap().panel.proposal, None);
    }

    #[test]
    fn a_callout_not_understood_drops_the_proposal_the_sidecar_dropped() {
        let inference = temp_inference();
        let launcher = FakeLauncher::default();
        let mut state = live_flight(&inference, &launcher);
        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::Proposed(climb_proposal(true))],
        );

        // The newest Callout replaces the waiting one even when it names nothing.
        report(
            &mut state,
            &launcher,
            vec![ListenerEvent::NotUnderstood {
                callout: "roger".into(),
            }],
        );

        assert_eq!(state.menu.live.as_ref().unwrap().panel.proposal, None);
    }
}
