//! Configures the local application proxy.
use std::{net::SocketAddr, sync::Arc};

use hudsucker::{
    certificate_authority::RcgenAuthority,
    hyper::{Request, Uri},
    rustls::crypto::aws_lc_rs,
    Body, HttpContext, HttpHandler, Proxy, RequestOrResponse,
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

use parking_lot::RwLock;

use crate::{
    api::cursor::proxy::{OFFICIAL_FORWARD_PATH, UPSTREAM_URL_HEADER},
    cursor::services::tab::is_tab_path,
    store::TabMode,
    Error, Result,
};

use super::ca::LoadedCa;

#[derive(Default)]
pub struct ProxyRuntime {
    url: Option<String>,
    port: Option<u16>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl ProxyRuntime {
    pub fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }
    pub fn url(&self) -> Option<String> {
        self.running().then(|| self.url.clone()).flatten()
    }
    pub fn port(&self) -> Option<u16> {
        if self.running() {
            self.port
        } else {
            None
        }
    }

    pub async fn start(
        &mut self,
        backend: SocketAddr,
        ca: LoadedCa,
        requested_port: u16,
        tab_mode: Arc<RwLock<TabMode>>,
    ) -> Result<(String, u16)> {
        if let Some(url) = self.url() {
            return Ok((url, self.port.unwrap_or_default()));
        }
        let listener = bind_proxy_listener(requested_port).await?;
        let address = listener.local_addr()?;
        let (stop, done) = oneshot::channel();
        let authority = RcgenAuthority::new(ca.issuer, 1_000, aws_lc_rs::default_provider());
        let proxy = Proxy::builder()
            .with_listener(listener)
            .with_ca(authority)
            .with_rustls_connector(aws_lc_rs::default_provider())
            .with_http_handler(CursorRelay { backend, tab_mode })
            .with_graceful_shutdown(async move {
                let _ = done.await;
            })
            .build()
            .map_err(|error| Error::Store(format!("build Cursor proxy: {error}")))?;
        self.stop = Some(stop);
        self.url = Some(format!("http://{address}"));
        self.port = Some(address.port());
        self.task = Some(tokio::spawn(async move {
            if let Err(error) = proxy.start().await {
                tracing::error!(%error, "Cursor proxy stopped unexpectedly");
            }
        }));
        Ok((self.url.clone().unwrap(), address.port()))
    }

    pub async fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), task).await;
        }
        self.url = None;
        self.port = None;
    }
}

async fn bind_proxy_listener(requested_port: u16) -> Result<TcpListener> {
    let requested = SocketAddr::from(([127, 0, 0, 1], requested_port));
    match TcpListener::bind(requested).await {
        Ok(listener) => Ok(listener),
        Err(error) if requested_port != 0 => {
            tracing::warn!(%requested, %error, "configured proxy port unavailable; selecting a random port");
            Ok(TcpListener::bind("127.0.0.1:0").await?)
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone)]
struct CursorRelay {
    backend: SocketAddr,
    tab_mode: Arc<RwLock<TabMode>>,
}

impl CursorRelay {
    fn route_request(&self, mut request: Request<Body>) -> Request<Body> {
        let original = request.uri().clone();
        if !is_cursor_host(original.host().unwrap_or_default())
            || request.method() == hudsucker::hyper::Method::CONNECT
        {
            return request;
        }
        let path = if should_route_locally(original.path(), *self.tab_mode.read()) {
            original.path_and_query().map_or("/", |path| path.as_str())
        } else if original.scheme_str() == Some("https")
            && !request
                .headers()
                .contains_key(hudsucker::hyper::header::UPGRADE)
        {
            // Never dispatch an arbitrary remote path into the desktop management router.
            OFFICIAL_FORWARD_PATH
        } else {
            return request;
        };
        if let (Ok(value), Ok(uri)) = (
            original.to_string().parse(),
            format!("http://{}{path}", self.backend).parse::<Uri>(),
        ) {
            request.headers_mut().insert(UPSTREAM_URL_HEADER, value);
            *request.uri_mut() = uri;
        }
        request
    }
}

impl HttpHandler for CursorRelay {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        request: Request<Body>,
    ) -> RequestOrResponse {
        self.route_request(request).into()
    }

    async fn should_intercept_connect(
        &mut self,
        _ctx: &HttpContext,
        request: &Request<Body>,
    ) -> bool {
        request
            .uri()
            .authority()
            .is_some_and(|authority| is_cursor_host(authority.host()))
    }

    async fn should_intercept_tls(
        &mut self,
        _ctx: &HttpContext,
        hello: hudsucker::rustls::server::ClientHello<'_>,
    ) -> bool {
        hello.server_name().is_some_and(is_cursor_host)
    }
}

pub fn is_cursor_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(host.as_str(), "api2.cursor.sh" | "api3.cursor.sh") || host.ends_with(".cursor.sh")
}

fn is_local_path(path: &str) -> bool {
    matches!(
        path,
        "/agent.v1.AgentService/RunSSE"
            | "/aiserver.v1.InferenceService/RunInferenceSSE"
            | "/aiserver.v1.BidiService/BidiAppend"
            | "/aiserver.v1.AiService/AvailableDocs"
            | "/aiserver.v1.DashboardService/GetEffectiveUserPlugins"
            | "/aiserver.v1.DashboardService/GetUserPrivacyMode"
            | "/agent.v1.AgentService/UpdateConversationMetadata"
            | "/aiserver.v1.AiService/GetServerConfig"
            | "/aiserver.v1.ServerConfigService/GetServerConfig"
            | "/aiserver.v1.AiService/AvailableModels"
            | "/agent.v1.AgentService/GetUsableModels"
            | "/aiserver.v1.AiService/GetUsableModels"
            | "/agent.v1.AgentService/GetDefaultModelForCli"
            | "/aiserver.v1.AiService/GetDefaultModelForCli"
            | "/aiserver.v1.AiService/GetDefaultModel"
            | "/aiserver.v1.AiService/GetDefaultModelNudgeData"
            | "/aiserver.v1.AuthService/GetEmail"
            | "/aiserver.v1.AuthService/GetUserMeta"
            | "/aiserver.v1.DashboardService/GetMe"
            | "/aiserver.v1.DashboardService/GetTeams"
            | "/aiserver.v1.DashboardService/GetUserProfile"
            | "/aiserver.v1.DashboardService/GetCurrentPeriodUsage"
            | "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants"
            | "/aiserver.v1.AiService/KnowledgeBaseAdd"
            | "/aiserver.v1.AiService/KnowledgeBaseList"
            | "/aiserver.v1.AiService/KnowledgeBaseUpdate"
            | "/aiserver.v1.AiService/KnowledgeBaseRemove"
            | "/aiserver.v1.AiService/WriteGitCommitMessage"
            | "/aiserver.v1.NetworkService/IsConnected"
            | "/aiserver.v1.AnalyticsService/BootstrapStatsig"
            | "/auth/full_stripe_profile"
            | "/auth/stripe_profile"
    )
}

fn should_route_locally(path: &str, tab_mode: TabMode) -> bool {
    is_local_path(path) || (is_tab_path(path) && tab_mode != TabMode::Direct)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_https_uses_forwarder_without_dispatching_remote_paths_locally() {
        let backend = "127.0.0.1:51526".parse().unwrap();
        let relay = CursorRelay {
            backend,
            tab_mode: Arc::new(RwLock::new(TabMode::Direct)),
        };
        for original in [
            "https://api2.cursor.sh/updates/api/update/test?track=stable",
            "https://api3.cursor.sh/__byok-api__/api/models",
        ] {
            let req = Request::builder()
                .uri(original)
                .header(UPSTREAM_URL_HEADER, "https://other.cursor.sh/")
                .body(Body::empty())
                .unwrap();
            let req = relay.route_request(req);
            assert_eq!(
                req.uri().to_string(),
                "http://127.0.0.1:51526/__byok-api__/cursor-forward"
            );
            assert_eq!(req.headers()[UPSTREAM_URL_HEADER], original);
        }
        for (method, uri) in [
            ("CONNECT", "api2.cursor.sh:443"),
            ("GET", "https://example.org/"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            assert_eq!(relay.route_request(req).uri().to_string(), uri);
        }
    }

    #[tokio::test]
    async fn official_update_connects_to_original_host_via_configured_proxy() {
        use crate::{
            api::cursor::proxy::{self, CursorProxy},
            network::NetworkClients,
            store::{ProxyMode, ProxySettingsInput, Store},
        };
        use axum::{routing::any, Extension, Router};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tower::ServiceExt;

        let mock = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: format!("http://{}", mock.local_addr().unwrap()),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        let relay = CursorRelay {
            backend: "127.0.0.1:51526".parse().unwrap(),
            tab_mode: Arc::new(RwLock::new(TabMode::Direct)),
        };
        let original = "https://api2.cursor.sh/updates/api/update/test?track=stable";
        let request = relay.route_request(Request::get(original).body(Body::empty()).unwrap());
        let router = Router::new()
            .route(OFFICIAL_FORWARD_PATH, any(proxy::forward))
            .layer(Extension(CursorProxy::cursor(NetworkClients::new(store))));
        let (request_head, response) =
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::join!(
                    async {
                        let (mut socket, _) = mock.accept().await.unwrap();
                        let mut first_line = String::new();
                        BufReader::new(&mut socket)
                            .read_line(&mut first_line)
                            .await
                            .unwrap();
                        socket
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .unwrap();
                        first_line
                    },
                    router.oneshot(request.map(axum::body::Body::new))
                )
            })
            .await
            .unwrap();
        assert_eq!(request_head, "CONNECT api2.cursor.sh:443 HTTP/1.1\r\n");
        assert_eq!(response.unwrap().status(), 502);
    }

    #[test]
    fn cursor_cli_transport_and_model_metadata_routes_stay_local() {
        for path in [
            "/aiserver.v1.AiService/GetServerConfig",
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            "/agent.v1.AgentService/GetDefaultModelForCli",
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            "/aiserver.v1.AiService/GetDefaultModel",
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            "/aiserver.v1.AiService/AvailableDocs",
            "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            "/aiserver.v1.AuthService/GetUserMeta",
            "/agent.v1.AgentService/UpdateConversationMetadata",
            "/auth/full_stripe_profile",
            "/auth/stripe_profile",
        ] {
            assert!(is_local_path(path), "{path} must not reach Cursor upstream");
        }
    }
}
