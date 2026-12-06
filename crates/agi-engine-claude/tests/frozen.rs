//! The frozen durable-prompt path, against a deterministic fake CLI.
//!
//! These tests never run the real `claude` binary. The fake records its argv and
//! stdin, then writes the stream-json frames and transcript rows the adapter is
//! required to adopt. That makes the argv vector, the single-frame stdin, the
//! atomic one-child rule, and the native `message.id` correlation assertable
//! without a network or an installed CLI.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agi_engine::{Engine, EngineError, FrozenPromptSettings, PromptMode, PromptTurnObservation};
use agi_engine_claude::engine::ClaudeEngine;
use agi_protocol::domain::SessionKey;
use agi_protocol::engine::EngineId;
use serde_json::Value;
use tempfile::TempDir;

struct Fake {
    dir: TempDir,
    script: PathBuf,
    projects: PathBuf,
    root: PathBuf,
}

impl Fake {
    fn new(mode: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let projects = root.join("projects");
        fs::create_dir_all(&projects).unwrap();
        let script = root.join("fake-claude");
        let body = format!(
            r#"#!/bin/sh
set -u
ROOT='{root}'
MODE='{mode}'
printf 'RUN\n' >> "$ROOT/runs.log"
prev=''
session=''
model=''
permission=''
for a in "$@"; do
  case "$prev" in
    --session-id|--resume) session="$a" ;;
    --model) model="$a" ;;
    --permission-mode) permission="$a" ;;
  esac
  prev="$a"
done
printf '%s\n' "$@" > "$ROOT/argv.log"
line=''
IFS= read -r line || true
printf '%s\n' "$line" > "$ROOT/stdin.log"
uuid=$(printf '%s' "$line" | sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p')
msg="msg_native_$$"
printf '%s' "$msg" > "$ROOT/last_msg"
mkdir -p "$ROOT/projects/proj"
write_init() {{
  printf '{{"type":"system","subtype":"init","session_id":"%s","model":"%s","permissionMode":"%s","uuid":"init-frame-uuid"}}\n' "$session" "$1" "$2"
}}
write_user() {{
  printf '{{"type":"user","uuid":"%s","sessionId":"%s","message":{{"role":"user","content":[{{"type":"text","text":"hi"}}]}}}}\n' "$uuid" "$1" > "$ROOT/projects/proj/$session.jsonl"
}}
if [ "$MODE" = "init-model-mismatch" ]; then
  write_init "claude-haiku-4" "$permission"
  exit 0
fi
if [ "$MODE" = "init-permission-mismatch" ]; then
  write_init "$model" "bypassPermissions"
  exit 0
fi
if [ "$MODE" = "init-missing" ]; then
  write_user "$session"
  printf '{{"type":"user","isReplay":true,"uuid":"%s","session_id":"%s","message":{{"role":"user","content":[]}}}}\n' "$uuid" "$session"
  printf '{{"type":"assistant","uuid":"top-level-frame-uuid","user_message_uuid":"%s","session_id":"%s","parent_tool_use_id":null,"message":{{"id":"%s","role":"assistant","content":[]}}}}\n' "$uuid" "$session" "$msg"
  exit 0
fi
if [ "$MODE" = "partial" ]; then
  write_user "$session"
  printf '{{"type":"user","isReplay":true,"uuid":"%s","session_id":"%s","message":{{"role":"user","content":[]}}}}\n' "$uuid" "$session"
  exit 0
fi
if [ "$MODE" = "mismatch" ]; then
  printf '{{"type":"system","subtype":"init","session_id":"other-session","model":"%s","permissionMode":"%s"}}\n' "$model" "$permission"
  write_user "other-session"
  printf '{{"type":"user","isReplay":true,"uuid":"%s","session_id":"%s","message":{{"role":"user","content":[]}}}}\n' "$uuid" "$session"
  printf '{{"type":"assistant","uuid":"top-level-frame-uuid","user_message_uuid":"%s","session_id":"other-session","parent_tool_use_id":null,"message":{{"id":"%s","role":"assistant","content":[]}}}}\n' "$uuid" "$msg"
  printf '{{"type":"result","user_message_uuid":"%s","session_id":"other-session","stop_reason":"end_turn","subtype":"success"}}\n' "$uuid"
  exit 0
fi
if [ "$MODE" = "fail" ]; then
  printf '{{"type":"user","isReplay":true,"uuid":"%s","session_id":"%s","message":{{"role":"user","content":[]}}}}\n' "$uuid" "$session"
  printf 'fake CLI could not authenticate\n' >&2
  # Close stdout while the process is still alive, then fail later. This makes
  # the reader observe EOF before `watch_child` can reap a nonzero status: the
  # regression is that an immediate `try_wait` sees a live child and reports an
  # unnamed turn instead of the upstream exit.
  exec 1>&-
  sleep 1
  exit 2
fi
if [ "$MODE" = "sleep" ]; then
  sleep 3
fi
if [ "$MODE" = "plain" ]; then
  sleep 1
  exit 0
fi
write_user "$session"
printf '{{"type":"assistant","uuid":"top-level-record-uuid","sessionId":"%s","message":{{"id":"%s","role":"assistant","model":"claude-opus-4","stop_reason":"end_turn","content":[{{"type":"text","text":"hello"}}]}}}}\n' "$session" "$msg" >> "$ROOT/projects/proj/$session.jsonl"
write_init "$model" "$permission"
printf '{{"type":"user","isReplay":true,"uuid":"%s","session_id":"%s","message":{{"role":"user","content":[]}}}}\n' "$uuid" "$session"
printf '{{"type":"assistant","uuid":"top-level-frame-uuid","user_message_uuid":"%s","session_id":"%s","parent_tool_use_id":null,"message":{{"id":"%s","role":"assistant","content":[]}}}}\n' "$uuid" "$session" "$msg"
printf '{{"type":"result","user_message_uuid":"%s","session_id":"%s","stop_reason":"end_turn","subtype":"success"}}\n' "$uuid" "$session"
exit 0
"#,
            root = root.display(),
            mode = mode,
        );
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            dir,
            script,
            projects,
            root,
        }
    }

    fn engine(&self) -> Arc<ClaudeEngine> {
        ClaudeEngine::new(&self.projects, self.script.to_string_lossy().to_string())
    }

    fn runs(&self) -> usize {
        fs::read_to_string(self.root.join("runs.log"))
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn argv(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("argv.log"))
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    fn stdin(&self) -> String {
        fs::read_to_string(self.root.join("stdin.log")).unwrap_or_default()
    }

    fn last_msg(&self) -> String {
        fs::read_to_string(self.root.join("last_msg")).unwrap_or_default()
    }

    fn transcript(&self, session: &str) -> PathBuf {
        self.root
            .join("projects")
            .join("proj")
            .join(format!("{session}.jsonl"))
    }

    fn hold_on(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }
}

fn settings(effort: Option<&str>) -> FrozenPromptSettings {
    FrozenPromptSettings {
        provider: "anthropic".to_string(),
        model: "claude-opus-4".to_string(),
        reasoning_effort: effort.map(str::to_string),
        permission: "plan".to_string(),
        approval_policy: Value::Null,
    }
}

fn operation(id: &str) -> String {
    id.to_string()
}

async fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} never appeared", path.display());
}

#[tokio::test]
async fn one_frozen_frame_one_child_and_the_native_message_id() {
    let fake = Fake::new("success");
    let engine = fake.engine();
    let key = engine
        .create(Some(fake.hold_on().to_str().unwrap()))
        .await
        .unwrap();
    let op = "11111111-1111-5111-8111-111111111111";
    let frame_uuid = "11111111-1111-5111-8111-111111111111";

    let receipt = engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation(op),
            &settings(Some("high")),
        )
        .await
        .expect("the fake CLI acknowledges the turn");

    assert_eq!(receipt.request_id, op);
    assert_eq!(receipt.message_id, frame_uuid);
    assert_eq!(receipt.turn_id, fake.last_msg());
    assert!(receipt.turn_ended);

    // Exact argv, in order.
    assert_eq!(
        fake.argv(),
        vec![
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--replay-user-messages",
            "--session-id",
            key.raw(),
            "--model",
            "claude-opus-4",
            "--effort",
            "high",
            "--permission-mode",
            "plan",
        ]
    );

    // Exactly one newline-delimited frame, carrying the deterministic uuid.
    let stdin = fake.stdin();
    assert_eq!(stdin.matches('\n').count(), 1);
    let frame: Value = serde_json::from_str(stdin.trim_end()).unwrap();
    assert_eq!(frame["type"], "user");
    assert_eq!(frame["uuid"], frame_uuid);
    assert_eq!(frame["session_id"], key.raw());

    // A retry reuses the durable row and starts no second child.
    let again = engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation(op),
            &settings(Some("high")),
        )
        .await
        .unwrap();
    assert_eq!(again, receipt);
    assert_eq!(fake.runs(), 1);

    let native = engine
        .prompt_engine_turn_receipt(&key, op)
        .await
        .unwrap()
        .expect("the transcript names the native message id");
    assert_eq!(native, receipt);
    match engine.prompt_turn_observation(&key, op).await.unwrap() {
        PromptTurnObservation::Observed { receipt } => {
            assert_eq!(receipt.turn_id.as_deref(), Some(fake.last_msg().as_str()));
            assert_eq!(receipt.message_id, frame_uuid);
            assert!(receipt.turn_ended);
            assert_eq!(receipt.config.model.as_deref(), Some("claude-opus-4"));
        }
        other => panic!("expected an observed turn, got {other:?}"),
    }
}

#[tokio::test]
async fn a_resumed_session_uses_the_resume_flag_and_a_new_session_does_not() {
    let fake = Fake::new("success");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    // Pretend the session already has a transcript, which is what selects
    // `--resume` instead of `--session-id`.
    fs::create_dir_all(fake.projects.join("proj")).unwrap();
    fs::write(fake.transcript(key.raw()), "").unwrap();

    engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation("22222222-2222-4222-8222-222222222222"),
            &settings(None),
        )
        .await
        .unwrap();

    let argv = fake.argv();
    assert!(argv.contains(&"--resume".to_string()));
    assert!(!argv.contains(&"--session-id".to_string()));
    assert!(!argv.contains(&"--effort".to_string()));
}

#[tokio::test]
async fn the_durable_lookup_survives_an_adapter_restart() {
    let fake = Fake::new("success");
    let op = "33333333-3333-4333-8333-333333333333";
    let key;
    {
        let engine = fake.engine();
        key = engine.create(None).await.unwrap();
        engine
            .prompt_with_frozen_settings(
                &key,
                "hello",
                &[],
                PromptMode::Queue,
                &operation(op),
                &settings(Some("low")),
            )
            .await
            .unwrap();
    }

    // A fresh engine object, as after a desktop restart: only the transcript
    // tree remains.
    let restarted = fake.engine();
    let native = restarted
        .prompt_engine_turn_receipt(&key, op)
        .await
        .unwrap()
        .expect("the transcript tree is the durable journal");
    assert_eq!(native.turn_id, fake.last_msg());
    assert_eq!(native.request_id, op);
}

#[tokio::test]
async fn a_fresh_engine_will_not_spawn_for_an_unclassified_transcript() {
    let fake = Fake::new("success");
    let op = "12121212-1212-4212-8212-121212121212";
    let key;
    {
        let engine = fake.engine();
        key = engine.create(None).await.unwrap();
        engine
            .prompt_with_frozen_settings(
                &key,
                "hello",
                &[],
                PromptMode::Queue,
                &operation(op),
                &settings(None),
            )
            .await
            .unwrap();
    }
    assert_eq!(fake.runs(), 1);

    // A fresh engine object, as after a desktop restart: the transcript tree
    // remains, but no session metadata has been loaded.
    let restarted = fake.engine();

    // The original operation is still proven by the transcript alone.
    let native = restarted
        .prompt_engine_turn_receipt(&key, op)
        .await
        .unwrap()
        .expect("the transcript tree is the durable journal");
    assert_eq!(native.turn_id, fake.last_msg());

    // A different operation cannot use that transcript as permission to spawn:
    // without metadata the engine cannot prove the session is not owned by
    // Claude Desktop, so it fails closed instead of starting a second child.
    let other = "13131313-1313-4313-8313-131313131313";
    let result = restarted
        .prompt_with_frozen_settings(
            &key,
            "second",
            &[],
            PromptMode::Queue,
            &operation(other),
            &settings(None),
        )
        .await;
    assert_eq!(
        result.unwrap_err().code(),
        "CLAUDE_FROZEN_SESSION_UNVERIFIED"
    );
    assert_eq!(fake.runs(), 1, "no second child may be spawned");
}

#[tokio::test]
async fn a_pending_transcript_row_still_pends_after_an_adapter_restart() {
    let fake = Fake::new("partial");
    let op = "14141414-1414-4414-8414-141414141414";
    let key;
    {
        let engine = fake.engine();
        key = engine.create(None).await.unwrap();
        let first = engine
            .prompt_with_frozen_settings(
                &key,
                "hello",
                &[],
                PromptMode::Queue,
                &operation(op),
                &settings(None),
            )
            .await;
        assert_eq!(first.unwrap_err().code(), "CLAUDE_FROZEN_TURN_UNAVAILABLE");
    }
    assert_eq!(fake.runs(), 1);

    // Durable lookup outranks the missing metadata: a submitted operation must
    // still report pending after a restart, not unverified, and must not spawn.
    let restarted = fake.engine();
    let result = restarted
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation(op),
            &settings(None),
        )
        .await;
    assert_eq!(
        result.unwrap_err().code(),
        "CLAUDE_FROZEN_OPERATION_PENDING"
    );
    assert_eq!(fake.runs(), 1, "no second child may be spawned");
}

#[tokio::test]
async fn an_unknown_operation_is_unknown_not_a_receipt() {
    let fake = Fake::new("success");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    let op = "44444444-4444-4444-8444-444444444444";
    assert_eq!(
        engine.prompt_engine_turn_receipt(&key, op).await.unwrap(),
        None
    );
    assert_eq!(
        engine.prompt_turn_observation(&key, op).await.unwrap(),
        PromptTurnObservation::Unknown {
            request_id: op.to_string()
        }
    );
}

#[tokio::test]
async fn a_partial_turn_is_pending_and_is_never_resubmitted() {
    let fake = Fake::new("partial");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    let op = "55555555-5555-4555-8555-555555555555";

    let first = engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation(op),
            &settings(None),
        )
        .await;
    assert_eq!(first.unwrap_err().code(), "CLAUDE_FROZEN_TURN_UNAVAILABLE");
    assert_eq!(
        engine.prompt_engine_turn_receipt(&key, op).await.unwrap(),
        None
    );

    // The child exits; a retry must observe the pending row and refuse to
    // start a second child.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match engine
            .prompt_with_frozen_settings(
                &key,
                "hello",
                &[],
                PromptMode::Queue,
                &operation(op),
                &settings(None),
            )
            .await
        {
            Err(error) if error.code() == "CLAUDE_FROZEN_OPERATION_PENDING" => break,
            Err(error) if error.code() == "WRITER_HELD" => {}
            other => panic!("expected pending, got {other:?}"),
        }
        assert!(Instant::now() < deadline, "the child never exited");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(fake.runs(), 1);
    assert_eq!(
        engine.prompt_turn_observation(&key, op).await.unwrap(),
        PromptTurnObservation::Unknown {
            request_id: op.to_string()
        }
    );
}

#[tokio::test]
async fn an_upstream_failure_is_not_reported_as_an_unnamed_turn() {
    let fake = Fake::new("fail");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    let op = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";

    let result = engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation(op),
            &settings(None),
        )
        .await;
    assert_eq!(result.unwrap_err().code(), "CLAUDE_FROZEN_UPSTREAM_EXIT");
    assert_eq!(
        engine.prompt_engine_turn_receipt(&key, op).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_mismatched_session_is_refused() {
    let fake = Fake::new("mismatch");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    let op = "66666666-6666-4666-8666-666666666666";

    let result = engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation(op),
            &settings(None),
        )
        .await;
    assert_eq!(result.unwrap_err().code(), "CLAUDE_FROZEN_SESSION_MISMATCH");
    assert_eq!(
        engine.prompt_engine_turn_receipt(&key, op).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn the_init_frame_must_name_the_frozen_model_and_permission() {
    for (mode, code) in [
        ("init-model-mismatch", "CLAUDE_FROZEN_MODEL_NOT_ADOPTED"),
        (
            "init-permission-mismatch",
            "CLAUDE_FROZEN_PERMISSION_NOT_ADOPTED",
        ),
        ("init-missing", "CLAUDE_FROZEN_INIT_MISSING"),
    ] {
        let fake = Fake::new(mode);
        let engine = fake.engine();
        let key = engine.create(None).await.unwrap();

        let result = engine
            .prompt_with_frozen_settings(
                &key,
                "hello",
                &[],
                PromptMode::Queue,
                &operation("edededed-eded-4ded-8ded-edededededed"),
                &settings(None),
            )
            .await;
        assert_eq!(result.unwrap_err().code(), code, "mode {mode}");
        assert_eq!(fake.runs(), 1, "mode {mode}");
    }
}

#[tokio::test]
async fn a_second_child_for_the_same_session_is_refused_while_the_first_runs() {
    let fake = Fake::new("sleep");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    let running = {
        let engine = Arc::clone(&engine);
        let key = key.clone();
        tokio::spawn(async move {
            engine
                .prompt_with_frozen_settings(
                    &key,
                    "slow",
                    &[],
                    PromptMode::Queue,
                    &operation("77777777-7777-4777-8777-777777777777"),
                    &settings(None),
                )
                .await
        })
    };
    wait_for(&fake.root.join("runs.log")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let second = engine
        .prompt_with_frozen_settings(
            &key,
            "second",
            &[],
            PromptMode::Queue,
            &operation("88888888-8888-4888-8888-888888888888"),
            &settings(None),
        )
        .await;
    assert_eq!(second.unwrap_err().code(), "WRITER_HELD");

    engine.cancel(&key).await.unwrap();
    let first = running.await.unwrap();
    assert!(first.is_err());
    assert_eq!(fake.runs(), 1);
}

#[tokio::test]
async fn different_sessions_run_concurrently() {
    let fake = Fake::new("success");
    let engine = fake.engine();
    let left = engine.create(None).await.unwrap();
    let right = engine.create(None).await.unwrap();
    let left_op = operation("99999999-9999-4999-8999-999999999999");
    let right_op = operation("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
    let frozen = settings(None);
    let (left_result, right_result) = tokio::join!(
        engine.prompt_with_frozen_settings(
            &left,
            "left",
            &[],
            PromptMode::Queue,
            &left_op,
            &frozen,
        ),
        engine.prompt_with_frozen_settings(
            &right,
            "right",
            &[],
            PromptMode::Queue,
            &right_op,
            &frozen,
        ),
    );
    assert!(left_result.is_ok());
    assert!(right_result.is_ok());
    assert_eq!(fake.runs(), 2);
    assert!(fake.transcript(left.raw()).exists());
    assert!(fake.transcript(right.raw()).exists());
}

#[tokio::test]
async fn desktop_sessions_and_steer_are_refused() {
    let fake = Fake::new("success");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    let op = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

    let steer = engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Steer,
            &operation(op),
            &settings(None),
        )
        .await;
    assert!(matches!(steer, Err(EngineError::Unsupported { .. })));

    let wrong = SessionKey::new(EngineId::Claude, "not-a-uuid");
    let invalid = engine
        .prompt_with_frozen_settings(
            &wrong,
            "hello",
            &[],
            PromptMode::Queue,
            &operation(op),
            &settings(None),
        )
        .await;
    assert_eq!(invalid.unwrap_err().code(), "CLAUDE_FROZEN_SESSION_ID");
    assert_eq!(fake.runs(), 0);
}

#[tokio::test]
async fn the_plain_path_is_unchanged_and_still_holds_the_session() {
    let fake = Fake::new("plain");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();

    engine.prompt(&key, "plain text").await.unwrap();
    wait_for(&fake.root.join("stdin.log")).await;
    let argv = fake.argv();
    assert!(!argv.iter().any(|arg| arg == "--input-format"));
    assert!(!argv.iter().any(|arg| arg == "--replay-user-messages"));
    assert!(!argv.iter().any(|arg| arg == "--model"));
    assert_eq!(fake.stdin().trim_end(), "plain text");

    // The first child is still inside its one-second hold.
    let busy = engine.prompt(&key, "second").await;
    assert_eq!(busy.unwrap_err().code(), "WRITER_HELD");
}

#[tokio::test]
async fn frozen_settings_are_read_from_the_override_or_the_transcript() {
    let fake = Fake::new("success");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    engine.set_model(&key, "claude-sonnet-4").await.unwrap();
    engine.set_permission(&key, "acceptEdits").await.unwrap();

    let read = engine.read_frozen_settings(&key).await.unwrap();
    assert_eq!(read.provider, "anthropic");
    assert_eq!(read.model, "claude-sonnet-4");
    assert_eq!(read.permission, "acceptEdits");
    assert!(read.reasoning_effort.is_none());
}

#[tokio::test]
async fn applying_frozen_settings_returns_the_next_turns_exact_configuration() {
    let fake = Fake::new("success");
    let engine = fake.engine();
    let key = engine.create(None).await.unwrap();
    let target = settings(Some("high"));

    let applied = engine.apply_frozen_settings(&key, &target).await.unwrap();
    assert_eq!(applied, target);
    assert_eq!(engine.read_frozen_settings(&key).await.unwrap(), target);

    // The receipt is not merely an echo: a frozen turn launched from the same
    // boundary carries those arguments.
    engine
        .prompt_with_frozen_settings(
            &key,
            "hello",
            &[],
            PromptMode::Queue,
            &operation("15151515-1515-4515-8515-151515151515"),
            &applied,
        )
        .await
        .unwrap();
    let argv = fake.argv();
    assert!(argv.contains(&"--model".to_string()));
    assert!(argv.contains(&"claude-opus-4".to_string()));
    assert!(argv.contains(&"--effort".to_string()));
    assert!(argv.contains(&"high".to_string()));
    assert!(argv.contains(&"--permission-mode".to_string()));
    assert!(argv.contains(&"plan".to_string()));
}
