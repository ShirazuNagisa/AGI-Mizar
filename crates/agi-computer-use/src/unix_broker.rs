use std::collections::HashSet;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{oneshot, watch, Mutex};
use tokio::task::JoinSet;

use crate::broker::{BrokerActor, BrokerHandle, BrokerRuntime};
use crate::error::CuaError;
use crate::frame::{read_frame, write_frame};
use crate::protocol::{BridgeCommand, BridgeRequest, BridgeResponse, BridgeResult};
use crate::state::ClientSessionKey;

const DEFAULT_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(70);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgePeer {
    pub pid: Option<u32>,
    pub uid: u32,
    pub gid: u32,
    pub claimed_client_id: String,
    pub claimed_session_id: String,
    pub protocol_fingerprint: Option<String>,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedBridge {
    pub client_id: String,
    pub session_id: String,
    pub executable: PathBuf,
}

pub trait BridgePeerVerifier: Send + Sync + 'static {
    fn verify(
        &self,
        peer: &BridgePeer,
        accepted_socket: BorrowedFd<'_>,
    ) -> Result<AuthorizedBridge, CuaError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FailClosedPeerVerifier;

impl BridgePeerVerifier for FailClosedPeerVerifier {
    fn verify(
        &self,
        _peer: &BridgePeer,
        _accepted_socket: BorrowedFd<'_>,
    ) -> Result<AuthorizedBridge, CuaError> {
        Err(CuaError::protocol_mismatch(
            "bridge peer verifier is not configured",
        ))
    }
}

pub struct UnixBrokerConfig {
    pub socket_path: PathBuf,
    pub verifier: Arc<dyn BridgePeerVerifier>,
    pub auth_timeout: Duration,
    pub response_timeout: Duration,
    pub required_protocol_fingerprint: Option<String>,
}

impl UnixBrokerConfig {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            verifier: Arc::new(FailClosedPeerVerifier),
            auth_timeout: DEFAULT_AUTH_TIMEOUT,
            response_timeout: DEFAULT_RESPONSE_TIMEOUT,
            required_protocol_fingerprint: None,
        }
    }

    pub fn with_verifier(mut self, verifier: impl BridgePeerVerifier) -> Self {
        self.verifier = Arc::new(verifier);
        self
    }
}

pub struct UnixBrokerRuntime {
    handle: BrokerHandle,
    broker_runtime: Option<BrokerRuntime>,
    listener_task: Option<tokio::task::JoinHandle<()>>,
    shutdown_tx: watch::Sender<bool>,
    socket_path: PathBuf,
}

impl UnixBrokerRuntime {
    pub fn start(actor: BrokerActor, config: UnixBrokerConfig) -> Result<Self, CuaError> {
        prepare_socket_path(&config.socket_path)?;
        let listener = UnixListener::bind(&config.socket_path).map_err(|error| {
            CuaError::sidecar_unavailable(format!("cannot bind broker UDS: {error}"))
        })?;
        set_socket_mode(&config.socket_path)?;

        let broker_runtime = BrokerRuntime::start(actor);
        let handle = broker_runtime.handle();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let active = Arc::new(Mutex::new(HashSet::<ClientSessionKey>::new()));
        let listener_task = tokio::spawn(accept_loop(
            listener,
            handle.clone(),
            config.verifier,
            config.auth_timeout,
            config.response_timeout,
            config.required_protocol_fingerprint,
            shutdown_rx,
            active,
        ));

        Ok(Self {
            handle,
            broker_runtime: Some(broker_runtime),
            listener_task: Some(listener_task),
            shutdown_tx,
            socket_path: config.socket_path,
        })
    }

    pub fn handle(&self) -> BrokerHandle {
        self.handle.clone()
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn shutdown(mut self) -> Result<(), CuaError> {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.listener_task.take() {
            let _ = task.await;
        }
        if let Some(runtime) = self.broker_runtime.take() {
            runtime.shutdown().await?;
        }
        let _ = std::fs::remove_file(&self.socket_path);
        Ok(())
    }
}

impl Drop for UnixBrokerRuntime {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.listener_task.take() {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

pub fn default_broker_socket_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Library")
        .join("Application Support")
        .join("AGI Mizar")
        .join("computer-use")
        .join("run")
        .join("broker.sock")
}

fn prepare_socket_path(socket_path: &Path) -> Result<(), CuaError> {
    let parent = socket_path.parent().ok_or_else(|| {
        CuaError::sidecar_unavailable("broker socket path has no parent directory")
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        CuaError::sidecar_unavailable(format!("cannot create broker runtime directory: {error}"))
    })?;
    set_directory_mode(parent)?;

    match std::fs::symlink_metadata(socket_path) {
        Ok(metadata) => {
            use std::os::unix::fs::FileTypeExt;
            use std::os::unix::fs::MetadataExt;
            let parent_metadata = std::fs::symlink_metadata(parent).map_err(|error| {
                CuaError::sidecar_unavailable(format!(
                    "cannot inspect broker runtime directory: {error}"
                ))
            })?;
            if !metadata.file_type().is_socket() || metadata.uid() != parent_metadata.uid() {
                return Err(CuaError::sidecar_unavailable(
                    "refusing to remove an existing path that is not an owned socket",
                ));
            }
            match std::os::unix::net::UnixStream::connect(socket_path) {
                Ok(_) => {
                    return Err(CuaError::sidecar_unavailable(
                        "broker UDS is already active at this path",
                    ));
                }
                Err(_) => {
                    std::fs::remove_file(socket_path).map_err(|error| {
                        CuaError::sidecar_unavailable(format!(
                            "cannot remove stale broker UDS: {error}"
                        ))
                    })?;
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CuaError::sidecar_unavailable(format!(
                "cannot inspect existing broker socket path: {error}"
            )));
        }
    }
    Ok(())
}

fn set_directory_mode(path: &Path) -> Result<(), CuaError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
        CuaError::sidecar_unavailable(format!("cannot set broker runtime directory mode: {error}"))
    })
}

fn set_socket_mode(path: &Path) -> Result<(), CuaError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|error| {
        CuaError::sidecar_unavailable(format!("cannot set broker UDS mode: {error}"))
    })
}

#[allow(clippy::too_many_arguments)]
async fn accept_loop(
    listener: UnixListener,
    handle: BrokerHandle,
    verifier: Arc<dyn BridgePeerVerifier>,
    auth_timeout: Duration,
    response_timeout: Duration,
    required_protocol_fingerprint: Option<String>,
    mut shutdown: watch::Receiver<bool>,
    active: Arc<Mutex<HashSet<ClientSessionKey>>>,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let handle = handle.clone();
                        let verifier = verifier.clone();
                        let active = active.clone();
                        let required_protocol_fingerprint =
                            required_protocol_fingerprint.clone();
                        connections.spawn(async move {
                            connection_task(
                                stream,
                                handle,
                                verifier,
                                auth_timeout,
                                response_timeout,
                                required_protocol_fingerprint,
                                active,
                            )
                            .await;
                        });
                    }
                    Err(_) => break,
                }
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
        }
    }

    let identities: Vec<ClientSessionKey> = active.lock().await.iter().cloned().collect();
    for identity in identities {
        handle.shared().cancel_active_for_owner(&identity);
        let _ = handle.bridge_disconnected(identity).await;
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

async fn connection_task(
    mut stream: UnixStream,
    handle: BrokerHandle,
    verifier: Arc<dyn BridgePeerVerifier>,
    auth_timeout: Duration,
    response_timeout: Duration,
    required_protocol_fingerprint: Option<String>,
    active: Arc<Mutex<HashSet<ClientSessionKey>>>,
) {
    let first_body = match tokio::time::timeout(auth_timeout, read_frame(&mut stream)).await {
        Ok(Ok(body)) => body,
        _ => return,
    };
    let first_request: BridgeRequest = match crate::frame::decode_frame(&first_body) {
        Ok(request) => request,
        Err(_) => return,
    };
    let (identity, protocol_fingerprint, capabilities) = match &first_request.command {
        BridgeCommand::InitializeClient {
            client_id,
            session_id,
            protocol_fingerprint,
            capabilities,
        } => (
            ClientSessionKey::new(client_id.clone(), session_id.clone()),
            protocol_fingerprint.clone(),
            capabilities.clone(),
        ),
        _ => {
            let _ = write_bridge_response(
                &mut stream,
                BridgeResponse::err(
                    first_request.request_id,
                    CuaError::protocol_mismatch("first UDS frame must initializeClient"),
                ),
            )
            .await;
            return;
        }
    };
    if required_protocol_fingerprint
        .as_deref()
        .is_some_and(|required| {
            protocol_fingerprint.as_deref() != Some(required)
                || crate::contract::validate_bridge_peer(
                    protocol_fingerprint.as_deref(),
                    &capabilities,
                )
                .is_err()
        })
    {
        let _ = write_bridge_response(
            &mut stream,
            BridgeResponse::err(
                first_request.request_id,
                CuaError::protocol_mismatch(
                    "bridge protocol fingerprint or capabilities are not accepted",
                ),
            ),
        )
        .await;
        return;
    }

    let peer_cred = match stream.peer_cred() {
        Ok(cred) => cred,
        Err(error) => {
            let _ = write_bridge_response(
                &mut stream,
                BridgeResponse::err(
                    first_request.request_id,
                    CuaError::protocol_mismatch(format!(
                        "cannot read bridge peer credentials: {error}"
                    )),
                ),
            )
            .await;
            return;
        }
    };
    let pid = peer_cred.pid().and_then(|pid| u32::try_from(pid).ok());
    let peer = BridgePeer {
        pid,
        uid: peer_cred.uid(),
        gid: peer_cred.gid(),
        claimed_client_id: identity.client_id.clone(),
        claimed_session_id: identity.session_id.clone(),
        protocol_fingerprint,
        capabilities,
    };
    let authorized = match verifier.verify(&peer, stream.as_fd()) {
        Ok(authorized) => authorized,
        Err(error) => {
            let _ = write_bridge_response(
                &mut stream,
                BridgeResponse::err(first_request.request_id, error),
            )
            .await;
            return;
        }
    };
    let authorized_identity =
        ClientSessionKey::new(authorized.client_id.clone(), authorized.session_id.clone());
    if authorized_identity != identity {
        let _ = write_bridge_response(
            &mut stream,
            BridgeResponse::err(
                first_request.request_id,
                CuaError::protocol_mismatch("verified bridge identity does not match its claim"),
            ),
        )
        .await;
        return;
    }
    if !active.lock().await.insert(identity.clone()) {
        let _ = write_bridge_response(
            &mut stream,
            BridgeResponse::err(
                first_request.request_id,
                CuaError::busy("this bridge identity already has an active UDS connection"),
            ),
        )
        .await;
        return;
    }

    let initialized = send_to_broker(
        &handle,
        &identity,
        first_request,
        response_timeout,
        &mut stream,
    )
    .await;
    if !initialized {
        active.lock().await.remove(&identity);
        let _ = handle.bridge_disconnected(identity).await;
        return;
    }

    let (mut reader, writer) = stream.into_split();
    let writer = Arc::new(Mutex::new(writer));
    let mut requests = JoinSet::new();
    loop {
        tokio::select! {
            body = read_frame(&mut reader) => {
                let body = match body {
                    Ok(body) => body,
                    Err(_) => break,
                };
                let request: BridgeRequest = match crate::frame::decode_frame(&body) {
                    Ok(request) => request,
                    Err(error) => {
                        let _ = write_owned_response(
                            &writer,
                            BridgeResponse::err(
                                "unknown",
                                CuaError::protocol_mismatch(format!("invalid bridge request: {error}")),
                            ),
                        )
                        .await;
                        break;
                    }
                };
                if !request.command.is_bridge_visible()
                    || matches!(&request.command, BridgeCommand::InitializeClient { .. })
                {
                    let _ = write_owned_response(
                        &writer,
                        BridgeResponse::err(
                            request.request_id,
                            CuaError::protocol_mismatch(
                                "command is not allowed after bridge initialization",
                            ),
                        ),
                    )
                    .await;
                    break;
                }
                if request
                    .command
                    .claimed_owner()
                    .is_some_and(|claimed| claimed != identity)
                {
                    let _ = write_owned_response(
                        &writer,
                        BridgeResponse::err(
                            request.request_id,
                            CuaError::protocol_mismatch(
                                "bridge command identity does not match this connection",
                            ),
                        ),
                    )
                    .await;
                    break;
                }
                let handle = handle.clone();
                let writer = writer.clone();
                let identity = identity.clone();
                requests.spawn(async move {
                    handle_bridge_frame(handle, writer, identity, request, response_timeout).await;
                });
            }
            _ = requests.join_next(), if !requests.is_empty() => {}
        }
    }

    requests.abort_all();
    handle.shared().cancel_active_for_owner(&identity);
    active.lock().await.remove(&identity);
    let _ = handle.bridge_disconnected(identity).await;
}

async fn handle_bridge_frame(
    handle: BrokerHandle,
    writer: Arc<Mutex<OwnedWriteHalf>>,
    identity: ClientSessionKey,
    request: BridgeRequest,
    response_timeout: Duration,
) {
    let request_id = request.request_id.clone();
    if let BridgeCommand::CancelCall { request_id: target } = request.command {
        handle
            .shared()
            .cancel_active_for_request(&identity, &target);
        let _ = handle.cancel_bridge_request(identity, target).await;
        let _ =
            write_owned_response(&writer, BridgeResponse::ok(request_id, BridgeResult::Ack)).await;
        return;
    }

    let (responder, receiver) = oneshot::channel();
    if handle
        .bridge_request(identity.clone(), request, responder)
        .await
        .is_err()
    {
        return;
    }
    match tokio::time::timeout(response_timeout, receiver).await {
        Ok(Ok(response)) => {
            let _ = write_owned_response(&writer, response).await;
        }
        _ => {
            handle
                .shared()
                .cancel_active_for_request(&identity, &request_id);
            let _ = handle
                .cancel_bridge_request(identity, request_id.clone())
                .await;
            let _ = write_owned_response(
                &writer,
                BridgeResponse::err(
                    request_id,
                    CuaError::approval_denied("broker response timed out"),
                ),
            )
            .await;
        }
    }
}

async fn send_to_broker(
    handle: &BrokerHandle,
    identity: &ClientSessionKey,
    request: BridgeRequest,
    response_timeout: Duration,
    stream: &mut UnixStream,
) -> bool {
    let request_id = request.request_id.clone();
    let (responder, receiver) = oneshot::channel();
    if handle
        .bridge_request(identity.clone(), request, responder)
        .await
        .is_err()
    {
        return false;
    }
    match tokio::time::timeout(response_timeout, receiver).await {
        Ok(Ok(response)) if response.error.is_none() => {
            let _ = write_bridge_response(stream, response).await;
            true
        }
        Ok(Ok(response)) => {
            let _ = write_bridge_response(stream, response).await;
            false
        }
        _ => {
            let _ = write_bridge_response(
                stream,
                BridgeResponse::err(
                    request_id,
                    CuaError::sidecar_unavailable("broker initialization timed out"),
                ),
            )
            .await;
            false
        }
    }
}

async fn write_bridge_response(
    stream: &mut UnixStream,
    response: BridgeResponse,
) -> Result<(), CuaError> {
    write_frame(stream, &response).await.map_err(|error| {
        CuaError::sidecar_unavailable(format!("cannot write UDS response: {error}"))
    })
}

async fn write_owned_response(
    writer: &Arc<Mutex<OwnedWriteHalf>>,
    response: BridgeResponse,
) -> Result<(), CuaError> {
    let mut writer = writer.lock().await;
    write_frame(&mut *writer, &response).await.map_err(|error| {
        CuaError::sidecar_unavailable(format!("cannot write UDS response: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_path_is_under_application_support() {
        let path = default_broker_socket_path();
        assert!(path.ends_with(Path::new(
            "Library/Application Support/AGI Mizar/computer-use/run/broker.sock"
        )));
    }
}
