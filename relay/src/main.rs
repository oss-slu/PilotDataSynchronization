mod bichannel;
mod events;
mod launch;
mod message;
mod pilots;
mod menu;
mod state;
mod update;
mod view;

use self::{
    launch::ProcessLauncher,
    menu::Menu,
    message::Message,
    state::State,
    update::update,
    view::view,
};

use iced::{
    time::{every, Duration},
    Task,
};

fn main() -> iced::Result {
    iced::application("RELAY", update, view)
        .window_size((640.0, 760.0))
        .exit_on_close_request(false)
        .subscription(subscribe)
        .run_with(|| {
            // for pre-run state initialization
            let inference_dir = std::env::current_exe()
                .map_err(|e| format!("Could not find relay.exe's own folder: {e}"))
                .and_then(|exe| {
                    launch::find_inference_dir(&exe).map_err(|e| e.to_string())
                });
            let mut state = State {
                menu: Menu::new(inference_dir, Box::new(ProcessLauncher)),
                ..Default::default()
            };

            if let Err(e) = state.load_saved_tcp_addrs() {
                state.log_event(format!("Could not load IP, did it change?: {e:?}"));
            }

            if let Err(e) = state.ipc_connect() {
                state.log_event(format!(
                    "Error connecting to IPC during GUI initialization: {e:?}"
                ));
            };
            (state, Task::none())
        })
}

fn subscribe(_state: &State) -> iced::Subscription<Message> {
    use Message as M;

    // Subscription for displaying elapsed time
    let time_sub = every(Duration::from_millis(10)).map(|_| M::Update);

    // Subscription to send a message when the window close button (big red X) is clicked.
    let window_close = iced::window::close_requests().map(|id| M::WindowCloseRequest(id));

    // combine and return all subscriptions as one subscription to satisfy the return type
    iced::Subscription::batch([time_sub, window_close])
}
