//! Local desktop side of the cross-repository bootstrap-read transport check.
//!
//! This is a focused fixture, not a product entry point. It starts the real
//! `MizarServer` and `RelayClient` around one in-memory read-only Codex engine,
//! plus a loopback control endpoint for the Node-side assertions.

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agi_core::Core;
use agi_engine::{Engine, EngineError, EngineEvent};
use agi_mizar::store::{hash_token, DeviceAccess};
use agi_mizar::{DeviceStore, MizarServer, RelayClient};
use agi_protocol::api::{ModelUsage, UsageDay};
use agi_protocol::catalog::{
    ModelCatalog, ModelOption, PermissionCatalog, PermissionOption, ProviderGroup, ReasoningEffort,
};
use agi_protocol::domain::{ContextPressure, Record, Session, SessionKey, Workspace};
use agi_protocol::engine::{Capabilities, EngineId};
use async_trait::async_trait;
use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::broadcast;

struct FakeCodex {
    sessions: Vec<Session>,
    workspaces: Vec<Workspace>,
    events: broadcast::Sender<EngineEvent>,
    prompt_calls: AtomicUsize,
    cancel_calls: AtomicUsize,
    model_calls: AtomicUsize,
    permission_calls: AtomicUsize,
    create_calls: AtomicUsize,
}

impl FakeCodex {
    fn new() -> Arc<Self> {
        let key = SessionKey::new(EngineId::Codex, "session-1");
        let workspace = Workspace {
            id: "codex:fixture-workspace".to_string(),
            path: "/tmp/codex-fixture-workspace".to_string(),
            name: Some("Codex fixture workspace".to_string()),
            session_ids: Some(vec![key.to_string()]),
        };
        let mut session = Session::bare(key, 1_700_000_000_000);
        session.cwd = Some(workspace.path.clone());
        session.title = Some("Codex fixture conversation".to_string());
        session.turns = 1;
        session.model = Some("codex-fixture-model".to_string());
        session.context = Some(ContextPressure {
            window: 200_000,
            used: 20_000,
            percent: 10.0,
        });
        let (events, _) = broadcast::channel(16);
        Arc::new(Self {
            sessions: vec![session],
            workspaces: vec![workspace],
            events,
            prompt_calls: AtomicUsize::new(0),
            cancel_calls: AtomicUsize::new(0),
            model_calls: AtomicUsize::new(0),
            permission_calls: AtomicUsize::new(0),
            create_calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl Engine for FakeCodex {
    fn id(&self) -> EngineId {
        EngineId::Codex
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            attachments: false,
            file_preview: false,
            fork: false,
            archive: false,
            activity: false,
            balance: false,
            models: true,
            permissions: true,
        }
    }

    fn status(&self) -> (bool, Option<String>) {
        (true, None)
    }

    async fn sessions(&self) -> Result<Vec<Session>, EngineError> {
        Ok(self.sessions.clone())
    }

    async fn records(
        &self,
        _session: &SessionKey,
        _limit: usize,
        _before: Option<i64>,
    ) -> Result<Vec<Record>, EngineError> {
        Ok(Vec::new())
    }

    async fn prompt(&self, _session: &SessionKey, _text: &str) -> Result<(), EngineError> {
        self.prompt_calls.fetch_add(1, Ordering::SeqCst);
        Err(self.unsupported("FIXTURE_MUTATION"))
    }

    async fn cancel(&self, _session: &SessionKey) -> Result<(), EngineError> {
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        Err(self.unsupported("FIXTURE_MUTATION"))
    }

    async fn answer(&self, _id: &str, _answer: agi_engine::Answer) -> Result<(), EngineError> {
        Err(self.unsupported("FIXTURE_MUTATION"))
    }

    async fn set_model(&self, _session: &SessionKey, _model: &str) -> Result<(), EngineError> {
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        Err(self.unsupported("FIXTURE_MUTATION"))
    }

    async fn set_permission(
        &self,
        _session: &SessionKey,
        _preset: &str,
    ) -> Result<(), EngineError> {
        self.permission_calls.fetch_add(1, Ordering::SeqCst);
        Err(self.unsupported("FIXTURE_MUTATION"))
    }

    async fn workspaces(&self) -> Result<Vec<Workspace>, EngineError> {
        Ok(self.workspaces.clone())
    }

    async fn usage_history(&self) -> Result<Vec<UsageDay>, EngineError> {
        Ok(vec![UsageDay {
            date: "2026-12-04".to_string(),
            messages: 1,
            models: vec![ModelUsage {
                model: "codex-fixture-model".to_string(),
                messages: 1,
                ..ModelUsage::default()
            }],
            ..UsageDay::default()
        }])
    }

    async fn model_catalog(&self) -> Result<ModelCatalog, EngineError> {
        Ok(ModelCatalog {
            default: None,
            providers: vec![ProviderGroup {
                id: "codex-fixture-provider".to_string(),
                name: "Codex fixture provider".to_string(),
                models: vec![ModelOption {
                    id: "codex-fixture-model".to_string(),
                    name: "Codex fixture model".to_string(),
                    description: None,
                    efforts: vec![ReasoningEffort {
                        id: "medium".to_string(),
                        name: "Medium".to_string(),
                        description: None,
                    }],
                    default_effort: Some("medium".to_string()),
                }],
            }],
            failures: Vec::new(),
        })
    }

    async fn permission_catalog(&self) -> Result<PermissionCatalog, EngineError> {
        let read_only = PermissionOption {
            value: "read-only".to_string(),
            name: "Read only".to_string(),
            description: None,
        };
        Ok(PermissionCatalog {
            options: vec![read_only.clone()],
            defaults: vec![read_only.clone()],
            default_preset: read_only.value,
        })
    }

    async fn create(&self, _cwd: Option<&str>) -> Result<SessionKey, EngineError> {
        self.create_calls.fetch_add(1, Ordering::SeqCst);
        Err(self.unsupported("FIXTURE_MUTATION"))
    }

    fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }
}

#[derive(Clone)]
struct Fixture {
    server: Arc<MizarServer>,
    store: Arc<DeviceStore>,
    fake: Arc<FakeCodex>,
    relay: Arc<RelayClient>,
}

async fn issue_code(State(fixture): State<Fixture>) -> Json<Value> {
    let code = fixture.server.issue_code();
    Json(json!({
        "code": code.display,
        "expiresAt": code.expires_at,
    }))
}

async fn inspect_token(State(fixture): State<Fixture>, Json(body): Json<Value>) -> Json<Value> {
    let token = body
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let hash = hash_token(token);
    let device = fixture
        .store
        .devices()
        .into_iter()
        .find(|device| device.token_hash == hash)
        .map(|device| {
            json!({
                "id": device.id,
                "model": device.model,
                "tokenHash": device.token_hash,
                "createdAt": device.created_at,
                "revokedAt": device.revoked_at,
                "expiresAt": device.expires_at,
                "access": match device.access {
                    DeviceAccess::Full => "full",
                    DeviceAccess::BootstrapRead => "bootstrapRead",
                },
            })
        });
    Json(json!({ "device": device }))
}

async fn state(State(fixture): State<Fixture>) -> Json<Value> {
    let devices: Vec<Value> = fixture
        .store
        .devices()
        .into_iter()
        .map(|device| {
            json!({
                "id": device.id,
                "model": device.model,
                "tokenHash": device.token_hash,
                "createdAt": device.created_at,
                "revokedAt": device.revoked_at,
                "expiresAt": device.expires_at,
                "access": match device.access {
                    DeviceAccess::Full => "full",
                    DeviceAccess::BootstrapRead => "bootstrapRead",
                },
            })
        })
        .collect();
    Json(json!({
        "devices": devices,
        "mutations": {
            "prompt": fixture.fake.prompt_calls.load(Ordering::SeqCst),
            "cancel": fixture.fake.cancel_calls.load(Ordering::SeqCst),
            "model": fixture.fake.model_calls.load(Ordering::SeqCst),
            "permission": fixture.fake.permission_calls.load(Ordering::SeqCst),
            "create": fixture.fake.create_calls.load(Ordering::SeqCst),
        },
        "relay": {
            "connected": fixture.relay.is_connected(),
            "room": fixture.relay.current_room(),
        },
    }))
}

fn env(name: &str) -> anyhow::Result<String> {
    std::env::var(name).map_err(|_| anyhow::anyhow!("{name} is required"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // The server reads its bind address from the environment in `bind`.
    // Keep every fixture listener on loopback only.
    std::env::set_var("MIZAR_BIND", "127.0.0.1");

    let relay_url = env("MIZAR_FIXTURE_RELAY_URL")?;
    let tunnel_token = env("MIZAR_FIXTURE_TUNNEL_TOKEN")?;
    let session = env("MIZAR_FIXTURE_SESSION")?;
    let device_id = env("MIZAR_FIXTURE_DEVICE_ID")?;
    let account_id = env("MIZAR_FIXTURE_ACCOUNT_ID")?;
    let state_dir = PathBuf::from(env("MIZAR_FIXTURE_STATE_DIR")?);
    std::fs::create_dir_all(&state_dir)?;

    let store = DeviceStore::open(state_dir.join("devices.json"), "fixture-desktop")?;
    let fake = FakeCodex::new();
    let core = Core::new(vec![Arc::clone(&fake) as Arc<dyn Engine>]);
    core.start().await;
    let server = MizarServer::new(
        Arc::clone(&core),
        Arc::clone(&store),
        "/tmp/mizar-bootstrap-read-fixture-home",
    );
    server.set_account_user(Some(account_id));
    server.bind(0).await?;

    let relay = RelayClient::new(relay_url, tunnel_token, server.port());
    relay.set_account_source(Arc::new(move || Some((session.clone(), device_id.clone()))));
    relay.attach_store(Arc::clone(&store));
    server.attach_relay(Arc::clone(&relay));
    tokio::spawn(Arc::clone(&relay).run());

    for _ in 0..100 {
        if relay.is_connected() && relay.current_room().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let room = relay
        .current_room()
        .ok_or_else(|| anyhow::anyhow!("the RelayClient did not receive a room"))?;

    let fixture = Fixture {
        server: Arc::clone(&server),
        store,
        fake,
        relay: Arc::clone(&relay),
    };
    let app = Router::new()
        .route("/issue-code", post(issue_code))
        .route("/inspect-token", post(inspect_token))
        .route("/state", get(state))
        .with_state(fixture);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let address: SocketAddr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    println!(
        "FIXTURE_READY {}",
        serde_json::to_string(&json!({
            "controlPort": address.port(),
            "serverPort": server.port(),
            "room": room,
        }))?
    );
    std::io::stdout().flush()?;

    let _ = tokio::signal::ctrl_c().await;
    relay.stop();
    Ok(())
}
