use futures::{SinkExt, StreamExt};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc},
};
use tokio_tungstenite::tungstenite::Message;
use zeron_preview::{PreviewService, Scope, signaling};

struct Token;
#[async_trait::async_trait]
impl signaling::TokenSource for Token {
    async fn token(&self) -> anyhow::Result<String> {
        Ok("token".into())
    }
}

type Sockets = Arc<Mutex<std::collections::HashMap<String, mpsc::UnboundedSender<String>>>>;

async fn coordinator() -> (
    String,
    mpsc::UnboundedReceiver<String>,
    mpsc::UnboundedReceiver<String>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let sockets: Sockets = Default::default();
    let (refused, refusals) = mpsc::unbounded_channel();
    let (registered, registrations) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let sockets = sockets.clone();
            let refused = refused.clone();
            let registered = registered.clone();
            tokio::spawn(async move {
                use tokio_tungstenite::tungstenite::handshake::server::{
                    ErrorResponse, Request, Response,
                };
                let mut device = String::new();
                let admit = |request: &Request, response: Response| {
                    let query = request.uri().query().unwrap_or_default();
                    let mut sign_in = false;
                    for (key, value) in query.split('&').filter_map(|p| p.split_once('=')) {
                        match key {
                            "device" => device = value.to_owned(),
                            "signIn" => sign_in = value == "1",
                            _ => {}
                        }
                    }
                    if !sign_in {
                        let _ = refused.send(device.clone());
                        let mut response = ErrorResponse::new(Some("Device limit reached".into()));
                        *response.status_mut() =
                            tokio_tungstenite::tungstenite::http::StatusCode::TOO_MANY_REQUESTS;
                        return Err(response);
                    }
                    Ok(response)
                };
                let Ok(ws) = tokio_tungstenite::accept_hdr_async(socket, admit).await else {
                    return;
                };
                let (mut write, mut read) = ws.split();
                let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                sockets.lock().await.insert(device.clone(), tx);
                let _ = registered.send(device.clone());
                tokio::spawn(async move {
                    while let Some(text) = rx.recv().await {
                        if write.send(Message::Text(text)).await.is_err() {
                            break;
                        }
                    }
                });
                while let Some(Ok(message)) = read.next().await {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    if text.as_str() == "ping" {
                        if let Some(me) = sockets.lock().await.get(&device) {
                            let _ = me.send("pong".into());
                        }
                        continue;
                    }
                    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                    if value["type"] == "signal" {
                        let to = value["to"].as_str().unwrap().to_owned();
                        let out = serde_json::json!({"type":"signal","from":device,"signal":value["signal"]});
                        if let Some(target) = sockets.lock().await.get(&to) {
                            let _ = target.send(out.to_string());
                        }
                    }
                }
            });
        }
    });
    (format!("http://{address}"), refusals, registrations)
}

async fn wait_for_devices(
    events: &mut mpsc::UnboundedReceiver<String>,
    host: &str,
    requester: &str,
) {
    let mut pending = HashSet::from([host, requester]);
    while !pending.is_empty() {
        let device = events.recv().await.expect("coordinator stopped");
        pending.remove(device.as_str());
    }
}

async fn service(dir: &std::path::Path, device: &str, edge: &str) -> PreviewService {
    let service = PreviewService::new(
        dir.join(format!("{device}.json")),
        device.into(),
        device.into(),
    )
    .unwrap();
    service
        .start(
            Arc::new(Scope::default),
            Some(signaling::Config {
                edge_url: edge.into(),
                org_id: "org".into(),
                tokens: Arc::new(Token),
            }),
        )
        .await
        .unwrap();
    service
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_remote_sign_in_reaches_the_running_devices_callback() {
    let dir = tempfile::tempdir().unwrap();
    let (edge, mut refusals, mut registrations) = coordinator().await;
    for (host_id, requester_id) in [("device-b", "device-a"), ("device-c", "device-d")] {
        let host = service(dir.path(), host_id, &edge).await;
        let requester = service(dir.path(), requester_id, &edge).await;
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_devices(&mut refusals, host_id, requester_id),
        )
        .await
        .expect("both devices refused before sign-in");

        let callback = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let callback_port = callback.local_addr().unwrap().port();
        let cli = tokio::spawn(async move {
            let (mut socket, _) = callback.accept().await.unwrap();
            let mut request = vec![0u8; 256];
            let n = socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            String::from_utf8_lossy(&request[..n]).into_owned()
        });
        host.callback_routes().register(
            "login-1",
            callback_port,
            requester_id,
            Duration::from_secs(60),
        );

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_port = probe.local_addr().unwrap().port();
        drop(probe);
        requester
            .open_login_tunnel("login-1", host_id, local_port, Duration::from_secs(60))
            .await
            .unwrap();
        // Signals to devices the coordinator has yet to register are dropped.
        tokio::time::timeout(
            Duration::from_secs(10),
            wait_for_devices(&mut registrations, host_id, requester_id),
        )
        .await
        .expect("both devices registered for sign-in");

        let mut browser = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
        browser
            .write_all(b"GET /callback?code=x HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut reply = String::new();
        tokio::time::timeout(Duration::from_secs(40), browser.read_to_string(&mut reply))
            .await
            .expect("callback reply in time")
            .unwrap();
        assert!(
            reply.ends_with("ok"),
            "{host_id}<-{requester_id}: {reply:?}"
        );
        assert!(cli.await.unwrap().starts_with("GET /callback?code=x"));
        requester.close_login_tunnel("login-1");
        host.shutdown().await;
        requester.shutdown().await;
    }
}
