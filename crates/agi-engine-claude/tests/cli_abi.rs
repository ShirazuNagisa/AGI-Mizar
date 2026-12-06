//! The real installed Claude Code CLI against a loopback fake Anthropic API.
//!
//! This is deliberately opt-in (`AGI_MIZAR_CLAUDE_ABI=1`) so the normal suite
//! never depends on an installed binary, a port, or the CLI's version. When it
//! runs, every remote-looking setting points at 127.0.0.1 and every local Claude
//! path is a fresh temporary directory; no real credential, settings file,
//! session history, or anthropic.com host is read or contacted.

#![cfg(unix)]

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use agi_engine::{Engine, FrozenPromptSettings, PromptMode};
use agi_engine_claude::engine::ClaudeEngine;
use serde_json::Value;

type SeenRequests = Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>;

fn gate_open() -> bool {
    matches!(
        env::var("AGI_MIZAR_CLAUDE_ABI").as_deref(),
        Ok("1") | Ok("true")
    )
}

fn claude_binary() -> Option<PathBuf> {
    if let Ok(path) = env::var("AGI_CLAUDE_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let output = Command::new("which").arg("claude").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}

/// One deterministic Anthropic streaming response.
const SSE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_fake_abi\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-opus-4\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ABI OK\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

fn read_request(stream: &mut TcpStream) -> std::io::Result<(String, Vec<u8>)> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(head) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buffer[..head]).to_string();
            let body_start = head + 4;
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while buffer.len() < body_start + length {
                let read = stream.read(&mut chunk)?;
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
            }
            let path = headers
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            return Ok((path, buffer[body_start..].to_vec()));
        }
    }
    Ok(("/".to_string(), Vec::new()))
}

fn serve(stream: &mut TcpStream, seen: &SeenRequests) {
    let Ok((path, body)) = read_request(stream) else {
        return;
    };
    seen.lock().unwrap().push((path.clone(), body));
    let (status, content_type, body) = if path.starts_with("/v1/messages") {
        ("200 OK", "text/event-stream", SSE.to_string())
    } else if path.contains("count_tokens") {
        (
            "200 OK",
            "application/json",
            "{\"input_tokens\":1}".to_string(),
        )
    } else {
        (
            "404 Not Found",
            "application/json",
            "{\"type\":\"error\",\"error\":{\"type\":\"not_found_error\",\"message\":\"loopback fake\"}}"
                .to_string(),
        )
    };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn start_server() -> (u16, SeenRequests, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let seen_thread = Arc::clone(&seen);
    let stop_thread = Arc::clone(&stop);
    thread::spawn(move || {
        while !stop_thread.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => serve(&mut stream, &seen_thread),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (port, seen, stop)
}

fn write_isolated_home(home: &Path, config: &Path, cwd: &Path) {
    fs::create_dir_all(home).unwrap();
    fs::create_dir_all(config).unwrap();
    fs::create_dir_all(cwd).unwrap();
    let project = cwd.display().to_string();
    let state = serde_json::json!({
        "hasCompletedOnboarding": true,
        "hasTrustDialogAccepted": true,
        "theme": "dark",
        "projects": {
            project: {
                "hasTrustDialogAccepted": true,
                "hasCompletedProjectOnboarding": true,
                "allowedTools": []
            }
        }
    });
    fs::write(home.join(".claude.json"), state.to_string()).unwrap();
    fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "permissions": { "defaultMode": "default" },
            "hasCompletedOnboarding": true
        })
        .to_string(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installed_cli_speaks_the_frozen_stream_json_abi() {
    if !gate_open() {
        eprintln!("skipping real-CLI ABI test: set AGI_MIZAR_CLAUDE_ABI=1");
        return;
    }
    let Some(binary) = claude_binary() else {
        panic!("AGI_MIZAR_CLAUDE_ABI=1 but no claude binary was found");
    };
    let version = Command::new(&binary)
        .arg("--version")
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    eprintln!("claude binary: {} ({version})", binary.display());

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("home");
    let config = root.join("config");
    let cwd = root.join("cwd");
    write_isolated_home(&home, &config, &cwd);

    let (port, seen, stop) = start_server();
    eprintln!("loopback Anthropic endpoint: http://127.0.0.1:{port}");

    // Isolate every path and credential the child could read, and point its
    // only remote endpoint at the loopback server.
    env::set_var("HOME", &home);
    env::set_var("CLAUDE_CONFIG_DIR", &config);
    env::set_var("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{port}"));
    env::set_var("ANTHROPIC_API_KEY", "sk-ant-api03-loopback-fake");
    env::set_var("ANTHROPIC_AUTH_TOKEN", "sk-ant-api03-loopback-fake");
    env::set_var("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    env::set_var("DISABLE_AUTOUPDATER", "1");
    env::set_var("CLAUDE_CODE_DISABLE_UPDATE_CHECK", "1");
    env::remove_var("CLAUDE_CODE_USE_BEDROCK");
    env::remove_var("CLAUDE_CODE_USE_VERTEX");

    let engine = ClaudeEngine::new(
        config.join("projects"),
        binary.to_string_lossy().to_string(),
    );
    let key = engine.create(Some(cwd.to_str().unwrap())).await.unwrap();
    eprintln!("isolated session: {}", key.raw());

    let settings = FrozenPromptSettings {
        provider: "anthropic".to_string(),
        model: "claude-opus-4".to_string(),
        reasoning_effort: Some("low".to_string()),
        permission: "default".to_string(),
        approval_policy: Value::Null,
    };
    let operation = "12121212-1212-4212-8212-121212121212";

    let result = tokio::time::timeout(
        Duration::from_secs(90),
        engine.prompt_with_frozen_settings(
            &key,
            "Reply with the two words ABI OK.",
            &[],
            PromptMode::Queue,
            operation,
            &settings,
        ),
    )
    .await;
    stop.store(true, Ordering::Relaxed);

    let requests = seen.lock().unwrap().clone();
    let paths: Vec<&str> = requests.iter().map(|(path, _)| path.as_str()).collect();
    eprintln!("loopback requests: {paths:?}");
    let (_, messages_body) = requests
        .iter()
        .find(|(path, _)| path.starts_with("/v1/messages"))
        .expect("the CLI never called the fake Messages endpoint");
    let messages: Value =
        serde_json::from_slice(messages_body).expect("the Messages request body is JSON");

    // The adapter only accepts the turn after the CLI's `system/init` frame
    // reports this model and permission mode, so a receipt below proves both
    // were adopted by the running CLI rather than merely passed as flags.
    assert_eq!(
        messages["model"], settings.model,
        "the configured model reached the Messages request"
    );
    // Claude Code 2.1.312 has no stable direct effort field in the request.
    // Its observed mapping for `--effort low` is an enabled thinking block
    // with a positive budget (31999 in this run); assert exactly that evidence.
    assert_eq!(messages["thinking"]["type"], "enabled");
    let budget = messages["thinking"]["budget_tokens"]
        .as_u64()
        .unwrap_or_default();
    assert!(
        budget > 0,
        "`--effort low` must reach the request as a positive thinking budget, got {}",
        messages["thinking"]
    );
    eprintln!(
        "Messages model/thinking: {} / {}",
        messages["model"], messages["thinking"]
    );

    let receipt = result
        .unwrap_or_else(|_| panic!("the real CLI did not answer within 90 s"))
        .unwrap_or_else(|error| panic!("real CLI frozen prompt failed: {error:?}"));
    eprintln!("frozen receipt: {receipt:?}");
    assert_eq!(receipt.request_id, operation);
    assert_eq!(receipt.turn_id, "msg_fake_abi");
    assert!(!receipt.message_id.is_empty());

    let native = engine
        .prompt_engine_turn_receipt(&key, operation)
        .await
        .unwrap()
        .expect("the real transcript carries the native assistant id");
    assert_eq!(native.turn_id, "msg_fake_abi");

    // The transcript must be under this test's isolated projects root.
    let transcript = config
        .join("projects")
        .join(
            fs::read_dir(config.join("projects"))
                .unwrap()
                .filter_map(Result::ok)
                .find(|entry| entry.path().is_dir())
                .expect("a project directory")
                .file_name(),
        )
        .join(format!("{}.jsonl", key.raw()));
    assert!(
        transcript.exists(),
        "transcript not under the isolated root: {}",
        transcript.display()
    );
}
