//! One OpenConnect tunnel, from start to cleanup.
use gp_connect::protocol::{Identity, Phase, Request, Status};
use gpapi::{
    gateway::{GatewayLoginClient, SessionContext, SessionExtensionAuth, extend_session},
    gp_params::GpParams,
    os_profile::{ClientOs, OsProfile, desktop},
    session::{SessionInfo, SessionRequestArgs, SessionWarning, desktop::tunnel::TunnelPhase},
};
use gptunnel::TunnelMonitor;
use openconnect::{HipSource, Vpn, VpnSessionInfo};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const INTERFACE: &str = "gpcosmic0";
const JOURNAL: &str = "Details: journalctl -u globalprotect-cosmic";

pub struct Tunnel {
    pub owner: u32,
    pub cancel: CancellationToken,
    pub done: CancellationToken,
    portal: String,
    label: String,
    up: AtomicBool,
    monitor: OnceLock<Arc<TunnelMonitor>>,
    notice: Mutex<String>,
}

impl Tunnel {
    pub fn new(owner: u32, request: &Request) -> Self {
        Self {
            owner,
            cancel: CancellationToken::new(),
            done: CancellationToken::new(),
            portal: request.portal.clone(),
            label: request.label.clone(),
            up: AtomicBool::new(false),
            monitor: OnceLock::new(),
            notice: Mutex::default(),
        }
    }

    pub fn was_up(&self) -> bool {
        self.up.load(Ordering::SeqCst)
    }

    pub fn count_traffic(&self, enabled: bool) {
        if let Some(monitor) = self.monitor.get() {
            monitor.set_statistics_enabled(enabled);
        }
    }

    pub fn status(&self) -> Status {
        self.count_traffic(true);
        let mut status = Status {
            phase: Phase::Connecting,
            portal: self.portal.clone(),
            gateway: self.label.clone(),
            notice: self.notice.lock().unwrap().clone(),
            ..Default::default()
        };
        if self.was_up()
            && let Some(monitor) = self.monitor.get()
        {
            let state = monitor.state();
            status.phase = match state.phase {
                TunnelPhase::Reconnecting => Phase::Reconnecting,
                TunnelPhase::Ended => Phase::Disconnecting,
                _ => Phase::Connected,
            };
            status.elapsed_secs = state.elapsed_ms / 1000;
            if state.transport.is_active() {
                status.transport = state.transport.label().into();
            }
            if let Some(sample) = monitor.statistics().view().and_then(|v| v.sample.as_ref()) {
                status.received_bytes = sample.received_bytes;
                status.sent_bytes = sample.sent_bytes;
            }
        }
        if self.cancel.is_cancelled() {
            status.phase = Phase::Disconnecting;
        }
        status
    }

    /// Runs until the tunnel ends. An error means it ended without being asked to.
    pub async fn run(
        self: Arc<Self>,
        request: Request,
        up: oneshot::Sender<()>,
    ) -> Result<(), String> {
        if Path::new("/sys/class/net").join(INTERFACE).exists() {
            return Err(format!(
                "The {INTERFACE} network interface already exists. If you connected with version 0.1, run: sudo gpclient disconnect"
            ));
        }
        let identity = request.identity.clone();
        let profile = tokio::task::spawn_blocking(move || os_profile(&identity))
            .await
            .map_err(|e| e.to_string())?;
        let vpn = Vpn::builder(&request.gateway, &request.cookie)
            .script_path(script().map_err(|e| e.to_string())?)
            .interface(INTERFACE.to_owned())
            .os(profile.client_os().to_openconnect_os().to_owned())
            .os_version(profile.os_version().to_owned())
            .client_version(profile.client_version().to_owned())
            .host_id(profile.host_id().to_owned())
            .user_agent(profile.user_agent().to_owned())
            .no_dtls(request.no_dtls)
            .hip_source(if request.hip {
                hip_report(profile.clone())
            } else {
                HipSource::Disabled
            })
            .build()
            .map_err(|e| e.to_string())?;
        let vpn = Arc::new(vpn);
        let monitor = TunnelMonitor::attach(vpn.clone());
        let _ = self.monitor.set(monitor.clone());

        let (info_tx, info) = oneshot::channel();
        let tunnel = self.clone();
        let worker = tokio::task::spawn_blocking({
            let vpn = vpn.clone();
            move || {
                vpn.connect(move |info| {
                    tunnel.up.store(true, Ordering::SeqCst);
                    let _ = up.send(());
                    let _ = info_tx.send(info);
                })
            }
        });
        let stop = tokio::spawn({
            let cancel = self.cancel.clone();
            async move {
                cancel.cancelled().await;
                vpn.disconnect();
            }
        });
        let lifetime = tokio::spawn({
            let tunnel = self.clone();
            async move {
                if let Ok(info) = info.await {
                    tunnel.follow_lifetime(info, request, profile).await;
                }
            }
        });

        let code = worker.await;
        stop.abort();
        lifetime.abort();
        monitor.stop().await;
        match code {
            _ if self.cancel.is_cancelled() => Ok(()),
            Ok(0) if self.was_up() => Err("The gateway ended the VPN session.".into()),
            Ok(code) if self.was_up() => {
                Err(format!("The VPN connection was lost ({code}). {JOURNAL}"))
            }
            Ok(code) => Err(format!(
                "The gateway did not open a VPN tunnel ({code}). {JOURNAL}"
            )),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Warns before the session expires and extends it if the portal allows that.
    async fn follow_lifetime(&self, info: VpnSessionInfo, request: Request, profile: OsProfile) {
        let mut info = SessionInfo::from_vpn_session_fields(
            info.lifetime_secs,
            info.user_expires,
            info.lifetime_warning.map(|warning| SessionWarning {
                prior_secs: warning.prior_secs,
                message: warning.message,
            }),
            request.credential.is_some(),
        );
        let context = request
            .credential
            .and_then(|credential| {
                let mut params = GpParams::builder(profile.clone()).build();
                params.set_is_gateway(true);
                let client = GatewayLoginClient::new(&request.gateway, params).ok()?;
                Some(SessionExtensionAuth::new(credential, client))
            })
            .map(|auth| {
                let args = SessionRequestArgs::new(request.cookie)
                    .with_user_agent(profile.user_agent().to_owned());
                SessionContext::new(request.gateway, request.portal, args).with_extension_auth(auth)
            });
        while let Some((delay, message)) = next_warning(&info, now()) {
            tokio::time::sleep(delay).await;
            *self.notice.lock().unwrap() = message;
            let Some(context) = &context else { return };
            if let Err(error) = extend_session(context).await {
                log::warn!("Could not extend the session: {error:#}");
                return;
            }
            self.notice.lock().unwrap().clear();
            log::info!("The session was extended");
            let Some(next) = info.rescheduled_after_extension() else {
                return;
            };
            info = next;
        }
    }
}

fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32
}

fn next_warning(info: &SessionInfo, now: u32) -> Option<(Duration, String)> {
    let warning = info.lifetime_warning.as_ref()?;
    let delay = match (info.user_expires, info.lifetime_secs) {
        (Some(expires), _) => expires
            .saturating_sub(warning.prior_secs)
            .saturating_sub(now),
        (None, Some(lifetime)) => lifetime.saturating_sub(warning.prior_secs),
        (None, None) => return None,
    };
    Some((Duration::from_secs(delay.into()), warning.message.clone()))
}

/// The script is installed next to this executable, in a directory only root can change.
fn script() -> std::io::Result<String> {
    let path: PathBuf = std::env::current_exe()?.with_file_name("vpnc-script");
    Ok(path.to_string_lossy().into_owned())
}

fn os_profile(identity: &Identity) -> OsProfile {
    let identity = desktop::identity_from_parts(
        identity.computer.clone(),
        identity.host_id.clone(),
        identity.serialno.clone(),
        identity.mac_addr.clone(),
    );
    let host_id = identity.host_id().to_owned();
    let builder = OsProfile::builder(ClientOs::Linux).host_identity(identity);
    desktop::collect_profile(builder, Some(&host_id))
}

fn hip_report(profile: OsProfile) -> HipSource {
    HipSource::Generator(Arc::new(move |request, control| {
        let input = gphip::ReportInput {
            profile: profile.clone(),
            context: gphip::ReportContext::Connected {
                cookie: request.cookie.clone(),
                client_ip: request.client_ip.clone(),
                client_ipv6: request.client_ipv6.clone(),
                md5: request.md5.clone(),
            },
        };
        gphip::generate_report_with_control(&input, &|| control.check()).map_err(|error| {
            error
                .downcast::<std::io::Error>()
                .unwrap_or_else(std::io::Error::other)
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn warnings_follow_the_expiry_time() {
        let mut info = SessionInfo::from_vpn_session_fields(
            Some(7200),
            Some(10_000),
            Some(SessionWarning {
                prior_secs: 1800,
                message: "Soon".into(),
            }),
            false,
        );
        let delay = |info: &SessionInfo| next_warning(info, 5000).unwrap().0.as_secs();
        assert_eq!(delay(&info), 3200);
        info.user_expires = None;
        assert_eq!(delay(&info), 5400);
        info.lifetime_warning = None;
        assert!(next_warning(&info, 5000).is_none());
    }
}
