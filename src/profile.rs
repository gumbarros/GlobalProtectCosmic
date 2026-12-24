use gp_connect::{
    login::{Gateway, Options},
    protocol::valid_server,
};
use serde::{Deserialize, Serialize};
use std::{env, fs, io, path::PathBuf};

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
pub struct Profile {
    pub server: String,
    pub direct: bool,
    pub gateway: String,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub gateways: Vec<Gateway>,
    pub browser: bool,
    pub hip: bool,
    pub tcp: bool,
}

impl Profile {
    pub fn valid(&self) -> bool {
        valid_server(&self.server)
    }

    pub fn options(&self) -> Options {
        Options {
            server: self.server.trim().into(),
            direct: self.direct,
            automatic: self.automatic,
            gateway: self.gateway.trim().into(),
            browser: self.browser,
            hip: self.hip,
            no_dtls: self.tcp,
        }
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
    fn reads_profiles_from_version_0_1() {
        let saved = r#"[{"server":"vpn.example.com","direct":false,"gateway":"a","gateways":[{"label":"A (a)","address":"a"}],"browser":true,"hip":false,"tcp":true}]"#;
        let profiles: Vec<Profile> = serde_json::from_str(saved).unwrap();
        assert_eq!(profiles[0].gateway_label(), "A (a)");
        let options = profiles[0].options();
        assert!(options.browser && options.no_dtls && !options.automatic);
    }
}
