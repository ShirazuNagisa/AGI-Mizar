#![cfg(target_os = "macos")]
#![allow(non_upper_case_globals)]

use std::ffi::{CStr, CString};
use std::fmt;
use std::mem::{size_of, MaybeUninit};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::raw::{c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::ptr;
use std::slice;

use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex};
use core_foundation_sys::base::{CFGetTypeID, CFIndex, CFRelease, OSStatus};
use core_foundation_sys::data::{
    CFDataCreate, CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef,
};
use core_foundation_sys::dictionary::{
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionaryCreate,
    CFDictionaryGetValue, CFDictionaryRef,
};
use core_foundation_sys::number::{kCFNumberSInt64Type, CFNumberGetTypeID, CFNumberGetValue};
use core_foundation_sys::string::{
    kCFStringEncodingUTF8, CFStringGetCString, CFStringGetLength, CFStringGetTypeID, CFStringRef,
};
use core_foundation_sys::url::{CFURLGetFileSystemRepresentation, CFURLGetTypeID};
use security_framework_sys::code_signing::{
    kSecGuestAttributeAudit, SecCSFlags, SecCodeCheckValidity, SecCodeCopyGuestWithAttributes,
    SecCodeCopySelf, SecCodeRef, SecRequirementCreateWithString, SecRequirementRef,
    SecStaticCodeRef,
};

use agi_computer_use::sidecar_events::{
    SidecarEventError, SidecarEventPeer, SidecarEventPeerVerifier,
};

const BRIDGE_EXECUTABLE_NAME: &str = "agi-cua-bridge";
const CUA_MCP_EXECUTABLE_NAME: &str = "cua-mcp";
const DEVELOPER_ID_REQUIREMENT: &str = concat!(
    "anchor apple generic and ",
    "certificate 1[field.1.2.840.113635.100.6.2.6] exists and ",
    "certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
);
const CS_RUNTIME: u64 = 0x0001_0000;
const K_SEC_CS_SIGNING_INFORMATION: SecCSFlags = 1 << 1;
const K_SEC_CS_REQUIREMENT_INFORMATION: SecCSFlags = 1 << 2;
const SIGNING_INFO_FLAGS: SecCSFlags =
    K_SEC_CS_SIGNING_INFORMATION | K_SEC_CS_REQUIREMENT_INFORMATION;
const CF_STRING_BUFFER_LIMIT: usize = 64 * 1024;
const PATH_BUFFER_SIZE: usize = 4096;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecCodeInfoCdHashes: CFStringRef;
    static kSecCodeInfoFlags: CFStringRef;
    static kSecCodeInfoIdentifier: CFStringRef;
    static kSecCodeInfoMainExecutable: CFStringRef;
    static kSecCodeInfoTeamIdentifier: CFStringRef;
    static kSecCodeInfoUnique: CFStringRef;

    fn SecCodeCopySigningInformation(
        code: SecStaticCodeRef,
        flags: SecCSFlags,
        information: *mut CFDictionaryRef,
    ) -> OSStatus;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AuditToken {
    val: [u32; 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputerUsePeerErrorKind {
    Configuration,
    HostSignature,
    PeerCredential,
    PeerSignature,
    UnsafePath,
    SecurityFramework,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerUsePeerError {
    kind: ComputerUsePeerErrorKind,
    message: String,
}

impl ComputerUsePeerError {
    pub fn kind(&self) -> ComputerUsePeerErrorKind {
        self.kind
    }

    fn configuration(message: impl Into<String>) -> Self {
        Self {
            kind: ComputerUsePeerErrorKind::Configuration,
            message: message.into(),
        }
    }

    fn host_signature(message: impl Into<String>) -> Self {
        Self {
            kind: ComputerUsePeerErrorKind::HostSignature,
            message: message.into(),
        }
    }

    fn peer_credential(message: impl Into<String>) -> Self {
        Self {
            kind: ComputerUsePeerErrorKind::PeerCredential,
            message: message.into(),
        }
    }

    fn peer_signature(message: impl Into<String>) -> Self {
        Self {
            kind: ComputerUsePeerErrorKind::PeerSignature,
            message: message.into(),
        }
    }

    fn unsafe_path(message: impl Into<String>) -> Self {
        Self {
            kind: ComputerUsePeerErrorKind::UnsafePath,
            message: message.into(),
        }
    }

    fn security_framework(message: impl Into<String>) -> Self {
        Self {
            kind: ComputerUsePeerErrorKind::SecurityFramework,
            message: message.into(),
        }
    }
}

impl fmt::Display for ComputerUsePeerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for ComputerUsePeerError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBridgePeer {
    pub executable: PathBuf,
    pub team_id: String,
    pub signing_id: String,
    pub cdhash: String,
    pub pid: u32,
    pub hardened_runtime: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSidecarEventPeer {
    pub executable: PathBuf,
    pub team_id: String,
    pub signing_id: String,
    pub cdhash: String,
    pub pid: u32,
    pub hardened_runtime: bool,
}

pub struct ComputerUsePeerVerifier {
    expected: ExpectedExecutable,
    host_team_id: String,
    #[cfg(test)]
    test_peer: Option<PeerCodeInfo>,
}

impl ComputerUsePeerVerifier {
    pub fn new(expected_bridge: impl Into<PathBuf>) -> Result<Self, ComputerUsePeerError> {
        let expected = ExpectedExecutable::bridge(expected_bridge.into())?;
        let host_team_id = load_host_team_id()?;
        Ok(Self {
            expected,
            host_team_id,
            #[cfg(test)]
            test_peer: None,
        })
    }

    pub fn expected_executable(&self) -> &Path {
        self.expected.executable()
    }

    pub fn verify_peer(
        &self,
        accepted_stream: BorrowedFd<'_>,
    ) -> Result<VerifiedBridgePeer, ComputerUsePeerError> {
        self.expected.validate_still_current()?;

        #[cfg(test)]
        let peer = if let Some(peer) = &self.test_peer {
            peer.clone()
        } else {
            load_peer_identity(accepted_stream, self.expected.peer_label)?
        };

        #[cfg(not(test))]
        let peer = load_peer_identity(accepted_stream, self.expected.peer_label)?;

        self.validate_peer(peer)
    }

    #[cfg(test)]
    fn new_for_test(
        expected_bridge: PathBuf,
        host_team_id: &str,
        peer: PeerCodeInfo,
    ) -> Result<Self, ComputerUsePeerError> {
        Ok(Self {
            expected: ExpectedExecutable::bridge(expected_bridge)?,
            host_team_id: host_team_id.to_owned(),
            test_peer: Some(peer),
        })
    }

    fn validate_peer(
        &self,
        peer: PeerCodeInfo,
    ) -> Result<VerifiedBridgePeer, ComputerUsePeerError> {
        let verified = validate_executable_peer(peer, &self.expected, &self.host_team_id)?;
        Ok(VerifiedBridgePeer {
            executable: verified.executable,
            team_id: verified.team_id,
            signing_id: verified.signing_id,
            cdhash: verified.cdhash,
            pid: verified.pid,
            hardened_runtime: verified.hardened_runtime,
        })
    }
}

impl fmt::Debug for ComputerUsePeerVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ComputerUsePeerVerifier")
            .field("expected", &self.expected)
            .field("host_team_id", &self.host_team_id)
            .finish_non_exhaustive()
    }
}

pub struct ComputerUseSidecarEventVerifier {
    expected: ExpectedExecutable,
    host_team_id: String,
    #[cfg(test)]
    test_peer: Option<PeerCodeInfo>,
}

impl ComputerUseSidecarEventVerifier {
    pub fn new(expected_cua_mcp: impl Into<PathBuf>) -> Result<Self, ComputerUsePeerError> {
        let expected = ExpectedExecutable::sidecar(expected_cua_mcp.into())?;
        let host_team_id = load_host_team_id()?;
        Ok(Self {
            expected,
            host_team_id,
            #[cfg(test)]
            test_peer: None,
        })
    }

    pub fn expected_executable(&self) -> &Path {
        self.expected.executable()
    }

    pub fn verify_peer(
        &self,
        accepted_socket: BorrowedFd<'_>,
        expected_pid: u32,
    ) -> Result<VerifiedSidecarEventPeer, ComputerUsePeerError> {
        if expected_pid == 0 {
            return Err(ComputerUsePeerError::configuration(
                "expected cua-mcp pid must be non-zero",
            ));
        }
        self.expected.validate_still_current()?;

        #[cfg(test)]
        let peer = if let Some(peer) = &self.test_peer {
            peer.clone()
        } else {
            load_peer_identity(accepted_socket, self.expected.peer_label)?
        };

        #[cfg(not(test))]
        let peer = load_peer_identity(accepted_socket, self.expected.peer_label)?;

        if peer.pid != expected_pid {
            return Err(ComputerUsePeerError::peer_credential(format!(
                "cua-mcp live peer pid {} does not match expected child pid {expected_pid}",
                peer.pid
            )));
        }

        let verified = validate_executable_peer(peer, &self.expected, &self.host_team_id)?;
        Ok(VerifiedSidecarEventPeer {
            executable: verified.executable,
            team_id: verified.team_id,
            signing_id: verified.signing_id,
            cdhash: verified.cdhash,
            pid: verified.pid,
            hardened_runtime: verified.hardened_runtime,
        })
    }

    #[cfg(test)]
    fn new_for_test(
        expected_cua_mcp: PathBuf,
        host_team_id: &str,
        peer: PeerCodeInfo,
    ) -> Result<Self, ComputerUsePeerError> {
        Ok(Self {
            expected: ExpectedExecutable::sidecar(expected_cua_mcp)?,
            host_team_id: host_team_id.to_owned(),
            test_peer: Some(peer),
        })
    }
}

impl SidecarEventPeerVerifier for ComputerUseSidecarEventVerifier {
    fn verify(&self, peer: &SidecarEventPeer<'_>) -> Result<(), SidecarEventError> {
        if peer.expected_pid != peer.claimed_pid {
            return Err(SidecarEventError::PeerVerification(
                "sidecar event hello PID does not match the expected child PID".to_string(),
            ));
        }
        self.verify_peer(peer.accepted_socket, peer.expected_pid)
            .map(|_| ())
            .map_err(|error| SidecarEventError::PeerVerification(error.message))
    }
}

impl fmt::Debug for ComputerUseSidecarEventVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ComputerUseSidecarEventVerifier")
            .field("expected", &self.expected)
            .field("host_team_id", &self.host_team_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpectedExecutable {
    executable: PathBuf,
    resources: PathBuf,
    bundle: PathBuf,
    executable_name: &'static str,
    peer_label: &'static str,
}

impl ExpectedExecutable {
    fn bridge(path: PathBuf) -> Result<Self, ComputerUsePeerError> {
        Self::new(path, BRIDGE_EXECUTABLE_NAME, "bridge")
    }

    fn sidecar(path: PathBuf) -> Result<Self, ComputerUsePeerError> {
        Self::new(path, CUA_MCP_EXECUTABLE_NAME, "cua-mcp")
    }

    fn new(
        path: PathBuf,
        executable_name: &'static str,
        peer_label: &'static str,
    ) -> Result<Self, ComputerUsePeerError> {
        let normalized = normalize_absolute_path(&path, peer_label)?;
        let lexical = inspect_executable_layout(&normalized, executable_name, peer_label)?;

        let bundle = canonicalize_checked(&lexical.bundle, "bundle root")?;
        let resources = canonicalize_checked(&lexical.resources, "Resources directory")?;
        let executable =
            canonicalize_checked(&lexical.executable, &format!("{peer_label} executable"))?;
        if executable != resources.join(executable_name) {
            return Err(ComputerUsePeerError::unsafe_path(format!(
                "{peer_label} executable canonicalizes outside its bundle Resources directory"
            )));
        }
        if resources != bundle.join("Contents").join("Resources") {
            return Err(ComputerUsePeerError::unsafe_path(
                "bundle Resources directory canonicalizes through an unexpected path",
            ));
        }

        let expected = Self {
            executable,
            resources,
            bundle,
            executable_name,
            peer_label,
        };
        inspect_executable_layout(expected.executable(), executable_name, peer_label)?;
        Ok(expected)
    }

    fn executable(&self) -> &Path {
        &self.executable
    }

    fn validate_still_current(&self) -> Result<(), ComputerUsePeerError> {
        let current = Self::new(
            self.executable.clone(),
            self.executable_name,
            self.peer_label,
        )?;
        if current != *self {
            return Err(ComputerUsePeerError::unsafe_path(format!(
                "expected {} path changed after verifier construction",
                self.peer_label
            )));
        }
        Ok(())
    }

    fn validate_live_executable(&self, live_path: &Path) -> Result<PathBuf, ComputerUsePeerError> {
        let live = Self::new(
            live_path.to_path_buf(),
            self.executable_name,
            self.peer_label,
        )?;
        if live != *self {
            return Err(ComputerUsePeerError::peer_signature(format!(
                "live {} main executable does not exactly match the expected path",
                self.peer_label
            )));
        }
        Ok(live.executable)
    }
}

#[derive(Debug)]
struct ExecutableLayout {
    executable: PathBuf,
    resources: PathBuf,
    bundle: PathBuf,
}

fn inspect_executable_layout(
    path: &Path,
    executable_name: &'static str,
    peer_label: &'static str,
) -> Result<ExecutableLayout, ComputerUsePeerError> {
    if path.file_name() != Some(executable_name.as_ref()) {
        return Err(ComputerUsePeerError::unsafe_path(format!(
            "expected {peer_label} executable must be named {executable_name}"
        )));
    }
    let resources = path.parent().ok_or_else(|| {
        ComputerUsePeerError::unsafe_path(format!("{peer_label} path has no Resources parent"))
    })?;
    if resources.file_name() != Some("Resources".as_ref()) {
        return Err(ComputerUsePeerError::unsafe_path(format!(
            "{peer_label} executable must be inside a Contents/Resources directory"
        )));
    }
    let contents = resources
        .parent()
        .ok_or_else(|| ComputerUsePeerError::unsafe_path("Resources directory has no parent"))?;
    if contents.file_name() != Some("Contents".as_ref()) {
        return Err(ComputerUsePeerError::unsafe_path(format!(
            "{peer_label} Resources directory must be inside a bundle Contents directory"
        )));
    }
    let bundle = contents.parent().ok_or_else(|| {
        ComputerUsePeerError::unsafe_path("Contents directory has no bundle root")
    })?;

    verify_non_symlink_directory(bundle, "bundle root")?;
    verify_non_symlink_directory(contents, "bundle Contents")?;
    verify_non_symlink_directory(resources, "bundle Resources")?;
    verify_non_symlink_file(path, &format!("{peer_label} executable"))?;

    Ok(ExecutableLayout {
        executable: path.to_path_buf(),
        resources: resources.to_path_buf(),
        bundle: bundle.to_path_buf(),
    })
}

fn normalize_absolute_path(path: &Path, peer_label: &str) -> Result<PathBuf, ComputerUsePeerError> {
    if !path.is_absolute() {
        return Err(ComputerUsePeerError::configuration(format!(
            "expected {peer_label} path must be absolute"
        )));
    }

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => normalized.push(Path::new("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
            Component::Prefix(_) => {
                return Err(ComputerUsePeerError::configuration(format!(
                    "expected {peer_label} path has an unsupported prefix"
                )));
            }
        }
    }
    Ok(normalized)
}

fn canonicalize_checked(path: &Path, label: &str) -> Result<PathBuf, ComputerUsePeerError> {
    std::fs::canonicalize(path).map_err(|error| {
        ComputerUsePeerError::unsafe_path(format!("cannot canonicalize {label}: {error}"))
    })
}

fn verify_non_symlink_file(path: &Path, label: &str) -> Result<(), ComputerUsePeerError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        ComputerUsePeerError::unsafe_path(format!("cannot inspect {label}: {error}"))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(ComputerUsePeerError::unsafe_path(format!(
            "{label} must not be a symbolic link"
        )));
    }
    if !metadata.file_type().is_file() {
        return Err(ComputerUsePeerError::unsafe_path(format!(
            "{label} must be a regular file"
        )));
    }
    Ok(())
}

fn verify_non_symlink_directory(path: &Path, label: &str) -> Result<(), ComputerUsePeerError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        ComputerUsePeerError::unsafe_path(format!("cannot inspect {label}: {error}"))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(ComputerUsePeerError::unsafe_path(format!(
            "{label} must not be a symbolic link"
        )));
    }
    if !metadata.file_type().is_dir() {
        return Err(ComputerUsePeerError::unsafe_path(format!(
            "{label} must be a directory"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostIdentity {
    team_id: Option<String>,
    signing_id: Option<String>,
    flags: u64,
    developer_id_valid: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PeerCodeInfo {
    main_executable: PathBuf,
    team_id: Option<String>,
    signing_id: Option<String>,
    cdhash: Option<String>,
    flags: u64,
    pid: u32,
    developer_id_valid: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VerifiedExecutablePeer {
    executable: PathBuf,
    team_id: String,
    signing_id: String,
    cdhash: String,
    pid: u32,
    hardened_runtime: bool,
}

fn validate_host_identity(host: &HostIdentity) -> Result<(), ComputerUsePeerError> {
    if !host.developer_id_valid {
        return Err(ComputerUsePeerError::host_signature(
            "host live code does not satisfy the Developer ID Application requirement",
        ));
    }
    non_empty_field(host.signing_id.clone(), "host signing identifier")
        .map_err(|error| ComputerUsePeerError::host_signature(error.message))?;
    if host.flags & CS_RUNTIME == 0 {
        return Err(ComputerUsePeerError::host_signature(
            "host code signature is missing the hardened runtime flag",
        ));
    }
    Ok(())
}

fn load_host_team_id() -> Result<String, ComputerUsePeerError> {
    let host = load_self_identity()
        .map_err(|error| ComputerUsePeerError::host_signature(error.message))?;
    validate_host_identity(&host)?;
    host.team_id
        .filter(|team_id| !team_id.is_empty())
        .ok_or_else(|| {
            ComputerUsePeerError::host_signature("host code signature does not contain a Team ID")
        })
}

fn non_empty_field(value: Option<String>, label: &str) -> Result<String, ComputerUsePeerError> {
    match value {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(ComputerUsePeerError::peer_signature(format!(
            "{label} is missing"
        ))),
    }
}

fn validate_executable_peer(
    peer: PeerCodeInfo,
    expected: &ExpectedExecutable,
    host_team_id: &str,
) -> Result<VerifiedExecutablePeer, ComputerUsePeerError> {
    let label = expected.peer_label;
    if !peer.developer_id_valid {
        return Err(ComputerUsePeerError::peer_signature(format!(
            "{label} live code does not satisfy the Developer ID Application requirement"
        )));
    }

    let team_id = non_empty_field(peer.team_id, &format!("{label} Team ID"))?;
    if team_id != host_team_id {
        return Err(ComputerUsePeerError::peer_signature(format!(
            "{label} Team ID {team_id:?} does not match host Team ID {host_team_id:?}"
        )));
    }

    let signing_id = non_empty_field(peer.signing_id, &format!("{label} signing identifier"))?;
    let cdhash = non_empty_field(peer.cdhash, &format!("{label} CDHash"))?;
    if peer.flags & CS_RUNTIME == 0 {
        return Err(ComputerUsePeerError::peer_signature(format!(
            "{label} code signature is missing the hardened runtime flag"
        )));
    }
    if peer.pid == 0 {
        return Err(ComputerUsePeerError::peer_credential(format!(
            "{label} peer pid is unavailable"
        )));
    }

    let executable = expected.validate_live_executable(&peer.main_executable)?;
    Ok(VerifiedExecutablePeer {
        executable,
        team_id,
        signing_id,
        cdhash,
        pid: peer.pid,
        hardened_runtime: true,
    })
}

fn load_self_identity() -> Result<HostIdentity, ComputerUsePeerError> {
    let mut raw_code: SecCodeRef = ptr::null_mut();
    // SAFETY: SecCodeCopySelf writes one retained SecCodeRef to raw_code on success.
    let status = unsafe { SecCodeCopySelf(0, &mut raw_code) };
    cvt_security("SecCodeCopySelf", status)?;
    // SAFETY: A successful SecCodeCopySelf returns a retained Core Foundation object.
    let code = unsafe { CfOwned::from_retained(raw_code.cast::<c_void>())? };
    let requirement = developer_id_requirement()?;
    check_dynamic_validity(&code, &requirement)?;

    let dict = copy_signing_information(&code)?;
    let signing_id = read_optional_string(&dict, info_identifier_key(), "host signing identifier")?;
    let team_id = read_optional_string(&dict, info_team_id_key(), "host Team ID")?;
    let flags = read_optional_u64(&dict, info_flags_key(), "host code signature flags")?
        .unwrap_or_default();

    Ok(HostIdentity {
        team_id,
        signing_id,
        flags,
        developer_id_valid: true,
    })
}

fn load_peer_identity(
    accepted_stream: BorrowedFd<'_>,
    peer_label: &str,
) -> Result<PeerCodeInfo, ComputerUsePeerError> {
    let pid = read_peer_pid(accepted_stream, peer_label)?;
    let audit_token = read_peer_audit_token(accepted_stream, peer_label)?;
    let token_data = copy_audit_token_data(&audit_token)?;
    let attributes = create_guest_attributes(&token_data)?;

    let mut raw_code: SecCodeRef = ptr::null_mut();
    // SAFETY: attributes contains a valid audit-token CFData. The Security framework writes one
    // retained live SecCodeRef to raw_code on success.
    let status = unsafe {
        SecCodeCopyGuestWithAttributes(
            ptr::null_mut(),
            attributes.as_dictionary(),
            0,
            &mut raw_code,
        )
    };
    cvt_peer_security("SecCodeCopyGuestWithAttributes", status)?;
    // SAFETY: A successful SecCodeCopyGuestWithAttributes returns a retained Core Foundation object.
    let code = unsafe { CfOwned::from_retained(raw_code.cast::<c_void>())? };

    let requirement = developer_id_requirement()?;
    check_dynamic_validity(&code, &requirement)?;
    let dict = copy_signing_information(&code)?;
    let main_executable = read_required_url(
        &dict,
        info_main_executable_key(),
        &format!("{peer_label} main executable"),
    )?;
    let team_id =
        read_optional_string(&dict, info_team_id_key(), &format!("{peer_label} Team ID"))?;
    let signing_id = read_optional_string(
        &dict,
        info_identifier_key(),
        &format!("{peer_label} signing identifier"),
    )?;
    let flags = read_optional_u64(
        &dict,
        info_flags_key(),
        &format!("{peer_label} code signature flags"),
    )?
    .unwrap_or_default();
    let cdhash = read_cdhash(&dict, peer_label)?;

    Ok(PeerCodeInfo {
        main_executable,
        team_id,
        signing_id,
        cdhash,
        flags,
        pid,
        developer_id_valid: true,
    })
}

fn read_peer_audit_token(
    accepted_stream: BorrowedFd<'_>,
    peer_label: &str,
) -> Result<AuditToken, ComputerUsePeerError> {
    let mut token = MaybeUninit::<AuditToken>::zeroed();
    let mut length = size_of::<AuditToken>() as libc::socklen_t;
    // SAFETY: accepted_stream is a borrowed Unix socket fd, and the output buffer points to a
    // correctly sized audit_token_t-compatible struct.
    let status = unsafe {
        libc::getsockopt(
            accepted_stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast::<c_void>(),
            &mut length,
        )
    };
    if status != 0 {
        return Err(ComputerUsePeerError::peer_credential(format!(
            "cannot read {peer_label} peer audit token: {}",
            std::io::Error::last_os_error()
        )));
    }
    if length as usize != size_of::<AuditToken>() {
        return Err(ComputerUsePeerError::peer_credential(format!(
            "{peer_label} peer audit token has an unexpected size"
        )));
    }
    // SAFETY: getsockopt succeeded and returned exactly sizeof(AuditToken) bytes.
    let token = unsafe { token.assume_init() };
    if token.val.iter().all(|word| *word == 0) {
        return Err(ComputerUsePeerError::peer_credential(format!(
            "{peer_label} peer audit token is empty"
        )));
    }
    Ok(token)
}

fn read_peer_pid(
    accepted_stream: BorrowedFd<'_>,
    peer_label: &str,
) -> Result<u32, ComputerUsePeerError> {
    let mut pid: libc::pid_t = 0;
    let mut length = size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: accepted_stream is a borrowed Unix socket fd, and pid points to a pid_t value.
    let status = unsafe {
        libc::getsockopt(
            accepted_stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast::<c_void>(),
            &mut length,
        )
    };
    if status != 0 {
        return Err(ComputerUsePeerError::peer_credential(format!(
            "cannot read {peer_label} peer pid: {}",
            std::io::Error::last_os_error()
        )));
    }
    if length as usize != size_of::<libc::pid_t>() || pid <= 0 {
        return Err(ComputerUsePeerError::peer_credential(format!(
            "{peer_label} peer pid is invalid"
        )));
    }
    u32::try_from(pid).map_err(|_| {
        ComputerUsePeerError::peer_credential(format!("{peer_label} peer pid does not fit in u32"))
    })
}

fn copy_audit_token_data(token: &AuditToken) -> Result<CfOwned, ComputerUsePeerError> {
    let bytes = token.val.as_ptr().cast::<u8>();
    let length = size_of::<AuditToken>() as CFIndex;
    // SAFETY: bytes points to the eight u32 words in AuditToken for length bytes.
    let raw = unsafe { CFDataCreate(ptr::null(), bytes, length) };
    // SAFETY: CFDataCreate returns a retained Core Foundation object.
    unsafe { CfOwned::from_retained(raw.cast::<c_void>()) }
}

fn create_guest_attributes(token_data: &CfOwned) -> Result<CfOwned, ComputerUsePeerError> {
    let keys = [unsafe { kSecGuestAttributeAudit.cast::<c_void>() }];
    let values = [token_data.as_ptr()];
    // SAFETY: keys and values are valid one-element arrays. The CF type callbacks retain the
    // audit-token CFData value for the lifetime of the returned dictionary.
    let raw = unsafe {
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    };
    // SAFETY: CFDictionaryCreate returns a retained Core Foundation object.
    unsafe { CfOwned::from_retained(raw.cast::<c_void>()) }
}

fn developer_id_requirement() -> Result<CfOwned, ComputerUsePeerError> {
    CString::new(DEVELOPER_ID_REQUIREMENT)
        .map_err(|_| ComputerUsePeerError::configuration("Developer ID requirement has NUL"))?;
    let text = create_cf_string(DEVELOPER_ID_REQUIREMENT)?;
    let mut raw_requirement: SecRequirementRef = ptr::null_mut();
    // SAFETY: text is a live CFString and raw_requirement receives a retained SecRequirementRef.
    let status =
        unsafe { SecRequirementCreateWithString(text.as_cf_string(), 0, &mut raw_requirement) };
    cvt_security("SecRequirementCreateWithString", status)?;
    // SAFETY: SecRequirementCreateWithString returns a retained Core Foundation object.
    unsafe { CfOwned::from_retained(raw_requirement.cast::<c_void>()) }
}

fn check_dynamic_validity(
    code: &CfOwned,
    requirement: &CfOwned,
) -> Result<(), ComputerUsePeerError> {
    // SAFETY: code is a live SecCodeRef and requirement is a valid SecRequirementRef.
    let status =
        unsafe { SecCodeCheckValidity(code.as_sec_code(), 0, requirement.as_requirement()) };
    cvt_peer_security("SecCodeCheckValidity", status)
}

fn copy_signing_information(code: &CfOwned) -> Result<CfOwned, ComputerUsePeerError> {
    let mut raw_dict: CFDictionaryRef = ptr::null();
    // SAFETY: SecCodeCopySigningInformation accepts a SecCodeRef where SecStaticCodeRef is
    // documented to be accepted, and writes one retained dictionary to raw_dict on success.
    let status = unsafe {
        SecCodeCopySigningInformation(code.as_static_code(), SIGNING_INFO_FLAGS, &mut raw_dict)
    };
    cvt_peer_security("SecCodeCopySigningInformation", status)?;
    // SAFETY: SecCodeCopySigningInformation returns a retained Core Foundation object.
    unsafe { CfOwned::from_retained(raw_dict.cast::<c_void>()) }
}

fn read_required_url(
    dict: &CfOwned,
    key: CFStringRef,
    label: &str,
) -> Result<PathBuf, ComputerUsePeerError> {
    let value = dictionary_value(dict, key)?;
    if value.is_null() {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} is missing from signing information"
        )));
    }
    verify_cf_type(value, unsafe { CFURLGetTypeID() }, label)?;

    let mut buffer = vec![0u8; PATH_BUFFER_SIZE];
    // SAFETY: value is a CFURL, and buffer is writable for buffer.len() bytes.
    let ok = unsafe {
        CFURLGetFileSystemRepresentation(
            value.cast::<core_foundation_sys::url::__CFURL>(),
            1,
            buffer.as_mut_ptr(),
            buffer.len() as CFIndex,
        )
    };
    if ok == 0 {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} is not a valid file URL"
        )));
    }
    let path = CStr::from_bytes_until_nul(&buffer).map_err(|_| {
        ComputerUsePeerError::security_framework(format!("{label} is not NUL-terminated"))
    })?;
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())))
}

fn read_optional_string(
    dict: &CfOwned,
    key: CFStringRef,
    label: &str,
) -> Result<Option<String>, ComputerUsePeerError> {
    let value = dictionary_value(dict, key)?;
    if value.is_null() {
        return Ok(None);
    }
    verify_cf_type(value, unsafe { CFStringGetTypeID() }, label)?;
    Ok(Some(cf_string_to_string(
        value.cast::<core_foundation_sys::string::__CFString>(),
        label,
    )?))
}

fn read_optional_u64(
    dict: &CfOwned,
    key: CFStringRef,
    label: &str,
) -> Result<Option<u64>, ComputerUsePeerError> {
    let value = dictionary_value(dict, key)?;
    if value.is_null() {
        return Ok(None);
    }
    verify_cf_type(value, unsafe { CFNumberGetTypeID() }, label)?;
    let mut raw = 0i64;
    // SAFETY: value is a CFNumber and raw is a writable i64.
    let ok = unsafe {
        CFNumberGetValue(
            value.cast::<core_foundation_sys::number::__CFNumber>(),
            kCFNumberSInt64Type,
            (&mut raw as *mut i64).cast::<c_void>(),
        )
    };
    if !ok || raw < 0 {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} is not a valid unsigned integer"
        )));
    }
    Ok(Some(raw as u64))
}

fn read_cdhash(dict: &CfOwned, peer_label: &str) -> Result<Option<String>, ComputerUsePeerError> {
    let cdhash_label = format!("{peer_label} CDHash");
    if let Some(cdhash) = read_optional_data_hex(dict, info_unique_key(), &cdhash_label)? {
        return Ok(Some(cdhash));
    }

    let value = dictionary_value(dict, info_cdhashes_key())?;
    if value.is_null() {
        return Ok(None);
    }
    verify_cf_type(
        value,
        unsafe { CFArrayGetTypeID() },
        &format!("{peer_label} CDHash list"),
    )?;
    let array = value.cast::<core_foundation_sys::array::__CFArray>();
    // SAFETY: value has already been verified as a CFArray.
    if unsafe { CFArrayGetCount(array) } < 1 {
        return Ok(None);
    }
    // SAFETY: the array has at least one element.
    let first = unsafe { CFArrayGetValueAtIndex(array, 0) };
    if first.is_null() {
        return Ok(None);
    }
    verify_cf_type(first, unsafe { CFDataGetTypeID() }, &cdhash_label)?;
    Ok(Some(cf_data_to_hex(
        first.cast::<core_foundation_sys::data::__CFData>(),
        &cdhash_label,
    )?))
}

fn read_optional_data_hex(
    dict: &CfOwned,
    key: CFStringRef,
    label: &str,
) -> Result<Option<String>, ComputerUsePeerError> {
    let value = dictionary_value(dict, key)?;
    if value.is_null() {
        return Ok(None);
    }
    verify_cf_type(value, unsafe { CFDataGetTypeID() }, label)?;
    Ok(Some(cf_data_to_hex(
        value.cast::<core_foundation_sys::data::__CFData>(),
        label,
    )?))
}

fn cf_data_to_hex(data: CFDataRef, label: &str) -> Result<String, ComputerUsePeerError> {
    // SAFETY: data has been verified as a CFData by the caller.
    let length = unsafe { CFDataGetLength(data) };
    if !matches!(length, 20 | 32) {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} has unsupported length {length}"
        )));
    }
    // SAFETY: data is a CFData and length bytes are readable until the object is released.
    let bytes = unsafe { slice::from_raw_parts(CFDataGetBytePtr(data), length as usize) };
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    Ok(encoded)
}

fn cf_string_to_string(value: CFStringRef, label: &str) -> Result<String, ComputerUsePeerError> {
    // SAFETY: value has been verified as a CFString by the caller.
    let length = unsafe { CFStringGetLength(value) };
    if length < 0 {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} has an invalid length"
        )));
    }
    let capacity = (length as usize)
        .checked_mul(4)
        .and_then(|size| size.checked_add(1))
        .filter(|size| *size <= CF_STRING_BUFFER_LIMIT)
        .ok_or_else(|| ComputerUsePeerError::security_framework(format!("{label} is too large")))?;
    let mut buffer = vec![0 as c_char; capacity];
    // SAFETY: value is a CFString and buffer is writable for capacity bytes.
    let ok = unsafe {
        CFStringGetCString(
            value,
            buffer.as_mut_ptr(),
            capacity as CFIndex,
            kCFStringEncodingUTF8,
        )
    };
    if ok == 0 {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} is not valid UTF-8"
        )));
    }
    // SAFETY: CFStringGetCString succeeded and NUL-terminated the buffer.
    let string = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    string
        .to_str()
        .map(str::to_owned)
        .map_err(|_| ComputerUsePeerError::security_framework(format!("{label} is not UTF-8")))
}

fn create_cf_string(value: &str) -> Result<CfOwned, ComputerUsePeerError> {
    // SAFETY: value.as_ptr() and value.len() describe a valid UTF-8 byte slice, and null allocator
    // selects the default Core Foundation allocator.
    let raw = unsafe {
        core_foundation_sys::string::CFStringCreateWithBytes(
            ptr::null(),
            value.as_ptr(),
            value.len() as CFIndex,
            kCFStringEncodingUTF8,
            0,
        )
    };
    // SAFETY: CFStringCreateWithBytes returns a retained Core Foundation object.
    unsafe { CfOwned::from_retained(raw.cast::<c_void>()) }
}

fn dictionary_value(
    dict: &CfOwned,
    key: CFStringRef,
) -> Result<*const c_void, ComputerUsePeerError> {
    // SAFETY: dict is a retained signing-information CFDictionary and key is a Security CFString
    // constant. CFDictionaryGetValue returns a borrowed unretained value.
    Ok(unsafe { CFDictionaryGetValue(dict.as_dictionary(), key.cast::<c_void>()) })
}

fn verify_cf_type(
    value: *const c_void,
    expected_type: usize,
    label: &str,
) -> Result<(), ComputerUsePeerError> {
    if value.is_null() {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} is missing"
        )));
    }
    // SAFETY: value came from a live Core Foundation dictionary and is only queried for type ID.
    let actual_type = unsafe { CFGetTypeID(value) };
    if actual_type != expected_type {
        return Err(ComputerUsePeerError::security_framework(format!(
            "{label} has an unexpected Core Foundation type"
        )));
    }
    Ok(())
}

fn cvt_security(operation: &str, status: OSStatus) -> Result<(), ComputerUsePeerError> {
    if status == 0 {
        Ok(())
    } else {
        Err(ComputerUsePeerError::security_framework(format!(
            "{operation} failed with OSStatus {status}"
        )))
    }
}

fn cvt_peer_security(operation: &str, status: OSStatus) -> Result<(), ComputerUsePeerError> {
    if status == 0 {
        Ok(())
    } else {
        Err(ComputerUsePeerError::peer_signature(format!(
            "{operation} failed with OSStatus {status}"
        )))
    }
}

fn info_main_executable_key() -> CFStringRef {
    // SAFETY: These constants are immutable Security framework globals.
    unsafe { kSecCodeInfoMainExecutable }
}

fn info_team_id_key() -> CFStringRef {
    // SAFETY: These constants are immutable Security framework globals.
    unsafe { kSecCodeInfoTeamIdentifier }
}

fn info_identifier_key() -> CFStringRef {
    // SAFETY: These constants are immutable Security framework globals.
    unsafe { kSecCodeInfoIdentifier }
}

fn info_flags_key() -> CFStringRef {
    // SAFETY: These constants are immutable Security framework globals.
    unsafe { kSecCodeInfoFlags }
}

fn info_unique_key() -> CFStringRef {
    // SAFETY: These constants are immutable Security framework globals.
    unsafe { kSecCodeInfoUnique }
}

fn info_cdhashes_key() -> CFStringRef {
    // SAFETY: These constants are immutable Security framework globals.
    unsafe { kSecCodeInfoCdHashes }
}

struct CfOwned {
    ptr: *const c_void,
}

impl CfOwned {
    unsafe fn from_retained(ptr: *const c_void) -> Result<Self, ComputerUsePeerError> {
        if ptr.is_null() {
            return Err(ComputerUsePeerError::security_framework(
                "Security framework returned a null Core Foundation object",
            ));
        }
        Ok(Self { ptr })
    }

    fn as_ptr(&self) -> *const c_void {
        self.ptr
    }

    fn as_sec_code(&self) -> SecCodeRef {
        self.ptr
            .cast_mut()
            .cast::<security_framework_sys::code_signing::OpaqueSecCodeRef>()
    }

    fn as_static_code(&self) -> SecStaticCodeRef {
        self.ptr
            .cast_mut()
            .cast::<security_framework_sys::code_signing::OpaqueSecStaticCodeRef>()
    }

    fn as_requirement(&self) -> SecRequirementRef {
        self.ptr
            .cast_mut()
            .cast::<security_framework_sys::code_signing::OpaqueSecRequirementRef>()
    }

    fn as_dictionary(&self) -> CFDictionaryRef {
        self.ptr
            .cast::<core_foundation_sys::dictionary::__CFDictionary>()
    }

    fn as_cf_string(&self) -> CFStringRef {
        self.ptr.cast::<core_foundation_sys::string::__CFString>()
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: CfOwned is only constructed from retained Core Foundation objects and drops
            // that ownership exactly once.
            unsafe { CFRelease(self.ptr) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::os::fd::AsFd;
    use std::os::unix::fs::symlink;

    struct TestBundle {
        _temp: tempfile::TempDir,
        executable: PathBuf,
    }

    impl TestBundle {
        fn new() -> Self {
            Self::new_named(BRIDGE_EXECUTABLE_NAME)
        }

        fn new_named(executable_name: &str) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let resources = temp
                .path()
                .join("AGI Mizar.app")
                .join("Contents")
                .join("Resources");
            fs::create_dir_all(&resources).unwrap();
            let executable = resources.join(executable_name);
            fs::write(&executable, b"test executable").unwrap();
            Self {
                _temp: temp,
                executable,
            }
        }

        fn peer(&self) -> PeerCodeInfo {
            PeerCodeInfo {
                main_executable: self.executable.clone(),
                team_id: Some("TEAM123456".to_owned()),
                signing_id: Some("com.example.agi-cua-bridge".to_owned()),
                cdhash: Some("00".repeat(20)),
                flags: CS_RUNTIME,
                pid: 4242,
                developer_id_valid: true,
            }
        }

        fn sidecar_peer(&self) -> PeerCodeInfo {
            PeerCodeInfo {
                main_executable: self.executable.clone(),
                team_id: Some("TEAM123456".to_owned()),
                signing_id: Some("com.example.cua-mcp".to_owned()),
                cdhash: Some("11".repeat(20)),
                flags: CS_RUNTIME,
                pid: 5151,
                developer_id_valid: true,
            }
        }
    }

    fn verify_with_peer(
        bundle: &TestBundle,
        peer: PeerCodeInfo,
    ) -> Result<VerifiedBridgePeer, ComputerUsePeerError> {
        let verifier =
            ComputerUsePeerVerifier::new_for_test(bundle.executable.clone(), "TEAM123456", peer)?;
        let file = File::open(&bundle.executable).unwrap();
        verifier.verify_peer(file.as_fd())
    }

    fn verify_sidecar_with_peer(
        bundle: &TestBundle,
        peer: PeerCodeInfo,
        expected_pid: u32,
    ) -> Result<VerifiedSidecarEventPeer, ComputerUsePeerError> {
        let verifier = ComputerUseSidecarEventVerifier::new_for_test(
            bundle.executable.clone(),
            "TEAM123456",
            peer,
        )?;
        let file = File::open(&bundle.executable).unwrap();
        verifier.verify_peer(file.as_fd(), expected_pid)
    }

    #[test]
    fn accepts_mocked_fully_signed_bridge_path() {
        let bundle = TestBundle::new();
        let peer = verify_with_peer(&bundle, bundle.peer()).unwrap();
        assert_eq!(
            peer.executable,
            fs::canonicalize(&bundle.executable).unwrap()
        );
        assert_eq!(peer.team_id, "TEAM123456");
        assert_eq!(peer.signing_id, "com.example.agi-cua-bridge");
        assert_eq!(peer.cdhash, "00".repeat(20));
    }

    #[test]
    fn rejects_unsigned_or_unknown_peer_even_with_matching_pid_uid_surface() {
        let bundle = TestBundle::new();
        let mut peer = bundle.peer();
        peer.team_id = None;
        peer.signing_id = None;
        peer.cdhash = None;
        peer.developer_id_valid = false;

        let error = verify_with_peer(&bundle, peer).unwrap_err();
        assert_eq!(error.kind(), ComputerUsePeerErrorKind::PeerSignature);
    }

    #[test]
    fn rejects_team_mismatch_and_missing_hardened_runtime() {
        let bundle = TestBundle::new();
        let mut wrong_team = bundle.peer();
        wrong_team.team_id = Some("OTHERTEAM".to_owned());
        assert_eq!(
            verify_with_peer(&bundle, wrong_team).unwrap_err().kind(),
            ComputerUsePeerErrorKind::PeerSignature
        );

        let mut no_runtime = bundle.peer();
        no_runtime.flags = 0;
        assert_eq!(
            verify_with_peer(&bundle, no_runtime).unwrap_err().kind(),
            ComputerUsePeerErrorKind::PeerSignature
        );
    }

    #[test]
    fn rejects_symlinked_expected_executable() {
        let bundle = TestBundle::new();
        let link = bundle
            .executable
            .parent()
            .unwrap()
            .join("agi-cua-bridge-link");
        symlink(&bundle.executable, &link).unwrap();

        let error =
            ComputerUsePeerVerifier::new_for_test(link, "TEAM123456", bundle.peer()).unwrap_err();
        assert_eq!(error.kind(), ComputerUsePeerErrorKind::UnsafePath);
    }

    #[test]
    fn rejects_wrong_basename_even_with_same_team_and_pid() {
        let bundle = TestBundle::new();
        let resources = bundle.executable.parent().unwrap();
        let wrong = resources.join("other-bridge");
        fs::write(&wrong, b"other").unwrap();
        let mut peer = bundle.peer();
        peer.main_executable = wrong.clone();

        let verifier =
            ComputerUsePeerVerifier::new_for_test(bundle.executable.clone(), "TEAM123456", peer)
                .unwrap();
        let file = File::open(&bundle.executable).unwrap();
        let error = verifier.verify_peer(file.as_fd()).unwrap_err();
        assert_eq!(error.kind(), ComputerUsePeerErrorKind::UnsafePath);
    }

    #[test]
    fn rejects_live_path_outside_resources() {
        let bundle = TestBundle::new();
        let outside = bundle
            ._temp
            .path()
            .join("AGI Mizar.app")
            .join("Contents")
            .join("MacOS");
        fs::create_dir_all(&outside).unwrap();
        let outside_bridge = outside.join(BRIDGE_EXECUTABLE_NAME);
        fs::write(&outside_bridge, b"outside").unwrap();
        let mut peer = bundle.peer();
        peer.main_executable = outside_bridge;

        let verifier =
            ComputerUsePeerVerifier::new_for_test(bundle.executable.clone(), "TEAM123456", peer)
                .unwrap();
        let file = File::open(&bundle.executable).unwrap();
        let error = verifier.verify_peer(file.as_fd()).unwrap_err();
        assert_eq!(error.kind(), ComputerUsePeerErrorKind::UnsafePath);
    }

    #[test]
    fn accepts_mocked_signed_cua_mcp_event_peer() {
        let bundle = TestBundle::new_named(CUA_MCP_EXECUTABLE_NAME);
        let peer = verify_sidecar_with_peer(&bundle, bundle.sidecar_peer(), 5151).unwrap();
        assert_eq!(
            peer.executable,
            fs::canonicalize(&bundle.executable).unwrap()
        );
        assert_eq!(peer.team_id, "TEAM123456");
        assert_eq!(peer.signing_id, "com.example.cua-mcp");
        assert_eq!(peer.cdhash, "11".repeat(20));
        assert_eq!(peer.pid, 5151);
        assert!(peer.hardened_runtime);
    }

    #[test]
    fn rejects_cua_mcp_live_pid_that_does_not_match_expected_child() {
        let bundle = TestBundle::new_named(CUA_MCP_EXECUTABLE_NAME);
        let error = verify_sidecar_with_peer(&bundle, bundle.sidecar_peer(), 9999).unwrap_err();
        assert_eq!(error.kind(), ComputerUsePeerErrorKind::PeerCredential);
    }

    #[test]
    fn rejects_cua_mcp_symlink_and_wrong_executable() {
        let bundle = TestBundle::new_named(CUA_MCP_EXECUTABLE_NAME);
        let link = bundle.executable.parent().unwrap().join("cua-mcp-link");
        symlink(&bundle.executable, &link).unwrap();
        let error = ComputerUseSidecarEventVerifier::new_for_test(
            link,
            "TEAM123456",
            bundle.sidecar_peer(),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ComputerUsePeerErrorKind::UnsafePath);

        let wrong = bundle.executable.parent().unwrap().join("agi-cua-bridge");
        fs::write(&wrong, b"wrong executable").unwrap();
        let mut peer = bundle.sidecar_peer();
        peer.main_executable = wrong;
        let verifier = ComputerUseSidecarEventVerifier::new_for_test(
            bundle.executable.clone(),
            "TEAM123456",
            peer,
        )
        .unwrap();
        let file = File::open(&bundle.executable).unwrap();
        let error = verifier.verify_peer(file.as_fd(), 5151).unwrap_err();
        assert_eq!(error.kind(), ComputerUsePeerErrorKind::UnsafePath);
    }

    #[test]
    fn developer_id_requirement_is_valid_on_this_macos() {
        developer_id_requirement().unwrap();
    }

    #[test]
    #[ignore = "requires running under a Developer ID Application signed, hardened macOS host"]
    fn system_host_identity_smoke() {
        let host = load_self_identity().unwrap();
        assert!(host.developer_id_valid);
        assert!(host
            .team_id
            .as_deref()
            .is_some_and(|value| !value.is_empty()));
        assert_ne!(host.flags & CS_RUNTIME, 0);
    }
}
