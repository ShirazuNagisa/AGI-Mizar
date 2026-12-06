//! The Codex adapter against a simulated app-server.
//!
//! The transport spawns a real child and speaks the real framing, so these tests
//! exercise everything except Codex itself: the handshake, the thread list, a
//! history read, a prompt, and — the one that is easy to get wrong — answering an
//! approval, where the reply has a different shape per method and Codex is
//! waiting on it.
//!
//! The stand-in is `tests/fake-app-server.mjs`; Node is the only runtime this
//! project can assume is present besides Rust, because the DSH helper plugin is
//! one too.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agi_engine::{Answer, Engine, EngineEvent, PromptMode};
use agi_engine_codex::{AppServerConfig, CodexEngine};
use agi_protocol::domain::{
    ActivityKind, AttachmentKind, PromptAttachment, RecordKind, SessionKey,
};
use agi_protocol::engine::EngineId;
use serde_json::json;

/// One engine wired to the stand-in, plus the file it records decisions in.
struct Harness {
    engine: Arc<CodexEngine>,
    record: PathBuf,
    _dir: tempfile::TempDir,
}

#[cfg(windows)]
static HANDSHAKE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn start() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("record.jsonl");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-app-server.mjs");

    let engine = CodexEngine::new(AppServerConfig {
        binary: "node".to_string(),
        // The transport appends `app-server` after these; the stand-in ignores it.
        args: vec![
            script.to_string_lossy().to_string(),
            record.to_string_lossy().to_string(),
        ],
        cwd: None,
    });

    let supervisor = Arc::clone(&engine);
    tokio::spawn(async move { supervisor.run().await });

    Harness {
        engine,
        record,
        _dir: dir,
    }
}

/// Poll until the engine reports connected, or fail.
async fn wait_connected(h: &Harness) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if h.engine.status().0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fake-app-server.mjs");
    panic!(
        "the app-server never became ready: {:?}; fixture: {}; record: {}",
        h.engine.status(),
        fixture.display(),
        h.record.display()
    );
}

async fn start_connected() -> Harness {
    // Windows CI once failed these tests in batches at the readiness deadline.
    // Later runs did not reproduce the stall. Serialize simulated child
    // startup and initialization, then release the lock for test requests.
    #[cfg(windows)]
    let _handshake = HANDSHAKE.lock().await;
    let h = start();
    wait_connected(&h).await;
    h
}

/// Wait for the stand-in to record something containing `needle`.
///
/// `answer` returns when the frame is written, not when the child has read it;
/// reading the file once would be a race that passes on a fast machine and fails
/// in CI.
fn wait_for_record(path: &PathBuf, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last = String::new();
    while Instant::now() < deadline {
        last = std::fs::read_to_string(path).unwrap_or_default();
        if last.contains(needle) {
            return last;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("never saw {needle:?} in {path:?}; last contents: {last}");
}

fn key() -> SessionKey {
    SessionKey::new(EngineId::Codex, "th_1")
}

#[tokio::test]
async fn completes_the_handshake_and_lists_threads() {
    let h = start_connected().await;

    let sessions = h.engine.sessions().await.unwrap();
    assert_eq!(sessions.len(), 2);

    let first = sessions.iter().find(|s| s.key.id == "th_1").unwrap();
    assert_eq!(first.key.to_string(), "codex:th_1");
    assert_eq!(first.title.as_deref(), Some("Fix the parser"));
    assert_eq!(first.cwd.as_deref(), Some("/tmp/work"));
    assert_eq!(first.model.as_deref(), Some("gpt-5"));
    // Seconds in, milliseconds out.
    assert_eq!(first.updated_at, 1_700_000_000_000);
    assert!(!first.running);

    let running = sessions.iter().find(|s| s.key.id == "th_2").unwrap();
    assert!(running.running, "status.type active must read as running");
    assert_eq!(running.title.as_deref(), Some("what is this codebase"));
}

#[tokio::test]
async fn reads_a_transcript_from_turns() {
    let h = start_connected().await;

    let records = h.engine.records(&key(), 50, None).await.unwrap();
    let kinds: Vec<RecordKind> = records.iter().map(|record| record.kind).collect();
    assert_eq!(
        kinds,
        vec![
            RecordKind::TurnStart,
            RecordKind::UserMessage,
            RecordKind::ToolCall,
            RecordKind::ToolResult,
            RecordKind::AssistantMessage,
            RecordKind::TurnEnd,
        ]
    );
    assert_eq!(records[1].text.as_deref(), Some("list the files"));
    assert_eq!(records[2].tool.as_ref().unwrap().name, "shell");
    assert_eq!(records[4].text.as_deref(), Some("one file"));

    // A page limited to two records returns the tail.
    let tail = h.engine.records(&key(), 2, None).await.unwrap();
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[1].kind, RecordKind::TurnEnd);
}

#[tokio::test]
async fn answers_the_approval_codex_is_waiting_on() {
    let h = start_connected().await;

    let mut events = h.engine.subscribe();
    h.engine.prompt(&key(), "run the build").await.unwrap();

    // Wait for the approval to be announced.
    let mut approval = None;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            Ok(Ok(EngineEvent::InteractionRequested(interaction))) => {
                approval = Some(interaction);
                break;
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    let approval = approval.expect("Codex asked for approval and nothing was announced");
    assert_eq!(approval.title, "shell");
    assert_eq!(
        approval.session.as_ref().map(|s| s.id.as_str()),
        Some("th_1")
    );
    assert_eq!(
        approval.detail.as_deref(),
        Some("wants to run rm -rf build")
    );

    h.engine
        .answer(
            &approval.id,
            Answer {
                outcome: Some("allowed-once".to_string()),
                answers: None,
            },
        )
        .await
        .unwrap();

    // The stand-in records what it received; the decision must be Codex's
    // vocabulary, not ours.
    wait_for_record(&h.record, r#""answered":{"decision":"accept"}"#);
}

#[tokio::test]
async fn stable_operation_id_reaches_turn_start_and_returns_the_real_turn() {
    let h = start_connected().await;
    let accepted = h
        .engine
        .prompt_with_operation_id(
            &key(),
            "run the build",
            &[],
            PromptMode::Queue,
            "operation-42",
        )
        .await
        .unwrap();
    assert_eq!(accepted.request_id, "operation-42");
    let receipt = h
        .engine
        .prompt_engine_turn_receipt(&key(), "operation-42")
        .await
        .unwrap()
        .expect("turn/start returned no queryable turn");
    assert_eq!(receipt.request_id, "operation-42");
    assert_eq!(receipt.message_id, "operation-42");
    assert_eq!(receipt.turn_id, "t_new");
    assert!(!receipt.turn_ended);

    let record = wait_for_record(&h.record, r#""clientUserMessageId":"operation-42""#);
    assert!(record.contains(r#""threadId":"th_1""#));
}

fn rpc_records(h: &Harness) -> Vec<serde_json::Value> {
    std::fs::read_to_string(&h.record)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn frozen_prompt_submits_settings_content_and_stable_id_in_one_native_rpc() {
    let h = start_connected().await;
    let mut frozen = h.engine.read_frozen_settings(&key()).await.unwrap();
    assert_eq!(frozen.provider, "fixture-provider");
    assert_eq!(frozen.model, "gpt-5");
    assert_eq!(frozen.reasoning_effort.as_deref(), Some("medium"));
    assert_eq!(frozen.permission, ":read-only");
    assert_eq!(frozen.approval_policy, "on-request");

    frozen.model = "target-model".into();
    frozen.reasoning_effort = None;
    frozen.permission = "project-safe".into();
    let attachments = [PromptAttachment {
        kind: AttachmentKind::Image,
        name: "diagram.png".into(),
        media_type: "image/png".into(),
        bytes: vec![],
        path: Some("/tmp/work/diagram.png".into()),
    }];
    let receipt = h
        .engine
        .prompt_with_frozen_settings(
            &key(),
            "check the diagram",
            &attachments,
            PromptMode::Queue,
            "operation-exact",
            &frozen,
        )
        .await
        .unwrap();
    assert_eq!(receipt.request_id, "operation-exact");
    assert_eq!(receipt.turn_id, "019aa2cf-73b8-79f3-bf04-e509d1d33099");
    assert_eq!(
        h.engine
            .prompt_engine_turn_receipt(&key(), "operation-exact")
            .await
            .unwrap(),
        Some(receipt)
    );

    let records = rpc_records(&h);
    assert!(records.iter().all(|row| row.get("settings").is_none()));
    let prompts: Vec<_> = records.iter().filter_map(|row| row.get("prompt")).collect();
    assert_eq!(
        prompts,
        [&json!({
            "threadId": "th_1",
            "input": [
                { "type": "text", "text": "check the diagram", "text_elements": [] },
                { "type": "localImage", "path": "/tmp/work/diagram.png" }
            ],
            "clientUserMessageId": "operation-exact",
            "model": "target-model",
            "effort": "high",
            "permissions": "project-safe",
            "approvalPolicy": "on-request",
        })]
    );
    assert!(records
        .iter()
        .filter_map(|row| row.get("frozenModels"))
        .all(|params| params["modelProvider"] == "fixture-provider"));
    assert!(records
        .iter()
        .any(|row| row["frozenProfiles"]["cwd"] == "/Users/example/project"));
}

#[tokio::test]
async fn frozen_prompt_refuses_unsafe_or_unproven_dispatch_before_sending_content() {
    let h = start_connected().await;
    let settings = h.engine.read_frozen_settings(&key()).await.unwrap();
    let mut unknown_profile = settings.clone();
    unknown_profile.permission = ":missing".into();
    let mut blocked_profile = settings.clone();
    blocked_profile.permission = "blocked-profile".into();
    let mut provider_drift = settings.clone();
    provider_drift.provider = "different-provider".into();
    let mut policy_drift = settings.clone();
    policy_drift.approval_policy = json!("never");
    for (thread, mode, settings, error) in [
        ("th_busy", PromptMode::Queue, &settings, "CODEX_THREAD_BUSY"),
        ("th_gui", PromptMode::Queue, &settings, "UNSUPPORTED"),
        ("th_goal", PromptMode::Queue, &settings, "UNSUPPORTED"),
        (
            "th_unknown",
            PromptMode::Queue,
            &settings,
            "CODEX_THREAD_NOT_READY",
        ),
        ("th_1", PromptMode::Steer, &settings, "UNSUPPORTED"),
        (
            "th_1",
            PromptMode::Queue,
            &unknown_profile,
            "CODEX_FROZEN_PROFILE_UNAVAILABLE",
        ),
        (
            "th_1",
            PromptMode::Queue,
            &blocked_profile,
            "CODEX_FROZEN_PROFILE_UNAVAILABLE",
        ),
        (
            "th_1",
            PromptMode::Queue,
            &provider_drift,
            "CODEX_FROZEN_SETTINGS_CHANGED",
        ),
        (
            "th_1",
            PromptMode::Queue,
            &policy_drift,
            "CODEX_FROZEN_SETTINGS_CHANGED",
        ),
    ] {
        let session = SessionKey::new(EngineId::Codex, thread);
        let result = h
            .engine
            .prompt_with_frozen_settings(
                &session,
                "unsent",
                &[],
                mode,
                "operation-invalid",
                settings,
            )
            .await;
        assert_eq!(result.unwrap_err().code(), error);
    }
    assert!(rpc_records(&h)
        .iter()
        .all(|row| row.get("prompt").is_none()));
}

#[tokio::test]
async fn frozen_first_prompt_uses_the_thread_start_settings_without_a_rollout() {
    let h = start_connected().await;
    let created = h.engine.create(Some("/tmp/new")).await.unwrap();
    let settings = h.engine.read_frozen_settings(&created).await.unwrap();
    assert_eq!(settings.permission, ":read-only");
    let receipt = h
        .engine
        .prompt_with_frozen_settings(
            &created,
            "first prompt",
            &[],
            PromptMode::Queue,
            "initial-operation",
            &settings,
        )
        .await
        .unwrap();
    assert_eq!(receipt.turn_id, "019aa2cf-73b8-79f3-bf04-e509d1d33099");
}

#[tokio::test]
async fn frozen_prompts_on_the_same_thread_cannot_both_pass_the_idle_guard() {
    let h = start_connected().await;
    let settings = h.engine.read_frozen_settings(&key()).await.unwrap();
    let session = key();
    let (first, second) = tokio::join!(
        h.engine.prompt_with_frozen_settings(
            &session,
            "first",
            &[],
            PromptMode::Queue,
            "first-operation",
            &settings,
        ),
        h.engine.prompt_with_frozen_settings(
            &session,
            "second",
            &[],
            PromptMode::Queue,
            "second-operation",
            &settings,
        ),
    );
    assert!(first.is_ok());
    assert_eq!(second.unwrap_err().code(), "CODEX_THREAD_BUSY");
    assert_eq!(
        rpc_records(&h)
            .iter()
            .filter(|row| row.get("prompt").is_some())
            .count(),
        1
    );
}

#[tokio::test]
async fn missing_turn_id_stays_unknown_and_blocks_a_second_exact_submission() {
    let h = start_connected().await;
    let session = SessionKey::new(EngineId::Codex, "th_no_receipt");
    let settings = h.engine.read_frozen_settings(&session).await.unwrap();
    let submit = || {
        h.engine.prompt_with_frozen_settings(
            &session,
            "possibly accepted",
            &[],
            PromptMode::Queue,
            "operation-no-receipt",
            &settings,
        )
    };

    assert_eq!(
        submit().await.unwrap_err().code(),
        "CODEX_TURN_RECEIPT_UNAVAILABLE"
    );
    assert!(h
        .engine
        .prompt_engine_turn_receipt(&session, "operation-no-receipt")
        .await
        .unwrap()
        .is_none());
    assert_eq!(submit().await.unwrap_err().code(), "CODEX_THREAD_NOT_READY");
    assert_eq!(
        rpc_records(&h)
            .iter()
            .filter(|row| row.get("prompt").is_some())
            .count(),
        1
    );
}

#[tokio::test]
async fn refuses_an_approval_it_does_not_know() {
    let h = start_connected().await;

    let error = h
        .engine
        .answer(
            "cx-999",
            Answer {
                outcome: Some("allowed-once".to_string()),
                answers: None,
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no pending approval"));
}

#[tokio::test]
async fn switches_model_and_permission_through_settings() {
    let h = start_connected().await;

    h.engine.set_model(&key(), "gpt-5-mini").await.unwrap();
    h.engine.set_permission(&key(), "workspace").await.unwrap();

    wait_for_record(&h.record, r#""model":"gpt-5-mini""#);
    // Codex names a profile with a leading colon.
    wait_for_record(&h.record, r#""permissions":":workspace""#);
}

#[tokio::test]
async fn applies_frozen_cli_settings_once_and_reads_the_native_configuration_back() {
    let h = start_connected().await;
    let mut target = h.engine.read_frozen_settings(&key()).await.unwrap();
    target.model = "target-model".into();
    target.reasoning_effort = None;
    target.permission = "project-safe".into();
    let actual = h
        .engine
        .apply_frozen_settings(&key(), &target)
        .await
        .unwrap();

    assert_eq!(actual.model, "target-model");
    assert_eq!(actual.provider, "fixture-provider");
    assert_eq!(actual.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(actual.permission, "project-safe");
    assert_eq!(actual.approval_policy, target.approval_policy);
    assert_eq!(h.engine.read_frozen_settings(&key()).await.unwrap(), actual);
    let records = rpc_records(&h);
    assert!(records.iter().all(|row| row.get("prompt").is_none()));
    assert_eq!(
        records
            .iter()
            .filter_map(|row| row.get("settings"))
            .collect::<Vec<_>>(),
        [&json!({
            "threadId": "th_1",
            "model": "target-model",
            "effort": "high",
            "permissions": "project-safe",
        })],
    );
}

#[tokio::test]
async fn confirms_first_settings_from_native_notification_without_a_rollout() {
    let h = start_connected().await;
    let session = h.engine.create(Some("/tmp/new")).await.unwrap();
    let mut target = h.engine.read_frozen_settings(&session).await.unwrap();
    target.permission = "project-safe".into();
    let actual = h
        .engine
        .apply_frozen_settings(&session, &target)
        .await
        .unwrap();

    assert_eq!(actual, target);
    assert_eq!(
        h.engine.read_frozen_settings(&session).await.unwrap(),
        target
    );
    assert_eq!(
        rpc_records(&h)
            .iter()
            .filter(|row| row.get("settings").is_some())
            .count(),
        1
    );
}

#[tokio::test]
async fn frozen_settings_require_idle_and_report_an_unconfirmed_write_as_unknown() {
    let h = start_connected().await;
    let mut target = h.engine.read_frozen_settings(&key()).await.unwrap();
    target.permission = "project-safe".into();
    for (thread, code) in [
        ("th_busy", "CODEX_THREAD_BUSY"),
        ("th_gui", "UNSUPPORTED"),
        ("th_unknown", "CODEX_THREAD_NOT_READY"),
        ("th_settings_no_effect", "CODEX_SETTINGS_OUTCOME_UNKNOWN"),
    ] {
        let session = SessionKey::new(EngineId::Codex, thread);
        let error = h
            .engine
            .apply_frozen_settings(&session, &target)
            .await
            .unwrap_err();
        assert_eq!(error.code(), code, "{thread}");
    }
    assert_eq!(
        rpc_records(&h)
            .iter()
            .filter_map(|row| row["settings"]["threadId"].as_str())
            .collect::<Vec<_>>(),
        ["th_settings_no_effect"],
    );
}

#[tokio::test]
async fn set_model_with_effort_preserves_the_explicit_cli_effort() {
    let h = start_connected().await;
    h.engine
        .set_model_with_effort(&key(), "target-model", Some("low"))
        .await
        .unwrap();
    let actual = h.engine.read_frozen_settings(&key()).await.unwrap();
    assert_eq!(actual.model, "target-model");
    assert_eq!(actual.reasoning_effort.as_deref(), Some("low"));
    assert_eq!(actual.permission, ":read-only");
    assert_eq!(actual.approval_policy, "on-request");
}

#[tokio::test]
async fn reads_the_catalog_the_app_server_volunteers() {
    let h = start_connected().await;

    let models = h.engine.models().await.unwrap();
    assert_eq!(models[0].id, "deepseek-flash");
    assert_eq!(models[0].reasoning, vec!["max".to_string()]);

    let presets = h.engine.permissions().await.unwrap();
    assert_eq!(presets[0].id, ":read-only");
    assert_eq!(presets[0].label, "read only");
}

#[tokio::test]
async fn starts_renames_archives_and_locates_a_thread() {
    let h = start_connected().await;

    let created = h.engine.create(Some("/tmp/new")).await.unwrap();
    assert_eq!(created.raw(), "th_new");
    wait_for_record(&h.record, r#""started":{"cwd":"/tmp/new"}"#);

    h.engine.rename(&created, "A name").await.unwrap();
    let renamed = wait_for_record(&h.record, r#""renamed""#);
    assert!(renamed.contains(r#""threadId":"th_new""#));
    assert!(renamed.contains(r#""name":"A name""#));

    h.engine.archive(&created, false).await.unwrap();
    wait_for_record(&h.record, r#""archived":{"threadId":"th_new"}"#);

    assert_eq!(
        h.engine.session_cwd(&created).await.unwrap(),
        "/Users/example/project"
    );
}

#[tokio::test]
async fn describes_the_latest_turn_from_its_records() {
    let h = start_connected().await;

    let entries = h.engine.activity(&key(), 20).await.unwrap();
    assert!(!entries.is_empty());
    assert!(entries
        .iter()
        .any(|entry| entry.kind == ActivityKind::Command));
    assert!(entries.iter().all(|entry| entry.turn.is_some()));
}

#[tokio::test]
async fn reports_the_turns_and_steps_of_a_thread() {
    let h = start_connected().await;

    let stats = h.engine.stats(&key()).await.unwrap();
    assert_eq!(stats.turns, 1);
    assert!(stats.steps >= 2, "the turn has a command and a reply");
}

#[tokio::test]
async fn carries_a_question_and_its_answer_back() {
    let h = start_connected().await;

    let mut events = h.engine.subscribe();
    h.engine.prompt(&key(), "pick a build").await.unwrap();

    let mut question = None;
    for _ in 0..30 {
        match tokio::time::timeout(Duration::from_secs(2), events.recv()).await {
            Ok(Ok(EngineEvent::InteractionRequested(interaction)))
                if matches!(
                    interaction.kind,
                    agi_protocol::domain::InteractionKind::Question
                ) =>
            {
                question = Some(interaction);
                break;
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    let question = question.expect("Codex asked a question and nothing was announced");
    assert_eq!(question.questions[0].id, "q1");
    assert_eq!(question.questions[0].options, vec!["Alpha", "Beta"]);

    h.engine
        .answer(
            &question.id,
            Answer {
                outcome: None,
                answers: Some(vec![json!({ "id": "q1", "answers": ["Alpha"] })]),
            },
        )
        .await
        .unwrap();

    let record = wait_for_record(&h.record, r#""question_answered""#);
    assert!(record.contains(r#""q1""#));
    assert!(record.contains(r#""Alpha""#));
}

#[tokio::test]
async fn reports_the_files_a_turn_changed() {
    let h = start_connected().await;

    h.engine.prompt(&key(), "edit the file").await.unwrap();
    // The patch update is a notification, not a reply; give it a moment to land.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut files = Vec::new();
    while Instant::now() < deadline {
        files = h.engine.deliverables(&key()).await.unwrap();
        if !files.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "src/a.rs");
    assert_eq!(files[0].name, "a.rs");
}

#[tokio::test]
async fn groups_threads_by_the_directory_they_work_in() {
    let h = start_connected().await;

    let workspaces = h.engine.workspaces().await.unwrap();
    let work = workspaces
        .iter()
        .find(|workspace| workspace.path == "/tmp/work")
        .expect("th_1 works in /tmp/work");
    assert_eq!(work.name.as_deref(), Some("work"));
    assert_eq!(
        work.session_ids.as_deref(),
        Some(&["codex:th_1".to_string()][..]),
        "only the thread that names a cwd is filed"
    );
}

#[tokio::test]
async fn archiving_a_thread_that_never_ran_is_still_done() {
    let h = start_connected().await;

    let empty = SessionKey::new(EngineId::Codex, "th_empty");
    h.engine.archive(&empty, false).await.unwrap();
}
