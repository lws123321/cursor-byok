//! Opaque CONNECT forwarding for hosts outside the Cursor interception boundary.
use std::{io, time::Duration};

use hudsucker::{
    hyper::{self, Request, Response, StatusCode, Uri},
    Body,
};
use hyper_tls::HttpsConnector;
use hyper_util::{
    client::{
        legacy::connect::{
            proxy::{SocksV4, SocksV5},
            HttpConnector,
        },
        proxy::matcher::Matcher,
    },
    rt::TokioIo,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;
use tower_service::Service;

use crate::{
    network::{reject_self_proxy, LOCAL_NO_PROXY},
    store::Store,
};

type ConnectError = Box<dyn std::error::Error + Send + Sync>;
trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

#[derive(Clone)]
pub(super) struct Tunnels {
    store: Store,
    port: u16,
    cancel: CancellationToken,
}

impl Tunnels {
    pub fn new(store: Store, port: u16, cancel: CancellationToken) -> Self {
        Self {
            store,
            port,
            cancel,
        }
    }

    pub async fn handle(&self, mut req: Request<Body>) -> Response<Body> {
        let Some(authority) = req.uri().authority().filter(|a| {
            a.port_u16().is_some() && !a.as_str().contains('@') && req.uri().scheme().is_none()
        }) else {
            return empty(StatusCode::BAD_REQUEST);
        };
        let dst = Uri::builder()
            .scheme("https")
            .authority(authority.clone())
            .path_and_query("/")
            .build()
            .expect("validated authority");
        let mut upstream = tokio::select! {
            _ = self.cancel.cancelled() => return empty(StatusCode::SERVICE_UNAVAILABLE),
            result = tokio::time::timeout(Duration::from_secs(15), self.connect(dst)) => match result {
                Ok(Ok(stream)) => stream,
                Ok(Err(_)) => { tracing::debug!(target_host = authority.host(), "outbound tunnel connection failed"); return empty(StatusCode::BAD_GATEWAY); },
                Err(_) => return empty(StatusCode::GATEWAY_TIMEOUT),
            }
        };
        let upgrade = hyper::upgrade::on(&mut req);
        let cancel = self.cancel.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {},
                _ = async {
                    if let Ok(client) = upgrade.await {
                        let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(client), &mut upstream).await;
                    }
                } => {},
            }
        });
        empty(StatusCode::OK)
    }

    async fn connect(&self, dst: Uri) -> Result<Box<dyn Stream>, ConnectError> {
        let settings = self.store.proxy_settings_secret().await?;
        let matcher = if settings.mode.is_custom() {
            let mut proxy = url::Url::parse(&settings.address)?;
            proxy
                .set_password(None)
                .map_err(|_| "invalid proxy address")?;
            proxy
                .set_username("")
                .map_err(|_| "invalid proxy address")?;
            if settings.auth_enabled {
                proxy
                    .set_username(&settings.username)
                    .map_err(|_| "invalid proxy username")?;
                proxy
                    .set_password(Some(&settings.password))
                    .map_err(|_| "invalid proxy password")?;
            }
            Matcher::builder()
                .all(proxy.as_str())
                .no(LOCAL_NO_PROXY)
                .build()
        } else {
            Matcher::from_system()
        };
        let mut tcp = HttpConnector::new();
        tcp.enforce_http(false);
        let Some(proxy) = matcher.intercept(&dst) else {
            reject_self_proxy(&dst.to_string(), self.port)?;
            return Ok(Box::new(tcp.call(dst).await?.into_inner()));
        };
        reject_self_proxy(&proxy.uri().to_string(), self.port)?;
        let uri = proxy.uri().clone();
        match uri.scheme_str() {
            Some("http" | "https") => {
                let mut transport = HttpsConnector::new();
                let stream = transport.call(uri).await?;
                // Check the actual peer as well: DNS aliases can refer back to this listener.
                use hyper_util::client::legacy::connect::{Connection, HttpInfo};
                let mut extras = axum::http::Extensions::new();
                stream.connected().get_extras(&mut extras);
                if extras.get::<HttpInfo>().is_some_and(|i| {
                    i.remote_addr().ip().is_loopback() && i.remote_addr().port() == self.port
                }) {
                    return Err("outbound proxy connects back to this listener".into());
                }
                let (mut sender, connection) =
                    hyper::client::conn::http1::handshake(stream).await?;
                tokio::spawn(connection.with_upgrades());
                let authority = dst.authority().ok_or("missing tunnel destination")?;
                let mut req = Request::connect(authority.as_str())
                    .header(hyper::header::HOST, authority.as_str());
                if let Some(auth) = proxy.basic_auth() {
                    req = req.header(hyper::header::PROXY_AUTHORIZATION, auth);
                }
                let response = sender.send_request(req.body(Body::empty())?).await?;
                if !response.status().is_success() {
                    return Err("upstream refused CONNECT".into());
                }
                Ok(Box::new(TokioIo::new(hyper::upgrade::on(response).await?)))
            }
            Some(scheme @ ("socks4" | "socks4a" | "socks5" | "socks5h")) => {
                let dst = if matches!(scheme, "socks4" | "socks5") {
                    let address = tokio::net::lookup_host(dst.authority().unwrap().as_str())
                        .await?
                        .find(|a| scheme != "socks4" || a.is_ipv4())
                        .ok_or_else(|| io::Error::other("no address for SOCKS target"))?;
                    format!("https://{address}/").parse()?
                } else {
                    dst
                };
                let proxy_addr: Uri = format!(
                    "http://{}:{}/",
                    uri.host().ok_or("missing SOCKS host")?,
                    uri.port_u16().unwrap_or(1080)
                )
                .parse()?;
                if matches!(scheme, "socks4" | "socks4a") {
                    return Ok(Box::new(
                        SocksV4::new(proxy_addr, tcp).call(dst).await?.into_inner(),
                    ));
                }
                let mut socks = SocksV5::new(proxy_addr, tcp);
                if let Some((user, pass)) = proxy.raw_auth() {
                    socks = socks.with_auth(user.into(), pass.into());
                }
                Ok(Box::new(socks.call(dst).await?.into_inner()))
            }
            _ => Err("unsupported outbound proxy scheme".into()),
        }
    }
}

fn empty(status: StatusCode) -> Response<Body> {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = status;
    r
}
