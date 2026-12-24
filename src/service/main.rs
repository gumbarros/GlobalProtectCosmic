//! Root service that owns the VPN tunnel. It is started on demand by D-Bus and
//! exits when there is no tunnel. Callers are checked with polkit.
mod tunnel;

use futures_util::StreamExt;
use gp_connect::protocol::{BUS_NAME, PATH, Phase, Request, Status};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::signal::unix::{SignalKind, signal};
use tunnel::Tunnel;
use zbus::{
    Connection,
    fdo::DBusProxy,
    message::Header,
    names::{BusName, UniqueName},
    zvariant::Value,
};

const POLKIT_ACTION: &str = "io.github.gumbarros.GlobalProtectCosmic.manage";
const IDLE_EXIT: Duration = Duration::from_secs(60);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "io.github.gumbarros.GlobalProtectCosmic1.Error")]
enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotAuthorized(String),
    Busy(String),
    InvalidRequest(String),
    Failed(String),
}
impl From<zbus::fdo::Error> for Error {
    fn from(error: zbus::fdo::Error) -> Self {
        Self::ZBus(error.into())
    }
}

#[derive(Default)]
struct State {
    tunnel: Option<Arc<Tunnel>>,
    /// Who owned the last tunnel, and why it ended without being asked to.
    ended: Option<(u32, String)>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    calls: AtomicUsize,
    last_poll: Mutex<Option<Instant>>,
}

impl Shared {
    fn tunnel(&self) -> Option<Arc<Tunnel>> {
        self.state.lock().unwrap().tunnel.clone()
    }
    fn busy(&self) -> bool {
        self.calls.load(Ordering::SeqCst) > 0 || self.tunnel().is_some()
    }
}

/// Keeps the service alive while a call waits for the user.
struct Call(Arc<Shared>);
impl Call {
    fn new(shared: &Arc<Shared>) -> Self {
        shared.calls.fetch_add(1, Ordering::SeqCst);
        Self(shared.clone())
    }
}
impl Drop for Call {
    fn drop(&mut self) {
        self.0.calls.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Service(Arc<Shared>);

#[zbus::interface(name = "io.github.gumbarros.GlobalProtectCosmic1")]
impl Service {
    /// Returns once the tunnel is up. The attempt stops if the caller disappears first.
    async fn connect(
        &self,
        request: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let _call = Call::new(&self.0);
        let request: Request = serde_json::from_str(&request)
            .map_err(|_| Error::InvalidRequest("The app and its service do not match.".into()))?;
        request
            .validate()
            .map_err(|e| Error::InvalidRequest(e.into()))?;
        let (caller, uid) = caller(connection, &header).await?;

        let bus = DBusProxy::new(connection).await?;
        let mut changes = bus
            .receive_name_owner_changed_with_args(&[(0, caller.as_str())])
            .await?;
        // The caller may have left before the subscription started.
        if !bus.name_has_owner(BusName::from(caller.clone())).await? {
            return Err(Error::Failed("Cancelled.".into()));
        }
        tokio::select! {
            biased;
            _ = changes.next() => return Err(Error::Failed("Cancelled.".into())),
            result = authorize(connection, &caller) => result?,
        }

        let tunnel = {
            let mut state = self.0.state.lock().unwrap();
            if state.tunnel.is_some() {
                return Err(Error::Busy("A VPN session is already active.".into()));
            }
            let tunnel = Arc::new(Tunnel::new(uid, &request));
            state.ended = None;
            state.tunnel = Some(tunnel.clone());
            tunnel
        };
        let (up, established) = tokio::sync::oneshot::channel();
        let shared = self.0.clone();
        let worker = tunnel.clone();
        let mut finished = tokio::spawn(async move {
            // A panic must not leave the service permanently busy.
            let run = tokio::spawn({
                let worker = worker.clone();
                async move { worker.run(request, up).await }
            });
            let result = run
                .await
                .unwrap_or_else(|_| Err("The VPN worker stopped unexpectedly.".into()));
            let mut state = shared.state.lock().unwrap();
            state.tunnel = None;
            if worker.was_up() {
                state.ended = result.clone().err().map(|reason| (worker.owner, reason));
            }
            drop(state);
            worker.done.cancel();
            result
        });
        tokio::select! {
            biased;
            Ok(()) = established => return Ok(()),
            result = &mut finished => return result
                .unwrap_or_else(|e| Err(e.to_string()))
                .and(Err("The VPN tunnel closed before it was ready.".into()))
                .map_err(Error::Failed),
            _ = changes.next() => tunnel.cancel.cancel(),
        }
        let _ = finished.await;
        Err(Error::Failed("Cancelled.".into()))
    }

    async fn disconnect(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let _call = Call::new(&self.0);
        let Some(tunnel) = self.0.tunnel() else {
            return Ok(());
        };
        let (caller, uid) = caller(connection, &header).await?;
        if uid != tunnel.owner {
            authorize(connection, &caller).await?;
        }
        tunnel.cancel.cancel();
        tokio::time::timeout(STOP_TIMEOUT, tunnel.done.cancelled())
            .await
            .map_err(|_| Error::Failed("The VPN is taking too long to stop.".into()))
    }

    /// Other users only learn that a tunnel exists, not where it goes.
    async fn status(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<String, Error> {
        let (_, uid) = caller(connection, &header).await?;
        let (tunnel, ended) = {
            let state = self.0.state.lock().unwrap();
            (state.tunnel.clone(), state.ended.clone())
        };
        let status = match tunnel {
            Some(tunnel) => {
                *self.0.last_poll.lock().unwrap() = Some(Instant::now());
                let status = tunnel.status();
                if uid == tunnel.owner {
                    status
                } else {
                    Status {
                        phase: status.phase,
                        elapsed_secs: status.elapsed_secs,
                        ..Default::default()
                    }
                }
            }
            None => Status {
                phase: Phase::Idle,
                notice: ended
                    .filter(|(owner, _)| *owner == uid)
                    .map(|(_, reason)| reason)
                    .unwrap_or_default(),
                ..Default::default()
            },
        };
        Ok(serde_json::to_string(&status).expect("status is serializable"))
    }
}

async fn caller(
    connection: &Connection,
    header: &Header<'_>,
) -> Result<(UniqueName<'static>, u32), Error> {
    let sender = header
        .sender()
        .ok_or_else(|| Error::NotAuthorized("Unknown caller.".into()))?
        .to_owned();
    let uid = DBusProxy::new(connection)
        .await?
        .get_connection_unix_user(BusName::from(sender.clone()))
        .await?;
    Ok((sender, uid))
}

async fn authorize(connection: &Connection, caller: &UniqueName<'_>) -> Result<(), Error> {
    const ALLOW_USER_INTERACTION: u32 = 1;
    let subject = (
        "system-bus-name",
        HashMap::from([("name", Value::from(caller.as_str()))]),
    );
    let reply = connection
        .call_method(
            Some("org.freedesktop.PolicyKit1"),
            "/org/freedesktop/PolicyKit1/Authority",
            Some("org.freedesktop.PolicyKit1.Authority"),
            "CheckAuthorization",
            &(
                subject,
                POLKIT_ACTION,
                HashMap::<&str, &str>::new(),
                ALLOW_USER_INTERACTION,
                "",
            ),
        )
        .await?;
    let (allowed, _, _): (bool, bool, HashMap<String, String>) = reply.body().deserialize()?;
    if allowed {
        Ok(())
    } else {
        Err(Error::NotAuthorized(
            "Administrator permission was not granted.".into(),
        ))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp(None)
        .init();
    let shared = Arc::new(Shared::default());
    let connection = zbus::connection::Builder::system()?
        .serve_at(PATH, Service(shared.clone()))?
        .name(BUS_NAME)?
        .build()
        .await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut idle_since = Instant::now();
    loop {
        tokio::select! {
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
        if let Some(tunnel) = shared.tunnel() {
            // Collect traffic counters only while an app is showing them.
            let watched = shared
                .last_poll
                .lock()
                .unwrap()
                .is_some_and(|poll| poll.elapsed() < Duration::from_secs(10));
            tunnel.count_traffic(watched);
        }
        if shared.busy() {
            idle_since = Instant::now();
        } else if idle_since.elapsed() >= IDLE_EXIT {
            // Refuse new calls first, then check that none arrived meanwhile.
            connection.release_name(BUS_NAME).await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
            if !shared.busy() {
                return Ok(());
            }
            connection.request_name(BUS_NAME).await?;
            idle_since = Instant::now();
        }
    }
    if let Some(tunnel) = shared.tunnel() {
        tunnel.cancel.cancel();
        // Restoring routes and DNS matters more than a quick exit. systemd sets the limit.
        tunnel.done.cancelled().await;
    }
    Ok(())
}
