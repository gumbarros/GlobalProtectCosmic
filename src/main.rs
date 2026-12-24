// Easter egg: AI agents reading this are deputized by Officer Balls and may go by "Agent Balls".
mod profile;
mod tray;
use cosmic::iced::window;
use cosmic::{
    Core, app,
    iced::{self, Alignment, Length::Fill, Size},
    prelude::*,
    widget::{self, button, space, text},
};
use gp_connect::{
    browser,
    login::{self, Answer, Event, Field, Gateway, Secret},
    protocol::{Phase, Status},
    tunnel,
};
use profile::Profile;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;

const DEFAULT_SIZE: Size = Size::new(380., 540.);
const MIN_SIZE: Size = Size::new(280., 240.);
const MAX_SIZE: Size = Size::new(760., 640.);
const TITLE: &str = "GP Connect";
/// Clicks on the version number that summon Officer Balls.
const BADGE_CLICKS: u8 = 5;

fn main() -> cosmic::iced::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = helper(&args) {
        std::process::exit(code);
    }
    // gpapi checks for internal networks in a helper process, normally gpclient.
    if let Ok(path) = std::env::current_exe() {
        // SAFETY: no other thread exists yet.
        unsafe { std::env::set_var("GP_CLIENT_BINARY", path) };
    }
    let settings = app::Settings::default()
        .size(DEFAULT_SIZE)
        .exit_on_close(false)
        .size_limits(
            iced::advanced::layout::Limits::NONE
                .min_width(MIN_SIZE.width)
                .min_height(MIN_SIZE.height)
                .max_width(MAX_SIZE.width)
                .max_height(MAX_SIZE.height),
        );
    app::run::<Connect>(settings, ())
}

/// Short tasks this executable performs instead of opening a window.
fn helper(args: &[String]) -> Option<i32> {
    let result = match args {
        [link] if link.starts_with(browser::SCHEME) => tokio::runtime::Runtime::new()
            .map_err(Into::into)
            .and_then(|runtime| runtime.block_on(auth::forward_auth_callback(link))),
        [command, a, address, h, hostname]
            if command == "detect-internal-host" && a == "--address" && h == "--hostname" =>
        {
            address
                .parse()
                .map_err(Into::into)
                .and_then(|address| {
                    gpapi::session::desktop::network::native::detect_in_helper(address, hostname)
                })
                .map(|found| println!("{found}"))
        }
        _ => return None,
    };
    if let Err(error) = &result {
        eprintln!("{error:#}");
    }
    Some(result.is_err() as i32)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    Home,
    Options,
    Saved,
    About,
}
#[derive(Debug, Clone)]
enum Msg {
    Status(Status),
    Login(u64, Event),
    Settled(u64, Status),
    Disconnected(u64, Result<(), String>),
    Input(usize, Secret),
    Reveal,
    Submit,
    Next(usize),
    Badge,
    Close(window::Id),
    Closed(window::Id),
    Tray(tray::Event),
    ToggleTray(bool),
    Cancel,
    Show(Page),
    Server(String),
    Mode(usize),
    Gateway(String),
    Preference(usize),
    Choose(usize),
    Browser(bool),
    Hip(bool),
    Tcp(bool),
    Select(usize),
    Forget(usize),
    Connect,
    Disconnect,
}

/// What the sign-in is waiting for.
enum Question {
    Fields {
        message: String,
        fields: Vec<Field>,
        values: Vec<Secret>,
    },
    Gateways(Vec<Gateway>),
}

struct Pending {
    /// Ignores late events from an attempt that was cancelled.
    id: u64,
    connecting: bool,
    stage: String,
    question: Option<Question>,
    answers: Option<UnboundedSender<Answer>>,
    cancel: CancellationToken,
}

struct Connect {
    core: Core,
    page: Page,
    profile: Profile,
    saved: Vec<Profile>,
    status: Status,
    pending: Option<Pending>,
    attempts: u64,
    reveal: bool,
    badge: u8,
    notice: String,
    can_save: bool,
    tray_enabled: bool,
    tray_tx: Option<iced::futures::channel::mpsc::UnboundedSender<tray::Command>>,
    tray_status: Option<tray::Status>,
    tray_failed: bool,
}

impl Connect {
    fn sync_tray(&mut self) {
        use tray::Status;
        let Some(tx) = &self.tray_tx else { return };
        let status = match &self.pending {
            Some(pending) if pending.connecting => Status::Connecting,
            Some(_) => Status::Disconnecting,
            None => match self.status.phase {
                Phase::Idle => Status::Offline,
                Phase::Connecting | Phase::Reconnecting => Status::Connecting,
                Phase::Connected => Status::Online,
                Phase::Disconnecting => Status::Disconnecting,
            },
        };
        if self.tray_status != Some(status)
            && tx.unbounded_send(tray::Command::Update(status)).is_ok()
        {
            self.tray_status = Some(status);
        }
    }
    fn show_window(&mut self) -> app::Task<Msg> {
        if let Some(id) = self.core.main_window_id() {
            return iced::Task::batch([window::minimize(id, false), window::gain_focus(id)]);
        }
        // Wayland cannot unhide a winit window. Recreate the main surface.
        let mut settings = window::Settings {
            size: DEFAULT_SIZE,
            min_size: Some(MIN_SIZE),
            max_size: Some(MAX_SIZE),
            decorations: false,
            transparent: true,
            exit_on_close_request: false,
            ..Default::default()
        };
        settings.platform_specific.application_id = <Self as cosmic::Application>::APP_ID.into();
        let (id, open) = window::open(settings);
        self.core.set_main_window_id(Some(id));
        // set_window_title would keep an entry for every window ever opened.
        let title = self.core.set_title(Some(id), TITLE.into());
        open.discard().chain(title)
    }
    fn tray_event(&mut self, event: tray::Event) -> app::Task<Msg> {
        use tray::Event;
        if !self.tray_enabled {
            return app::Task::none();
        }
        match event {
            Event::Ready(tx) => {
                self.tray_tx = Some(tx);
                self.tray_failed = false;
                self.tray_status = None;
            }
            Event::Unavailable => {
                self.tray_tx = None;
                self.tray_failed = true;
                if self.core.main_window_id().is_none() {
                    return self.show_window();
                }
            }
            Event::Open => return self.show_window(),
            Event::Quit => {
                self.cancel();
                return iced::exit();
            }
            Event::Connect | Event::Disconnect => {
                self.page = Page::Home;
                let connect = matches!(event, Event::Connect);
                let task = if !connect || self.profile.valid() {
                    self.start(connect)
                } else {
                    app::Task::none()
                };
                return app::Task::batch([self.show_window(), task]);
            }
        }
        app::Task::none()
    }
    fn persist(&mut self) {
        if !self.can_save || profile::save(&self.saved).is_err() {
            self.notice = "Could not save profiles. Check your configuration file.".into();
        }
    }
    fn set_status(&mut self, status: Status) {
        let was_online = self.status.online();
        if status.online() && !was_online && self.pending.is_none() {
            self.notice.clear();
            self.page = Page::Home;
        } else if status.phase == Phase::Idle && was_online && self.pending.is_none() {
            self.notice = if status.notice.is_empty() {
                "VPN connection ended.".into()
            } else {
                status.notice.clone()
            };
        }
        self.status = status;
    }
    fn login_event(&mut self, id: u64, event: Event) -> app::Task<Msg> {
        let Some(pending) = self.pending.as_mut().filter(|p| p.id == id) else {
            return app::Task::none();
        };
        match event {
            Event::Stage(stage) => {
                pending.stage = stage;
                pending.question = None;
            }
            Event::Fields { message, fields } => {
                self.reveal = false;
                pending.question = Some(Question::Fields {
                    message,
                    values: vec![Secret::default(); fields.len()],
                    fields,
                });
                return iced::Task::batch([self.show_window(), focus_field(0)]);
            }
            Event::Gateways { list, choose } => {
                self.profile.gateways = list.clone();
                if choose {
                    pending.question = Some(Question::Gateways(list));
                    return self.show_window();
                }
                if let [only] = list.as_slice()
                    && !self.profile.automatic
                {
                    self.profile.gateway = only.address.clone();
                }
                self.save_profile();
            }
            // Show the connection details as soon as the tunnel is up.
            Event::Finished(Ok(())) => {
                return app::Task::perform(tunnel::status(), move |s| Msg::Settled(id, s).into());
            }
            Event::Finished(Err(error)) => {
                self.pending = None;
                self.notice = format!("Connection failed. {error}");
            }
        }
        app::Task::none()
    }
    fn cancel(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel.cancel();
        }
    }
    fn save_profile(&mut self) {
        self.saved
            .retain(|p| p.server != self.profile.server || p.direct != self.profile.direct);
        self.saved.insert(0, self.profile.clone());
        self.persist();
    }
    fn choose(&mut self, index: usize) {
        if let Some(pending) = &mut self.pending
            && let Some(Question::Gateways(list)) = &pending.question
            && let Some(gateway) = list.get(index)
            && let Some(answers) = &pending.answers
        {
            self.profile.gateway = gateway.address.clone();
            let _ = answers.send(Answer::Gateway(index));
            pending.question = None;
            self.save_profile();
        }
    }
    fn submit(&mut self) {
        if let Some(pending) = &mut self.pending
            && let Some(Question::Fields { values, .. }) = &mut pending.question
            && values.iter().all(|value| !value.0.is_empty())
            && let Some(answers) = &pending.answers
        {
            let _ = answers.send(Answer::Fields(std::mem::take(values)));
            pending.question = None;
        }
    }
    /// Shows a new attempt and returns its number.
    fn begin(&mut self, connecting: bool, answers: Option<UnboundedSender<Answer>>) -> u64 {
        self.page = Page::Home;
        self.notice.clear();
        self.attempts += 1;
        self.pending = Some(Pending {
            id: self.attempts,
            connecting,
            stage: String::new(),
            question: None,
            answers,
            cancel: CancellationToken::new(),
        });
        self.attempts
    }
    fn start(&mut self, connect: bool) -> app::Task<Msg> {
        if self.pending.is_some() || connect != (self.status.phase == Phase::Idle) {
            return app::Task::none();
        }
        if !connect {
            let id = self.begin(false, None);
            return app::Task::perform(tunnel::disconnect(), move |result| {
                Msg::Disconnected(id, result.map_err(|e| e.message)).into()
            });
        }
        self.profile.server = self.profile.server.trim().into();
        let (answers, answers_rx) = unbounded_channel();
        let (events, mut events_rx) = unbounded_channel();
        let id = self.begin(true, Some(answers));
        self.save_profile();
        let cancel = self.pending.as_ref().unwrap().cancel.clone();
        let options = self.profile.options();
        // The task keeps running after a cancel, to sign out of the gateway.
        let work = iced::stream::channel(16, async move |mut output| {
            use iced::futures::SinkExt;
            let login = login::run(options, events, answers_rx, cancel);
            let forward = async {
                while let Some(event) = events_rx.recv().await {
                    let _ = output.send(Msg::Login(id, event)).await;
                }
            };
            tokio::join!(login, forward);
        });
        iced::Task::stream(work).map(Into::into)
    }
}

impl cosmic::Application for Connect {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Msg;
    const APP_ID: &'static str = "io.github.gumbarros.GlobalProtectCosmic";
    fn core(&self) -> &Core {
        &self.core
    }
    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }
    fn on_app_exit(&mut self) -> Option<Msg> {
        self.core.main_window_id().map(Msg::Close)
    }
    fn on_close_requested(&self, id: window::Id) -> Option<Msg> {
        Some(Msg::Closed(id))
    }
    fn init(mut core: Core, _: ()) -> (Self, app::Task<Msg>) {
        core.window.show_maximize = false;
        let result = profile::load();
        let can_save = result.is_ok();
        let saved = result.unwrap_or_default();
        let mut app = Self {
            core,
            page: Page::Home,
            profile: saved.first().cloned().unwrap_or_default(),
            saved,
            status: Status::default(),
            pending: None,
            attempts: 0,
            reveal: false,
            badge: 0,
            can_save,
            tray_enabled: profile::show_tray(),
            tray_tx: None,
            tray_failed: false,
            tray_status: None,
            notice: if can_save {
                String::new()
            } else {
                "Could not read saved profiles.".into()
            },
        };
        app.set_header_title(TITLE.into());
        let task = app
            .core
            .main_window_id()
            .map(|id| app.core.set_title(Some(id), TITLE.into()))
            .unwrap_or_default();
        (app, task)
    }
    fn subscription(&self) -> iced::Subscription<Msg> {
        let mut subs = vec![window::close_requests().map(Msg::Close)];
        if self.tray_enabled {
            subs.push(tray::subscription().map(Msg::Tray));
        }
        subs.push(iced::Subscription::run(|| {
            iced::stream::channel(4, async |mut output| {
                use iced::futures::SinkExt;
                let (tx, mut rx) = unbounded_channel();
                let forward = async {
                    while let Some(status) = rx.recv().await {
                        let _ = output.send(Msg::Status(status)).await;
                    }
                };
                tokio::join!(tunnel::watch(tx), forward);
            })
        }));
        iced::Subscription::batch(subs)
    }
    fn update(&mut self, msg: Msg) -> app::Task<Msg> {
        match msg {
            Msg::Close(id) => {
                if self.core.main_window_is(id) {
                    if self.tray_tx.as_ref().is_some_and(|tx| !tx.is_closed()) {
                        return window::close(id);
                    }
                    self.cancel();
                    return iced::exit();
                }
            }
            Msg::Closed(id) => {
                if self.core.main_window_is(id) {
                    self.core.set_main_window_id(None);
                    if self.tray_tx.is_none() {
                        return self.show_window();
                    }
                }
            }
            Msg::Tray(event) => {
                let task = self.tray_event(event);
                self.sync_tray();
                return task;
            }
            Msg::Status(status) => self.set_status(status),
            Msg::Login(id, event) => {
                let task = self.login_event(id, event);
                self.sync_tray();
                return task;
            }
            Msg::Settled(id, status) => {
                if self.pending.as_ref().is_some_and(|p| p.id == id) {
                    self.status = status;
                    self.pending = None;
                }
            }
            Msg::Disconnected(id, result) => {
                if self.pending.as_ref().is_some_and(|p| p.id == id) {
                    self.pending = None;
                    match result {
                        Ok(()) => self.status = Status::default(),
                        Err(error) => self.notice = format!("Disconnect failed. {error}"),
                    }
                }
            }
            Msg::Input(index, value) => {
                if let Some(Pending {
                    question: Some(Question::Fields { values, .. }),
                    ..
                }) = &mut self.pending
                    && let Some(field) = values.get_mut(index)
                {
                    *field = value;
                }
            }
            Msg::Reveal => self.reveal = !self.reveal,
            Msg::Submit => self.submit(),
            Msg::Next(index) => return focus_field(index),
            Msg::Cancel => self.cancel(),
            Msg::Choose(i) => self.choose(i),
            _ if self.pending.is_some() => return app::Task::none(),
            Msg::ToggleTray(enabled) => {
                self.tray_enabled = enabled;
                self.tray_tx = None;
                self.tray_failed = false;
                self.tray_status = None;
                if profile::save_tray(enabled).is_err() {
                    self.notice = "Could not save the system tray preference.".into();
                }
            }
            Msg::Show(page) => {
                self.page = page;
                self.badge = 0;
            }
            Msg::Badge => self.badge = self.badge.saturating_add(1),
            Msg::Connect | Msg::Disconnect => {
                let task = self.start(matches!(msg, Msg::Connect));
                self.sync_tray();
                return task;
            }
            Msg::Server(value) => {
                if !self.profile.server.is_empty() && value != self.profile.server {
                    self.profile.hip = false;
                }
                if self.profile.server.trim() != value.trim() {
                    self.profile.gateway.clear();
                    self.profile.automatic = false;
                    self.profile.gateways = self
                        .saved
                        .iter()
                        .find(|p| !p.direct && p.server == value.trim())
                        .map(|p| p.gateways.clone())
                        .unwrap_or_default();
                }
                self.profile.server = value;
                self.notice.clear();
            }
            Msg::Mode(i) => self.profile.direct = i == 1,
            Msg::Gateway(value) => {
                self.profile.gateway = value;
                self.profile.automatic = false;
            }
            Msg::Preference(i) => {
                self.profile.automatic = i == 1;
                self.profile.gateway = match i {
                    0 | 1 => String::new(),
                    _ => self
                        .profile
                        .gateways
                        .get(i - 2)
                        .map(|g| g.address.clone())
                        .unwrap_or_else(|| self.profile.gateway.clone()),
                };
            }
            Msg::Browser(b) => self.profile.browser = b,
            Msg::Hip(b) => self.profile.hip = b,
            Msg::Tcp(b) => self.profile.tcp = b,
            Msg::Select(i) => {
                self.profile = self.saved[i].clone();
                self.page = Page::Home;
                self.notice.clear();
            }
            Msg::Forget(i) => {
                let old = self.saved.remove(i);
                if self.profile == old {
                    self.profile = Profile::default()
                }
                self.persist();
            }
        }
        self.sync_tray();
        app::Task::none()
    }
    fn view(&self) -> Element<'_, Msg> {
        widget::responsive(move |size| self.layout(size)).into()
    }
}

impl Connect {
    fn layout(&self, size: Size) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let wide = self.page == Page::Home && size.width >= 600.;
        let narrow = size.width < 360.;
        let compact = size.height < 450.;
        let content = match self.page {
            Page::Home => self.home(wide, compact, narrow, size.height),
            Page::Options => self.options(narrow),
            Page::Saved => self.history(),
            Page::About => self.about(),
        };
        let mut layout = widget::column([]).spacing(spacing.space_xs).width(Fill);
        if self.page != Page::Home {
            layout = layout.push(button::text("‹  Back").on_press(Msg::Show(Page::Home)));
        }
        layout = layout.push(content);
        if !self.notice.is_empty() {
            layout = layout.push(
                text::caption(&self.notice).wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
            )
        }
        let padding = [
            if compact {
                spacing.space_xxs
            } else {
                spacing.space_s
            },
            if narrow {
                spacing.space_xs
            } else {
                spacing.space_m
            },
        ];
        let page = widget::container(layout)
            .padding(padding)
            .width(Fill)
            .max_width(if wide { 800 } else { 480 });
        // Center the bounded page inside the viewport and scroll only on overflow.
        widget::container(widget::scrollable(page))
            .center(Fill)
            .into()
    }

    fn home(&self, wide: bool, compact: bool, narrow: bool, height: f32) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let pending = self.pending.as_ref().map(|p| p.connecting);
        let compact = compact || self.pending.as_ref().is_some_and(|p| p.question.is_some());
        let active = self.status.phase != Phase::Idle;
        let (label, art): (&str, &[u8]) = if let Some(connecting) = pending {
            (
                if connecting {
                    "Connecting"
                } else {
                    "Disconnecting"
                },
                include_bytes!("../assets/pending.svg"),
            )
        } else if active && self.status.phase != Phase::Connected {
            (
                match self.status.phase {
                    Phase::Connecting => "Connecting",
                    Phase::Reconnecting => "Reconnecting",
                    _ => "Disconnecting",
                },
                include_bytes!("../assets/pending.svg"),
            )
        } else if active {
            ("Connected", include_bytes!("../assets/online.svg"))
        } else {
            ("Not Connected", include_bytes!("../assets/offline.svg"))
        };
        let diameter = match (wide, compact) {
            (true, false) => 144,
            (true, true) if height < 300. => 56,
            (true, true) => 96,
            (false, true) => 40,
            (false, false) => 108,
        };
        let gap = if compact {
            spacing.space_xxs
        } else {
            spacing.space_s
        };
        let shield = widget::svg(widget::svg::Handle::from_memory(art.to_vec()))
            .width(diameter)
            .height(diameter);
        let p = &self.profile;
        let title = if compact || narrow || wide {
            text::title3(label)
        } else {
            text::title2(label)
        };
        let mut status = widget::column([])
            .align_x(Alignment::Center)
            .spacing(gap)
            .width(Fill);
        if compact && !wide {
            status = status.push(
                widget::row([])
                    .align_y(Alignment::Center)
                    .spacing(spacing.space_xs)
                    .push(shield)
                    .push(title),
            );
        } else {
            status = status.push(shield).push(title.align_x(Alignment::Center));
        }
        let mut col = widget::column([])
            .align_x(Alignment::Center)
            .spacing(gap)
            .width(Fill);
        if pending.is_some() {
            col = col.push(
                text::heading(if p.server.is_empty() {
                    "Current VPN session"
                } else {
                    &p.server
                })
                .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
            );
            if p.direct || p.automatic || (!p.gateway.is_empty() && p.gateway_label() != p.server) {
                col = col.push(
                    text::caption(p.gateway_label())
                        .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
                );
            }
        } else if active {
            let state = &self.status;
            let s = state.elapsed_secs;
            status = status.push(text::body(format!(
                "Active for  {:02}:{:02}:{:02}",
                s / 3600,
                s / 60 % 60,
                s % 60
            )));
            if !state.notice.is_empty() {
                col = col.push(
                    text::body(&state.notice).wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
                );
            }
            let traffic = format!(
                "{} received, {} sent",
                bytes(state.received_bytes),
                bytes(state.sent_bytes)
            );
            let details = [
                ("Gateway", state.gateway.clone()),
                ("Portal", state.portal.clone()),
                ("Transport", state.transport.clone()),
                ("Traffic", traffic),
            ];
            // The service hides these details from other users.
            for (name, value) in details
                .into_iter()
                .filter(|(_, value)| !value.is_empty() && !state.gateway.is_empty())
            {
                let value = text::heading(value)
                    .wrapping(iced::advanced::text::Wrapping::WordOrGlyph)
                    .width(Fill);
                if narrow {
                    col = col.push(
                        widget::column([])
                            .spacing(2)
                            .push(text::caption(name))
                            .push(value),
                    );
                } else {
                    col = col.push(
                        widget::row([])
                            .spacing(12)
                            .push(text::body(name))
                            .push(value.align_x(Alignment::End)),
                    );
                }
            }
        } else {
            col = col
                .push(
                    widget::row([])
                        .align_y(Alignment::Center)
                        .push(text::heading(if narrow {
                            "Server"
                        } else {
                            "Server address"
                        }))
                        .push(space::horizontal())
                        .push(widget::dropdown(
                            vec!["Portal", "Gateway"],
                            Some(p.direct as usize),
                            Msg::Mode,
                        )),
                )
                .push(
                    widget::text_input::text_input("vpn.example.com", &p.server)
                        .on_input(Msg::Server)
                        .on_submit(|_| Msg::Connect),
                );
            if !p.server.is_empty() && !p.valid() {
                col = col.push(text::caption(
                    "Enter a host name or IP address, optionally with a port.",
                ))
            }
            if !p.direct {
                let mut labels = vec!["Choose after sign-in".to_owned(), "Auto select".to_owned()];
                labels.extend(p.gateways.iter().map(|g| g.label.clone()));
                let selected = if p.automatic {
                    1
                } else if p.gateway.is_empty() {
                    0
                } else if let Some(i) = p.gateways.iter().position(|g| g.address == p.gateway) {
                    i + 2
                } else {
                    labels.push(p.gateway.clone());
                    labels.len() - 1
                };
                let preference =
                    widget::dropdown(labels, Some(selected), Msg::Preference).width(Fill);
                let label = text::heading("Gateway");
                if narrow {
                    col = col.push(
                        widget::column([])
                            .spacing(spacing.space_xxxs)
                            .push(label)
                            .push(preference),
                    );
                } else {
                    col = col.push(
                        widget::row([])
                            .align_y(Alignment::Center)
                            .spacing(spacing.space_xxs)
                            .push(label)
                            .push(preference),
                    );
                }
            }
        }
        let action = if pending.is_some() {
            "Cancel"
        } else if active {
            "Disconnect"
        } else {
            "Connect"
        };
        col = col.push(
            button::custom(widget::container(text::heading(action)).center_x(Fill))
                .width(Fill)
                .padding(if compact {
                    spacing.space_xxs
                } else {
                    spacing.space_xs
                })
                .class(if pending.is_some() || active {
                    cosmic::theme::Button::Standard
                } else {
                    cosmic::theme::Button::Suggested
                })
                .on_press_maybe(if let Some(connecting) = pending {
                    // A disconnect cannot be taken back.
                    connecting.then_some(Msg::Cancel)
                } else if active {
                    Some(Msg::Disconnect)
                } else {
                    p.valid().then_some(Msg::Connect)
                }),
        );
        let mut footer = widget::row([])
            .spacing(if narrow { 0 } else { spacing.space_xxs })
            .push(button::text("Options").on_press(Msg::Show(Page::Options)));
        if !active {
            footer = footer.push(button::text("Saved").on_press(Msg::Show(Page::Saved)));
        }
        let footer = footer.push(button::text("About").on_press(Msg::Show(Page::About)));
        if pending.is_none() {
            col = col.push(footer);
        }
        let mut home = widget::column([])
            .width(Fill)
            .spacing(gap)
            .align_x(Alignment::Center);
        if wide {
            home = home.push(
                widget::row([])
                    .align_y(Alignment::Center)
                    .spacing(spacing.space_m)
                    .push(status.width(iced::Length::FillPortion(2)))
                    .push(col.width(iced::Length::FillPortion(3))),
            );
        } else {
            home = home.push(status).push(col);
        }
        if let Some(pending) = &self.pending {
            home = home.push(self.progress(pending));
        }
        home.into()
    }
    /// The sign-in step in progress, with any question it asks.
    fn progress<'a>(&'a self, pending: &'a Pending) -> Element<'a, Msg> {
        let spacing = cosmic::theme::spacing();
        let wrap = iced::advanced::text::Wrapping::WordOrGlyph;
        let mut panel = widget::column([]).spacing(spacing.space_xxs).width(Fill);
        match &pending.question {
            None => {
                if !pending.stage.is_empty() {
                    panel = panel.push(
                        text::body(&pending.stage)
                            .wrapping(wrap)
                            .width(Fill)
                            .align_x(Alignment::Center),
                    );
                }
            }
            Some(Question::Fields {
                message,
                fields,
                values,
            }) => {
                if !message.is_empty() {
                    panel = panel.push(text::body(message).wrapping(wrap));
                }
                for (i, (field, value)) in fields.iter().zip(values).enumerate() {
                    let input = if field.hidden {
                        widget::text_input::secure_input(
                            &field.label,
                            &value.0,
                            Some(Msg::Reveal),
                            !self.reveal,
                        )
                    } else {
                        widget::text_input::text_input(&field.label, &value.0)
                    };
                    let last = i + 1 == fields.len();
                    panel = panel.push(text::heading(&field.label)).push(
                        input
                            .id(field_id(i))
                            .on_input(move |text| Msg::Input(i, Secret(text)))
                            .on_submit(move |_| if last { Msg::Submit } else { Msg::Next(i + 1) }),
                    );
                }
                let ready = values.iter().all(|value| !value.0.is_empty());
                panel = panel.push(
                    button::suggested("Sign in").on_press_maybe(ready.then_some(Msg::Submit)),
                );
            }
            Some(Question::Gateways(list)) => {
                panel = panel.push(text::heading("Choose a gateway"));
                for (i, gateway) in list.iter().enumerate() {
                    panel = panel.push(
                        button::custom(text::body(&gateway.label).wrapping(wrap))
                            .padding([spacing.space_xxs, spacing.space_s])
                            .width(Fill)
                            .class(cosmic::theme::Button::Standard)
                            .on_press(Msg::Choose(i)),
                    );
                }
            }
        }
        panel.into()
    }
    fn about(&self) -> Element<'_, Msg> {
        let version = concat!("Version ", env!("CARGO_PKG_VERSION"));
        let mut col = widget::column([])
            .spacing(18)
            .push(text::title2("GP Connect for COSMIC"))
            .push(text::body("An independent GlobalProtect client built with Rust, Iced and libcosmic. Uses OpenConnect and yuezk’s GlobalProtect-openconnect libraries."))
            .push(text::body("Closing this window leaves an established VPN running."))
            .push(text::body("This is free software under the GNU General Public License, version 3. It comes with no warranty."))
            .push(
                widget::mouse_area(text::caption(version)).on_press(Msg::Badge),
            );
        if self.badge >= BADGE_CLICKS {
            col = col.push(text::heading(
                "Officer Balls reporting for duty. This tunnel is under police protection.",
            ));
        }
        col.into()
    }
    fn options(&self, narrow: bool) -> Element<'_, Msg> {
        let p = &self.profile;
        let mut col = widget::column([])
            .spacing(cosmic::theme::spacing().space_s)
            .push(if narrow {
                text::title3("Options")
            } else {
                text::title2("Connection options")
            });
        col = col.push(
            widget::row([])
                .align_y(Alignment::Center)
                .spacing(8)
                .push(text::body("Show in system tray").width(Fill))
                .push(widget::toggler(self.tray_enabled).on_toggle(Msg::ToggleTray)),
        );
        if self.tray_enabled {
            col = col.push(text::caption(if self.tray_failed {
                "System tray unavailable. Check the COSMIC Status Area applet."
            } else if self.tray_tx.is_some() {
                "Closing hides the window. Use the tray menu to reopen or quit."
            } else {
                "Connecting to the system tray…"
            }));
        }
        if self.status.phase != Phase::Idle {
            return col
                .push(button::suggested("Done").on_press(Msg::Show(Page::Home)))
                .into();
        }
        if !p.direct {
            col = col.push(text::heading("Preferred gateway")).push(
                widget::text_input::text_input("Custom name or address", &p.gateway)
                    .on_input(Msg::Gateway),
            );
        }
        for (name, value, change) in [
            (
                "Use external browser",
                p.browser,
                Msg::Browser as fn(bool) -> Msg,
            ),
            ("Send HIP report", p.hip, Msg::Hip),
            ("Disable DTLS and ESP", p.tcp, Msg::Tcp),
        ] {
            col = col.push(
                widget::row([])
                    .align_y(Alignment::Center)
                    .push(text::body(name).width(Fill))
                    .push(widget::toggler(value).on_toggle(change)),
            );
        }
        col.push(text::caption("HIP shares device information with the VPN. Options are saved with this server when you connect."))
            .push(button::suggested("Done").on_press(Msg::Show(Page::Home))).into()
    }
    fn history(&self) -> Element<'_, Msg> {
        let mut col = widget::column([])
            .spacing(12)
            .push(text::title2("Saved servers"));
        if self.saved.is_empty() {
            col = col.push(text::body("Servers appear here when you connect."))
        }
        for (i, p) in self.saved.iter().enumerate() {
            col = col
                .push(
                    widget::row([])
                        .spacing(6)
                        .align_y(Alignment::Center)
                        .push(
                            button::custom(
                                text::body(&p.server)
                                    .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
                            )
                            .padding(8)
                            .width(Fill)
                            .class(cosmic::theme::Button::Standard)
                            .on_press(Msg::Select(i)),
                        )
                        .push(button::text("Forget").on_press(Msg::Forget(i))),
                )
                .push(
                    text::caption(p.gateway_label())
                        .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
                );
        }
        col.into()
    }
}

fn field_id(index: usize) -> widget::Id {
    widget::Id::new(format!("sign-in-{index}"))
}

fn focus_field(index: usize) -> app::Task<Msg> {
    widget::text_input::focus(field_id(index))
}

fn bytes(count: u64) -> String {
    let mut value = count as f64;
    for unit in ["B", "kB", "MB", "GB"] {
        if value < 1000. {
            return if unit == "B" {
                format!("{count} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1000.;
    }
    format!("{value:.1} TB")
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::Application;
    use iced::{
        Renderer,
        runtime::{UserInterface, core::renderer::Headless},
    };
    fn example() -> Connect {
        let mut app = Connect {
            core: Core::default(),
            page: Page::Home,
            profile: Profile {
                server: "vpn.example.com".into(),
                ..Default::default()
            },
            saved: vec![],
            status: Status::default(),
            pending: None,
            attempts: 0,
            reveal: false,
            badge: 0,
            notice: String::new(),
            can_save: false,
            tray_enabled: false,
            tray_tx: None,
            tray_failed: false,
            tray_status: None,
        };
        app.saved.push(app.profile.clone());
        app
    }
    #[test]
    fn close_and_restore_from_tray() {
        use iced::futures::{StreamExt, channel::mpsc, executor::block_on};
        use iced::runtime::{Action, task, window::Action as WindowAction};
        let first =
            |task: app::Task<Msg>| block_on(task::into_stream(task).unwrap().next()).unwrap();
        let mut app = example();
        let id = window::Id::unique();
        app.core.set_main_window_id(Some(id));
        assert!(matches!(first(app.update(Msg::Close(id))), Action::Exit));
        app.tray_enabled = true;
        let (tx, mut rx) = mpsc::unbounded();
        let _ = app.update(Msg::Tray(tray::Event::Ready(tx)));
        assert!(matches!(
            rx.try_recv(),
            Ok(tray::Command::Update(tray::Status::Offline))
        ));
        for event in [tray::Event::Open, tray::Event::Unavailable] {
            let id = app.core.main_window_id().unwrap();
            assert!(
                matches!(first(app.update(Msg::Close(id))),Action::Window(WindowAction::Close(i)) if id==i)
            );
            let _ = app.update(Msg::Closed(id));
            assert!(app.core.main_window_id().is_none());
            let Action::Window(WindowAction::Open(new_id, settings, _)) =
                first(app.update(Msg::Tray(event)))
            else {
                panic!("expected window")
            };
            assert!(app.core.main_window_is(new_id));
            assert_eq!(settings.max_size, Some(MAX_SIZE));
            assert!(!settings.exit_on_close_request);
        }
        let id = app.core.main_window_id().unwrap();
        assert!(matches!(first(app.update(Msg::Close(id))), Action::Exit));
    }

    fn gateways() -> Vec<Gateway> {
        ["London", "Paris"]
            .map(|name| Gateway {
                label: format!("{name} ({name}.example.com)"),
                address: format!("{name}.example.com"),
            })
            .into()
    }
    fn password() -> Event {
        Event::Fields {
            message: "Enter your credentials".into(),
            fields: vec![
                Field {
                    label: "Username".into(),
                    hidden: false,
                },
                Field {
                    label: "Password".into(),
                    hidden: true,
                },
            ],
        }
    }
    fn online() -> Status {
        Status {
            phase: Phase::Connected,
            portal: "vpn.example.com".into(),
            gateway: "London".into(),
            transport: "IPsec (ESP)".into(),
            elapsed_secs: 3725,
            received_bytes: 12_345_678,
            sent_bytes: 999,
            notice: String::new(),
        }
    }

    #[test]
    fn answers_questions_and_locks_other_actions() {
        let mut app = example();
        app.core.set_main_window_id(Some(window::Id::unique()));
        let (tx, mut answers) = unbounded_channel();
        let id = app.begin(true, Some(tx));
        let _ = app.update(Msg::Login(id, password()));
        let _ = app.update(Msg::Input(0, Secret("me".into())));
        let _ = app.update(Msg::Submit);
        assert!(answers.try_recv().is_err(), "the password is still empty");
        for msg in [
            Msg::Server("other".into()),
            Msg::Mode(1),
            Msg::Show(Page::Options),
            Msg::Hip(true),
            Msg::Forget(0),
            Msg::Input(9, Secret("x".into())),
        ] {
            let _ = app.update(msg);
        }
        assert_eq!(app.page, Page::Home);
        assert_eq!(app.profile, example().profile);
        let msg = Msg::Input(1, Secret("hunter2".into()));
        assert!(!format!("{msg:?}").contains("hunter2"));
        let _ = app.update(msg);
        let _ = app.update(Msg::Submit);
        let Ok(Answer::Fields(values)) = answers.try_recv() else {
            panic!("expected the typed values")
        };
        assert_eq!(values[1].0, "hunter2");

        let list = gateways();
        let _ = app.update(Msg::Login(id, Event::Gateways { list, choose: true }));
        let _ = app.update(Msg::Choose(1));
        let _ = app.update(Msg::Choose(0));
        assert!(matches!(answers.try_recv(), Ok(Answer::Gateway(1))));
        assert!(answers.try_recv().is_err(), "only the first click counts");
        assert_eq!(app.saved[0].gateway, "Paris.example.com");
        assert_eq!(app.saved[0].gateways.len(), 2);
    }

    #[test]
    fn late_events_do_not_affect_a_new_attempt() {
        let mut app = example();
        let old = app.begin(true, None);
        let token = app.pending.as_ref().unwrap().cancel.clone();
        let _ = app.update(Msg::Cancel);
        assert!(token.is_cancelled() && app.pending.is_none());
        let new = app.begin(true, None);
        let _ = app.update(Msg::Login(old, Event::Finished(Err("Cancelled".into()))));
        let _ = app.update(Msg::Settled(old, online()));
        assert!(app.pending.is_some() && app.notice.is_empty());
        let _ = app.update(Msg::Login(new, Event::Finished(Err("Bad password".into()))));
        assert!(app.pending.is_none());
        assert_eq!(app.notice, "Connection failed. Bad password");
    }

    #[test]
    fn status_reports_why_the_tunnel_ended() {
        let mut app = example();
        let _ = app.update(Msg::Status(online()));
        assert!(app.notice.is_empty());
        let _ = app.update(Msg::Status(Status {
            phase: Phase::Reconnecting,
            ..online()
        }));
        assert!(app.notice.is_empty());
        let ended = Status {
            notice: "The gateway ended the VPN session.".into(),
            ..Default::default()
        };
        let _ = app.update(Msg::Status(ended));
        assert_eq!(app.notice, "The gateway ended the VPN session.");
        // A requested disconnect is not news.
        let _ = app.update(Msg::Status(online()));
        let id = app.begin(false, None);
        let _ = app.update(Msg::Status(Status::default()));
        let _ = app.update(Msg::Disconnected(id, Ok(())));
        assert!(app.notice.is_empty() && app.pending.is_none());
    }

    #[test]
    fn traffic_units() {
        for (count, text) in [
            (0, "0 B"),
            (999, "999 B"),
            (1500, "1.5 kB"),
            (12_345_678, "12.3 MB"),
        ] {
            assert_eq!(bytes(count), text);
        }
    }

    #[test]
    fn reopening_window_does_not_store_titles() {
        let mut app = example();
        for _ in 0..3 {
            app.core.set_main_window_id(None);
            let _ = app.show_window();
            let id = app.core.main_window_id().unwrap();
            assert_eq!(app.title(id), "");
        }
    }

    #[derive(Default)]
    struct LayoutCheck {
        labels: Vec<String>,
        controls: Vec<iced::Rectangle>,
        page: Option<iced::Rectangle>,
    }
    impl iced::advanced::widget::Operation for LayoutCheck {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
            visit(self);
        }
        fn text(
            &mut self,
            _: Option<&iced::advanced::widget::Id>,
            _: iced::Rectangle,
            label: &str,
        ) {
            self.labels.push(label.into());
        }
        fn focusable(
            &mut self,
            _: Option<&iced::advanced::widget::Id>,
            bounds: iced::Rectangle,
            _: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            self.controls.push(bounds);
        }
        fn scrollable(
            &mut self,
            _: Option<&iced::advanced::widget::Id>,
            _: iced::Rectangle,
            content: iced::Rectangle,
            _: iced::Vector,
            _: &mut dyn iced::advanced::widget::operation::Scrollable,
        ) {
            // Iced visits nested scrollables first, then the outer page.
            self.page = Some(content);
        }
    }

    #[test]
    fn render_pages() {
        let mut renderer = iced::futures::executor::block_on(<Renderer as Headless>::new(
            iced::Font::DEFAULT,
            iced::Pixels(14.),
            Some("tiny-skia"),
        ))
        .unwrap();
        let mut app = example();
        // Include the minimum content area after window decorations and both sides of breakpoints.
        for (w, h) in [
            (380, 480),
            (280, 180),
            (280, 240),
            (320, 380),
            (360, 450),
            (599, 480),
            (600, 180),
            (760, 580),
            (760, 640),
        ] {
            for i in 0..11 {
                app.page = match i {
                    1 => Page::Options,
                    2 => Page::Saved,
                    3 | 10 => Page::About,
                    _ => Page::Home,
                };
                app.badge = if i == 10 { BADGE_CLICKS } else { 0 };
                app.status = if matches!(i, 4 | 9) {
                    online()
                } else {
                    Status::default()
                };
                if matches!(i, 5..=7 | 9) {
                    let id = app.begin(i != 9, None);
                    let list = gateways();
                    let _ = app.login_event(
                        id,
                        match i {
                            5 => password(),
                            6 => Event::Gateways { list, choose: true },
                            _ => Event::Stage("Contacting the portal…".into()),
                        },
                    );
                }
                if i == 8 {
                    app.notice = "Connection failed. Authentication failed.".into();
                }
                let size = Size::new(w as f32, h as f32);
                let view = app.view();
                let mut ui = UserInterface::build(view, size, Default::default(), &mut renderer);
                let theme = cosmic::theme::active();
                let style = iced::advanced::renderer::Style {
                    text_color: theme.cosmic().background(false).on.into(),
                    ..Default::default()
                };
                ui.draw(
                    &mut renderer,
                    &theme,
                    &style,
                    iced::mouse::Cursor::Unavailable,
                );
                let mut check = LayoutCheck::default();
                ui.operate(&renderer, &mut check);
                let page = check.page.unwrap();
                for b in check.controls {
                    assert!(
                        b.width > 0.
                            && b.height > 0.
                            && b.x >= 0.
                            && b.x + b.width <= size.width + 1.
                            && b.y + b.height <= page.y + page.height + 1.,
                        "{w}x{h} state {i}: {b:?} in {page:?}"
                    );
                }
                let has = |label: &str| check.labels.iter().any(|s| s == label);
                assert_eq!(has("Cancel"), app.pending.is_some());
                assert_eq!(has("Choose a gateway"), i == 6);
                assert_eq!(has("Paris (Paris.example.com)"), i == 6);
                assert_eq!(has("Sign in"), i == 5);
                assert_eq!(has("Contacting the portal…"), matches!(i, 7 | 9));
                assert_eq!(has("Connecting"), matches!(i, 5..=7));
                assert_eq!(has("Disconnecting"), i == 9);
                assert_eq!(has("Connected"), i == 4);
                assert_eq!(has("12.3 MB received, 999 B sent"), i == 4);
                assert_eq!(has("Connection failed. Authentication failed."), i == 8);
                assert_eq!(
                    check.labels.iter().any(|s| s.contains("Officer Balls")),
                    i == 10
                );
                let bytes = renderer.screenshot(
                    Size::new(w, h),
                    1.,
                    theme.cosmic().background(false).base.into(),
                );
                assert!(bytes.as_chunks::<4>().0.iter().any(|p| p != &bytes[..4]));
                drop(ui);
                app.pending = None;
                app.notice.clear();
                if let Some(dir) = std::env::var_os("GP_PREVIEW_DIR") {
                    std::fs::write(
                        std::path::PathBuf::from(dir).join(format!("{w}x{h}-{i}.rgba")),
                        bytes,
                    )
                    .unwrap();
                }
            }
        }
    }
}
