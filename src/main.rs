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
        let title = self.set_window_title("GP Connect".into(), id);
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
                return self.show_window();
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
                Ok(Some(_)) => {
                    let summary = if *connecting {
                        "Connection failed."
                    } else {
                        "Disconnect failed."
                    };
                    let log = terminal.transcript();
                    let lines: Vec<_> = log.lines().collect();
                    let tail = lines[lines.len().saturating_sub(5)..].join("\n");
                    self.notice = format!("{summary}\n{tail}");
                }
                Err(e) => {
                    self.notice = format!("Terminal error. {e}");
                    self.cancel();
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
            self.cancel();
            self.notice = format!("Could not send gateway choice. {e}");
        } else if let Some(g) = selected {
            self.profile.gateway = g.address;
            self.save_profile();
        }
    }
    fn start(&mut self, connect: bool) {
        if self.pending.is_some() || connect == self.since.is_some() {
            return;
        }
        self.notice.clear();
        self.profile.server = self.profile.server.trim().into();
        match vpn::launch(connect.then_some(&self.profile)) {
            Ok(child) => {
                self.pending = Some((child, connect));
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
        app.set_header_title("GP Connect".into());
        let task = app
            .core
            .main_window_id()
            .map(|id| app.set_window_title("GP Connect".into(), id))
            .unwrap_or_default();
        (app, task)
    }
    fn subscription(&self) -> iced::Subscription<Msg> {
        let mut subs = vec![window::close_requests().map(Msg::Close)];
        if self.tray_enabled {
            subs.push(tray::subscription().map(Msg::Tray));
        }
        let interval = if let Some((term, _)) = &self.pending {
            if term.menu.is_none() && self.core.main_window_id().is_some() {
                subs.push(
                    iced::keyboard::listen()
                        .filter_map(terminal::Input::key)
                        .map(Msg::Input),
                );
            }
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
            Msg::ToggleTray(enabled) => {
                self.tray_enabled = enabled;
                self.tray_tx = None;
                self.tray_failed = false;
                self.tray_status = None;
                if vpn::save_tray(enabled).is_err() {
                    self.notice = "Could not save the system tray preference.".into();
                }
            }
            Msg::Tray(event) => {
                let task = self.tray_event(event);
                self.sync_tray();
                return task;
            }
            Msg::Tick => self.refresh(),
            Msg::Cancel => self.cancel(),
            Msg::Input(input) => {
                if let Some((terminal, _)) = &mut self.pending
                    && let Err(e) = terminal.send(input)
                {
                    self.cancel();
                    self.notice = format!("Could not write to terminal. {e}");
                }
            }
            Msg::Show(page) => self.page = page,
            Msg::Connect => self.start(true),
            Msg::Disconnect => self.start(false),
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
            Msg::Choose(i) => self.gateway_action(Some(i), false),
            Msg::More(next) => self.gateway_action(None, next),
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
        if let Some((terminal, connecting)) = &self.pending {
            if let Some(menu) = &terminal.menu {
                return gateway_panel(menu);
            }
            return terminal_panel(*connecting, terminal.transcript(), size);
        }
        let wide = self.page == Page::Home && size.width >= 600.;
        let narrow = size.width < 360.;
        let compact = size.height < 450.;
        let content = match self.page {
            Page::Home => self.home(wide, compact, narrow),
            Page::Options => self.options(narrow),
            Page::Saved => self.history(),
            Page::About => widget::column([]).spacing(18)
                .push(text::title2("GP Connect for COSMIC"))
                .push(text::body("An independent GlobalProtect client built with Rust, Iced and libcosmic. Uses yuezk’s gpclient and OpenConnect."))
                .push(text::body("Complete sign-in in the terminal. Closing this window leaves an established VPN running."))
                .push(text::body("Status follows the gpcosmic0 tunnel. The timer starts when this window detects the tunnel."))
                .push(text::caption(concat!("Version ", env!("CARGO_PKG_VERSION")))).into(),
        };
        let mut layout = widget::column([]).spacing(12).width(Fill);
        if self.page != Page::Home {
            layout = layout.push(button::text("‹  Back").on_press(Msg::Show(Page::Home)));
        }
        layout = layout.push(content);
        if !self.notice.is_empty() {
            layout = layout.push(
                text::caption(&self.notice).wrapping(iced::advanced::text::Wrapping::WordOrGlyph),
            )
        }
        let padding = [if compact { 8 } else { 16 }, if narrow { 12 } else { 22 }];
        let page = widget::container(layout)
            .padding(padding)
            .width(Fill)
            .max_width(if wide { 800 } else { 480 });
        // Center the bounded page inside the viewport and scroll only on overflow.
        widget::container(widget::scrollable(page))
            .center(Fill)
            .into()
    }

    fn home(&self, wide: bool, compact: bool, narrow: bool) -> Element<'_, Msg> {
        let active = self.since.is_some();
        let (label, art): (&str, &[u8]) = if active {
            ("Connected", include_bytes!("../assets/online.svg"))
        } else {
            ("Not Connected", include_bytes!("../assets/offline.svg"))
        };
        let diameter = match (wide, compact) {
            (true, false) => 144,
            (true, true) => 96,
            (false, true) => 56,
            (false, false) => 108,
        };
        let gap = if compact { 6 } else { 14 };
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
            .width(Fill)
            .push(shield)
            .push(title.align_x(Alignment::Center));
        let mut col = widget::column([])
            .align_x(Alignment::Center)
            .spacing(gap)
            .width(Fill);
        if let Some(start) = self.since {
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
                col = col.push(
                    widget::row([])
                        .align_y(Alignment::Center)
                        .spacing(8)
                        .push(text::heading("Gateway"))
                        .push(
                            widget::dropdown(labels, Some(selected), Msg::Preference).width(Fill),
                        ),
                );
            }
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
        }
        let action = if active { "Disconnect" } else { "Connect" };
        col = col.push(
            button::custom(widget::container(text::heading(action)).center_x(Fill))
                .width(Fill)
                .padding(12)
                .class(if active {
                    cosmic::theme::Button::Standard
                } else {
                    cosmic::theme::Button::Suggested
                })
                .on_press_maybe(if active {
                    Some(Msg::Disconnect)
                } else {
                    p.valid().then_some(Msg::Connect)
                }),
        );
        let mut footer = widget::row([]).spacing(if narrow { 0 } else { 6 });
        footer = footer.push(button::text("Options").on_press(Msg::Show(Page::Options)));
        if !active {
            footer = footer.push(button::text("Saved").on_press(Msg::Show(Page::Saved)));
        }
        let controls =
            col.push(footer.push(button::text("About").on_press(Msg::Show(Page::About))));
        if wide {
            widget::row([])
                .align_y(Alignment::Center)
                .spacing(28)
                .push(status.width(iced::Length::FillPortion(2)))
                .push(controls.width(iced::Length::FillPortion(3)))
                .into()
        } else {
            widget::column([])
                .spacing(gap)
                .push(status)
                .push(controls)
                .into()
        }
    }
    fn options(&self, narrow: bool) -> Element<'_, Msg> {
        let p = &self.profile;
        let mut col = widget::column([]).spacing(16).push(if narrow {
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

fn gateway_panel(menu: &gateway::Menu) -> Element<'static, Msg> {
    let labels: Vec<_> = menu.entries.iter().map(|g| g.label.clone()).collect();
    let mut col = widget::column([])
        .spacing(16)
        .push(text::title3("Choose a gateway"))
        .push(
            widget::dropdown(labels, None, Msg::Choose)
                .placeholder("Select to connect")
                .width(Fill),
        );
    let mut actions = widget::row([])
        .align_y(Alignment::Center)
        .push(button::text("Cancel").on_press(Msg::Cancel))
        .push(space::horizontal());
    if menu.previous {
        actions = actions.push(button::text("Previous").on_press(Msg::More(false)))
    }
    if menu.next {
        actions = actions.push(button::text("Next").on_press(Msg::More(true)))
    }
    col = col.push(actions);
    widget::container(widget::scrollable(
        widget::container(col)
            .padding(12)
            .width(Fill)
            .max_width(480),
    ))
    .center(Fill)
    .into()
}

fn terminal_panel(connecting: bool, mut output: String, size: Size) -> Element<'static, Msg> {
    let compact = size.height < 320.;
    let label = if connecting {
        "Connecting…"
    } else {
        "Disconnecting…"
    };
    let icon = widget::svg(widget::svg::Handle::from_memory(
        include_bytes!("../assets/pending.svg").as_slice(),
    ))
    .width(32)
    .height(32);
    let header = widget::row([])
        .spacing(8)
        .align_y(Alignment::Center)
        .push(icon)
        .push(text::heading(label))
        .push(space::horizontal())
        .push(button::standard("Cancel").on_press(Msg::Cancel));
    output.push('▏');
    let log = widget::text(output)
        .font(iced::Font::MONOSPACE)
        .size(13)
        .wrapping(iced::advanced::text::Wrapping::WordOrGlyph)
        .width(Fill);
    let panel = widget::container(widget::scrollable(log).height(Fill).anchor_bottom())
        .padding(12)
        .width(Fill)
        .height(Fill)
        .class(cosmic::theme::Container::Card);
    let content = widget::column([])
        .spacing(if compact { 6 } else { 12 })
        .push(header)
        .push(panel)
        .push(text::caption(
            "Type here and press Enter. Passwords stay hidden.",
        ));
    widget::container(
        widget::container(content)
            .padding(if compact { 8 } else { 16 })
            .width(Fill)
            .height(Fill)
            .max_width(840)
            .max_height(650),
    )
    .center(Fill)
    .into()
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

    #[test]
    fn render_pages() {
        let mut renderer = iced::futures::executor::block_on(<Renderer as Headless>::new(
            iced::Font::DEFAULT,
            iced::Pixels(14.),
            Some("tiny-skia"),
        ))
        .unwrap();
        let mut app = example();
        for (w, h) in [(380, 480), (280, 190), (320, 380), (600, 260), (760, 580)] {
            app.since = None;
            for (i, page) in [
                Page::Home,
                Page::Options,
                Page::Saved,
                Page::About,
                Page::Home,
                Page::Home,
                Page::Home,
            ]
            .into_iter()
            .enumerate()
            {
                app.page = page;
                if i == 0 {
                    app.profile.gateway.clear();
                }
                if i == 4 {
                    app.profile.gateway = "lon.example".into();
                    app.since = Some(Instant::now());
                }
                let size = Size::new(w as f32, h as f32);
                let view = if i == 6 {
                    gateway_panel(&gateway::Menu::parse("? Which gateway do you want to connect to?\n> London (lon.example)\n  Paris (par.example)\n↑↓ to move, enter to select, type to filter",false).unwrap())
                } else if i == 5 {
                    terminal_panel(true, "[sudo] password for user: ".into(), size)
                } else {
                    app.view()
                };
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
                let bytes = renderer.screenshot(
                    Size::new(w, h),
                    1.,
                    theme.cosmic().background(false).base.into(),
                );
                assert!(bytes.as_chunks::<4>().0.iter().any(|p| p != &bytes[..4]));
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
