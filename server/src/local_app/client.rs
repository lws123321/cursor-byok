//! Detects local Cursor / Grok Build clients and resolves their configuration paths.
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{Error, Result};

use super::settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Desktop,
    RemoteServer,
    GrokTui,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DetectedClient {
    pub kind: ClientKind,
    pub present: bool,
    pub config_path: String,
    pub proxy_configured: Option<bool>,
}

pub(super) fn resolve_home() -> Result<PathBuf> {
    dirs::home_dir().ok_or_else(|| Error::Config("cannot resolve user home directory".into()))
}

fn uses_real_home(home: &Path) -> bool {
    dirs::home_dir().as_deref() == Some(home)
}

fn desktop_data_dir(home: &Path) -> Result<PathBuf> {
    match std::env::consts::OS {
        "macos" => Ok(home
            .join("Library")
            .join("Application Support")
            .join("Cursor")),
        "windows" => {
            let root = if uses_real_home(home) {
                std::env::var_os("APPDATA")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            } else {
                home.join("AppData").join("Roaming")
            };
            Ok(root.join("Cursor"))
        }
        "linux" => {
            let root = if uses_real_home(home) {
                std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
            } else {
                home.join(".config")
            };
            Ok(root.join("Cursor"))
        }
        platform => Err(Error::Config(format!(
            "Cursor settings are unsupported on {platform}"
        ))),
    }
}

pub(super) fn desktop_settings_path(home: &Path) -> Result<PathBuf> {
    Ok(desktop_data_dir(home)?.join("User").join("settings.json"))
}

pub(super) fn state_db_path(home: &Path) -> Result<PathBuf> {
    Ok(desktop_data_dir(home)?
        .join("User")
        .join("globalStorage")
        .join("state.vscdb"))
}

pub(super) fn cursor_server_present(home: &Path) -> bool {
    home.join(".cursor-server").is_dir()
}

pub(super) fn machine_settings_path(home: &Path) -> PathBuf {
    home.join(".cursor-server")
        .join("data")
        .join("Machine")
        .join("settings.json")
}

pub(super) fn grok_config_path(home: &Path) -> PathBuf {
    home.join(".grok").join("config.toml")
}

pub(super) fn detect_clients(home: &Path, proxy_url: Option<&str>) -> Result<Vec<DetectedClient>> {
    let desktop_dir = desktop_data_dir(home)?;
    let desktop_settings = desktop_settings_path(home)?;
    let desktop_present = desktop_dir.is_dir() || desktop_settings.is_file();
    let desktop_configured = proxy_url
        .map(|url| settings::desktop_settings_match_at(&desktop_settings, url).unwrap_or(false));

    let mut clients = vec![DetectedClient {
        kind: ClientKind::Desktop,
        present: desktop_present,
        config_path: desktop_settings.display().to_string(),
        proxy_configured: desktop_configured,
    }];

    let remote_present = cursor_server_present(home);
    if remote_present {
        let machine_settings = machine_settings_path(home);
        let machine_configured = proxy_url.map(|url| {
            settings::machine_settings_match_at(&machine_settings, url).unwrap_or(false)
        });
        clients.push(DetectedClient {
            kind: ClientKind::RemoteServer,
            present: true,
            config_path: machine_settings.display().to_string(),
            proxy_configured: machine_configured,
        });
    }

    let grok_config = grok_config_path(home);
    let grok_present = home.join(".grok").is_dir() || grok_config.is_file();
    clients.push(DetectedClient {
        kind: ClientKind::GrokTui,
        present: grok_present,
        config_path: grok_config.display().to_string(),
        proxy_configured: None,
    });

    Ok(clients)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn detects_desktop_remote_server_and_grok_tui_presence() {
        let home = tempfile::tempdir().unwrap();
        let initial = detect_clients(home.path(), None).unwrap();
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].kind, ClientKind::Desktop);
        assert!(!initial[0].present);
        assert_eq!(initial[1].kind, ClientKind::GrokTui);
        assert!(!initial[1].present);

        fs::create_dir_all(home.path().join(".cursor-server")).unwrap();
        fs::create_dir_all(home.path().join(".grok")).unwrap();
        settings::write_proxy_settings_at(home.path(), "http://127.0.0.1:18789").unwrap();

        let detected = detect_clients(home.path(), Some("http://127.0.0.1:18789")).unwrap();
        assert_eq!(detected.len(), 3);
        assert!(detected[0].present);
        assert_eq!(detected[0].proxy_configured, Some(true));
        assert_eq!(detected[1].kind, ClientKind::RemoteServer);
        assert!(detected[1].present);
        assert_eq!(detected[1].proxy_configured, Some(true));
        assert_eq!(detected[2].kind, ClientKind::GrokTui);
        assert!(detected[2].present);
        assert_eq!(detected[2].proxy_configured, None);
    }
}
