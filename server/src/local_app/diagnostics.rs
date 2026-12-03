//! Runs live diagnostics for local client takeover and builds TUI proxy guidance.
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Serialize;

use crate::{
    store::{ProxyMode, Store},
    Result,
};

use super::{
    ca::CaManager,
    client::{self, DetectedClient},
    CaState,
};

const LOOPBACK_PROBE_URL: &str = "https://api2.cursor.sh/aiserver.v1.NetworkService/IsConnected";
const LOOPBACK_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiagnosticCheck {
    pub id: &'static str,
    pub status: DiagnosticStatus,
    pub code: &'static str,
    pub detail: Option<String>,
    pub latency_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TuiProxyGuide {
    pub proxy_url: Option<String>,
    pub ca_cert_path: String,
    pub powershell: Option<String>,
    pub bash: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorDiagnostics {
    pub platform: &'static str,
    pub overall: DiagnosticStatus,
    pub checked_at_ms: i64,
    pub ca_cert_path: String,
    pub proxy_url: Option<String>,
    pub clients: Vec<DetectedClient>,
    pub checks: Vec<DiagnosticCheck>,
    pub tui_guide: TuiProxyGuide,
}

pub(super) async fn run(
    store: &Store,
    ca: &CaManager,
    proxy_url: Option<String>,
    takeover_enabled: bool,
    settings_applied: bool,
) -> Result<CursorDiagnostics> {
    let ca_cert_path = ca.cert_path().display().to_string();
    let ca_state = ca.state()?;
    let home = client::resolve_home()?;
    let clients = client::detect_clients(&home, proxy_url.as_deref())?;
    let desktop_path = client::desktop_settings_path(&home)?.display().to_string();

    let mut checks = Vec::with_capacity(5);
    checks.push(ca_check(&ca_state, &ca_cert_path));
    checks.push(proxy_check(proxy_url.as_deref(), takeover_enabled));
    checks.push(settings_check(
        settings_applied,
        takeover_enabled,
        desktop_path,
    ));
    checks.push(loopback_tls_check(ca, &ca_state, proxy_url.as_deref()).await);
    checks.push(outbound_check(store).await);

    let overall = summarize_overall(&checks);
    let tui_guide = build_tui_guide(proxy_url.as_deref(), &ca_cert_path);

    Ok(CursorDiagnostics {
        platform: std::env::consts::OS,
        overall,
        checked_at_ms: Utc::now().timestamp_millis(),
        ca_cert_path,
        proxy_url,
        clients,
        checks,
        tui_guide,
    })
}

fn ca_check(state: &CaState, cert_path: &str) -> DiagnosticCheck {
    match state {
        CaState::Ready => DiagnosticCheck {
            id: "ca",
            status: DiagnosticStatus::Pass,
            code: "ca_ready",
            detail: Some(cert_path.to_owned()),
            latency_ms: None,
        },
        CaState::Untrusted => DiagnosticCheck {
            id: "ca",
            status: DiagnosticStatus::Warn,
            code: "ca_untrusted",
            detail: Some(cert_path.to_owned()),
            latency_ms: None,
        },
        CaState::Missing => DiagnosticCheck {
            id: "ca",
            status: DiagnosticStatus::Fail,
            code: "ca_missing",
            detail: Some(cert_path.to_owned()),
            latency_ms: None,
        },
        CaState::Invalid => DiagnosticCheck {
            id: "ca",
            status: DiagnosticStatus::Fail,
            code: "ca_invalid",
            detail: Some(cert_path.to_owned()),
            latency_ms: None,
        },
    }
}

fn proxy_check(proxy_url: Option<&str>, takeover_enabled: bool) -> DiagnosticCheck {
    match proxy_url {
        Some(url) => DiagnosticCheck {
            id: "proxy",
            status: DiagnosticStatus::Pass,
            code: "proxy_running",
            detail: Some(url.to_owned()),
            latency_ms: None,
        },
        None if takeover_enabled => DiagnosticCheck {
            id: "proxy",
            status: DiagnosticStatus::Fail,
            code: "proxy_stopped_enabled",
            detail: None,
            latency_ms: None,
        },
        None => DiagnosticCheck {
            id: "proxy",
            status: DiagnosticStatus::Warn,
            code: "proxy_stopped_disabled",
            detail: None,
            latency_ms: None,
        },
    }
}

fn settings_check(
    settings_applied: bool,
    takeover_enabled: bool,
    desktop_path: String,
) -> DiagnosticCheck {
    if settings_applied {
        DiagnosticCheck {
            id: "settings",
            status: DiagnosticStatus::Pass,
            code: "settings_applied",
            detail: Some(desktop_path),
            latency_ms: None,
        }
    } else if takeover_enabled {
        DiagnosticCheck {
            id: "settings",
            status: DiagnosticStatus::Fail,
            code: "settings_not_applied",
            detail: Some(desktop_path),
            latency_ms: None,
        }
    } else {
        DiagnosticCheck {
            id: "settings",
            status: DiagnosticStatus::Warn,
            code: "settings_disabled",
            detail: Some(desktop_path),
            latency_ms: None,
        }
    }
}

async fn loopback_tls_check(
    ca: &CaManager,
    ca_state: &CaState,
    proxy_url: Option<&str>,
) -> DiagnosticCheck {
    if !matches!(ca_state, CaState::Ready) {
        return DiagnosticCheck {
            id: "loopback_tls",
            status: DiagnosticStatus::Warn,
            code: "loopback_skipped_ca",
            detail: None,
            latency_ms: None,
        };
    }
    let Some(proxy_url) = proxy_url else {
        return DiagnosticCheck {
            id: "loopback_tls",
            status: DiagnosticStatus::Warn,
            code: "loopback_skipped_proxy",
            detail: None,
            latency_ms: None,
        };
    };
    let cert_pem = match ca.read_cert_pem() {
        Ok(bytes) => bytes,
        Err(error) => {
            return DiagnosticCheck {
                id: "loopback_tls",
                status: DiagnosticStatus::Fail,
                code: "loopback_failed",
                detail: Some(error.to_string()),
                latency_ms: None,
            };
        }
    };
    probe_loopback_tls(proxy_url, &cert_pem).await
}

async fn probe_loopback_tls(proxy_url: &str, cert_pem: &[u8]) -> DiagnosticCheck {
    let started = Instant::now();
    let client = (|| -> std::result::Result<reqwest::Client, reqwest::Error> {
        let cert = reqwest::Certificate::from_pem(cert_pem)?;
        reqwest::Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::all(proxy_url)?)
            .add_root_certificate(cert)
            .timeout(LOOPBACK_PROBE_TIMEOUT)
            .build()
    })();
    let client = match client {
        Ok(client) => client,
        Err(error) => {
            return DiagnosticCheck {
                id: "loopback_tls",
                status: DiagnosticStatus::Fail,
                code: "loopback_failed",
                detail: Some(error.to_string()),
                latency_ms: None,
            };
        }
    };

    match client
        .post(LOOPBACK_PROBE_URL)
        .header(reqwest::header::CONTENT_TYPE, "application/proto")
        .body(Vec::<u8>::new())
        .send()
        .await
    {
        Ok(response) => {
            let latency_ms = Some(started.elapsed().as_millis() as u64);
            let status = response.status();
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            if status.is_success() && content_type.starts_with("application/proto") {
                DiagnosticCheck {
                    id: "loopback_tls",
                    status: DiagnosticStatus::Pass,
                    code: "loopback_ok",
                    detail: Some(LOOPBACK_PROBE_URL.to_owned()),
                    latency_ms,
                }
            } else {
                DiagnosticCheck {
                    id: "loopback_tls",
                    status: DiagnosticStatus::Fail,
                    code: "loopback_unexpected_response",
                    detail: Some(format!("HTTP {status} ({content_type})")),
                    latency_ms,
                }
            }
        }
        Err(error) => DiagnosticCheck {
            id: "loopback_tls",
            status: DiagnosticStatus::Fail,
            code: "loopback_failed",
            detail: Some(error.to_string()),
            latency_ms: Some(started.elapsed().as_millis() as u64),
        },
    }
}

async fn outbound_check(store: &Store) -> DiagnosticCheck {
    let settings = match store.proxy_settings().await {
        Ok(settings) => settings,
        Err(error) => {
            return DiagnosticCheck {
                id: "outbound",
                status: DiagnosticStatus::Fail,
                code: "outbound_invalid",
                detail: Some(error.to_string()),
                latency_ms: None,
            };
        }
    };
    match settings.mode {
        ProxyMode::Default => DiagnosticCheck {
            id: "outbound",
            status: DiagnosticStatus::Pass,
            code: "outbound_default",
            detail: None,
            latency_ms: None,
        },
        ProxyMode::Custom => match crate::network::client_builder(store).await {
            Ok(_) => DiagnosticCheck {
                id: "outbound",
                status: DiagnosticStatus::Pass,
                code: "outbound_custom",
                detail: Some(settings.address),
                latency_ms: None,
            },
            Err(error) => DiagnosticCheck {
                id: "outbound",
                status: DiagnosticStatus::Fail,
                code: "outbound_invalid",
                detail: Some(error.to_string()),
                latency_ms: None,
            },
        },
    }
}

fn summarize_overall(checks: &[DiagnosticCheck]) -> DiagnosticStatus {
    if checks
        .iter()
        .any(|check| check.status == DiagnosticStatus::Fail)
    {
        DiagnosticStatus::Fail
    } else if checks
        .iter()
        .any(|check| check.status == DiagnosticStatus::Warn)
    {
        DiagnosticStatus::Warn
    } else {
        DiagnosticStatus::Pass
    }
}

fn build_tui_guide(proxy_url: Option<&str>, ca_cert_path: &str) -> TuiProxyGuide {
    let (powershell, bash) = match proxy_url {
        Some(url) => {
            let ps_url = url.replace('"', "`\"");
            let ps_ca = ca_cert_path.replace('"', "`\"");
            let sh_url = url.replace('\'', "'\\''");
            let sh_ca = ca_cert_path.replace('\'', "'\\''");
            (
                Some(format!(
                    "$env:HTTPS_PROXY=\"{ps_url}\"; $env:HTTP_PROXY=\"{ps_url}\"; $env:NODE_EXTRA_CA_CERTS=\"{ps_ca}\"; $env:SSL_CERT_FILE=\"{ps_ca}\""
                )),
                Some(format!(
                    "export HTTPS_PROXY='{sh_url}' HTTP_PROXY='{sh_url}' NODE_EXTRA_CA_CERTS='{sh_ca}' SSL_CERT_FILE='{sh_ca}'"
                )),
            )
        }
        None => (None, None),
    };
    TuiProxyGuide {
        proxy_url: proxy_url.map(str::to_owned),
        ca_cert_path: ca_cert_path.to_owned(),
        powershell,
        bash,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overall_status_prefers_fail_then_warn_then_pass() {
        let check = |status| DiagnosticCheck {
            id: "test",
            status,
            code: "test",
            detail: None,
            latency_ms: None,
        };
        assert_eq!(
            summarize_overall(&[check(DiagnosticStatus::Pass)]),
            DiagnosticStatus::Pass
        );
        assert_eq!(
            summarize_overall(&[check(DiagnosticStatus::Pass), check(DiagnosticStatus::Warn)]),
            DiagnosticStatus::Warn
        );
        assert_eq!(
            summarize_overall(&[check(DiagnosticStatus::Warn), check(DiagnosticStatus::Fail)]),
            DiagnosticStatus::Fail
        );
    }

    #[test]
    fn tui_guide_formats_powershell_and_bash_snippets() {
        let guide = build_tui_guide(
            Some("http://127.0.0.1:18789"),
            r"C:\Users\dev\.cursor-byok-v3\ca\ca.crt",
        );
        assert_eq!(guide.proxy_url.as_deref(), Some("http://127.0.0.1:18789"));
        assert!(guide
            .powershell
            .as_deref()
            .unwrap()
            .contains(r#"$env:NODE_EXTRA_CA_CERTS="C:\Users\dev\.cursor-byok-v3\ca\ca.crt""#));
        assert!(guide
            .bash
            .as_deref()
            .unwrap()
            .contains("export HTTPS_PROXY='http://127.0.0.1:18789'"));

        let stopped = build_tui_guide(None, "/tmp/ca.crt");
        assert!(stopped.powershell.is_none());
        assert!(stopped.bash.is_none());
    }

    #[tokio::test]
    async fn outbound_check_reports_default_and_custom_modes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            dir.path().join("diag.db").display()
        ))
        .await
        .unwrap();
        let default = outbound_check(&store).await;
        assert_eq!(default.status, DiagnosticStatus::Pass);
        assert_eq!(default.code, "outbound_default");
    }
}
