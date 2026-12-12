//! Agent side of the local API.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use noosync_core::Paths;
use std::pin::Pin;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Semaphore, broadcast, mpsc};

use crate::api::{
    API_VERSION, ApiResult, AttachRequest, ClientMessage, Event, Request, ResponseData,
    ServerMessage,
};
use crate::frame::{read_json, write_json};
use crate::{IpcError, Token};

/// Implemented by the agent.
pub trait Handler: Send + Sync + 'static {
    fn handle(&self, request: Request)
    -> impl Future<Output = Result<ResponseData, String>> + Send;
    fn subscribe(&self) -> broadcast::Receiver<Event>;
    /// Serve a dedicated session connection. The default refuses it.
    fn attach(&self, request: AttachRequest, io: LocalIo) -> impl Future<Output = ()> + Send {
        let _ = (request, io);
        async {}
    }
}

/// Both halves of an authenticated local connection handed to
/// [`Handler::attach`].
pub struct LocalIo {
    pub reader: Pin<Box<dyn AsyncRead + Send>>,
    pub writer: Pin<Box<dyn AsyncWrite + Send>>,
}

impl std::fmt::Debug for LocalIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalIo")
    }
}

const MAX_CONNECTIONS: usize = 32;
const MAX_INFLIGHT_PER_CONNECTION: usize = 16;
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// Serve one already-accepted local connection until it closes.
pub async fn serve_connection<S, H>(
    stream: S,
    handler: Arc<H>,
    token: Token,
) -> Result<(), IpcError>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    H: Handler,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let hello: ClientMessage = tokio::time::timeout(HELLO_TIMEOUT, read_json(&mut reader))
        .await
        .map_err(|_| IpcError::Unauthorized)??;
    match hello {
        ClientMessage::Hello { token: t, .. } if token.matches(&t) => {}
        ClientMessage::Attach {
            token: t, request, ..
        } if token.matches(&t) => {
            write_json(
                &mut writer,
                &ServerMessage::Welcome {
                    api_version: API_VERSION,
                },
            )
            .await?;
            let io = LocalIo {
                reader: Box::pin(reader),
                writer: Box::pin(writer),
            };
            handler.attach(request, io).await;
            return Ok(());
        }
        _ => {
            let _ = write_json(
                &mut writer,
                &ServerMessage::Error {
                    message: "unauthorized".into(),
                },
            )
            .await;
            return Err(IpcError::Unauthorized);
        }
    }
    write_json(
        &mut writer,
        &ServerMessage::Welcome {
            api_version: API_VERSION,
        },
    )
    .await?;

    let (tx, mut rx) = mpsc::channel::<ServerMessage>(256);
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if write_json(&mut writer, &msg).await.is_err() {
                break;
            }
        }
    });
    let inflight = Arc::new(Semaphore::new(MAX_INFLIGHT_PER_CONNECTION));
    let mut events_task: Option<tokio::task::JoinHandle<()>> = None;
    let result = loop {
        let msg: ClientMessage = match read_json(&mut reader).await {
            Ok(m) => m,
            Err(IpcError::Closed) => break Ok(()),
            Err(e) => break Err(e),
        };
        let ClientMessage::Request { id, request } = msg else {
            continue;
        };
        if request == Request::Subscribe {
            if events_task.is_none() {
                let mut sub = handler.subscribe();
                let etx = tx.clone();
                events_task = Some(tokio::spawn(async move {
                    loop {
                        let event = match sub.recv().await {
                            Ok(e) => e,
                            Err(broadcast::error::RecvError::Lagged(_)) => Event::Lagged,
                            Err(broadcast::error::RecvError::Closed) => break,
                        };
                        if etx.send(ServerMessage::Event { event }).await.is_err() {
                            break;
                        }
                    }
                }));
            }
            let _ = tx
                .send(ServerMessage::Response {
                    id,
                    result: ApiResult::Ok(ResponseData::Done),
                })
                .await;
            continue;
        }
        let Ok(permit) = inflight.clone().acquire_owned().await else {
            break Ok(());
        };
        let h = handler.clone();
        let rtx = tx.clone();
        tokio::spawn(async move {
            let result = match h.handle(request).await {
                Ok(d) => ApiResult::Ok(d),
                Err(e) => ApiResult::Err(e),
            };
            let mut msg = ServerMessage::Response { id, result };
            // A reply that cannot be encoded must still answer the request,
            // or the client waits forever and the writer stops.
            if let Err(e) = serde_json::to_vec(&msg) {
                msg = ServerMessage::Response {
                    id,
                    result: ApiResult::Err(format!("internal error: reply not encodable: {e}")),
                };
            }
            let _ = rtx.send(msg).await;
            drop(permit);
        });
    };
    if let Some(t) = events_task {
        t.abort();
    }
    drop(tx);
    let _ = writer_task.await;
    result
}

/// Listening endpoint for local clients.
pub struct Listener {
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(unix)]
    owner_uid: u32,
    #[cfg(windows)]
    pipe_name: String,
    #[cfg(windows)]
    next: Option<tokio::net::windows::named_pipe::NamedPipeServer>,
    path: String,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener")
            .field("path", &self.path)
            .finish()
    }
}

impl Listener {
    #[cfg(unix)]
    pub fn bind(paths: &Paths) -> Result<Self, IpcError> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        paths.ensure()?;
        let sock = paths.ipc_socket();
        if sock.exists() {
            if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
                return Err(IpcError::Io(std::io::Error::new(
                    std::io::ErrorKind::AddrInUse,
                    format!("another agent is already listening on {}", sock.display()),
                )));
            }
            std::fs::remove_file(&sock)?;
        }
        let inner = tokio::net::UnixListener::bind(&sock)?;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
        let owner_uid = std::fs::metadata(&paths.runtime_dir)?.uid();
        Ok(Self {
            inner,
            owner_uid,
            path: sock.display().to_string(),
        })
    }

    #[cfg(windows)]
    pub fn bind(paths: &Paths) -> Result<Self, IpcError> {
        use tokio::net::windows::named_pipe::ServerOptions;
        paths.ensure()?;
        let pipe_name = paths.ipc_pipe_name();
        let first = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&pipe_name)?;
        Ok(Self {
            path: pipe_name.clone(),
            pipe_name,
            next: Some(first),
        })
    }

    pub fn address(&self) -> &str {
        &self.path
    }

    /// Identity of the socket file this listener created (Unix), used to
    /// avoid deleting a socket that belongs to another agent instance.
    #[cfg(unix)]
    pub fn socket_inode(&self) -> Option<u64> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&self.path).ok().map(|m| m.ino())
    }

    #[cfg(not(unix))]
    pub fn socket_inode(&self) -> Option<u64> {
        None
    }

    /// Accept connections forever, serving each with `handler`.
    #[cfg_attr(unix, allow(unused_mut))]
    pub async fn run<H: Handler>(mut self, handler: Arc<H>, token: Token) -> Result<(), IpcError> {
        let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let permit = limit
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| IpcError::Closed)?;
            let h = handler.clone();
            let t = token.clone();
            #[cfg(unix)]
            {
                let (stream, _) = self.inner.accept().await?;
                match stream.peer_cred() {
                    Ok(cred) if cred.uid() == self.owner_uid => {}
                    other => {
                        tracing::warn!(?other, "rejected local client with foreign uid");
                        continue;
                    }
                }
                tokio::spawn(async move {
                    if let Err(e) = serve_connection(stream, h, t).await {
                        tracing::debug!("local client disconnected: {e}");
                    }
                    drop(permit);
                });
            }
            #[cfg(windows)]
            {
                use tokio::net::windows::named_pipe::ServerOptions;
                let server = match self.next.take() {
                    Some(s) => s,
                    None => ServerOptions::new()
                        .reject_remote_clients(true)
                        .create(&self.pipe_name)?,
                };
                server.connect().await?;
                self.next = Some(
                    ServerOptions::new()
                        .reject_remote_clients(true)
                        .create(&self.pipe_name)?,
                );
                tokio::spawn(async move {
                    if let Err(e) = serve_connection(server, h, t).await {
                        tracing::debug!("local client disconnected: {e}");
                    }
                    drop(permit);
                });
            }
        }
    }
}
