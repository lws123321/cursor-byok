//! Terminates local Cursor / Grok Build desktop processes before an explicit takeover.

use tokio::process::Command;

use crate::{Error, Result};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

pub async fn terminate_cursor() -> Result<()> {
    terminate_platform_cursor().await
}

#[cfg(target_os = "macos")]
async fn terminate_platform_cursor() -> Result<()> {
    for name in ["Cursor", "Grok Build"] {
        terminate_unix_process(name).await?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn terminate_platform_cursor() -> Result<()> {
    for name in ["cursor", "Cursor", "grok-build"] {
        terminate_unix_process(name).await?;
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_unix_process(name: &str) -> Result<()> {
    let running = Command::new("pgrep").args(["-x", name]).status().await?;
    if !running.success() {
        return match running.code() {
            Some(1) => Ok(()),
            _ => Err(Error::Config(format!(
                "failed to inspect the {name} process"
            ))),
        };
    }
    let terminated = Command::new("pkill").args(["-x", name]).status().await?;
    if terminated.success() || terminated.code() == Some(1) {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to terminate the {name} process"
        )))
    }
}

#[cfg(target_os = "windows")]
async fn terminate_platform_cursor() -> Result<()> {
    for image_name in ["Cursor.exe", "Grok Build.exe", "GrokBuild.exe"] {
        terminate_windows_process(image_name).await?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
async fn terminate_windows_process(image_name: &str) -> Result<()> {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let filter = format!("IMAGENAME eq {image_name}");
    let processes = list
        .args(["/FI", &filter, "/NH", "/FO", "CSV"])
        .output()
        .await?;
    if !processes.status.success() {
        return Err(Error::Config(format!(
            "failed to inspect the {image_name} process"
        )));
    }
    if !String::from_utf8_lossy(&processes.stdout)
        .to_ascii_lowercase()
        .contains(&image_name.to_ascii_lowercase())
    {
        return Ok(());
    }
    let mut kill = Command::new("taskkill");
    hide_console(&mut kill);
    let terminated = kill.args(["/F", "/T", "/IM", image_name]).status().await?;
    if terminated.success() {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to terminate the {image_name} process"
        )))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
async fn terminate_platform_cursor() -> Result<()> {
    Err(Error::Config(format!(
        "terminating Cursor is unsupported on {}",
        std::env::consts::OS
    )))
}
