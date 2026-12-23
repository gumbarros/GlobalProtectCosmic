use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const INTERFACE: &str = "gpcosmic0";

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
pub struct Profile {
    pub server: String,
    pub direct: bool,
    pub gateway: String,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub gateways: Vec<crate::gateway::Gateway>,
    pub browser: bool,
    pub hip: bool,
    pub tcp: bool,
}

impl Profile {
    pub fn valid(&self) -> bool {
        let server = self.server.trim();
        let host = server
            .strip_prefix("https://")
            .unwrap_or(server)
            .trim_end_matches('/');
        !host.is_empty()
            && !host.starts_with('-')
            && url::Url::parse(&format!("https://{host}"))
                .is_ok_and(|url| url.has_host() && url.port() != Some(0))
            && host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_:[]".contains(&c))
    }

    fn arguments(&self) -> Vec<String> {
        let mut args = vec![
            "connect".into(),
            self.server.trim().into(),
            "--background".into(),
            "--interface".into(),
            INTERFACE.into(),
        ];
        if self.direct {
            args.push("--as-gateway".into())
        } else if self.automatic {
            args.push("--auto-gateway".into())
        } else if !self.gateway.trim().is_empty() {
            args.push(format!("--gateway={}", self.gateway.trim()))
        }
        for (enabled, flag) in [
            (self.browser, "--browser"),
            (self.hip, "--hip"),
            (self.tcp, "--no-dtls"),
        ] {
            if enabled {
                args.push(flag.into())
            }
        }
        args
    }

    pub fn gateway_label(&self) -> &str {
        if self.direct {
            "Direct gateway"
        } else if self.automatic {
            "Auto select"
        } else if self.gateway.trim().is_empty() {
            "Choose after sign-in"
        } else {
            self.gateways
                .iter()
                .find(|g| g.address == self.gateway)
                .map_or(self.gateway.trim(), |g| g.label.as_str())
        }
    }
}

pub fn active() -> bool {
    let path = Path::new("/sys/class/net").join(INTERFACE);
    path.join("tun_flags").exists()
        && fs::read_to_string(path.join("flags"))
            .ok()
            .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
            .is_some_and(|flags| flags & 1 != 0)
}

pub fn launch(connect: Option<&Profile>) -> Result<crate::terminal::Terminal, String> {
    let args = match connect {
        Some(p) if p.valid() && !active() => p.arguments(),
        None if active() && Path::new("/run/gpclient.lock").exists() => {
            vec!["disconnect".into(), "--wait".into(), "2".into()]
        }
        _ => return Err("Check the server address and gpclient session.".into()),
    };
    let cli = ["/usr/bin/gpclient", "/usr/local/bin/gpclient"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .ok_or("Install gpclient to use this app.")?;
    crate::terminal::Terminal::spawn(Command::new("/usr/bin/sudo").arg("--").arg(cli).args(args))
        .map_err(|e| format!("Could not start sudo in the terminal. {e}"))
}

fn config_path() -> io::Result<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|p| p.join("globalprotect-cosmic/profiles.json"))
        .ok_or(io::ErrorKind::NotFound.into())
}

pub fn show_tray() -> bool {
    config_path()
        .and_then(|p| fs::read(p.with_file_name("show-tray")))
        .is_ok_and(|v| v == b"true")
}
pub fn save_tray(enabled: bool) -> io::Result<()> {
    write_config(
        config_path()?.with_file_name("show-tray"),
        enabled.to_string().as_bytes(),
    )
}

pub fn load() -> io::Result<Vec<Profile>> {
    match fs::read(config_path()?) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}
pub fn save(profiles: &[Profile]) -> io::Result<()> {
    write_config(config_path()?, &serde_json::to_vec_pretty(profiles)?)
}
fn write_config(path: PathBuf, bytes: &[u8]) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    fs::create_dir_all(path.parent().unwrap())?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    // A crashed process with the same ID may have left this file behind.
    let _ = fs::remove_file(&temp);
    let result = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_write_does_not_block_later_saves() {
        let dir = env::temp_dir().join(format!("globalprotect-cosmic-{}", std::process::id()));
        let path = dir.join("profiles.json");
        // Renaming a file over a directory fails after the temporary file is written.
        fs::create_dir_all(&path).unwrap();
        assert!(write_config(path.clone(), b"first").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir(&path).unwrap();
        write_config(path.clone(), b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn addresses() {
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
        ] {
            assert!(
                !Profile {
                    server: addr.into(),
                    ..Default::default()
                }
                .valid()
            );
        }
        assert!(
            Profile {
                server: "https://vpn.example.com:444/".into(),
                ..Default::default()
            }
            .valid()
        );
    }
    #[test]
    fn gateway_modes() {
        let mut p = Profile {
            server: "vpn.example.com".into(),
            ..Default::default()
        };
        assert_eq!(p.arguments().len(), 5);
        p.automatic = true;
        assert_eq!(
            p.arguments(),
            [
                "connect",
                "vpn.example.com",
                "--background",
                "--interface",
                "gpcosmic0",
                "--auto-gateway"
            ]
        );
        p.automatic = false;
        p.gateway = "Site A".into();
        p.browser = true;
        assert_eq!(&p.arguments()[5..], ["--gateway=Site A", "--browser"]);
        p.direct = true;
        p.hip = true;
        p.tcp = true;
        assert_eq!(
            &p.arguments()[5..],
            ["--as-gateway", "--browser", "--hip", "--no-dtls"]
        );
    }
}
