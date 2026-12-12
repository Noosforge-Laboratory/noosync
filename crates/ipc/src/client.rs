//! Client side of the local API (used by the desktop app and CLI).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use noosync_core::Paths;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::api::{
    API_VERSION, ApiResult, AttachRequest, ClientMessage, Event, Request, ResponseData,
    ServerMessage,
};
use crate::frame::{read_json, write_json};
use crate::server::LocalIo;
use crate::{IpcError, read_token};

type Pending = Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<ApiResult>>>>;

/// A connection to the agent. Cheap to share behind an `Arc`.
pub struct Client {
    tx: mpsc::Sender<ClientMessage>,
    pending: Pending,
    next_id: AtomicU64,
    events: Mutex<Option<mpsc::Receiver<Event>>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Client")
    }
}

impl Client {
    /// Connect to the agent described by `paths`.
    pub async fn connect(paths: &Paths) -> Result<Self, IpcError> {
        let token = read_token(&paths.ipc_token_file())?;
        #[cfg(unix)]
        {
            let sock = paths.ipc_socket();
            let stream = tokio::net::UnixStream::connect(&sock)
                .await
                .map_err(|_| IpcError::NotRunning(sock.display().to_string()))?;
            Self::handshake(stream, token.as_str()).await
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ClientOptions;
            let name = paths.ipc_pipe_name();
            let mut attempts = 0;
            let stream = loop {
                match ClientOptions::new().open(&name) {
                    Ok(s) => break s,
                    // ERROR_PIPE_BUSY: all instances in use; retry briefly.
                    Err(e) if e.raw_os_error() == Some(231) && attempts < 20 => {
                        attempts += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                    Err(_) => return Err(IpcError::NotRunning(name)),
                }
            };
            Self::handshake(stream, token.as_str()).await
        }
    }

    /// Open a dedicated session connection (for example a remote desktop
    /// view). After this returns, the connection carries protocol envelopes.
    pub async fn attach(paths: &Paths, request: AttachRequest) -> Result<LocalIo, IpcError> {
        let token = read_token(&paths.ipc_token_file())?;
        #[cfg(unix)]
        {
            let sock = paths.ipc_socket();
            let stream = tokio::net::UnixStream::connect(&sock)
                .await
                .map_err(|_| IpcError::NotRunning(sock.display().to_string()))?;
            Self::attach_over(stream, token.as_str(), request).await
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ClientOptions;
            let name = paths.ipc_pipe_name();
            let mut attempts = 0;
            let stream = loop {
                match ClientOptions::new().open(&name) {
                    Ok(s) => break s,
                    Err(e) if e.raw_os_error() == Some(231) && attempts < 20 => {
                        attempts += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                    Err(_) => return Err(IpcError::NotRunning(name)),
                }
            };
            Self::attach_over(stream, token.as_str(), request).await
        }
    }

    /// [`Client::attach`] over an established stream.
    pub async fn attach_over<S>(
        stream: S,
        token: &str,
        request: AttachRequest,
    ) -> Result<LocalIo, IpcError>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (mut reader, mut writer) = tokio::io::split(stream);
        write_json(
            &mut writer,
            &ClientMessage::Attach {
                token: token.to_string(),
                api_version: API_VERSION,
                request,
            },
        )
        .await?;
        match read_json::<_, ServerMessage>(&mut reader).await? {
            ServerMessage::Welcome { .. } => Ok(LocalIo {
                reader: Box::pin(reader),
                writer: Box::pin(writer),
            }),
            _ => Err(IpcError::Unauthorized),
        }
    }

    /// Authenticate over an established stream.
    pub async fn handshake<S>(stream: S, token: &str) -> Result<Self, IpcError>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (mut reader, mut writer) = tokio::io::split(stream);
        write_json(
            &mut writer,
            &ClientMessage::Hello {
                token: token.to_string(),
                api_version: API_VERSION,
            },
        )
        .await?;
        match read_json::<_, ServerMessage>(&mut reader).await? {
            ServerMessage::Welcome { .. } => {}
            _ => return Err(IpcError::Unauthorized),
        }
        let (tx, mut rx) = mpsc::channel::<ClientMessage>(64);
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if write_json(&mut writer, &m).await.is_err() {
                    break;
                }
            }
        });
        let pending: Pending = Arc::default();
        let (etx, erx) = mpsc::channel::<Event>(512);
        let p = pending.clone();
        tokio::spawn(async move {
            let lagged = AtomicBool::new(false);
            while let Ok(msg) = read_json::<_, ServerMessage>(&mut reader).await {
                match msg {
                    ServerMessage::Response { id, result } => {
                        let waiter = p.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        if let Some(w) = waiter {
                            let _ = w.send(result);
                        }
                    }
                    ServerMessage::Event { event } => {
                        if lagged.load(Ordering::Relaxed) && etx.try_send(Event::Lagged).is_ok() {
                            lagged.store(false, Ordering::Relaxed);
                        }
                        if etx.try_send(event).is_err() {
                            lagged.store(true, Ordering::Relaxed);
                        }
                    }
                    ServerMessage::Welcome { .. } | ServerMessage::Error { .. } => {}
                }
            }
            // Fail outstanding calls.
            p.lock().unwrap_or_else(|e| e.into_inner()).clear();
        });
        Ok(Self {
            tx,
            pending,
            next_id: AtomicU64::new(1),
            events: Mutex::new(Some(erx)),
        })
    }

    /// Send a request and wait for its response.
    pub async fn call(&self, request: Request) -> Result<ResponseData, IpcError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (otx, orx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, otx);
        self.tx
            .send(ClientMessage::Request { id, request })
            .await
            .map_err(|_| IpcError::Closed)?;
        match orx.await.map_err(|_| IpcError::Closed)? {
            ApiResult::Ok(d) => Ok(d),
            ApiResult::Err(e) => Err(IpcError::Api(e)),
        }
    }

    /// Subscribe to agent events. Can be called once per client.
    pub async fn subscribe(&self) -> Result<mpsc::Receiver<Event>, IpcError> {
        let rx = self
            .events
            .lock()
            .await
            .take()
            .ok_or_else(|| IpcError::Api("already subscribed".into()))?;
        self.call(Request::Subscribe).await?;
        Ok(rx)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::api::*;
    use crate::{Handler, Listener, load_or_create_token};
    use tokio::sync::broadcast;

    struct Echo(broadcast::Sender<Event>);

    impl Handler for Echo {
        async fn handle(&self, request: Request) -> Result<ResponseData, String> {
            match request {
                Request::Ping { device_id } if device_id == "fail" => Err("boom".into()),
                Request::Ping { .. } => {
                    let _ = self.0.send(Event::DevicesChanged);
                    Ok(ResponseData::Pong { rtt_ms: 1.5 })
                }
                _ => Ok(ResponseData::Done),
            }
        }
        fn subscribe(&self) -> broadcast::Receiver<Event> {
            self.0.subscribe()
        }
    }

    #[tokio::test]
    async fn request_response_events_and_auth() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path().to_path_buf());
        let listener = Listener::bind(&paths).unwrap();
        let token = load_or_create_token(&paths.ipc_token_file()).unwrap();
        let (etx, _) = broadcast::channel(16);
        let handler = Arc::new(Echo(etx));
        tokio::spawn(listener.run(handler, token));

        let client = Client::connect(&paths).await.unwrap();
        let mut events = client.subscribe().await.unwrap();
        let r = client
            .call(Request::Ping {
                device_id: "x".into(),
            })
            .await
            .unwrap();
        assert_eq!(r, ResponseData::Pong { rtt_ms: 1.5 });
        assert_eq!(events.recv().await.unwrap(), Event::DevicesChanged);
        let e = client
            .call(Request::Ping {
                device_id: "fail".into(),
            })
            .await
            .unwrap_err();
        assert_eq!(e.to_string(), "boom");

        // Wrong token is refused.
        let stream = tokio::net::UnixStream::connect(paths.ipc_socket())
            .await
            .unwrap();
        assert!(matches!(
            Client::handshake(stream, "wrong").await,
            Err(IpcError::Unauthorized)
        ));

        // A second agent cannot steal the socket while the first is alive.
        assert!(Listener::bind(&paths).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.ipc_socket())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[tokio::test]
    async fn not_running_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path().to_path_buf());
        assert!(matches!(
            Client::connect(&paths).await,
            Err(IpcError::NotRunning(_))
        ));
    }
}
