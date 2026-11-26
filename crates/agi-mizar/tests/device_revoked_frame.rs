//! The relay's `device-revoked` control frame.
//!
//! A phone removed from the account is removed from the relay's directory at the
//! same moment; the relay tells every signed-in computer in the account so a
//! token minted for that phone stops working here too. This file drives the real
//! tunnel client against a stand-in relay and checks both halves of that: the
//! roster tokens are revoked, and the host's hook (the one that closes sockets)
//! is called with the account and device the frame named.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agi_mizar::{DeviceStore, RelayClient};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

/// A relay that accepts one tunnel, welcomes it, and then sends `frame`.
///
/// The socket is held open afterwards: a relay that hung up immediately would
/// let a broken client paper over its failure with a reconnect.
async fn fake_relay(frame: Value) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::Text(
                json!({ "t": "welcome", "room": "room-1", "protocolVersion": 1 }).to_string(),
            ))
            .await
            .unwrap();
        socket.send(Message::Text(frame.to_string())).await.unwrap();
        // Keep the socket alive while the test looks at the roster.
        let _ = tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
    });
    port
}

fn revoked_frame() -> Value {
    json!({
        "t": "device-revoked",
        "account": "u1",
        "device": "phone-1",
        "platform": "ios"
    })
}

/// Wait for `check` to say yes, so the assertion is about the effect and not
/// about how many scheduler slices the tunnel needed.
async fn eventually(mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    check()
}

fn roster() -> (Arc<DeviceStore>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = DeviceStore::open(dir.path().join("devices.json"), "host").unwrap();
    (store, dir)
}

#[tokio::test]
async fn a_revoked_device_frame_drops_the_tokens_this_account_minted() {
    let (store, _dir) = roster();
    let phone = store
        .issue("iPhone", Some("account:u1:phone-1".to_string()))
        .unwrap();
    let peer = store
        .issue("Peer Mac", Some("peer:u1:phone-1:dsh".to_string()))
        .unwrap();
    let other_phone = store
        .issue("iPad", Some("account:u1:phone-2".to_string()))
        .unwrap();
    let other_account = store
        .issue("iPhone", Some("account:u2:phone-1".to_string()))
        .unwrap();

    let port = fake_relay(revoked_frame()).await;
    let client = RelayClient::new(format!("http://127.0.0.1:{port}"), "secret", 1);
    client.attach_store(Arc::clone(&store));
    let running = Arc::clone(&client);
    let tunnel = tokio::spawn(async move { running.run().await });

    assert!(
        eventually(|| store.lookup(&phone.token).is_none()).await,
        "the phone token was not revoked"
    );
    assert!(store.lookup(&peer.token).is_none(), "the peer token stays");
    assert!(store.lookup(&other_phone.token).is_some());
    assert!(store.lookup(&other_account.token).is_some());

    client.stop();
    tunnel.abort();
}

#[tokio::test]
async fn the_composed_hosts_hook_hears_the_account_and_device() {
    let (store, _dir) = roster();
    // The roster still holds the token: with a hook, revoking is the host's job
    // (the hook is the one that also closes sockets). The tunnel must not do it
    // twice behind the hook's back.
    let phone = store
        .issue("iPhone", Some("account:u1:phone-1".to_string()))
        .unwrap();
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));

    let port = fake_relay(revoked_frame()).await;
    let client = RelayClient::new(format!("http://127.0.0.1:{port}"), "secret", 1);
    client.attach_store(Arc::clone(&store));
    let calls = Arc::clone(&seen);
    client.set_device_revoked_hook(Arc::new(move |account: &str, device: &str| {
        calls
            .lock()
            .unwrap()
            .push((account.to_string(), device.to_string()));
    }));
    let running = Arc::clone(&client);
    let tunnel = tokio::spawn(async move { running.run().await });

    assert!(
        eventually(|| !seen.lock().unwrap().is_empty()).await,
        "the hook was never called"
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        vec![("u1".to_string(), "phone-1".to_string())]
    );
    assert!(
        store.lookup(&phone.token).is_some(),
        "a composed host decides what to revoke"
    );

    client.stop();
    tunnel.abort();
}
