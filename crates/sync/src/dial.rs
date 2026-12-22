use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::MaybeTlsStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::{Error as WsError, UrlError};
use tokio_tungstenite::tungstenite::{
    handshake::client::{Request, generate_key},
    http::HeaderMap,
    protocol::WebSocketConfig,
};

use crate::edge_route::{self, Router};

const STAGGER: Duration = Duration::from_millis(250);
const DIAL_TIMEOUT: Duration = Duration::from_secs(20);
const EDGE_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(8);

pub type WsStream = crate::socket::Connection<MaybeTlsStream<crate::socket::ProgressIo<TcpStream>>>;

pub async fn connect_ws(url: &str) -> Result<WsStream, WsError> {
    connect_ws_with_headers(url).await.map(|(ws, _)| ws)
}

pub async fn connect_ws_with_headers(url: &str) -> Result<(WsStream, HeaderMap), WsError> {
    let connection = connect_request(
        url.into_client_request()?,
        ws_config(),
        DIAL_TIMEOUT,
        edge_route::shared(),
    )
    .await?;
    crate::wake::notify_online();
    Ok(connection)
}

pub async fn connect_ws_request(
    request: Request,
    config: WebSocketConfig,
    timeout: Duration,
) -> Result<WsStream, WsError> {
    connect_request(request, config, timeout, edge_route::shared())
        .await
        .map(|(socket, _)| socket)
}

async fn connect_request(
    request: Request,
    config: WebSocketConfig,
    timeout: Duration,
    router: &Arc<Router>,
) -> Result<(WsStream, HeaderMap), WsError> {
    let url = reqwest::Url::parse(&request.uri().to_string()).ok();
    if let Some(url) = url.filter(|url| router.index(url).is_some()) {
        tokio::time::timeout(DIAL_TIMEOUT, connect_edge(request, config, &url, router))
            .await
            .map_err(|_| dial_timeout())?
    } else {
        tokio::time::timeout(timeout, connect_ws_inner(request, config))
            .await
            .map_err(|_| dial_timeout())?
    }
}

async fn connect_edge(
    request: Request,
    config: WebSocketConfig,
    url: &reqwest::Url,
    router: &Arc<Router>,
) -> Result<(WsStream, HeaderMap), WsError> {
    let mut index = router.select().await;
    for last_attempt in [false, true] {
        let mut routed = request.clone();
        if last_attempt {
            routed
                .headers_mut()
                .insert("sec-websocket-key", generate_key().parse()?);
        }
        let url = router.rewrite(url, index);
        *routed.uri_mut() = url
            .as_str()
            .parse()
            .map_err(|_| WsError::Url(UrlError::NoHostName))?;
        let host = routed
            .uri()
            .authority()
            .ok_or(WsError::Url(UrlError::NoHostName))?
            .as_str()
            .parse()?;
        routed.headers_mut().insert("host", host);
        let result = tokio::time::timeout(EDGE_ATTEMPT_TIMEOUT, connect_ws_inner(routed, config))
            .await
            .unwrap_or_else(|_| Err(dial_timeout()));
        match result {
            Ok((connection, headers)) => {
                router.succeeded(index);
                connection.progress.set_route(router.clone(), index);
                return Ok((connection, headers));
            }
            Err(error) => {
                let retryable = match &error {
                    WsError::Http(response) => {
                        edge_route::temporary_status(response.status().as_u16())
                    }
                    WsError::Io(_) | WsError::Tls(_) | WsError::Protocol(_) => true,
                    _ => false,
                };
                if !retryable {
                    return Err(error);
                }
                let next = router.failed(index);
                if last_attempt || next == index {
                    return Err(error);
                }
                index = next;
            }
        }
    }
    unreachable!("bounded dial attempts")
}

fn dial_timeout() -> WsError {
    WsError::Io(io::Error::new(
        io::ErrorKind::TimedOut,
        "WebSocket dial timed out",
    ))
}

fn ws_config() -> WebSocketConfig {
    const MAX_MESSAGE_BYTES: usize = 512 << 20;
    WebSocketConfig {
        max_message_size: Some(MAX_MESSAGE_BYTES),
        max_frame_size: Some(MAX_MESSAGE_BYTES),
        ..Default::default()
    }
}

async fn connect_ws_inner(
    request: Request,
    config: WebSocketConfig,
) -> Result<(WsStream, HeaderMap), WsError> {
    let uri = request.uri();
    let host = uri
        .host()
        .ok_or(WsError::Url(UrlError::NoHostName))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
        Some("wss") => 443,
        _ => 80,
    });
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await?
        .collect();
    let stream = race_connect(interleave_families(addrs))
        .await
        .map_err(|err| io::Error::new(err.kind(), format!("{host}:{port}: {err}")))?;
    let _ = stream.set_nodelay(true);
    let (stream, progress) = crate::socket::ProgressIo::new(stream);
    let (ws, response) =
        tokio_tungstenite::client_async_tls_with_config(request, stream, Some(config), None)
            .await?;
    Ok((
        crate::socket::Connection {
            socket: ws,
            progress,
        },
        response.headers().clone(),
    ))
}

async fn race_connect(mut queue: VecDeque<SocketAddr>) -> io::Result<TcpStream> {
    let Some(first) = queue.pop_front() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no addresses resolved",
        ));
    };
    let mut pending = FuturesUnordered::new();
    pending.push(TcpStream::connect(first));
    let stagger = tokio::time::sleep(STAGGER);
    tokio::pin!(stagger);

    loop {
        tokio::select! {
            res = pending.next(), if !pending.is_empty() => match res {
                Some(Ok(stream)) => return Ok(stream),
                Some(Err(err)) => {
                    match queue.pop_front() {
                        Some(addr) => {
                            pending.push(TcpStream::connect(addr));
                            stagger.as_mut().reset(tokio::time::Instant::now() + STAGGER);
                        }
                        None if pending.is_empty() => return Err(err),
                        None => {}
                    }
                }
                None => unreachable!("guarded on !pending.is_empty()"),
            },
            _ = stagger.as_mut(), if !queue.is_empty() => {
                if let Some(addr) = queue.pop_front() {
                    pending.push(TcpStream::connect(addr));
                }
                stagger.as_mut().reset(tokio::time::Instant::now() + STAGGER);
            }
        }
    }
}

fn interleave_families(addrs: Vec<SocketAddr>) -> VecDeque<SocketAddr> {
    let first_is_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (preferred, other): (Vec<_>, Vec<_>) =
        addrs.into_iter().partition(|a| a.is_ipv6() == first_is_v6);
    let mut out = VecDeque::with_capacity(preferred.len() + other.len());
    let (mut preferred, mut other) = (preferred.into_iter(), other.into_iter());
    loop {
        match (preferred.next(), other.next()) {
            (None, None) => break,
            (a, b) => {
                out.extend(a);
                out.extend(b);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::SinkExt;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::{Message, http::Response};

    async fn entrance(
        status: Option<u16>,
    ) -> (
        String,
        mpsc::UnboundedReceiver<Request>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (stream, _) = accepted.unwrap();
                        let tx = tx.clone();
                        tasks.spawn(async move {
                            let socket = tokio_tungstenite::accept_hdr_async(stream, move |request: &Request, mut response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                if request.uri().path() == "/health" {
                                    let body = r#"{"ok":true,"auth":"workos"}"#;
                                    return Err(Response::builder().status(200).header("content-length", body.len()).body(Some(body.to_owned())).unwrap());
                                }
                                tx.send(request.clone()).unwrap();
                                if let Some(protocol) = request.headers().get("sec-websocket-protocol") {
                                    response.headers_mut().insert("sec-websocket-protocol", protocol.clone());
                                }
                                match status {
                                    Some(status) => Err(Response::builder().status(status).body(None).unwrap()),
                                    None => Ok(response),
                                }
                            }).await;
                            if let Ok(mut socket) = socket {
                                let _ = socket.send(Message::Text("x".repeat(2048))).await;
                                std::future::pending::<()>().await;
                            }
                        });
                    }
                    _ = tasks.join_next(), if !tasks.is_empty() => {}
                }
            }
        });
        (origin, rx, task)
    }

    #[tokio::test]
    async fn websocket_fails_over_sequentially_preserving_credentials_query_and_limits() {
        let (a, mut seen_a, task_a) = entrance(Some(503)).await;
        let (b, mut seen_b, task_b) = entrance(None).await;
        let router = crate::edge_route::Router::new([&a, &b]);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network-route.json"),
            serde_json::json!({"origin": a}).to_string(),
        )
        .unwrap();
        router.configure_cache(dir.path());
        let mut request = format!(
            "{}/preview/org/ws?device=abc&token=test",
            a.replace("http:", "ws:")
        )
        .into_client_request()
        .unwrap();
        request
            .headers_mut()
            .insert("authorization", "Bearer test-bearer".parse().unwrap());
        request
            .headers_mut()
            .insert("sec-websocket-protocol", "zerun-test".parse().unwrap());
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(1024);
        config.max_frame_size = Some(1024);
        let (mut socket, _) = connect_request(request, config, DIAL_TIMEOUT, &router)
            .await
            .unwrap();
        let first = seen_a.recv().await.unwrap();
        let second = seen_b.recv().await.unwrap();
        assert_eq!(first.uri().path_and_query(), second.uri().path_and_query());
        assert_eq!(second.headers()["authorization"], "Bearer test-bearer");
        assert_eq!(second.headers()["sec-websocket-protocol"], "zerun-test");
        assert_eq!(second.headers()["host"], b.trim_start_matches("http://"));
        assert_ne!(
            first.headers()["sec-websocket-key"],
            second.headers()["sec-websocket-key"]
        );
        assert!(matches!(
            socket.socket.next().await.unwrap(),
            Err(WsError::Capacity(_))
        ));
        task_a.abort();
        task_b.abort();
    }

    #[tokio::test]
    async fn websocket_auth_rejection_does_not_try_the_other_entrance() {
        let (a, mut seen_a, task_a) = entrance(Some(401)).await;
        let (b, mut seen_b, task_b) = entrance(Some(401)).await;
        let router = crate::edge_route::Router::new([&a, &b]);
        let request = format!("{}/ws", a.replace("http:", "ws:"))
            .into_client_request()
            .unwrap();
        let error = connect_request(request, ws_config(), DIAL_TIMEOUT, &router)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, WsError::Http(response) if response.status() == 401));
        let hits = usize::from(seen_a.try_recv().is_ok()) + usize::from(seen_b.try_recv().is_ok());
        assert_eq!(hits, 1);
        task_a.abort();
        task_b.abort();
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[tokio::test]
    async fn stalled_upgrade_has_an_overall_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            accepted_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        let mut dial = tokio::spawn(async move { connect_ws(&url).await });
        tokio::time::timeout(Duration::from_secs(5), accepted_rx)
            .await
            .unwrap()
            .unwrap();
        tokio::time::pause();
        let result = tokio::time::timeout(Duration::from_secs(21), &mut dial).await;
        server.abort();
        dial.abort();
        let err = result
            .expect("dial remained stuck after 21 seconds")
            .unwrap()
            .err()
            .expect("dial unexpectedly succeeded");
        assert!(matches!(err, WsError::Io(ref e) if e.kind() == io::ErrorKind::TimedOut));
    }

    #[test]
    fn interleaves_families_from_resolver_first_pick() {
        let ordered = interleave_families(vec![
            addr("[2001:db8::1]:443"),
            addr("[2001:db8::2]:443"),
            addr("192.0.2.1:443"),
            addr("192.0.2.2:443"),
            addr("192.0.2.3:443"),
        ]);
        let got: Vec<_> = ordered.into_iter().collect();
        assert_eq!(
            got,
            vec![
                addr("[2001:db8::1]:443"),
                addr("192.0.2.1:443"),
                addr("[2001:db8::2]:443"),
                addr("192.0.2.2:443"),
                addr("192.0.2.3:443"),
            ]
        );
    }

    #[test]
    fn single_family_passes_through() {
        let ordered = interleave_families(vec![addr("192.0.2.1:80"), addr("192.0.2.2:80")]);
        let got: Vec<_> = ordered.into_iter().collect();
        assert_eq!(got, vec![addr("192.0.2.1:80"), addr("192.0.2.2:80")]);
    }

    #[tokio::test]
    async fn blackholed_first_address_does_not_block_the_working_one() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let queue: VecDeque<SocketAddr> = vec![
            addr("192.0.2.1:9"),
            format!("127.0.0.1:{port}").parse().unwrap(),
        ]
        .into();
        let started = std::time::Instant::now();
        let stream = tokio::time::timeout(Duration::from_secs(5), race_connect(queue))
            .await
            .expect("raced connect hung on the blackholed address")
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap().port(), port);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "raced connect took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn all_failures_surface_the_last_error() {
        let a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (pa, pb) = (
            a.local_addr().unwrap().port(),
            b.local_addr().unwrap().port(),
        );
        drop((a, b));
        let queue: VecDeque<SocketAddr> = vec![
            format!("127.0.0.1:{pa}").parse().unwrap(),
            format!("127.0.0.1:{pb}").parse().unwrap(),
        ]
        .into();
        let err = tokio::time::timeout(Duration::from_secs(5), race_connect(queue))
            .await
            .expect("failed race must resolve promptly")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
    }
}
