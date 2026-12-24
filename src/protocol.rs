//! Messages exchanged between the app and the root service over the system bus.
use serde::{Deserialize, Serialize};

pub const BUS_NAME: &str = "io.github.gumbarros.GlobalProtectCosmic";
pub const PATH: &str = "/io/github/gumbarros/GlobalProtectCosmic";
pub const INTERFACE: &str = "io.github.gumbarros.GlobalProtectCosmic1";
/// Returned when a gateway could not be reached, so another one may still work.
pub const ERROR_FAILED: &str = "io.github.gumbarros.GlobalProtectCosmic1.Error.Failed";

/// The identity used to sign in. The gateway expects the tunnel to repeat it.
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub computer: String,
    pub host_id: String,
    pub serialno: String,
    pub mac_addr: String,
}

/// A signed-in gateway session. It holds secrets, so it has no `Debug`.
#[derive(Clone, Serialize, Deserialize)]
pub struct Request {
    pub portal: String,
    pub gateway: String,
    pub label: String,
    pub cookie: String,
    pub identity: Identity,
    pub hip: bool,
    pub no_dtls: bool,
    /// Present only when the portal lets the client extend its session.
    pub credential: Option<gpapi::credential::Credential>,
}

impl Request {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !valid_server(&self.portal) || !valid_server(&self.gateway) {
            return Err("The server address is not valid.");
        }
        let id = &self.identity;
        let short = [
            &self.label,
            &id.computer,
            &id.host_id,
            &id.serialno,
            &id.mac_addr,
        ];
        if short
            .iter()
            .any(|s| s.len() > 512 || s.chars().any(char::is_control))
            || self.cookie.is_empty()
            || self.cookie.len() > 64 * 1024
            || self.cookie.chars().any(char::is_control)
        {
            return Err("The session details are not valid.");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    #[default]
    Idle,
    Connecting,
    Connected,
    Reconnecting,
    Disconnecting,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub phase: Phase,
    pub portal: String,
    pub gateway: String,
    pub transport: String,
    pub elapsed_secs: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
    /// Why the last tunnel ended, or a warning about the current one.
    pub notice: String,
}

impl Status {
    /// Whether a tunnel is up, including while it recovers from a network change.
    pub fn online(&self) -> bool {
        matches!(self.phase, Phase::Connected | Phase::Reconnecting)
    }
}

pub fn valid_server(server: &str) -> bool {
    let server = server.trim();
    let host = server
        .strip_prefix("https://")
        .unwrap_or(server)
        .trim_end_matches('/');
    !host.is_empty()
        && !host.starts_with('-')
        && host.len() <= 300
        && url::Url::parse(&format!("https://{host}"))
            .is_ok_and(|url| url.has_host() && url.port() != Some(0))
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_:[]".contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn servers() {
        for addr in [
            "",
            "--help",
            "vpn example",
            "https://user:pass@vpn",
            "vpn/path",
            "vpn;id",
            "vpn:99999",
            "[bad]",
            "vpn:0",
            "vpn\0",
        ] {
            assert!(!valid_server(addr), "{addr}");
        }
        assert!(valid_server("https://vpn.example.com:444/"));
    }
    #[test]
    fn requests_reject_unsafe_values() {
        let request = Request {
            portal: "vpn.example.com".into(),
            gateway: "gw.example.com".into(),
            label: "East".into(),
            cookie: "authcookie=a&user=b".into(),
            identity: Identity {
                computer: "pc".into(),
                host_id: "id".into(),
                serialno: "serial".into(),
                mac_addr: "00:11:22:33:44:55".into(),
            },
            hip: false,
            no_dtls: false,
            credential: None,
        };
        assert!(request.validate().is_ok());
        let change = |edit: fn(&mut Request)| {
            let mut request = request.clone();
            edit(&mut request);
            request.validate().is_err()
        };
        assert!(change(|r| r.gateway = "gw/path".into()));
        assert!(change(|r| r.cookie.clear()));
        assert!(change(|r| r.cookie.push('\0')));
        assert!(change(|r| r.identity.computer.push('\n')));
        assert!(change(|r| r.label = "x".repeat(513)));
    }
}
