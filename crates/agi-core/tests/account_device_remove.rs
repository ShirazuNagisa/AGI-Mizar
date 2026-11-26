//! Removing an account device, through the real command.
//!
//! One test binary on purpose: `Core::new` reads `AGI_ACCOUNT_URL` and
//! `MIZAR_DATA_DIR` from the process environment, so a second test here would
//! race the first. What this proves: the command calls the account API with the
//! contract's path and headers, refuses a device the relay refuses without
//! touching anything locally, and hands the account/device pair to the composed
//! device source so the roster tokens (and their sockets) are dropped.

use std::sync::{Arc, Mutex};

use agi_core::{Core, DeviceStatusSource};
use agi_protocol::api::{Command, CommandResponse, DeviceView};
use axum::extract::State;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde_json::{json, Value};

#[derive(Clone, Default)]
struct Seen {
    log: Arc<Mutex<Vec<String>>>,
    /// Devices the fake has removed; `/me` stops listing them.
    removed: Arc<Mutex<Vec<String>>>,
}

async fn me(
    State(seen): State<Seen>,
    headers: axum::http::HeaderMap,
) -> (axum::http::StatusCode, Json<Value>) {
    let authorization = auth(&headers);
    seen.log
        .lock()
        .unwrap()
        .push(format!("GET /account/v1/me {authorization}"));
    if authorization != "Bearer account-session" {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(json!({"error": "UNAUTHENTICATED", "message": "no session"})),
        );
    }
    let removed = seen.removed.lock().unwrap().clone();
    let mut devices = vec![
        json!({"id": "this-device", "name": "This Mac", "model": "Mac",
               "platform": "macos", "loginAt": 1, "lastSeenAt": 2, "current": true}),
        json!({"id": "phone-1", "name": "iPhone", "model": "iPhone17,1",
               "platform": "ios", "loginAt": 3, "lastSeenAt": 4, "current": false}),
    ];
    devices.retain(|device| {
        let id = device["id"].as_str().unwrap_or_default();
        !removed.iter().any(|gone| gone == id)
    });
    (
        axum::http::StatusCode::OK,
        Json(json!({
            "user": {
                "id": "u1", "username": "shirazu", "email": null,
                "plan": "paid", "paidUntil": 1_800_000_000_000i64,
                "devices": devices
            }
        })),
    )
}

async fn remove_device(
    State(seen): State<Seen>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> (axum::http::StatusCode, Json<Value>) {
    let authorization = auth(&headers);
    let client = headers
        .get("x-mizar-client-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    seen.log.lock().unwrap().push(format!(
        "DELETE /account/v1/devices/{id} {authorization} {client}"
    ));
    match id.as_str() {
        // The relay's own refusal: the calling device cannot remove itself.
        "this-device" => (
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"error": "SELF_DEVICE", "message": "this is the calling device"})),
        ),
        "gone" => (
            axum::http::StatusCode::NOT_FOUND,
            Json(json!({"error": "NO_SUCH_DEVICE", "message": "no such device"})),
        ),
        _ => {
            seen.removed.lock().unwrap().push(id.clone());
            (
                axum::http::StatusCode::OK,
                Json(json!({"ok": true, "deviceId": id})),
            )
        }
    }
}

fn auth(headers: &axum::http::HeaderMap) -> String {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn fake_account() -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new()
        .route("/account/v1/me", get(me))
        .route("/account/v1/devices/:id", delete(remove_device))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), seen)
}

/// The composed phone server, as the kernel sees it: it records what it was
/// asked to revoke instead of owning a real roster.
#[derive(Default)]
struct FakeDevices {
    revoked: Mutex<Vec<String>>,
    accounts: Mutex<Vec<(String, String)>>,
}

impl DeviceStatusSource for FakeDevices {
    fn device_views(&self) -> Vec<DeviceView> {
        Vec::new()
    }

    fn revoke_device(&self, id: &str) -> bool {
        self.revoked.lock().unwrap().push(id.to_string());
        true
    }

    fn revoke_account_device(&self, account: &str, device: &str) -> usize {
        self.accounts
            .lock()
            .unwrap()
            .push((account.to_string(), device.to_string()));
        1
    }
}

fn ok(response: CommandResponse) -> Value {
    assert!(response.ok, "command failed: {:?}", response.error);
    response.value.expect("a value")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_device_remove_deletes_on_the_relay_then_revokes_locally() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("MIZAR_DATA_DIR", dir.path());
    let (base, seen) = fake_account().await;
    std::env::set_var("AGI_ACCOUNT_URL", &base);

    let account_file = dir.path().join("account.json");
    std::fs::write(
        &account_file,
        serde_json::to_vec(&json!({
            "token": "account-session",
            "device": {
                "id": "this-device",
                "name": "This Mac",
                "model": "Mac",
                "platform": "macos",
                "appVersion": "test"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let core = Core::new(Vec::new());
    core.load_account(account_file);
    let devices = Arc::new(FakeDevices::default());
    core.attach_devices(devices.clone());

    let answer = ok(core
        .dispatch(Command::AccountDeviceRemove {
            device_id: "phone-1".to_string(),
        })
        .await);
    assert_eq!(answer["removed"], true);
    assert_eq!(answer["user"]["id"], "u1");
    let devices_left: Vec<&str> = answer["user"]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|device| device["id"].as_str())
        .collect();
    assert_eq!(devices_left, ["this-device"]);

    // The contract: one DELETE with this machine's id and the session, then a
    // `/me` so the window can draw the list without a second command.
    assert_eq!(
        seen.log.lock().unwrap().clone(),
        vec![
            "DELETE /account/v1/devices/phone-1 Bearer account-session this-device".to_string(),
            "GET /account/v1/me Bearer account-session".to_string(),
        ]
    );
    // The account id comes from the fresh account object, not from a guess.
    assert_eq!(
        devices.accounts.lock().unwrap().clone(),
        vec![("u1".to_string(), "phone-1".to_string())]
    );

    // A refusal changes nothing: no extra token revocation, no local removal.
    let refused = core
        .dispatch(Command::AccountDeviceRemove {
            device_id: "gone".to_string(),
        })
        .await;
    assert!(!refused.ok);
    assert_eq!(refused.error.unwrap().code, "NO_SUCH_DEVICE");
    assert_eq!(devices.accounts.lock().unwrap().len(), 1);

    let own = core
        .dispatch(Command::AccountDeviceRemove {
            device_id: "this-device".to_string(),
        })
        .await;
    assert!(!own.ok);
    assert_eq!(own.error.unwrap().code, "SELF_DEVICE");
    assert_eq!(devices.accounts.lock().unwrap().len(), 1);

    // The local command is the roster half, and needs no account at all.
    let forgot = ok(core
        .dispatch(Command::DeviceForget {
            id: "roster-1".to_string(),
        })
        .await);
    assert_eq!(forgot["removed"], true);
    assert_eq!(devices.revoked.lock().unwrap().clone(), vec!["roster-1"]);
}
