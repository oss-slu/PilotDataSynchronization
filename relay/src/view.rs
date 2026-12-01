//! UI view definitions using iced.
//!
//! Each UI element is produced by a small focused function to improve readability,
//! testability and maintainability. The `view` function composes those elements.

use iced::mouse;
use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke};
use iced::widget::{
    button, column, container, pick_list, radio, row, scrollable, text, text_input, toggler,
};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};
use iced_aw::{helpers::card, style};

use crate::events::{MapPilot, MapPoint, Proposal};
use crate::menu::{FlightCapture, LiveGroupsFlight, Menu, MenuMessage, Screen};
use crate::pilots::FlightMode;
use crate::state::{IMOTIONS_ADDR_HINT, MIRROR_ADDR_HINT};
use crate::{Message, State};

type UIElement<'a> = Element<'a, Message>;

/// How many of the most recent `event_log` entries the GUI renders.
const EVENT_LOG_VISIBLE: usize = 5;

/// One colour per group, fixed so a group keeps its colour all Flight.
const GROUP_PALETTE: [Color; 8] = [
    Color::from_rgb(0.12, 0.47, 0.71),
    Color::from_rgb(1.0, 0.50, 0.05),
    Color::from_rgb(0.17, 0.63, 0.17),
    Color::from_rgb(0.58, 0.40, 0.74),
    Color::from_rgb(0.09, 0.75, 0.81),
    Color::from_rgb(0.55, 0.34, 0.29),
    Color::from_rgb(0.89, 0.47, 0.76),
    Color::from_rgb(0.74, 0.74, 0.13),
];

const MAP_WIDTH: f32 = 320.0;
const MAP_HEIGHT: f32 = 240.0;
/// Space kept clear around the outermost points.
const MAP_PADDING: f32 = 20.0;

/// Compose the UI by collecting small, single-responsibility elements.
pub(crate) fn view(state: &State) -> UIElement {
    // Start menu, Pilot form, main window and Capture mode, above the rest.
    let mut elements: Vec<UIElement> = vec![menu_panel(state)];

    // Optional error banner
    if let Some(err) = spawn_error_message(state) {
        elements.push(err);
    }

    // Informational text
    elements.push(elapsed_time_element(state));
    elements.push(baton_data_element(state));
    elements.push(baton_connect_status_element(state));

    // Action buttons
    elements.push(send_packet_row(state));

    // TCP controls and status
    elements.push(tcp_connect_status_element(state));
    elements.push(check_tcp_status_button());

    // IPC controls
    elements.push(ipc_connect_button());
    elements.push(ipc_disconnect_button());

    // TCP connect/disconnect row
    elements.push(tcp_connect_button(state));
    elements.push(tcp_disconnect_button());

    // Second destination, read by the Python side
    elements.push(mirror_row(state));

    // Metrics (if enabled)
    elements.push(metrics_block(state));

    // Recent event log
    elements.push(event_log_element(state));

    // XML download / card
    elements.push(xml_download_popup(state));

    scrollable(column(elements)).into()
}

fn spawn_error_message(state: &State) -> Option<UIElement> {
    state
        .error_message
        .as_ref()
        .map(|err| {
            container(text(format!("[WARN] {}", err)))
                .padding(10)
                .width(Length::Fill)
                .style(container::rounded_box)
                .center_x(Length::Fill)
                .into()
        })
}

fn elapsed_time_element(state: &State) -> UIElement {
    text(format!("Elapsed time: {:?}", state.elapsed_time)).into()
}

fn baton_connect_status_element(state: &State) -> UIElement {
    let connection_status = if state.active_baton_connection {
        ":) Baton Connected!".to_string()
    } else {
        ":( No Baton Connection".to_string()
    };
    text(connection_status).into()
}

fn baton_data_element(state: &State) -> UIElement {
    let content = match &state.latest_baton_send {
        Some(data) => format!("[BATON]: {}", data),
        None => "No data from baton.".into(),
    };
    text(content).into()
}

// Added this for tcp counter - Nyla Hughes
fn metrics_block(state: &State) -> UIElement {
    if !state.show_metrics {
        return text("").into();
    }

    let packets_60 = state.packets_last_60s;
    let bps_str = human_bps(state.bps);

    column![
        text(format!("Packets sent in the last 60's: {packets_60}")),
        text(format!("Throughput: {bps_str}")),
    ]
    .into()
}

/// Render the most recent `event_log` entries so connect/disconnect failures
/// are visible in the GUI instead of only being recorded in state.
fn event_log_element(state: &State) -> UIElement {
    if state.event_log.is_empty() {
        return text("").into();
    }

    // Newest first, so the latest failure is the line the user sees.
    let mut entries: Vec<UIElement> = vec![text("Recent events").size(14).into()];
    entries.extend(
        state
            .event_log
            .iter()
            .rev()
            .take(EVENT_LOG_VISIBLE)
            .map(|entry| -> UIElement { text(entry).size(12).into() }),
    );

    container(column(entries).spacing(2))
        .padding(10)
        .width(Length::Fill)
        .style(container::rounded_box)
        .into()
}

fn human_bps(bps: f64) -> String {
    const K: f64 = 1_000.0;
    if bps < K {
        return format!("{:.0} bps", bps);
    }
    let kbps = bps / K;
    if kbps < K {
        return format!("{:.1} Kbps", kbps);
    }
    let mbps = kbps / K;
    if mbps < K {
        return format!("{:.2} Mbps", mbps);
    }
    let gbps = mbps / K;
    format!("{:.2} Gbps", gbps)
}

fn tcp_connect_status_element(state: &State) -> UIElement {
    text(format!("TCP Connection Status: {}", state.tcp_connected)).into()
}

/// Simple helper: a button which triggers the app to verify the TCP connection state.
fn check_tcp_status_button() -> UIElement<'static> {
    button("Check TCP Connection Status")
        .on_press(Message::ConnectionMessage)
        .into()
}

/// IPC connect / disconnect buttons
fn ipc_connect_button() -> UIElement<'static> {
    button("Connect IPC").on_press(Message::ConnectIpc).into()
}

fn ipc_disconnect_button() -> UIElement<'static> {
    button("Disconnect IPC")
        .on_press(Message::DisconnectIpc)
        .into()
}

/// Build the TCP address input widget wired to `Message::TcpAddrFieldUpdate`.
fn tcp_addr_input(state: &State) -> UIElement {
    text_input(IMOTIONS_ADDR_HINT, &state.tcp_addr_field)
        .on_input(|addr| Message::TcpAddrFieldUpdate(addr))
        .into()
}

fn tcp_addr_dropdown(state: &State) -> UIElement {
    pick_list(
        state.saved_tcp_addrs.clone(),
        state.selected_tcp_addr.clone(),
        Message::SavedTcpAddrSelected,
    )
    .placeholder("Saved IPs")
    .into()
}

fn tcp_validation_text(state: &State) -> UIElement {
    if let Some(err) = &state.tcp_addr_validation_error {
        text(err).into()
    } else {
        text(" ").into()
    }
}

fn tcp_connect_button(state: &State) -> UIElement {
    column![
        row![
            button("Connect TCP").on_press(Message::ConnectTcp),
            tcp_addr_input(state),
            tcp_addr_dropdown(state),
        ]
        .spacing(5),
        tcp_validation_text(state),
    ]
    .spacing(5)
    .into()
}

fn tcp_disconnect_button() -> UIElement<'static> {
    button("Disconnect TCP")
        .on_press(Message::DisconnectTcp)
        .into()
}

/// Build the mirror address input, wired to `Message::MirrorAddrFieldUpdate`.
fn mirror_addr_input(state: &State) -> UIElement {
    text_input(MIRROR_ADDR_HINT, &state.mirror_addr_field)
        .on_input(Message::MirrorAddrFieldUpdate)
        .into()
}

fn mirror_status_element(state: &State) -> UIElement {
    let status = if state.mirror_connected {
        "Python mirror: connected"
    } else {
        "Python mirror: not connected"
    };
    text(status).into()
}

fn mirror_connect_button() -> UIElement<'static> {
    button("Connect mirror").on_press(Message::ConnectMirror).into()
}

fn mirror_disconnect_button() -> UIElement<'static> {
    button("Disconnect mirror")
        .on_press(Message::DisconnectMirror)
        .into()
}

/// Mirror controls: a second destination that receives a copy of every packet,
/// so the Python side can read the stream while iMotions keeps recording.
fn mirror_row(state: &State) -> UIElement {
    column![
        mirror_status_element(state),
        row![
            mirror_connect_button(),
            mirror_addr_input(state),
            mirror_disconnect_button(),
        ]
        .spacing(5),
    ]
    .spacing(5)
    .into()
}

/// XML download card or opener button depending on `state.card_open`
fn xml_download_popup(state: &State) -> UIElement {
    if state.card_open {
        container(
            card(
                text("Download the XML File!"),
                column![
                    toggler(state.altitude_toggle)
                        .label("Altitude")
                        .on_toggle(Message::AltitudeToggle),
                    toggler(state.airspeed_toggle)
                        .label("Airspeed")
                        .on_toggle(Message::AirspeedToggle),
                    toggler(state.vertical_airspeed_toggle)
                        .label("Vertical Airspeed")
                        .on_toggle(Message::VerticalAirspeedToggle),
                    toggler(state.heading_toggle)
                        .label("Heading")
                        .on_toggle(Message::HeadingToggle),
                    toggler(state.roll_toggle)
                        .label("Roll")
                        .on_toggle(Message::RollToggle),
                    toggler(state.pitch_toggle)
                        .label("Pitch")
                        .on_toggle(Message::PitchToggle),
                    toggler(state.yaw_toggle)
                        .label("Yaw")
                        .on_toggle(Message::YawToggle),
                    toggler(state.gforce_toggle)
                        .label("G-Force")
                        .on_toggle(Message::GForceToggle),
                    button("Generate XML File").on_press(Message::CreateXMLFile),
                ],
            )
            .style(style::card::primary)
            .on_close(Message::CardClose),
        )
        .into()
    } else {
        button("Open XML Download Menu")
            .on_press(Message::CardOpen)
            .into()
    }
}

/// Send packet button: enabled variant wires the message, disabled variant is inert.
fn send_packet_button(state: &State) -> UIElement {
    if state.is_tcp_connected() {
        button("Send Packet").on_press(Message::SendPacket).into()
    } else {
        button("Send Packet (TCP Not Connected)").into()
    }
}

/// Timestamp of the last test packet, shown next to the button.
fn last_send_timestamp_element(state: &State) -> UIElement {
    let content = match &state.last_send_timestamp {
        Some(timestamp) => format!("Last test packet: {}", timestamp),
        None => "No test packet sent yet".to_string(),
    };
    text(content).into()
}

/// The Send Packet button with its timestamp beside it.
fn send_packet_row(state: &State) -> UIElement {
    row![
        send_packet_button(state),
        last_send_timestamp_element(state),
    ]
    .spacing(5)
    .align_y(iced::Alignment::Center)
    .into()
}

// --- Start menu, Pilot form, main window, Capture mode (#290) and Live groups mode (#293) ---

/// The menu panel: whichever screen the Instructor is on, plus the last
/// problem, if there is one.
fn menu_panel(state: &State) -> UIElement {
    let menu = &state.menu;
    let mut panel: Vec<UIElement> = vec![match menu.screen {
        Screen::StartMenu => start_menu(menu),
        Screen::PilotForm => pilot_form(menu),
        Screen::Main => main_window_menu(menu),
        Screen::NewFlight => new_flight_screen(menu),
        Screen::Capturing => capturing_screen(state),
        Screen::LiveGroups => live_groups_screen(state),
    }];
    if let Some(error) = &menu.error {
        panel.push(text(format!("[WARN] {error}")).into());
    }
    container(column(panel).spacing(8))
        .padding(10)
        .width(Length::Fill)
        .style(container::rounded_box)
        .into()
}

fn menu_button(label: &str, message: MenuMessage) -> UIElement<'_> {
    button(label).on_press(Message::Menu(message)).into()
}

fn start_menu(menu: &Menu) -> UIElement {
    let ids: Vec<String> = menu.pilots.iter().map(|p| p.pilot_id.clone()).collect();
    column![
        text("Choose the pilot").size(20),
        pick_list(ids, menu.picked_pilot.clone(), |id| {
            Message::Menu(MenuMessage::PilotPicked(id))
        })
        .placeholder("Pilot"),
        row![
            menu_button("Continue", MenuMessage::Continue),
            menu_button("New pilot", MenuMessage::NewPilot),
        ]
        .spacing(5),
    ]
    .spacing(8)
    .into()
}

/// A labelled text box. With no `on_input` it is read-only.
fn labelled_input<'a>(
    label: &'a str,
    value: &'a str,
    on_input: Option<fn(String) -> MenuMessage>,
) -> UIElement<'a> {
    let mut input = text_input("", value);
    if let Some(make) = on_input {
        input = input.on_input(move |value| Message::Menu(make(value)));
    }
    column![text(label).size(14), input].spacing(2).into()
}

fn pilot_form(menu: &Menu) -> UIElement {
    let form = &menu.pilot_form;
    let heading = if form.editing {
        format!("Edit pilot {}", form.pilot_id)
    } else {
        "New pilot".to_string()
    };
    let id_input: Option<fn(String) -> MenuMessage> = if form.editing {
        None
    } else {
        Some(MenuMessage::PilotFormId)
    };
    column![
        text(heading).size(20),
        labelled_input("Pilot ID", &form.pilot_id, id_input),
        labelled_input(
            "Certification level",
            &form.certification_level,
            Some(MenuMessage::PilotFormCertification),
        ),
        labelled_input(
            "Flight hours",
            &form.flight_hours,
            Some(MenuMessage::PilotFormHours),
        ),
        labelled_input(
            "Pilot rating",
            &form.pilot_rating,
            Some(MenuMessage::PilotFormRating),
        ),
        row![
            menu_button("Save", MenuMessage::SavePilot),
            menu_button("Cancel", MenuMessage::CancelForm),
        ]
        .spacing(5),
    ]
    .spacing(8)
    .into()
}

fn merge_button(menu: &Menu) -> UIElement {
    if menu.merge.is_some() {
        button("Merging…").into()
    } else {
        menu_button("Merge flights", MenuMessage::MergeFlights)
    }
}

fn main_window_menu(menu: &Menu) -> UIElement {
    let pilot = menu.current_pilot.as_deref().unwrap_or("");
    column![
        text(format!("Pilot: {pilot}")).size(20),
        row![
            menu_button("New flight", MenuMessage::NewFlight),
            menu_button("Edit pilot", MenuMessage::EditPilot),
            menu_button("Change pilot", MenuMessage::ChangePilot),
            merge_button(menu),
        ]
        .spacing(5),
    ]
    .spacing(8)
    .into()
}

fn new_flight_screen(menu: &Menu) -> UIElement {
    let mut lines: Vec<UIElement> = vec![
        text("New flight").size(20).into(),
        labelled_input(
            "Flight ID",
            &menu.flight_id_field,
            Some(MenuMessage::FlightIdChanged),
        ),
        text("Mode").size(14).into(),
        row![
            mode_radio("Capture", FlightMode::Capture, menu),
            mode_radio("Live groups", FlightMode::LiveGroups, menu),
        ]
        .spacing(15)
        .into(),
    ];
    match menu.flight_mode {
        FlightMode::Capture => lines.push(
            text("The logger runs on this PC. To log on a second PC, start it there by hand (#264).")
                .size(14)
                .into(),
        ),
        FlightMode::LiveGroups => {
            lines.push(text("Brief").size(14).into());
            if menu.briefs.is_empty() {
                lines.push(
                    text("No Briefs found: put a Brief (a CSV of Instructions) in inference/briefs/.")
                        .style(text::secondary)
                        .into(),
                );
            } else {
                lines.push(
                    pick_list(menu.briefs.clone(), menu.picked_brief.clone(), |brief| {
                        Message::Menu(MenuMessage::BriefPicked(brief))
                    })
                    .placeholder("Brief")
                    .into(),
                );
            }
            lines.push(
                text(
                    "The sidecar runs on this PC and plays the Brief. Press Give instruction \
                     as each Instruction is spoken.",
                )
                .size(14)
                .into(),
            );
        }
    }
    lines.push(
        row![
            menu_button("Start flight", MenuMessage::StartFlight),
            menu_button("Cancel", MenuMessage::CancelForm),
        ]
        .spacing(5)
        .into(),
    );
    column(lines).spacing(8).into()
}

fn mode_radio<'a>(label: &'a str, mode: FlightMode, menu: &Menu) -> UIElement<'a> {
    radio(label, mode, Some(menu.flight_mode), |mode| {
        Message::Menu(MenuMessage::ModePicked(mode))
    })
    .into()
}

/// Where the logger is in getting its Samples.
fn logger_status(state: &State, capture: &FlightCapture) -> String {
    if state.tcp_thread_handle.is_none() {
        "Logger: waiting for TCP to iMotions".to_string()
    } else if !state.mirror_connected {
        format!(
            "Logger: waiting for it to listen on port {}",
            capture.mirror.port
        )
    } else {
        "Logger: receiving".to_string()
    }
}

fn capturing_screen(state: &State) -> UIElement {
    let mut lines: Vec<UIElement> = Vec::new();
    if let Some(capture) = &state.menu.capture {
        lines.push(
            text(format!("Capturing Flight {}", capture.flight_id))
                .size(20)
                .into(),
        );
        lines.push(text(logger_status(state, capture)).into());
        lines.push(text(format!("Samples written: {}", capture.samples)).into());
        lines.push(text(format!("File: {}", capture.csv.display())).into());
    }
    lines.push(menu_button("Stop", MenuMessage::StopFlight));
    column(lines).spacing(8).into()
}

// --- Live groups mode (#293) -----------------------------------------------------

/// Where the sidecar is in getting its Samples.
fn sidecar_status(state: &State, live: &LiveGroupsFlight) -> String {
    if live.stopping() {
        "Sidecar: stopping".to_string()
    } else if state.tcp_thread_handle.is_none() {
        "Sidecar: waiting for TCP to iMotions".to_string()
    } else if !state.mirror_connected {
        format!(
            "Sidecar: waiting for it to listen on port {}",
            live.mirror.port
        )
    } else {
        match live.panel.link.as_ref().map(|l| (l.state.as_str(), &l.message)) {
            Some(("failed", why)) => format!("Sidecar: could not read the mirror: {why}"),
            Some(("disconnected", _)) => "Sidecar: the mirror has disconnected".to_string(),
            Some(("connected", _)) => "Sidecar: receiving".to_string(),
            _ => "Sidecar: mirror connected, waiting for it to report".to_string(),
        }
    }
}

/// The unit a Target is in, from the factor's name.
fn target_unit(factor: &str) -> &'static str {
    match factor {
        "altitude" => " ft",
        "heading" => " deg",
        "airspeed" => " kts",
        "vertical_speed" => " ft/min",
        _ => "",
    }
}

/// The Targets in force, with units, in the order the Instructor reads them.
fn targets_line(targets: &std::collections::BTreeMap<String, f64>) -> String {
    const ORDER: [&str; 4] = ["altitude", "heading", "airspeed", "vertical_speed"];
    let known = ORDER
        .iter()
        .filter_map(|name| targets.get_key_value(*name));
    let others = targets
        .iter()
        .filter(|(name, _)| !ORDER.contains(&name.as_str()));
    known
        .chain(others)
        .map(|(name, value)| format!("{name} {value:.0}{}", target_unit(name)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What has been scored, which factors are settling, and the group.
fn scoring_lines(live: &LiveGroupsFlight) -> Vec<UIElement<'_>> {
    let Some(status) = &live.panel.status else {
        return vec![text("Waiting for the first status.").into()];
    };
    let settling = if status.settling_all {
        "all factors".to_string()
    } else if status.settling.is_empty() {
        "none".to_string()
    } else {
        status.settling.join(", ")
    };
    let group = match (status.provisional, status.group) {
        (false, Some(group)) => format!("Group: {group}"),
        _ => format!(
            "Group: provisional, {:.0} s scored of {:.0} s needed",
            status.scored_seconds, status.min_scored
        ),
    };
    vec![
        text(format!("Scored time: {:.0} s", status.scored_seconds)).into(),
        text(format!("Settling: {settling}")).into(),
        text(group).size(18).into(),
    ]
}

/// The Callout box, the Proposed Instruction waiting on it, and the note for a
/// Callout that named no Target.
fn callout_lines<'a>(state: &'a State, live: &'a LiveGroupsFlight) -> Vec<UIElement<'a>> {
    let mut input = text_input("e.g. climb and maintain four thousand", &state.menu.callout_field);
    if !live.stopping() {
        input = input
            .on_input(|value| Message::Menu(MenuMessage::CalloutChanged(value)))
            .on_submit(Message::Menu(MenuMessage::SubmitCallout));
    }
    let mut lines: Vec<UIElement<'a>> = vec![column![text("Callout").size(14), input]
        .spacing(2)
        .into()];
    if let Some(proposal) = &live.panel.proposal {
        lines.push(proposal_card(proposal, live.stopping()));
    }
    if let Some(callout) = &live.panel.not_understood {
        lines.push(text(format!("Not understood: \"{callout}\"")).into());
    }
    lines
}

/// The Proposed Instruction: what was said, what was read from it, whether it
/// matches the Brief, and the choice to give it or drop it.
fn proposal_card(proposal: &Proposal, stopping: bool) -> UIElement<'_> {
    let brief = if proposal.matches {
        format!("Matches the Brief: {}", proposal.text)
    } else {
        match &proposal.next {
            Some(next) => format!("Off-Brief: replaces {next}"),
            None => "Off-Brief".to_string(),
        }
    };
    let confirm: UIElement = if proposal.can_confirm && !stopping {
        menu_button("Confirm", MenuMessage::ConfirmProposal)
    } else {
        button("Confirm").into()
    };
    let dismiss: UIElement = if stopping {
        button("Dismiss").into()
    } else {
        menu_button("Dismiss", MenuMessage::DismissProposal)
    };
    let mut body: Vec<UIElement> = vec![
        text(format!("\"{}\"", proposal.callout)).size(18).into(),
        text(format!("Targets: {}", targets_line(&proposal.targets))).into(),
        text(brief).into(),
    ];
    if !proposal.can_confirm {
        body.push(text("The first Instruction must match the Brief").size(14).into());
    }
    body.push(row![confirm, dismiss].spacing(5).into());
    container(column(body).spacing(4))
        .padding(10)
        .width(Length::Fill)
        .style(container::rounded_box)
        .into()
}

fn live_groups_screen(state: &State) -> UIElement {
    let Some(live) = &state.menu.live else {
        return text("No Live groups Flight is running.").into();
    };
    let panel = &live.panel;
    let mut lines: Vec<UIElement> = vec![
        text(format!("Live groups: Flight {}", live.flight_id))
            .size(20)
            .into(),
        text(sidecar_status(state, live)).into(),
    ];
    if let Some((k, pilots)) = panel.fitted {
        let agreement = panel
            .agreement
            .map_or(String::new(), |a| format!(", agreement {a:.2}"));
        lines.push(
            text(format!(
                "{k} groups fitted on {pilots} reference pilots{agreement}"
            ))
            .size(14)
            .into(),
        );
    }
    lines.push(match &panel.instruction {
        Some(instruction) => {
            text(format!("Instruction {}/{}: {instruction}", panel.given, panel.total))
                .size(18)
                .into()
        }
        None => text(format!(
            "Waiting for the first Instruction ({} in the Brief)",
            panel.total
        ))
        .into(),
    });
    lines.push(match (&panel.next, panel.brief_used_up()) {
        (Some(next), _) => text(format!("Next: {next}")).into(),
        (None, true) => text("The Brief is used up.").into(),
        (None, false) => text("Next: not known yet").into(),
    });
    if !panel.targets.is_empty() {
        lines.push(text(format!("Targets: {}", targets_line(&panel.targets))).into());
    }
    lines.extend(scoring_lines(live));
    lines.extend(callout_lines(state, live));

    let give: UIElement = if panel.brief_used_up() || live.stopping() {
        button("Give instruction").into()
    } else {
        menu_button("Give instruction", MenuMessage::GiveInstruction)
    };
    let stop: UIElement = if live.stopping() {
        button("Stopping…").into()
    } else {
        menu_button("Stop", MenuMessage::StopFlight)
    };
    lines.push(row![give, stop].spacing(5).into());
    lines.push(
        text("The reference cohort is synthetic pilots, so the group is a demonstration, not a measurement.")
            .size(14)
            .into(),
    );
    lines.push(group_map(&panel.cohort, panel.position.as_ref()));
    lines.push(map_legend(&panel.cohort));
    lines.push(
        text("The map flattens the deviation features into 2D; the group named above is the one that counts.")
            .size(12)
            .into(),
    );
    lines.push(text(format!("File: {}", live.csv.display())).size(12).into());
    column(lines).spacing(8).into()
}

fn group_color(group: i64) -> Color {
    GROUP_PALETTE[group.rem_euclid(GROUP_PALETTE.len() as i64) as usize]
}

/// The legend under the map: each group in its colour.
fn map_legend(cohort: &[MapPilot]) -> UIElement<'_> {
    let mut groups: Vec<i64> = cohort.iter().map(|p| p.group).collect();
    groups.sort_unstable();
    groups.dedup();
    let mut entries: Vec<UIElement> = groups
        .into_iter()
        .map(|group| -> UIElement {
            text(format!("● group {group}"))
                .size(14)
                .color(group_color(group))
                .into()
        })
        .collect();
    entries.push(text("◉ this pilot").size(14).into());
    row(entries).spacing(12).into()
}

/// The group map: the reference pilots as small dots coloured by group, and
/// the live pilot as a larger, outlined dot. The map is fitted on the cohort
/// alone, so it stays put as the pilot moves; a pilot beyond its edge is drawn
/// as a hollow dot on the edge.
fn group_map<'a>(cohort: &'a [MapPilot], position: Option<&'a MapPoint>) -> UIElement<'a> {
    if cohort.is_empty() {
        return text("Fitting the reference cohort…").size(14).into();
    }
    Canvas::new(GroupMap { cohort, position })
        .width(Length::Fixed(MAP_WIDTH))
        .height(Length::Fixed(MAP_HEIGHT))
        .into()
}

struct GroupMap<'a> {
    cohort: &'a [MapPilot],
    position: Option<&'a MapPoint>,
}

/// Where the points go on a canvas of `size`: scaled to fit them all with
/// `MAP_PADDING` around, the same scale on both axes so distances are true,
/// and `y` flipped so up is up.
struct MapFit {
    min_x: f64,
    max_y: f64,
    scale: f64,
    offset: (f64, f64),
}

impl MapFit {
    fn new(points: &[(f64, f64)], size: Size) -> Self {
        let min_x = points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        // A single point, or points on one line, would leave an axis with no
        // span: give it a minimum around its midpoint so it is drawn centred.
        let raw_x = (max_x - min_x).max(0.0);
        let raw_y = (max_y - min_y).max(0.0);
        let longest = raw_x.max(raw_y);
        let floor = if longest > 1e-9 { longest * 0.1 } else { 1.0 };
        let span_x = raw_x.max(floor);
        let span_y = raw_y.max(floor);
        let (min_x, max_y) = ((min_x + max_x) / 2.0 - span_x / 2.0, (min_y + max_y) / 2.0 + span_y / 2.0);
        let room_x = f64::from(size.width - 2.0 * MAP_PADDING);
        let room_y = f64::from(size.height - 2.0 * MAP_PADDING);
        let scale = (room_x / span_x).min(room_y / span_y);
        let scale = if scale.is_finite() { scale } else { 1.0 };
        MapFit {
            min_x,
            max_y,
            scale,
            offset: (
                f64::from(MAP_PADDING) + (room_x - span_x * scale) / 2.0,
                f64::from(MAP_PADDING) + (room_y - span_y * scale) / 2.0,
            ),
        }
    }

    fn point(&self, x: f64, y: f64) -> Point {
        Point::new(
            (self.offset.0 + (x - self.min_x) * self.scale) as f32,
            (self.offset.1 + (self.max_y - y) * self.scale) as f32,
        )
    }
}

impl<'a> canvas::Program<Message> for GroupMap<'a> {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let frame_outline = Path::rectangle(Point::ORIGIN, bounds.size());
        frame.stroke(
            &frame_outline,
            Stroke::default().with_color(Color::from_rgb(0.6, 0.6, 0.6)),
        );

        let points: Vec<(f64, f64)> = self.cohort.iter().map(|p| (p.x, p.y)).collect();
        if points.is_empty() {
            return vec![frame.into_geometry()];
        }
        let fit = MapFit::new(&points, bounds.size());

        for pilot in self.cohort {
            let dot = Path::circle(fit.point(pilot.x, pilot.y), 4.0);
            frame.fill(&dot, group_color(pilot.group));
        }
        if let Some(position) = self.position {
            let at = fit.point(position.x, position.y);
            let edge = Point::new(
                at.x.clamp(MAP_PADDING, bounds.width - MAP_PADDING),
                at.y.clamp(MAP_PADDING, bounds.height - MAP_PADDING),
            );
            let dot = Path::circle(edge, 8.0);
            if edge == at {
                frame.fill(&dot, Color::BLACK);
                frame.stroke(
                    &dot,
                    Stroke::default().with_color(Color::WHITE).with_width(2.5),
                );
            } else {
                // Off the map: hollow, on the nearest edge.
                frame.stroke(
                    &dot,
                    Stroke::default().with_color(Color::BLACK).with_width(2.5),
                );
            }
        }
        vec![frame.into_geometry()]
    }
}
