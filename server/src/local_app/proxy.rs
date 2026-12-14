//! Configures the local application proxy.
use std::{net::SocketAddr, sync::Arc};

use hudsucker::{
    certificate_authority::{CertificateAuthority, RcgenAuthority},
    hyper::{http::uri::Authority, Request, Response, StatusCode, Uri},
    rustls::{crypto::aws_lc_rs, ServerConfig},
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
    tunnels: Option<tokio_util::sync::DropGuard>,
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
        store: crate::store::Store,
    ) -> Result<(String, u16)> {
        if let Some(url) = self.url() {
            return Ok((url, self.port.unwrap_or_default()));
        }
        let listener = bind_proxy_listener(requested_port).await?;
        let address = listener.local_addr()?;
        let (stop, done) = oneshot::channel();
        let authority = NoAlpnAuthority(RcgenAuthority::new(
            ca.issuer,
            1_000,
            aws_lc_rs::default_provider(),
        ));
        let cancel = tokio_util::sync::CancellationToken::new();
        let proxy = Proxy::builder()
            .with_listener(listener)
            .with_ca(authority)
            .with_rustls_connector(aws_lc_rs::default_provider())
            .with_http_handler(ProxyHandler {
                relay: CursorRelay { backend, tab_mode },
                tunnels: super::tunnel::Tunnels::new(store, address.port(), cancel.clone()),
            })
            .with_graceful_shutdown(async move {
                let _ = done.await;
            })
            .build()
            .map_err(|error| Error::Store(format!("build Cursor proxy: {error}")))?;
        self.tunnels = Some(cancel.drop_guard());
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
        self.tunnels.take();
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

/// Omits the TLS ALPN extension on intercepted Cursor connections.
///
/// Node's `http2.connect` offers only `["h2"]` in ClientHello; advertising
/// `["http/1.1"]` makes rustls abort the handshake with fatal alert 120
/// (`no_application_protocol`), which Cursor treats as an internal error rather
/// than an HTTP/2 ALPN fallback trigger. Leaving `alpn_protocols` empty lets
/// TLS finish with no ALPN selected so Cursor's `http2UnavailableInterceptor`
/// cleanly downgrades the daemon to `http1_sse` (`RunInferenceSSE` + `BidiAppend`).
struct NoAlpnAuthority(RcgenAuthority);

impl CertificateAuthority for NoAlpnAuthority {
    async fn gen_server_config(&self, authority: &Authority) -> Arc<ServerConfig> {
        let mut config = (*self.0.gen_server_config(authority).await).clone();
        config.alpn_protocols.clear();
        Arc::new(config)
    }
}

#[derive(Clone)]
struct CursorRelay {
    backend: SocketAddr,
    tab_mode: Arc<RwLock<TabMode>>,
}

impl CursorRelay {
    fn handle_cursor_request(&self, request: Request<Body>) -> RequestOrResponse {
        if is_agent_websocket_upgrade(&request) {
            tracing::info!(
                path = request.uri().path(),
                "refusing Cursor Agent WebSocket upgrade to keep traffic on HTTP/1.1"
            );
            return Response::builder()
                .status(StatusCode::UPGRADE_REQUIRED)
                .body(Body::empty())
                .expect("valid 426 response")
                .into();
        }
        self.route_request(request).into()
    }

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

#[derive(Clone)]
struct ProxyHandler {
    relay: CursorRelay,
    tunnels: super::tunnel::Tunnels,
}

impl HttpHandler for ProxyHandler {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        request: Request<Body>,
    ) -> RequestOrResponse {
        if request.method() == hudsucker::hyper::Method::CONNECT
            && !is_cursor_host(request.uri().host().unwrap_or_default())
        {
            return self.tunnels.handle(request).await.into();
        }
        self.relay.handle_cursor_request(request)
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

fn is_agent_websocket_upgrade(request: &Request<Body>) -> bool {
    let uri = request.uri();
    is_cursor_host(uri.host().unwrap_or_default())
        && uri.path() == "/agent/v1/run"
        && request
            .headers()
            .contains_key(hudsucker::hyper::header::UPGRADE)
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

    #[tokio::test]
    async fn marketplace_connect_uses_configured_proxy_without_terminating_tls() {
        use crate::store::{ProxyMode, ProxySettingsInput, Store};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpStream;

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let store = Store::connect("sqlite::memory:").await.unwrap();
        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: format!("http://{}", upstream.local_addr().unwrap()),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        let ca = LoadedCa {
            issuer: rcgen::Issuer::new(
                rcgen::CertificateParams::default(),
                rcgen::KeyPair::generate().unwrap(),
            ),
        };
        let mut relay = ProxyRuntime::default();
        let (_, port) = relay
            .start(
                "127.0.0.1:1".parse().unwrap(),
                ca,
                0,
                Arc::new(RwLock::new(TabMode::Direct)),
                store,
            )
            .await
            .unwrap();
        let target = "marketplace.cursorapi.com:443";
        let connect = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        let mut client = BufReader::new(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
        client
            .get_mut()
            .write_all(connect.as_bytes())
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (peer, _) = upstream.accept().await.unwrap();
            let mut peer = BufReader::new(peer);
            let mut line = String::new();
            peer.read_line(&mut line).await.unwrap();
            assert_eq!(line, format!("CONNECT {target} HTTP/1.1\r\n"));
            while {
                line.clear();
                peer.read_line(&mut line).await.unwrap() > 0 && line != "\r\n"
            } {}
            peer.get_mut().write_all(b"HTTP/1.").await.unwrap();
            peer.get_mut()
                .write_all(b"1 200 OK\r\n\r\nhello!")
                .await
                .unwrap();
            line.clear();
            client.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("HTTP/1.1 200"));
            while {
                line.clear();
                client.read_line(&mut line).await.unwrap() > 0 && line != "\r\n"
            } {}
            let mut bytes = [0; 6];
            client.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"hello!");
            client.get_mut().write_all(b"opaque").await.unwrap();
            peer.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"opaque");
            peer.get_mut().write_all(b"result").await.unwrap();
            client.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"result");
        })
        .await
        .expect("the configured upstream must receive the CONNECT and relay bytes");
        drop(client);
        relay.stop().await;
    }

    #[tokio::test]
    #[ignore = "requires network access to the live Cursor marketplace"]
    async fn marketplace_search_and_vsix_download_via_system_proxy() {
        let store = crate::store::Store::connect("sqlite::memory:")
            .await
            .unwrap();
        let ca = LoadedCa {
            issuer: rcgen::Issuer::new(
                rcgen::CertificateParams::default(),
                rcgen::KeyPair::generate().unwrap(),
            ),
        };
        let mut relay = ProxyRuntime::default();
        let (url, _) = relay
            .start(
                "127.0.0.1:1".parse().unwrap(),
                ca,
                0,
                Arc::new(RwLock::new(TabMode::Direct)),
                store,
            )
            .await
            .unwrap();
        let client = reqwest::Client::builder()
            .use_native_tls()
            .proxy(reqwest::Proxy::all(url).unwrap())
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap();
        let result: serde_json::Value = client.post("https://marketplace.cursorapi.com/_apis/public/gallery/extensionquery")
            .header("accept", "application/json;api-version=3.0-preview.1")
            .json(&serde_json::json!({"filters":[{"criteria":[{"filterType":10,"value":"python"}],"pageNumber":1,"pageSize":1}],"flags":0}))
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let files = result["results"][0]["extensions"][0]["versions"][0]["files"]
            .as_array()
            .unwrap();
        let package = files
            .iter()
            .find(|f| f["assetType"] == "Microsoft.VisualStudio.Services.VSIXPackage")
            .unwrap()["source"]
            .as_str()
            .unwrap();
        assert!(package.starts_with("https://"));
        let bytes = client
            .get(package)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        assert!(archive.by_name("extension/package.json").is_ok());
        relay.stop().await;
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

    #[tokio::test]
    async fn cursor_mitm_alpn_is_empty_so_h2_only_clients_downgrade_cleanly() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpStream;

        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let issuer = rcgen::Issuer::new(ca_params, ca_key);

        let authority = NoAlpnAuthority(RcgenAuthority::new(
            issuer,
            16,
            aws_lc_rs::default_provider(),
        ));
        let server_cfg = authority
            .gen_server_config(&Authority::from_static("api2.cursor.sh"))
            .await;
        assert!(server_cfg.alpn_protocols.is_empty());

        // End-to-end TLS handshake with an h2-only ClientHello (matching Node's http2.connect).
        let ca_key2 = rcgen::KeyPair::generate().unwrap();
        let mut ca_params2 = rcgen::CertificateParams::default();
        ca_params2.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_cert2 = ca_params2.self_signed(&ca_key2).unwrap();
        let ca_der2 = ca_cert2.der().clone();
        let store = crate::store::Store::connect("sqlite::memory:")
            .await
            .unwrap();
        let mut relay = ProxyRuntime::default();
        let (_, port) = relay
            .start(
                "127.0.0.1:1".parse().unwrap(),
                LoadedCa {
                    issuer: rcgen::Issuer::new(ca_params2, ca_key2),
                },
                0,
                Arc::new(RwLock::new(TabMode::Direct)),
                store,
            )
            .await
            .unwrap();

        let mut stream = BufReader::new(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
        stream
            .get_mut()
            .write_all(b"CONNECT api2.cursor.sh:443 HTTP/1.1\r\nHost: api2.cursor.sh:443\r\n\r\n")
            .await
            .unwrap();
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 200"), "unexpected: {line}");
        while {
            line.clear();
            stream.read_line(&mut line).await.unwrap() > 0 && line != "\r\n"
        } {}

        let mut roots = hudsucker::rustls::RootCertStore::empty();
        roots.add(ca_der2).unwrap();
        let mut client_cfg = hudsucker::rustls::ClientConfig::builder_with_provider(Arc::new(
            aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        client_cfg.alpn_protocols = vec![b"h2".to_vec()];

        let mut conn = hudsucker::rustls::ClientConnection::new(
            Arc::new(client_cfg),
            "api2.cursor.sh".try_into().unwrap(),
        )
        .unwrap();
        let mut tcp = stream.into_inner();
        let mut buf = [0u8; 4096];
        while conn.is_handshaking() {
            let mut out = Vec::new();
            while conn.wants_write() {
                conn.write_tls(&mut out).unwrap();
            }
            if !out.is_empty() {
                tcp.write_all(&out).await.unwrap();
            }
            if conn.wants_read() {
                let n = tcp.read(&mut buf).await.unwrap();
                assert!(n > 0, "TLS peer closed before handshake completed");
                let mut slice = &buf[..n];
                conn.read_tls(&mut slice).unwrap();
                conn.process_new_packets()
                    .expect("h2-only ClientHello must complete TLS without alert 120");
            }
        }
        assert_eq!(conn.alpn_protocol(), None);
        drop(tcp);
        relay.stop().await;
    }

    #[test]
    fn agent_websocket_upgrade_is_refused_with_426() {
        let relay = CursorRelay {
            backend: "127.0.0.1:51526".parse().unwrap(),
            tab_mode: Arc::new(RwLock::new(TabMode::Direct)),
        };
        let upgrade = Request::builder()
            .uri("https://api2.cursor.sh/agent/v1/run")
            .header(hudsucker::hyper::header::UPGRADE, "websocket")
            .body(Body::empty())
            .unwrap();
        match relay.handle_cursor_request(upgrade) {
            RequestOrResponse::Response(response) => {
                assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
            }
            RequestOrResponse::Request(_) => {
                panic!("agent WebSocket upgrade must be refused with 426");
            }
        }

        let other_ws = Request::builder()
            .uri("https://api2.cursor.sh/other/ws")
            .header(hudsucker::hyper::header::UPGRADE, "websocket")
            .body(Body::empty())
            .unwrap();
        assert!(matches!(
            relay.handle_cursor_request(other_ws),
            RequestOrResponse::Request(_)
        ));
    }
}
