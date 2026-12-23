//! StatusNotifierItem for the COSMIC Status Area applet.
use cosmic::iced::{
    self,
    futures::{SinkExt, StreamExt, channel::mpsc},
};
use ksni::{TrayMethods, menu::StandardItem};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Offline,
    Connecting,
    Online,
    Disconnecting,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Offline => "Not connected",
            Self::Connecting => "Connecting…",
            Self::Online => "Connected",
            Self::Disconnecting => "Disconnecting…",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    Ready(mpsc::UnboundedSender<Command>),
    Unavailable,
    Open,
    Connect,
    Disconnect,
    Quit,
}

#[derive(Clone, Debug)]
pub enum Command {
    Update(Status),
    Action(Event),
}

struct Item {
    tx: mpsc::UnboundedSender<Command>,
    status: Status,
}

impl Item {
    fn send(&self, event: Event) {
        let _ = self.tx.unbounded_send(Command::Action(event));
    }
    fn entry(label: &str, event: Event) -> ksni::MenuItem<Self> {
        StandardItem {
            label: label.into(),
            activate: Box::new(move |item: &mut Self| item.send(event.clone())),
            ..Default::default()
        }
        .into()
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        env!("CARGO_PKG_NAME").into()
    }
    fn title(&self) -> String {
        "GP Connect".into()
    }
    fn icon_name(&self) -> String {
        match self.status {
            Status::Online => "network-vpn-symbolic",
            Status::Offline => "network-vpn-disconnected-symbolic",
            _ => "network-vpn-acquiring-symbolic",
        }
        .into()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.title(),
            description: self.status.label().into(),
            ..Default::default()
        }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Event::Open)
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let mut items = vec![
            StandardItem {
                label: self.status.label().into(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            Self::entry("Show GP Connect", Event::Open),
        ];
        match self.status {
            Status::Offline => items.push(Self::entry("Connect…", Event::Connect)),
            Status::Online => items.push(Self::entry("Disconnect…", Event::Disconnect)),
            _ => {}
        }
        items.push(ksni::MenuItem::Separator);
        items.push(Self::entry("Quit GP Connect", Event::Quit));
        items
    }
    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        self.send(Event::Unavailable);
        true
    }
    fn watcher_online(&self) {
        self.send(Event::Ready(self.tx.clone()));
    }
}

// Dropping an Iced subscription must also unregister its D-Bus item.
struct Service(ksni::Handle<Item>);
impl Drop for Service {
    fn drop(&mut self) {
        drop(self.0.shutdown());
    }
}

pub fn subscription() -> iced::Subscription<Event> {
    iced::Subscription::run(|| {
        iced::stream::channel(8, async |mut output| {
            let (tx, mut rx) = mpsc::unbounded();
            let item = Item {
                tx: tx.clone(),
                status: Status::Offline,
            };
            let Ok(handle) = item.spawn().await else {
                let _ = output.send(Event::Unavailable).await;
                return;
            };
            let service = Service(handle);
            if output.send(Event::Ready(tx)).await.is_err() {
                return;
            }
            while let Some(cmd) = rx.next().await {
                match cmd {
                    Command::Update(status) => {
                        if service
                            .0
                            .update(|item| item.status = status)
                            .await
                            .is_none()
                        {
                            let _ = output.send(Event::Unavailable).await;
                            break;
                        }
                    }
                    Command::Action(event) => {
                        if output.send(event).await.is_err() {
                            break;
                        }
                    }
                }
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;
    #[test]
    fn status_and_activation() {
        let (tx, mut rx) = mpsc::unbounded();
        let mut item = Item {
            tx,
            status: Status::Offline,
        };
        let offline = item.icon_name();
        item.status = Status::Online;
        assert_ne!(offline, item.icon_name());
        assert_eq!(item.tool_tip().description, "Connected");
        let menu = item.menu();
        let ksni::MenuItem::Standard(action) = &menu[2] else {
            panic!("expected disconnect action")
        };
        (action.activate)(&mut item);
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::Action(Event::Disconnect))
        ));
        item.activate(0, 0);
        assert!(matches!(rx.try_recv(), Ok(Command::Action(Event::Open))));
        assert!(item.watcher_offline(ksni::OfflineReason::No));
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::Action(Event::Unavailable))
        ));
    }
}
