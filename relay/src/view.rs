//! UI view definitions using iced.
//!
//! Each UI element is produced by a small focused function to improve readability,
//! testability and maintainability. The `view` function composes those elements.

use iced::widget::{
    button, column, container, pick_list, row, scrollable, text, text_input, toggler,
};
use iced::{Element, Length};
use iced_aw::{helpers::card, style};

use crate::menu::{FlightCapture, Menu, MenuMessage, Screen};
use crate::state::{IMOTIONS_ADDR_HINT, MIRROR_ADDR_HINT};
use crate::{Message, State};

type UIElement<'a> = Element<'a, Message>;

/// How many of the most recent `event_log` entries the GUI renders.
const EVENT_LOG_VISIBLE: usize = 5;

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

// --- Start menu, Pilot form, main window and Capture mode (#290) ---------------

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
    column![
        text("New flight").size(20),
        labelled_input(
            "Flight ID",
            &menu.flight_id_field,
            Some(MenuMessage::FlightIdChanged),
        ),
        text("Mode: Capture"),
        text("Live groups mode: not available yet (#293)").style(text::secondary),
        text("The logger runs on this PC. To log on a second PC, start it there by hand (#264).")
            .size(14),
        row![
            menu_button("Start capture", MenuMessage::StartCapture),
            menu_button("Cancel", MenuMessage::CancelForm),
        ]
        .spacing(5),
    ]
    .spacing(8)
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
    lines.push(menu_button("Stop", MenuMessage::StopCapture));
    column(lines).spacing(8).into()
}
