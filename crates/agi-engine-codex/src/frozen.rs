//! Native app-server contract for starting a turn with frozen settings.

use agi_engine::{EngineError, FrozenPromptSettings};
use agi_protocol::{domain::SessionKey, engine::EngineId};
use serde_json::{json, Value};

use crate::{
    engine::engine_error,
    rpc::{AppServer, RpcError},
};

pub(super) fn error(code: &str, message: &str) -> EngineError {
    EngineError::Upstream {
        code: code.to_owned(),
        message: message.to_owned(),
        details: None,
    }
}

pub(super) fn require_cli_thread(thread: &Value, session: &SessionKey) -> Result<(), EngineError> {
    if thread["id"].as_str() != Some(session.raw()) {
        return Err(EngineError::UnknownSession(session.clone()));
    }
    let originator = thread["originator"].as_str();
    // The installed app-server marks an AGI Mizar-created thread as "vscode".
    // The originator is independent of the current client and disambiguates it.
    let native_cli = match thread["source"].as_str() {
        Some("cli") => true,
        Some("vscode" | "appServer") => originator == Some("agi-mizar"),
        _ => false,
    };
    if !native_cli || originator == Some("Codex Desktop") || !thread["attachedToThreadId"].is_null()
    {
        return Err(EngineError::Unsupported {
            engine: EngineId::Codex,
            feature: "FROZEN_NON_CLI_PROMPT",
        });
    }
    Ok(())
}

pub(super) fn require_idle(thread: &Value) -> Result<(), EngineError> {
    match thread["status"]["type"].as_str() {
        Some("idle")
            if thread["canAcceptDirectInput"].as_bool() == Some(true)
                && thread["daybreakEnabled"].as_bool() != Some(true) =>
        {
            Ok(())
        }
        Some("active") => Err(error(
            "CODEX_THREAD_BUSY",
            "the Codex thread has an active turn",
        )),
        _ => Err(error(
            "CODEX_THREAD_NOT_READY",
            "the app-server did not confirm an idle writable thread",
        )),
    }
}

pub(super) fn require_settings_match(
    thread: &Value,
    settings: &FrozenPromptSettings,
) -> Result<(), EngineError> {
    if thread["modelProvider"].as_str() != Some(settings.provider.as_str())
        || thread["model"].as_str() != Some(settings.model.as_str())
        || thread["reasoningEffort"].as_str() != settings.reasoning_effort.as_deref()
    {
        return Err(error(
            "CODEX_FROZEN_SETTINGS_CHANGED",
            "the Codex thread settings changed during readback",
        ));
    }
    Ok(())
}

/// Codex can launch a goal continuation without input on this stdio connection.
pub(super) async fn require_no_automatic_turn(
    server: &AppServer,
    session: &SessionKey,
) -> Result<(), EngineError> {
    match server
        .call("thread/goal/get", json!({ "threadId": session.raw() }))
        .await
    {
        Ok(response) if response.get("goal") == Some(&Value::Null) => Ok(()),
        Err(RpcError::Upstream { message, .. }) if message == "goals feature is disabled" => Ok(()),
        Err(error) => Err(engine_error(error)),
        Ok(_) => Err(EngineError::Unsupported {
            engine: EngineId::Codex,
            feature: "FROZEN_CODEX_GOAL_THREAD",
        }),
    }
}

pub(super) fn settings_from_response(response: &Value) -> Option<FrozenPromptSettings> {
    parse_settings(response, "reasoningEffort")
}

pub(super) fn settings_from_notification(params: &Value) -> Option<FrozenPromptSettings> {
    parse_settings(&params["threadSettings"], "effort")
}

fn parse_settings(response: &Value, effort_field: &str) -> Option<FrozenPromptSettings> {
    let nonempty = |field: &Value| {
        field
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    };
    let approval_policy = &response["approvalPolicy"];
    if !matches!(
        approval_policy.as_str(),
        Some("untrusted" | "on-request" | "never")
    ) && !approval_policy["granular"].is_object()
    {
        return None;
    }
    let reasoning_effort = match response.get(effort_field)? {
        Value::Null => None,
        effort => Some(nonempty(effort)?),
    };
    Some(FrozenPromptSettings {
        provider: nonempty(&response["modelProvider"])?,
        model: nonempty(&response["model"])?,
        reasoning_effort,
        permission: nonempty(&response["activePermissionProfile"]["id"])?,
        approval_policy: approval_policy.clone(),
    })
}

pub(super) async fn resolve_effort(
    server: &AppServer,
    settings: &FrozenPromptSettings,
) -> Result<String, EngineError> {
    let mut cursor = Value::Null;
    loop {
        let page = server
            .call(
                "model/list",
                json!({
                    "cursor": cursor,
                    "includeHidden": true,
                    "modelProvider": settings.provider,
                }),
            )
            .await
            .map_err(engine_error)?;
        if let Some(model) = page["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|model| model["model"].as_str() == Some(settings.model.as_str()))
        {
            let effort = settings
                .reasoning_effort
                .as_deref()
                .or_else(|| model["defaultReasoningEffort"].as_str())
                .filter(|effort| !effort.trim().is_empty());
            return effort
                .filter(|effort| {
                    model["supportedReasoningEfforts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|option| option["reasoningEffort"].as_str() == Some(*effort))
                })
                .map(str::to_owned)
                .ok_or_else(|| {
                    error(
                        "CODEX_FROZEN_EFFORT_UNAVAILABLE",
                        "the model did not confirm the frozen or default reasoning effort",
                    )
                });
        }
        let next = &page["nextCursor"];
        if next.as_str().is_none_or(str::is_empty) || next == &cursor {
            return Err(error(
                "CODEX_FROZEN_MODEL_UNAVAILABLE",
                "the thread's provider did not list the frozen model",
            ));
        }
        cursor = next.clone();
    }
}

pub(super) async fn require_profile(
    server: &AppServer,
    cwd: &str,
    profile: &str,
) -> Result<(), EngineError> {
    let profiles = server
        .call("permissionProfile/list", json!({ "cwd": cwd }))
        .await
        .map_err(engine_error)?;
    if profiles["data"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| row["id"].as_str() == Some(profile) && row["allowed"].as_bool() == Some(true))
    {
        Ok(())
    } else {
        Err(error(
            "CODEX_FROZEN_PROFILE_UNAVAILABLE",
            "the app-server did not list the named profile as allowed",
        ))
    }
}
