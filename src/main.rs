mod gateway;
mod terminal;
mod tray;
mod vpn;
use cosmic::iced::window;
use cosmic::{
    Core, app,
    iced::{self, Alignment, Length::Fill, Size},
    prelude::*,
    widget::{self, button, space, text},
};
use std::time::{Duration, Instant};
use vpn::Profile;

const DEFAULT_SIZE: Size = Size::new(380., 540.);
const MIN_SIZE: Size = Size::new(280., 240.);
const MAX_SIZE: Size = Size::new(760., 640.);
const TITLE: &str = "GP Connect";
/// How long the tunnel interface may lag behind a successful command.
const SETTLE_TIME: Duration = Duration::from_secs(5);

fn main() -> cosmic::iced::Result {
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

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    Home,
    Options,
    Saved,
    About,
}
#[derive(Debug, Clone)]
enum Msg {
    Tick,
    Close(window::Id),
    Closed(window::Id),
    Tray(tray::Event),
    ToggleTray(bool),
    Input(terminal::Input),
    ToggleConsole,
    Cancel,
    Show(Page),
    Server(String),
    Mode(usize),
    Gateway(String),
    Preference(usize),
    Choose(usize),
    More(bool),
    Browser(bool),
    Hip(bool),
    Tcp(bool),
    Select(usize),
    Forget(usize),
    Connect,
    Disconnect,
}

struct Connect {
    core: Core,
    page: Page,
    profile: Profile,
    saved: Vec<Profile>,
    since: Option<Instant>,
    pending: Option<(terminal::Terminal, bool)>,
    /// When the pending command succeeded without the tunnel state matching yet.
    settling: Option<Instant>,
    expanded: bool,
    failed_output: Option<String>,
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
            Some((_, true)) => Status::Connecting,
            Some((_, false)) => Status::Disconnecting,
            None if self.since.is_some() => Status::Online,
            None => Status::Offline,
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
                if !connect || self.profile.valid() {
                    self.start(connect)
                }
                return app::Task::batch([self.show_window(), focus_console()]);
            }
        }
        app::Task::none()
    }
    fn persist(&mut self) {
        if !self.can_save || vpn::save(&self.saved).is_err() {
            self.notice = "Could not save profiles. Check your configuration file.".into();
        }
    }
    fn refresh(&mut self) {
        let online = vpn::active();
        if online && self.since.is_none() {
            self.since = Some(Instant::now());
            self.notice.clear();
            self.page = Page::Home;
        } else if !online && self.since.take().is_some() {
            self.notice = if matches!(self.pending, Some((_, false))) {
                String::new()
            } else {
                "VPN connection ended.".into()
            };
        }
        self.poll_command(online);
    }
    fn poll_command(&mut self, online: bool) {
        if let Some((terminal, connecting)) = &mut self.pending {
            match terminal.poll() {
                Ok(None) => {
                    if *connecting
                        && !self.profile.direct
                        && !self.profile.automatic
                        && self.profile.gateway.is_empty()
                    {
                        terminal.read_menu();
                    }
                    return;
                }
                Ok(Some(status)) if status.success() && online == *connecting => {}
                Ok(Some(status))
                    if status.success()
                        && self.settling.get_or_insert_with(Instant::now).elapsed()
                            < SETTLE_TIME =>
                {
                    return;
                }
                Ok(Some(status)) => {
                    let summary = match (status.success(), *connecting) {
                        (true, true) => "The command finished, but the VPN did not come up.",
                        (true, false) => "The command finished, but the VPN is still up.",
                        (false, true) => "Connection failed.",
                        (false, false) => "Disconnect failed.",
                    };
                    self.failed_output = Some(terminal.transcript());
                    self.notice = summary.into();
                    self.pending = None;
                    return;
                }
                Err(e) => {
                    self.fail(format!("Terminal error. {e}"));
                    return;
                }
            }
            if *connecting
                && online
                && self.profile.gateway.is_empty()
                && !self.profile.automatic
                && !self.profile.direct
            {
                let transcript = terminal.transcript();
                if let Some(gateway) = transcript.lines().find_map(|line| {
                    line.split_once("Connecting to the only available gateway: ")
                        .and_then(|(_, label)| gateway::Gateway::parse(label))
                }) {
                    self.profile.gateway = gateway.address.clone();
                    self.profile.gateways = vec![gateway];
                    self.save_profile();
                }
            }
            self.pending = None;
        }
    }
    fn fail(&mut self, notice: String) {
        self.failed_output = self.pending.as_ref().map(|(term, _)| term.transcript());
        self.notice = notice;
        self.cancel();
    }
    fn cancel(&mut self) {
        if let Some((terminal, _)) = self.pending.take() {
            terminal.cancel();
        }
    }
    fn save_profile(&mut self) {
        self.saved
            .retain(|p| p.server != self.profile.server || p.direct != self.profile.direct);
        self.saved.insert(0, self.profile.clone());
        self.persist();
    }
    fn gateway_action(&mut self, choice: Option<usize>, next: bool) {
        let Some((term, true)) = &mut self.pending else {
            return;
        };
        let Some(menu) = &term.menu else { return };
        let selected = choice.and_then(|i| menu.entries.get(i)).cloned();
        if choice.is_some() && selected.is_none() {
            return;
        }
        if !menu.previous && !menu.next {
            self.profile.gateways.clear();
        }
        for g in &menu.entries {
            if !self.profile.gateways.contains(g) {
                self.profile.gateways.push(g.clone());
            }
        }
        let result = match choice {
            Some(i) => term.choose(i),
            None => term.page(next),
        };
        if let Err(e) = result {
            self.fail(format!("Could not send gateway choice. {e}"));
        } else if let Some(g) = selected {
            self.profile.gateway = g.address;
            self.save_profile();
        }
    }
    fn begin(&mut self, child: terminal::Terminal, connect: bool) {
        self.page = Page::Home;
        self.expanded = true;
        self.settling = None;
        self.pending = Some((child, connect));
    }
    fn has_console(&self) -> bool {
        self.pending.is_some() || self.failed_output.is_some()
    }
    fn start(&mut self, connect: bool) {
        if self.pending.is_some() || connect == self.since.is_some() {
            return;
        }
        self.failed_output = None;
        self.notice.clear();
        self.profile.server = self.profile.server.trim().into();
        match vpn::launch(connect.then_some(&self.profile)) {
            Ok(child) => {
                self.begin(child, connect);
                if connect {
                    self.save_profile();
                }
            }
            Err(error) => self.notice = error,
        }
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
        let result = vpn::load();
        let can_save = result.is_ok();
        let saved = result.unwrap_or_default();
        let mut app = Self {
            core,
            page: Page::Home,
            profile: saved.first().cloned().unwrap_or_default(),
            saved,
            since: vpn::active().then(Instant::now),
            pending: None,
            settling: None,
            expanded: false,
            failed_output: None,
            can_save,
            tray_enabled: vpn::show_tray(),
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
        if self.has_console() && self.page == Page::Home && self.core.main_window_id().is_some() {
            let interactive =
                self.expanded && self.pending.as_ref().is_some_and(|(t, _)| t.menu.is_none());
            if interactive {
                subs.push(
                    iced::keyboard::listen()
                        .filter_map(terminal::Input::key)
                        .map(Msg::Input),
                );
            }
            subs.push(iced::keyboard::listen().filter_map(|event| {
                use iced::keyboard::{Event, Key, key::Named};
                match event {
                    Event::KeyPressed {
                        key: Key::Named(Named::F6),
                        repeat: false,
                        ..
                    } => Some(Msg::ToggleConsole),
                    _ => None,
                }
            }));
        }
        let interval = if self.pending.is_some() {
            Duration::from_millis(50)
        } else {
            Duration::from_secs(1)
        };
        subs.push(iced::time::every(interval).map(|_| Msg::Tick));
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
            Msg::Tick => self.refresh(),
            Msg::ToggleConsole => {
                if self.has_console() {
                    self.expanded = !self.expanded;
                    if self.expanded && self.pending.is_some() {
                        return focus_console();
                    }
                }
            }
            Msg::Cancel => self.cancel(),
            Msg::Input(input) => {
                if self.expanded
                    && self.settling.is_none()
                    && self.core.main_window_id().is_some()
                    && let Some((terminal, _)) = &mut self.pending
                    && let Err(e) = terminal.send(input)
                {
                    self.fail(format!("Could not write to terminal. {e}"));
                }
            }
            Msg::Choose(i) => {
                self.gateway_action(Some(i), false);
                return focus_console();
            }
            Msg::More(next) => self.gateway_action(None, next),
            _ if self.pending.is_some() => return app::Task::none(),
            Msg::ToggleTray(enabled) => {
                self.tray_enabled = enabled;
                self.tray_tx = None;
                self.tray_failed = false;
                self.tray_status = None;
                if vpn::save_tray(enabled).is_err() {
                    self.notice = "Could not save the system tray preference.".into();
                }
            }
            Msg::Show(page) => self.page = page,
            Msg::Connect => {
                self.start(true);
                return focus_console();
            }
            Msg::Disconnect => {
                self.start(false);
                return focus_console();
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
                self.failed_output = None;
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
                self.failed_output = None;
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
            Page::About => widget::column([]).spacing(18)
                .push(text::title2("GP Connect for COSMIC"))
                .push(text::body("An independent GlobalProtect client built with Rust, Iced and libcosmic. Uses yuezk’s gpclient and OpenConnect."))
                .push(text::body("Complete sign-in in the terminal. Closing this window leaves an established VPN running."))
                .push(text::body("Status follows the gpcosmic0 tunnel. The timer starts when this window detects the tunnel."))
                .push(text::caption(concat!("Version ", env!("CARGO_PKG_VERSION")))).into(),
        };
        let mut layout = widget::column([]).spacing(spacing.space_xs).width(Fill);
        if self.page != Page::Home {
            layout = layout.push(button::text("‹  Back").on_press(Msg::Show(Page::Home)));
        }
        layout = layout.push(content);
        if !self.notice.is_empty() && (self.page != Page::Home || !self.has_console()) {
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
        let pending = self.pending.as_ref().map(|(_, connecting)| *connecting);
        let compact = compact || self.has_console();
        let active = self.since.is_some();
        let (label, art): (&str, &[u8]) = if let Some(connecting) = pending {
            (
                if connecting {
                    "Connecting"
                } else {
                    "Disconnecting"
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
        } else if let Some(start) = self.since {
            let s = start.elapsed().as_secs();
            status = status.push(text::body(format!(
                "Active for  {:02}:{:02}:{:02}",
                s / 3600,
                s / 60 % 60,
                s % 60
            )));
            for (name, value) in [
                ("Gateway", p.gateway_label()),
                ("Server", p.server.as_str()),
            ] {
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
                .on_press_maybe(if pending.is_some() {
                    Some(Msg::Cancel)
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
        if self.has_console() {
            home = home.push(self.console(height));
        }
        home.into()
    }
    fn console(&self, height: f32) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let mut panel = widget::column([])
            .spacing(spacing.space_xxs)
            .align_x(Alignment::Center);
        if !self.notice.is_empty() {
            panel = panel.push(
                text::heading(&self.notice).wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
            );
        }
        let menu = self
            .pending
            .as_ref()
            .and_then(|(term, _)| term.menu.as_ref());
        if let Some(menu) = menu {
            panel = panel.push(gateway_panel(menu));
        }
        let header = widget::row([])
            .align_y(Alignment::Center)
            .push(text::heading(if self.expanded {
                "Hide console"
            } else {
                "Show console"
            }))
            .push(space::horizontal())
            .push(text::caption("F6"));
        panel = panel.push(
            button::custom(header)
                .id("console-toggle".into())
                .width(Fill)
                .padding([spacing.space_xxs, spacing.space_xs])
                .class(cosmic::theme::Button::Text)
                .on_press(Msg::ToggleConsole),
        );
        if self.expanded {
            let mut output = self
                .pending
                .as_ref()
                .map(|(term, _)| term.transcript())
                .or_else(|| self.failed_output.clone())
                .unwrap_or_default();
            let interactive = self.pending.is_some() && menu.is_none();
            if interactive {
                output.push('▏');
            }
            let log = widget::text(output)
                .font(iced::Font::MONOSPACE)
                .size(13)
                .wrapping(iced::advanced::text::Wrapping::WordOrGlyph)
                .width(Fill);
            let rows = if interactive {
                height * 0.32
            } else {
                height * 0.18
            };
            panel = panel.push(
                widget::container(
                    widget::scrollable(log)
                        .id("console-input")
                        .height(rows.clamp(72., 200.))
                        .anchor_bottom(),
                )
                .padding(spacing.space_xs)
                .width(Fill)
                .class(cosmic::theme::Container::Card),
            );
            if interactive {
                panel = panel.push(text::caption(
                    "Type here and press Enter. Passwords stay hidden.",
                ));
            }
        }
        panel.into()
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
        if self.since.is_some() {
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

/// Take focus away from buttons so Enter answers the prompt instead of pressing Cancel.
fn focus_console() -> app::Task<Msg> {
    iced::widget::operation::focus("console-input")
}

fn gateway_panel(menu: &gateway::Menu) -> Element<'static, Msg> {
    let spacing = cosmic::theme::spacing();
    let mut col = widget::column([])
        .spacing(spacing.space_xxs)
        .push(text::heading("Choose a gateway"));
    for (i, entry) in menu.entries.iter().enumerate() {
        col = col.push(
            button::custom(
                text::body(entry.label.clone())
                    .wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
            )
            .padding([spacing.space_xxs, spacing.space_s])
            .width(Fill)
            .class(cosmic::theme::Button::Standard)
            .on_press(Msg::Choose(i)),
        );
    }
    if menu.previous || menu.next {
        let mut actions = widget::row([]);
        if menu.previous {
            actions = actions.push(button::text("Previous").on_press(Msg::More(false)));
        }
        if menu.next {
            actions = actions
                .push(space::horizontal())
                .push(button::text("Next").on_press(Msg::More(true)));
        }
        col = col.push(actions);
    }
    col.into()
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
            since: None,
            pending: None,
            settling: None,
            expanded: false,
            failed_output: None,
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

    fn prompt(script: &str) -> terminal::Terminal {
        let mut term =
            terminal::Terminal::spawn(std::process::Command::new("/bin/sh").args(["-c", script]))
                .unwrap();
        for _ in 0..400 {
            assert!(term.poll().unwrap().is_none());
            if !term.transcript().is_empty() {
                return term;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        term.cancel();
        panic!("missing prompt");
    }

    #[test]
    fn collapse_preserves_prompt_and_failure() {
        let mut app = example();
        app.core.set_main_window_id(Some(window::Id::unique()));
        app.page = Page::Options;
        app.begin(prompt("stty -echo; printf 'Code: '; read -r code; test \"$code\" = ab && printf 'Rejected'; exit 1"), true);
        assert!(app.expanded);
        let input = |s| Msg::Input(terminal::Input::test(s));
        for msg in [
            input("a"),
            Msg::ToggleConsole,
            input("x"),
            Msg::Server("other".into()),
            Msg::Mode(1),
            Msg::Show(Page::Options),
            Msg::Hip(true),
            Msg::Forget(0),
        ] {
            let _ = app.update(msg);
        }
        assert_eq!(app.page, Page::Home);
        assert_eq!(app.profile, example().profile);
        assert_eq!(app.saved.len(), 1);
        assert!(!app.expanded);
        for msg in [Msg::ToggleConsole, input("b\r"), Msg::ToggleConsole] {
            let _ = app.update(msg);
        }
        for _ in 0..400 {
            app.poll_command(false);
            if app.pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.expanded);
        assert_eq!(app.failed_output.as_deref(), Some("Code: Rejected"));
        assert_eq!(app.notice, "Connection failed.");
        let _ = app.update(Msg::ToggleConsole);
        assert!(app.expanded);
        let _ = app.update(Msg::Server(String::new()));
        assert!(!app.has_console());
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

    #[test]
    fn success_waits_for_tunnel_state() {
        for connect in [true, false] {
            for settles in [true, false] {
                let mut app = example();
                app.begin(prompt("printf Ready; sleep 0.1"), connect);
                for _ in 0..400 {
                    app.poll_command(!connect);
                    if app.settling.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(app.settling.is_some() && app.pending.is_some());
                assert!(app.failed_output.is_none() && app.notice.is_empty());
                if settles {
                    app.poll_command(connect);
                } else {
                    app.settling = Instant::now().checked_sub(SETTLE_TIME);
                    app.poll_command(!connect);
                }
                assert!(app.pending.is_none());
                assert_eq!(app.failed_output.is_none(), settles);
                assert_eq!(app.notice.is_empty(), settles);
            }
        }
    }

    #[test]
    fn gateway_choice_works_with_console_hidden() {
        let mut app = example();
        let term = prompt(
            r#"printf '? Which gateway do you want to connect to?\n> London (vpn.example.com)\n  Paris (vpn.example.com)\n↑↓ to move, enter to select, type to filter\n'; read -r choice; test "$choice" = j"#,
        );
        app.begin(term, true);
        let _ = app.update(Msg::ToggleConsole);
        for _ in 0..400 {
            app.poll_command(false);
            if app.pending.as_ref().unwrap().0.menu.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = app.update(Msg::Choose(1));
        assert_eq!(app.profile.gateway, "vpn.example.com");
        assert_eq!(app.saved[0].gateways.len(), 2);
        assert!(!app.expanded);
        for _ in 0..400 {
            app.poll_command(true);
            if app.pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.has_console());
        app.begin(prompt("printf Ready; read -r answer"), false);
        assert!(app.expanded);
        let _ = app.update(Msg::Cancel);
        assert!(!app.has_console());
    }

    #[derive(Default)]
    struct LayoutCheck {
        labels: Vec<String>,
        controls: Vec<iced::Rectangle>,
        toggle: Option<iced::Rectangle>,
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
            id: Option<&iced::advanced::widget::Id>,
            bounds: iced::Rectangle,
            _: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            if id == Some(&"console-toggle".into()) {
                self.toggle = Some(bounds);
            }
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
        let menu = "? Which gateway do you want to connect to?\n> London (vpn.example.com)\n  Paris (vpn.example.com)\n↑↓ to move, enter to select, type to filter";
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
                    3 => Page::About,
                    _ => Page::Home,
                };
                app.since = matches!(i, 4 | 9).then(Instant::now);
                app.profile.gateway = if app.since.is_some() {
                    "vpn.example.com".into()
                } else {
                    String::new()
                };
                if matches!(i, 5..=7 | 9) {
                    let mut term = if i == 6 {
                        prompt("printf 'Sign-in complete. Select a gateway.'; read -r answer")
                    } else {
                        prompt("printf 'Password: '; read -r answer")
                    };
                    term.menu = (i == 6).then(|| gateway::Menu::parse(menu, false).unwrap());
                    app.begin(term, i != 9);
                }
                if matches!(i, 8 | 10) {
                    app.failed_output = Some("Authentication failed. Please try again.".into());
                    app.notice = "Connection failed.".into();
                    app.expanded = i == 8;
                }
                if i == 7 {
                    let _ = app.update(Msg::ToggleConsole);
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
                if i >= 5 {
                    assert!(has(if app.expanded {
                        "Hide console"
                    } else {
                        "Show console"
                    }));
                    assert_eq!(has("Cancel"), app.pending.is_some());
                    assert_eq!(has("Choose a gateway"), i == 6);
                    assert_eq!(has("Connection failed."), matches!(i, 8 | 10));
                    assert_eq!(has("Disconnecting"), i == 9);
                    assert_eq!(has("Connecting"), matches!(i, 5..=7));
                    assert_eq!(
                        check.labels.iter().any(|s| s.contains("Password:")),
                        matches!(i, 5 | 9)
                    );
                    assert_eq!(
                        check
                            .labels
                            .iter()
                            .any(|s| s.contains("Authentication failed")),
                        i == 8
                    );
                }
                let bytes = renderer.screenshot(
                    Size::new(w, h),
                    1.,
                    theme.cosmic().background(false).base.into(),
                );
                assert!(bytes.as_chunks::<4>().0.iter().any(|p| p != &bytes[..4]));
                if (w, h) == (380, 480) && matches!(i, 5 | 7) {
                    use iced::{Event, keyboard, mouse};
                    use keyboard::{
                        Key,
                        key::{Code, Named, Physical},
                    };
                    let mut messages = Vec::new();
                    let bounds = check.toggle.unwrap();
                    let click = [
                        mouse::Event::ButtonPressed(mouse::Button::Left),
                        mouse::Event::ButtonReleased(mouse::Button::Left),
                    ]
                    .map(Event::Mouse);
                    let _ = ui.update(
                        &click,
                        mouse::Cursor::Available(bounds.center()),
                        &mut renderer,
                        &mut iced::advanced::clipboard::Null,
                        &mut messages,
                    );
                    assert!(matches!(messages.as_slice(), [Msg::ToggleConsole]));
                    messages.clear();
                    ui.operate(
                        &renderer,
                        &mut iced::advanced::widget::operation::focusable::focus(
                            "console-toggle".into(),
                        ),
                    );
                    let enter = keyboard::Event::KeyPressed {
                        key: Key::Named(Named::Enter),
                        modified_key: Key::Named(Named::Enter),
                        physical_key: Physical::Code(Code::Enter),
                        location: keyboard::Location::Standard,
                        modifiers: keyboard::Modifiers::empty(),
                        text: None,
                        repeat: false,
                    };
                    let (_, statuses) = ui.update(
                        &[Event::Keyboard(enter)],
                        mouse::Cursor::Unavailable,
                        &mut renderer,
                        &mut iced::advanced::clipboard::Null,
                        &mut messages,
                    );
                    assert!(matches!(messages.as_slice(), [Msg::ToggleConsole]));
                    assert_eq!(statuses, [iced::event::Status::Captured]);
                }
                drop(ui);
                if let Some((term, _)) = app.pending.take() {
                    term.cancel().join().unwrap().unwrap();
                }
                app.failed_output = None;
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
