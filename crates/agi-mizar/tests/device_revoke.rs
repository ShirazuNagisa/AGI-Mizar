//! Removing a device, from the roster's side.
//!
//! Two questions matter here and neither is answered by a unit test on the
//! store: does a revoked token stop authenticating (the store already does), and
//! does the socket that is holding it right now actually go away? The second one
//! is the promise the settings page makes when the operator presses 删除, so it
//! is checked over a real WebSocket against a real server.

use std::sync::Arc;
use std::time::Duration;

use agi_core::{Core, DeviceStatusSource};
use agi_mizar::{DeviceStore, MizarServer};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message};

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

/// A server over an empty kernel and a temporary roster.
async fn start() -> (Arc<MizarServer>, Arc<DeviceStore>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = DeviceStore::open(dir.path().join("devices.json"), "test-host").unwrap();
    let core = Core::new(Vec::new());
    core.start().await;
    let server = MizarServer::new(core, Arc::clone(&store), "/tmp/dsh-home");
    server.bind(0).await.unwrap();
    (server, store, dir)
}

/// Open the phone socket and complete the handshake.
async fn connect(port: u16, token: &str) -> (Socket, Value) {
    let (mut socket, _) = connect_async(format!("ws://127.0.0.1:{port}/mizar/v1/ws"))
        .await
        .unwrap();
    socket
        .send(Message::Text(
            json!({
                "v": 1, "type": "hello", "id": "h1",
                "payload": { "token": token, "appVersion": "0.1.0", "deviceModel": "iPhone17,1" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let welcome = next(&mut socket).await;
    (socket, welcome)
}

async fn next(socket: &mut Socket) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .expect("the host sent nothing")
        .expect("the socket closed without a frame")
        .unwrap();
    serde_json::from_str(&message.into_text().unwrap()).unwrap()
}

#[tokio::test]
async fn a_revoked_device_loses_its_token_its_row_and_its_socket() {
    let (server, store, _dir) = start().await;
    let issued = store
        .issue("iPhone", Some("account:u1:phone-1".to_string()))
        .unwrap();
    let (mut socket, welcome) = connect(server.port(), &issued.token).await;
    assert_eq!(welcome["type"], "welcome");
    assert_eq!(welcome["deviceId"], issued.device.id);

    let ids: Vec<String> = server
        .device_views()
        .into_iter()
        .map(|device| device.id)
        .collect();
    assert_eq!(ids, vec![issued.device.id.clone()]);

    // The command goes through the trait the kernel composes.
    assert!(DeviceStatusSource::revoke_device(
        &*server,
        &issued.device.id
    ));

    // The open socket is told why and then closed -- not left to notice on its
    // next reconnect.
    let answer = next(&mut socket).await;
    assert_eq!(answer["type"], "error");
    assert_eq!(answer["code"], "DEVICE_REVOKED");
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match socket.next().await {
                None => return true,
                Some(Ok(Message::Close(_))) | Some(Err(_)) => return true,
                Some(Ok(Message::Text(text))) => {
                    panic!("the host kept talking after the revocation: {text}")
                }
                Some(Ok(_)) => continue,
            }
        }
    })
    .await
    .expect("the socket stayed open after the revocation");
    assert!(closed);

    assert!(store.authenticate(&issued.token).is_none());
    assert!(server.device_views().is_empty());
    // Revoking twice answers honestly: nothing was removed the second time.
    assert!(!DeviceStatusSource::revoke_device(
        &*server,
        &issued.device.id
    ));
}

#[tokio::test]
async fn removing_an_account_device_revokes_both_token_kinds_and_nothing_else() {
    let (server, store, _dir) = start().await;
    // The same device can hold a phone token and a peer token; another engine's
    // scope and another device's token must both survive.
    let phone = store
        .issue("iPhone", Some("account:u1:phone-1:dsh".to_string()))
        .unwrap();
    let peer = store
        .issue("Peer Mac", Some("peer:u1:phone-1".to_string()))
        .unwrap();
    let other_phone = store
        .issue("iPad", Some("account:u1:phone-2".to_string()))
        .unwrap();
    let other_account = store
        .issue("iPhone", Some("account:u2:phone-1".to_string()))
        .unwrap();

    let (mut socket, welcome) = connect(server.port(), &phone.token).await;
    assert_eq!(welcome["type"], "welcome");

    let revoked = DeviceStatusSource::revoke_account_device(&*server, "u1", "phone-1");
    assert_eq!(revoked, 2, "the phone and the peer tokens were live");

    assert!(store.authenticate(&phone.token).is_none());
    assert!(store.authenticate(&peer.token).is_none());
    assert!(store.authenticate(&other_phone.token).is_some());
    assert!(store.authenticate(&other_account.token).is_some());

    // The live socket behind the revoked token goes away too.
    let answer = next(&mut socket).await;
    assert_eq!(answer["code"], "DEVICE_REVOKED");
}
