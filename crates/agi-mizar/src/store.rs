//! The device roster.
//!
//! One JSON file in the state directory, and one rule that matters: **only a hash
//! of each device token is written down**. A state file that leaks — a backup, a
//! synced folder, somebody's screenshot of a directory listing — does not hand
//! out access to the computer. The token itself exists exactly once, in the
//! response to the pairing request that created it.
//!
//! ### Why a file and not SQLite
//!
//! Three hundred devices would be a lot. A file is readable by a person debugging
//! at two in the morning, which is worth more than the query planner.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How long a push registration keeps being replayed to the relay.
///
/// `last_seen_at` is refreshed by [`DeviceStore::authenticate`], which runs on
/// every `hello` from a paired phone. A device that has not said hello for a
/// week is not a phone the operator is holding: its APNs address may still be
/// deliverable, but an approval from seven days ago is long dead, and replaying
/// the registration every 60 seconds means every new approval is also sent to a
/// phone that will never answer it. Seven days is deliberately generous -- a
/// phone left in a drawer over a holiday stays registered -- while still
/// letting a genuinely abandoned install fall out without an operator having to
/// revoke it by hand. Nothing is lost by dropping it: the next time that phone
/// connects it authenticates and registers again, so the window only has to
/// cover "the phone comes back before this approval could still matter".
pub const PUSH_REGISTRATION_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// One paired phone.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DeviceAccess {
    #[default]
    Full,
    BootstrapRead,
}

/// One paired phone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// When the phone last registered live-activity push tokens.
    ///
    /// A backgrounded phone has no socket, but a running session still reaches
    /// it through the lock screen. Persisted so a desktop restart does not
    /// forget a phone that registered before it; the window pairs this with
    /// "something is running" before it draws the lamp.
    #[serde(
        rename = "liveActivityAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub live_activity_at: Option<i64>,
    /// What the phone said it is in its `hello` (`iPhone17,1`, `iPad13,18`).
    ///
    /// `model` stays the provisioning marker (`account:…`) because token
    /// rotation matches on it; this is what the device list can show. Absent on
    /// records written before the hello carried it, and on phones that never
    /// reconnect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<String>,
    /// The language the phone asked its notifications to be written in.
    ///
    /// Sent with `push.register` (the app's first preferred language) and kept
    /// so a notification composed while the phone is suspended can follow it.
    /// Absent on records written before the field existed; absent means the
    /// desktop's default, English.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    /// SHA-256 of the token, hex. Never the token.
    #[serde(rename = "tokenHash")]
    pub token_hash: String,
    /// The offline-stash credential the relay compares on pull.
    ///
    /// Derived from the same token hash (see `stash::derive_cred`), so it is a
    /// second lock for the mailbox, not a second secret: the relay only ever
    /// stores this value, and it cannot be turned back into a device token.
    /// Written when a phone says it speaks `stash.v1` in its hello; absent for
    /// every phone that never did, which is what keeps the host from PUTting
    /// anything for a client that cannot read it.
    #[serde(rename = "stashCred", default, skip_serializing_if = "Option::is_none")]
    pub stash_cred: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "lastSeenAt", default)]
    pub last_seen_at: i64,
    /// Set when the operator removed this device.
    #[serde(rename = "revokedAt", default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
    /// The transport powers one token is allowed to exercise.
    #[serde(default)]
    pub access: DeviceAccess,
    /// Absolute expiry for a short-lived bootstrap-read token.
    #[serde(rename = "expiresAt", default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl Device {
    /// Whether this device may still connect.
    pub fn is_live(&self) -> bool {
        self.revoked_at.is_none()
            && self
                .expires_at
                .is_none_or(|expires_at| crate::pairing::now_ms() < expires_at)
    }
}

/// What the file holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileContents {
    #[serde(rename = "hostId")]
    host_id: String,
    #[serde(rename = "hostName", default)]
    host_name: String,
    #[serde(default)]
    devices: Vec<Device>,
    #[serde(
        rename = "pushRegistrations",
        default,
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    push_registrations: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Called with the device id when a revocable device is revoked.
///
/// The roster knows the device; only the server knows the tunnel. This seam
/// lets a revocation reach `DELETE /stash/v1/device` without teaching the
/// roster about relays.
pub(crate) type RevokeHook = Arc<dyn Fn(&str) + Send + Sync>;

/// The roster.
pub struct DeviceStore {
    path: PathBuf,
    state: Mutex<FileContents>,
    revoke_hook: Mutex<Option<RevokeHook>>,
}

/// A token handed out once, at pairing time.
#[derive(Debug, Clone)]
pub struct Issued {
    pub device: Device,
    /// The plaintext token. Not stored anywhere.
    pub token: String,
}

impl DeviceStore {
    /// Open the roster, creating it — with a new host id — when it is missing.
    pub fn open(path: impl Into<PathBuf>, host_name: impl Into<String>) -> io::Result<Arc<Self>> {
        let path = path.into();
        let state = match std::fs::read_to_string(&path) {
            Ok(text) if !text.trim().is_empty() => {
                serde_json::from_str(&text).map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{} is not a device roster: {error}", path.display()),
                    )
                })?
            }
            _ => FileContents {
                host_id: uuid::Uuid::new_v4().to_string(),
                host_name: host_name.into(),
                devices: Vec::new(),
                push_registrations: Default::default(),
            },
        };

        let store = Arc::new(Self {
            path,
            state: Mutex::new(state),
            revoke_hook: Mutex::new(None),
        });
        // Written immediately so a host id exists before the first phone asks.
        store.save()?;
        Ok(store)
    }

    fn state(&self) -> MutexGuard<'_, FileContents> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// This computer's stable identity.
    pub fn host_id(&self) -> String {
        self.state().host_id.clone()
    }

    /// The name shown on the phone.
    pub fn host_name(&self) -> String {
        self.state().host_name.clone()
    }

    /// The roster file this store owns.
    ///
    /// Servers keep peer durable state beside it so a test or alternate state
    /// directory moves all related files together.
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Replace the display name, when the machine was renamed.
    pub fn set_host_name(&self, name: &str) -> io::Result<()> {
        {
            let mut state = self.state();
            if state.host_name == name {
                return Ok(());
            }
            state.host_name = name.to_string();
        }
        self.save()
    }

    /// Pair one device, returning its token exactly once.
    pub fn issue(&self, name: &str, model: Option<String>) -> io::Result<Issued> {
        self.issue_with_access(name, model, DeviceAccess::Full, None)
    }

    /// Mint one short-lived, read-only bootstrap token.
    pub(crate) fn issue_bootstrap_read(
        &self,
        name: &str,
        model: Option<String>,
        expires_at: i64,
    ) -> io::Result<Issued> {
        self.issue_with_access(name, model, DeviceAccess::BootstrapRead, Some(expires_at))
    }

    fn issue_with_access(
        &self,
        name: &str,
        model: Option<String>,
        access: DeviceAccess,
        expires_at: Option<i64>,
    ) -> io::Result<Issued> {
        let token = format!("mz_{}", uuid::Uuid::new_v4().simple());
        let device = Device {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            model,
            live_activity_at: None,
            hardware: None,
            locale: None,
            token_hash: hash_token(&token),
            stash_cred: None,
            created_at: crate::pairing::now_ms(),
            last_seen_at: 0,
            revoked_at: None,
            access,
            expires_at,
        };
        {
            self.state().devices.push(device.clone());
        }
        self.save()?;
        Ok(Issued { device, token })
    }

    /// Find the live device behind a token, and record that it was seen.
    ///
    /// Returns `None` for an unknown token **and** for a revoked one: the caller
    /// must not be able to tell those apart, or a revoked device learns that its
    /// old token was once real.
    pub fn authenticate(&self, token: &str) -> Option<Device> {
        let hash = hash_token(token);
        let mut state = self.state();
        let device = state
            .devices
            .iter_mut()
            .find(|device| device.is_live() && device.token_hash == hash)?;
        device.last_seen_at = crate::pairing::now_ms();
        let snapshot = device.clone();
        drop(state);
        // A failed write is not a reason to refuse a valid token.
        let _ = self.save();
        Some(snapshot)
    }

    /// Look a device up by token without recording a visit.
    pub fn lookup(&self, token: &str) -> Option<Device> {
        let hash = hash_token(token);
        self.state()
            .devices
            .iter()
            .find(|device| device.is_live() && device.token_hash == hash)
            .cloned()
    }

    /// Revoke one device. Returns whether it was live.
    pub fn revoke(&self, id: &str) -> io::Result<bool> {
        let (revoked, had_stash) = {
            let mut state = self.state();
            match state.devices.iter_mut().find(|device| device.id == id) {
                Some(device) if device.is_live() => {
                    device.revoked_at = Some(crate::pairing::now_ms());
                    // The mailbox credential goes with the token: a revoked
                    // device must not be able to pull, and the host must stop
                    // deriving the content key for this token hash.
                    let had_stash = device.stash_cred.take().is_some();
                    (true, had_stash)
                }
                _ => (false, false),
            }
        };
        if revoked {
            self.state().push_registrations.remove(id);
            self.save()?;
            if had_stash {
                self.notify_revoked(id);
            }
        }
        Ok(revoked)
    }

    /// Install the callback that tells the relay to drop a device's mailbox.
    pub(crate) fn set_revoke_hook(&self, hook: Option<RevokeHook>) {
        *self
            .revoke_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    fn notify_revoked(&self, id: &str) {
        let hook = self
            .revoke_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(id);
        }
    }

    /// Remember (or clear) the offline-stash credential a hello asked for.
    ///
    /// Returns whether the file changed, so a reconnect that repeats the same
    /// value does not rewrite the roster.
    pub fn set_stash_cred(&self, id: &str, cred: Option<String>) -> io::Result<bool> {
        let changed = {
            let mut state = self.state();
            match state.devices.iter_mut().find(|device| device.id == id) {
                Some(device) if device.stash_cred != cred => {
                    device.stash_cred = cred;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.save()?;
        }
        Ok(changed)
    }

    /// Remember the hardware a phone reported in its hello.
    ///
    /// The account marker is what proves which phone a token belongs to, so it
    /// stays in `model`; the hardware is what lets the roster tell an iPhone
    /// from an iPad (or two iPhones apart). Returns whether anything changed, so
    /// a reconnect that repeats the same model does not rewrite the file.
    pub fn describe(&self, id: &str, hardware: &str) -> io::Result<bool> {
        let hardware = hardware.trim();
        if hardware.is_empty() || hardware.len() > 64 {
            return Ok(false);
        }
        {
            let mut state = self.state();
            let Some(device) = state.devices.iter_mut().find(|device| device.id == id) else {
                return Ok(false);
            };
            if device.hardware.as_deref() == Some(hardware) {
                return Ok(false);
            }
            device.hardware = Some(hardware.to_string());
        }
        self.save()?;
        Ok(true)
    }

    /// Remember (or forget) that a phone registered live-activity push tokens.
    ///
    /// Rare enough to write through; the roster reads it on every snapshot.
    pub fn set_live_activity(&self, id: &str, registered: bool) -> io::Result<()> {
        {
            let mut state = self.state();
            let Some(device) = state.devices.iter_mut().find(|device| device.id == id) else {
                return Ok(());
            };
            if registered == device.live_activity_at.is_some() {
                return Ok(());
            }
            device.live_activity_at = registered.then(crate::pairing::now_ms);
        }
        self.save()
    }

    /// Remember the language a phone asked its notifications to be written in.
    ///
    /// `locale` is the app's first preferred language (`zh-Hans-CN`, `en-US`),
    /// not a display name; a value that is empty or oversized is ignored rather
    /// than persisted, so a malformed frame cannot grow the roster.
    pub fn set_locale(&self, id: &str, locale: &str) -> io::Result<()> {
        let locale = locale.trim().to_ascii_lowercase();
        if locale.is_empty() || locale.len() > 35 {
            return Ok(());
        }
        {
            let mut state = self.state();
            let Some(device) = state.devices.iter_mut().find(|device| device.id == id) else {
                return Ok(());
            };
            if device.locale.as_deref() == Some(locale.as_str()) {
                return Ok(());
            }
            device.locale = Some(locale);
        }
        self.save()
    }

    /// Whether notifications should be written in Chinese.
    ///
    /// The notification text is room-wide, so one phone's language is picked
    /// for everybody. Chinese wins when any live phone speaks it: an English
    /// phone can read the fallback in the app, a Chinese one reading an English
    /// banner is the complaint this exists to remove.
    ///
    /// Before the first phone has registered (or when a phone predates the
    /// locale field), the computer's own language is the best guess: the phone
    /// is usually set up next to it, and an operator who reads Chinese on the
    /// Mac does not want English on the Lock Screen while they wait for the app
    /// to reconnect.
    pub fn prefers_chinese(&self) -> bool {
        let locales: Vec<String> = self
            .state()
            .devices
            .iter()
            .filter(|device| device.revoked_at.is_none())
            .filter_map(|device| device.locale.clone())
            .collect();
        if locales.iter().any(|locale| locale.starts_with("zh")) {
            return true;
        }
        if locales.is_empty() {
            return desktop_prefers_chinese();
        }
        false
    }

    /// APNs addresses are replayed after a relay restart while the phone sleeps.
    /// They are stored in the existing 0600 roster, never in source or logs.
    pub fn cache_push_registration(&self, id: &str, body: serde_json::Value) -> io::Result<()> {
        {
            let mut state = self.state();
            if !state
                .devices
                .iter()
                .any(|device| device.id == id && device.is_live())
            {
                return Ok(());
            }
            if state.push_registrations.get(id) == Some(&body) {
                return Ok(());
            }
            state.push_registrations.insert(id.to_string(), body);
        }
        self.save()
    }

    pub fn forget_push_registration(&self, id: &str) -> io::Result<()> {
        self.state().push_registrations.remove(id);
        self.save()
    }

    /// The registrations worth replaying to the relay right now.
    ///
    /// Liveness alone is not enough. A phone that was revoked is gone, but a
    /// phone that merely stopped connecting is still `live`, and replaying its
    /// address forever turns one abandoned install into a copy of every
    /// approval for the rest of the host's life. `last_seen_at == 0` is a phone
    /// that paired and never said hello: it has no wake-up worth spending, and
    /// its first hello re-registers it anyway. A `last_seen_at` in the future
    /// (the machine clock moved backwards) saturates to zero age instead of
    /// producing a negative one, because the phone is more likely recent than
    /// malicious.
    pub fn push_registrations(&self) -> Vec<serde_json::Value> {
        let state = self.state();
        let now = crate::pairing::now_ms();
        state
            .push_registrations
            .iter()
            .filter(|(id, _)| {
                state.devices.iter().any(|device| {
                    device.id == **id
                        && device.is_live()
                        && device.last_seen_at != 0
                        && now.saturating_sub(device.last_seen_at) <= PUSH_REGISTRATION_MAX_AGE_MS
                })
            })
            .map(|(_, body)| body.clone())
            .collect()
    }

    /// Every device, revoked ones included.
    pub fn devices(&self) -> Vec<Device> {
        self.state().devices.clone()
    }

    /// Write the roster atomically, owner-readable only.
    fn save(&self) -> io::Result<()> {
        let text = {
            let state = self.state();
            serde_json::to_string_pretty(&*state)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?
        };
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension("json.tmp");
        std::fs::write(&temp, format!("{text}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&temp, &self.path)
    }
}

/// SHA-256 of a token, hex encoded.
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// The default roster path.
pub fn default_store_path() -> PathBuf {
    // `~/.agi-mizar/devices.json`, on whichever platform "home" means there.
    agi_platform::data_dir().join("devices.json")
}

/// The machine's name, as a person would recognise it.
pub fn host_name() -> String {
    agi_platform::host_name()
}

/// Every address a phone on this network could dial, best first.
///
/// **Not** "the address the OS would use to reach the internet": on a machine
/// with a VPN that answer is the tunnel's, and a phone cannot dial a tunnel
/// endpoint. Measured here, that trick returned `198.18.0.1` — the benchmark
/// range a tunnel had taken over — while the real interface was `10.14.217.149`
/// on `en1`.
///
/// So interfaces are enumerated and ranked:
///
/// - only IPv4, only `UP`, never loopback;
/// - never a point-to-point interface (tunnels: `utun`, `tun`, `tap`, `gif`,
///   `stf`, `ppp`) or a peer-to-peer one (`awdl`, `llw`) — those are for other
///   Apple devices, not for a phone on the Wi-Fi;
/// - never a virtual adapter: on Windows, Hyper-V switches, WSL, VMware,
///   VirtualBox, VPN clients and Bluetooth links all hold private addresses and
///   would otherwise outrank the real Ethernet (see [`is_virtual_adapter`]);
/// - never the benchmark ranges `198.18.0.0/15`, nor link-local `169.254/16`;
/// - private addresses rank above public ones, and `192.168` above `10` above
///   `172.16/12`, because that is the order a home network is usually described
///   in.
pub fn local_addresses() -> Vec<std::net::IpAddr> {
    use std::net::IpAddr;

    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };

    let mut found: Vec<(u8, IpAddr)> = Vec::new();
    for interface in interfaces {
        let name = interface.name.to_ascii_lowercase();
        if is_tunnel(&name) || is_virtual_adapter(&name) {
            continue;
        }
        let IpAddr::V4(address) = interface.addr.ip() else {
            continue;
        };
        if address.is_loopback() || address.is_link_local() || is_benchmark(address.octets()) {
            continue;
        }
        found.push((rank(address.octets()), IpAddr::V4(address)));
    }

    found.sort_by_key(|(rank, _)| *rank);
    found.dedup_by_key(|(_, address)| *address);
    found.into_iter().map(|(_, address)| address).collect()
}

/// Whether an interface name belongs to a tunnel or a peer-to-peer link.
fn is_tunnel(name: &str) -> bool {
    [
        "utun", "tun", "tap", "gif", "stf", "ppp", "awdl", "llw", "ipsec", "bridge",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

/// Whether an interface is a virtual adapter a phone cannot dial.
///
/// Windows enumerates a long list of software adapters — Hyper-V switches, WSL,
/// VMware, VirtualBox, VPN clients, Bluetooth links, the loopback pseudo
/// interface — and every one of them holds a private address. The address
/// ranking alone would then put a `192.168` VMnet ahead of the machine's real
/// Ethernet and the pairing QR would point at an address no phone can reach.
///
/// The names are matched as substrings, lowercased, because Windows spells them
/// "VMware Network Adapter VMnet1", "vEthernet (Default Switch)", "本地连接* 1".
/// macOS interface names (`en0`, `utun0`) contain none of these words, so the
/// check is harmless there and keeps one code path for both.
fn is_virtual_adapter(name: &str) -> bool {
    const VIRTUAL: &[&str] = &[
        // Hypervisors.
        "vmware",
        "virtualbox",
        "vbox",
        "hyper-v",
        "vethernet",
        "virtual ethernet",
        "wsl",
        // Overlay networks and VPN clients.
        "tailscale",
        "zerotier",
        "vpn",
        "openvpn",
        "wireguard",
        "wintun",
        "tap",
        "tun",
        // Windows' own pseudo-adapters.
        "loopback",
        "bluetooth",
        "蓝牙",
        "本地连接",
        "wi-fi direct",
        "wifi direct",
        "npcap",
        // Consumer VPN clients and PPPoE dial-up.
        "hamachi",
        "radmin",
        "pppoe",
        "宽带连接",
        "broadband",
    ];
    VIRTUAL.iter().any(|needle| name.contains(needle))
}

/// The `198.18.0.0/15` benchmark range, which tunnels and sandboxes occupy.
fn is_benchmark(octets: [u8; 4]) -> bool {
    octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
}

/// Lower is better.
fn rank(octets: [u8; 4]) -> u8 {
    match octets {
        // Home networks first: they are what a phone is most likely on.
        [192, 168, ..] => 0,
        [10, ..] => 1,
        [172, second, ..] if (16..=31).contains(&second) => 2,
        // A public address can still be the right answer on a corporate network.
        _ => 3,
    }
}

/// The single address to put in a pairing URI.
pub fn best_address() -> Option<std::net::IpAddr> {
    local_addresses().into_iter().next()
}

/// The language this computer's operator reads, for notifications composed
/// before any phone has registered one.
///
/// macOS keeps the preference in `AppleLanguages`; other platforms expose it
/// through the usual `LC_ALL`/`LANG` environment. Anything unknown is English,
/// the language every build carries anyway.
fn desktop_prefers_chinese() -> bool {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("/usr/bin/defaults")
            .args(["read", "-g", "AppleLanguages"])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
            if text.contains("zh") {
                return true;
            }
        }
    }
    std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LANG"))
        .map(|value| value.to_ascii_lowercase().starts_with("zh"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (Arc<DeviceStore>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = DeviceStore::open(dir.path().join("devices.json"), "test-host").unwrap();
        (store, dir)
    }

    #[test]
    fn creates_a_host_identity_on_first_open() {
        let (store, _dir) = store();
        assert!(!store.host_id().is_empty());
        assert_eq!(store.host_name(), "test-host");

        // Reopening keeps the same identity.
        let path = store.path.clone();
        let again = DeviceStore::open(&path, "another-name").unwrap();
        assert_eq!(again.host_id(), store.host_id());
    }

    #[test]
    fn a_token_is_returned_once_and_stored_only_as_a_hash() {
        let (store, dir) = store();
        let issued = store
            .issue("iPhone", Some("iPhone17,1".to_string()))
            .unwrap();

        let text = std::fs::read_to_string(dir.path().join("devices.json")).unwrap();
        assert!(
            !text.contains(&issued.token),
            "the token must not be on disk"
        );
        assert!(text.contains(&hash_token(&issued.token)));

        assert!(store.authenticate(&issued.token).is_some());
        assert!(store.authenticate("mz_nope").is_none());
    }

    #[test]
    fn a_revoked_device_cannot_authenticate() {
        let (store, _dir) = store();
        let issued = store.issue("iPhone", None).unwrap();
        assert!(store.revoke(&issued.device.id).unwrap());

        assert!(store.authenticate(&issued.token).is_none());
        // Revoking twice reports that nothing changed.
        assert!(!store.revoke(&issued.device.id).unwrap());
    }

    #[test]
    fn authentication_records_when_the_device_was_seen() {
        let (store, _dir) = store();
        let issued = store.issue("iPhone", None).unwrap();
        assert_eq!(store.devices()[0].last_seen_at, 0);

        store.authenticate(&issued.token).unwrap();
        assert!(store.devices()[0].last_seen_at > 0);
    }

    #[test]
    fn the_phone_language_is_remembered_and_chinese_wins() {
        let (store, _dir) = store();
        let phone = store.issue("iPhone", None).unwrap();
        // No phone locale yet: the answer is the desktop's own language, which
        // depends on the machine running this test -- not asserted here.

        store.set_locale(&phone.device.id, "zh-Hans-CN").unwrap();
        assert!(store.prefers_chinese(), "a zh locale selects Chinese");

        // An English phone does not override the Chinese one while it is live:
        // one notification text goes to the room, and Chinese is the one that
        // cannot be read by its audience otherwise.
        let tablet = store.issue("iPad", None).unwrap();
        store.set_locale(&tablet.device.id, "en-US").unwrap();
        assert!(store.prefers_chinese());

        // Oversized values are ignored rather than persisted.
        store.set_locale(&phone.device.id, &"z".repeat(50)).unwrap();
        assert!(store.prefers_chinese(), "the previous valid locale stays");
    }

    #[test]
    fn two_devices_get_different_tokens() {
        let (store, _dir) = store();
        let a = store.issue("iPhone", None).unwrap();
        let b = store.issue("Pixel", None).unwrap();
        assert_ne!(a.token, b.token);
        assert_ne!(a.device.id, b.device.id);
        assert_eq!(store.devices().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn the_roster_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (store, dir) = store();
        let mode = std::fs::metadata(dir.path().join("devices.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        drop(store);
    }

    #[test]
    fn virtual_adapters_never_become_pairing_addresses() {
        // Real names seen on a Windows 11 machine with Hyper-V, VMware and WSL
        // installed, plus the localised Wi-Fi Direct pseudo-adapter.
        for name in [
            "vmware network adapter vmnet1",
            "vmware network adapter vmnet8",
            "virtualbox host-only network",
            "vboxnet0",
            "hyper-v virtual ethernet adapter",
            "vethernet (default switch)",
            "vethernet (wsl)",
            "tailscale",
            "zerotier one [abc]",
            "loopback pseudo-interface 1",
            "bluetooth network connection",
            "蓝牙网络连接",
            "本地连接* 1",
            "宽带连接",
            "microsoft wi-fi direct virtual adapter",
            "tap-windows adapter v9",
            "openvpn wintun",
            "wireguard tunnel",
        ] {
            assert!(is_virtual_adapter(name), "{name} should be filtered");
        }
        // The adapters a phone on the same network actually uses must stay.
        for name in [
            "以太网",
            "ethernet",
            "ethernet 2",
            "wlan",
            "wi-fi",
            "en0",
            "eth0",
        ] {
            assert!(!is_virtual_adapter(name), "{name} must stay");
        }
    }

    #[test]
    fn tunnel_names_keep_their_macos_meaning() {
        for name in [
            "utun0", "tun0", "tap0", "gif0", "stf0", "ppp0", "awdl0", "llw0", "ipsec0", "bridge0",
        ] {
            assert!(is_tunnel(name), "{name} should be a tunnel");
        }
        for name in ["en0", "以太网", "ethernet"] {
            assert!(!is_tunnel(name), "{name} is not a tunnel");
        }
    }
    #[test]
    fn cached_push_registration_survives_reopen_and_revocation_removes_it() {
        let (store, dir) = store();
        let issued = store.issue("Phone", None).unwrap();
        // Replay is for a phone that has connected; a freshly paired record is
        // last_seen_at == 0 until its first hello, which the filter below
        // treats as "no wake-up to spend yet".
        assert!(store.authenticate(&issued.token).is_some());
        let body = serde_json::json!({"deviceId": issued.device.id, "token": "test-apns-address", "liveActivityVersion": 2, "liveActivityTokenObservedAt": 100});
        store
            .cache_push_registration(&issued.device.id, body.clone())
            .unwrap();
        let reopened = DeviceStore::open(dir.path().join("devices.json"), "test-host").unwrap();
        assert_eq!(reopened.push_registrations(), vec![body]);
        reopened.revoke(&issued.device.id).unwrap();
        assert!(reopened.push_registrations().is_empty());
    }

    fn registration_body(device_id: &str) -> serde_json::Value {
        serde_json::json!({"deviceId": device_id, "token": "test-apns-address"})
    }

    /// Backdate a hello, which is the one thing a test cannot make the clock do.
    fn set_last_seen(store: &Arc<DeviceStore>, device_id: &str, last_seen_at: i64) {
        {
            let mut state = store.state();
            let device = state
                .devices
                .iter_mut()
                .find(|device| device.id == device_id)
                .expect("the device is in the roster");
            device.last_seen_at = last_seen_at;
        }
        store.save().unwrap();
    }

    #[test]
    fn a_push_registration_expires_after_a_week_without_a_hello() {
        let (store, _dir) = store();
        let phone = store.issue("iPhone", None).unwrap();
        store
            .cache_push_registration(&phone.device.id, registration_body(&phone.device.id))
            .unwrap();
        // One millisecond past the window: past this point the approval a
        // registration could deliver is older than anything worth a banner,
        // and the phone will re-register on its next hello anyway.
        set_last_seen(
            &store,
            &phone.device.id,
            crate::pairing::now_ms() - PUSH_REGISTRATION_MAX_AGE_MS - 1,
        );
        assert!(store.push_registrations().is_empty());
    }

    #[test]
    fn a_push_registration_for_a_recently_seen_device_is_replayed() {
        let (store, _dir) = store();
        let phone = store.issue("iPhone", None).unwrap();
        // `authenticate` is exactly what a hello runs, so this is the ordinary
        // path rather than a backdated clock.
        assert!(store.authenticate(&phone.token).is_some());
        let body = registration_body(&phone.device.id);
        store
            .cache_push_registration(&phone.device.id, body.clone())
            .unwrap();
        assert_eq!(store.push_registrations(), vec![body]);
    }

    #[test]
    fn a_device_that_never_said_hello_is_not_replayed() {
        let (store, _dir) = store();
        let phone = store.issue("iPhone", None).unwrap();
        assert_eq!(store.devices()[0].last_seen_at, 0);
        store
            .cache_push_registration(&phone.device.id, registration_body(&phone.device.id))
            .unwrap();
        // The registration exists, but the device has never proved it is still
        // in the room; the first hello is what makes replay meaningful.
        assert!(store.push_registrations().is_empty());
    }

    #[test]
    fn bootstrap_read_tokens_expire_without_affecting_full_tokens() {
        let (store, _dir) = store();
        let full = store.issue("Phone", None).unwrap();
        let expired = store
            .issue_bootstrap_read(
                "Phone",
                Some("bootstrap-read:u1:phone:dsh".to_string()),
                crate::pairing::now_ms() - 1,
            )
            .unwrap();
        assert!(store.lookup(&expired.token).is_none());
        assert!(store.lookup(&full.token).is_some());

        let live = store
            .issue_bootstrap_read(
                "Phone",
                Some("bootstrap-read:u1:phone:dsh".to_string()),
                crate::pairing::now_ms() + 60_000,
            )
            .unwrap();
        assert_eq!(
            store.lookup(&live.token).unwrap().access,
            DeviceAccess::BootstrapRead
        );
    }
}
