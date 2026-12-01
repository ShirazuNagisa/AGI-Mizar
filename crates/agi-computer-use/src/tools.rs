use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::contract::{AGENT_TOOLS, AGENT_TOOL_NAMES as CONTRACT_AGENT_TOOL_NAMES};
use crate::error::{CuaError, CuaErrorCode};

/// Model-visible code-mode tool (contract §1).
pub const TOOL_JS: &str = "js";
/// Model-visible code-mode tool (contract §1).
pub const TOOL_JS_RESET: &str = "js_reset";
/// Model-visible code-mode tool (contract §1).
pub const TOOL_TURN_ENDED: &str = "turn_ended";

/// Internal action tool, routed through the broker to the sidecar. Not
/// model-visible in code mode; the Agent reaches it through `cua.<method>`.
pub const TOOL_LIST_APPS: &str = "list_apps";
pub const TOOL_GET_APP_STATE: &str = "get_app_state";
pub const TOOL_CLICK: &str = "click";
pub const TOOL_PERFORM_SECONDARY_ACTION: &str = "perform_secondary_action";
pub const TOOL_SET_VALUE: &str = "set_value";
pub const TOOL_SELECT_TEXT: &str = "select_text";
pub const TOOL_SCROLL: &str = "scroll";
pub const TOOL_DRAG: &str = "drag";
pub const TOOL_PRESS_KEY: &str = "press_key";
pub const TOOL_TYPE_TEXT: &str = "type_text";
pub const TOOL_PASTE: &str = "paste";
/// Audio capture uses its own approval; it is an internal action so the Agent
/// reaches it through `cua.startAudioRecording` / `cua.stopAudioRecording`.
pub const TOOL_START_AUDIO_RECORDING: &str = "start_audio_recording";
pub const TOOL_STOP_AUDIO_RECORDING: &str = "stop_audio_recording";

/// The three tools the model sees (contract §1).
pub const MODEL_TOOL_NAMES: [&str; 3] = [TOOL_JS, TOOL_JS_RESET, TOOL_TURN_ENDED];

/// Same set as [`MODEL_TOOL_NAMES`], under the name `lib.rs` re-exports as the
/// Agent-facing tool list. Kept equal on purpose: a caller asking for "the
/// Agent tools" always gets the model-visible surface, never the action table.
pub const AGENT_TOOL_NAMES: [&str; 3] = MODEL_TOOL_NAMES;

/// The thirteen internal action tools the broker still routes by name.
pub const ACTION_TOOL_NAMES: [&str; 13] = [
    TOOL_LIST_APPS,
    TOOL_GET_APP_STATE,
    TOOL_CLICK,
    TOOL_PERFORM_SECONDARY_ACTION,
    TOOL_SET_VALUE,
    TOOL_SELECT_TEXT,
    TOOL_SCROLL,
    TOOL_DRAG,
    TOOL_PRESS_KEY,
    TOOL_TYPE_TEXT,
    TOOL_PASTE,
    TOOL_START_AUDIO_RECORDING,
    TOOL_STOP_AUDIO_RECORDING,
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// True for every tool name this crate accepts from a bridge: the three
/// model-visible tools plus the thirteen internal action tools the broker routes.
///
/// `broker.rs` uses this as its routability gate, so it must cover both sets —
/// a nested `cua.click()` arrives at the broker as `tool: "click"`. Use
/// [`is_model_tool`] or [`is_action_tool`] when the distinction matters.
pub fn is_agent_tool(name: &str) -> bool {
    is_model_tool(name) || is_action_tool(name)
}

/// True only for the model-visible code-mode tools (contract §1).
pub fn is_model_tool(name: &str) -> bool {
    AGENT_TOOL_NAMES.contains(&name)
}

/// True only for the internal action tools (contract §3 `cua.*`).
pub fn is_action_tool(name: &str) -> bool {
    ACTION_TOOL_NAMES.contains(&name)
}

/// Approval gate. `js` / `js_reset` / `turn_ended` never ask: the code itself
/// has no side effect, and each nested `cua.*` action reaches the broker on its
/// own and passes this same gate there with its action-tool name.
pub fn tool_requires_approval(name: &str) -> bool {
    if is_model_tool(name) {
        return false;
    }
    // Stopping a recording must always be possible: asking again here can
    // strand an active capture behind a dialog (or a locked console). Only
    // starting one is gated.
    !matches!(name, TOOL_LIST_APPS | TOOL_STOP_AUDIO_RECORDING)
}

/// Production adapters opt into this only after they can deliver an
/// end-to-end verified screenshot. The default is fail-closed.
pub(crate) fn get_app_state_requests_screenshot(agent: &Value) -> Result<bool, CuaError> {
    let normalized = normalize_tool_arguments(TOOL_GET_APP_STATE, agent)?;
    Ok(normalized
        .get("include_screenshot")
        .and_then(Value::as_bool)
        .unwrap_or(true))
}

/// A click with x/y always consumes pixels from a screenshot. Drag always does.
/// Element clicks may use AXPress first, so the sidecar performs the final
/// coordinate-fallback check.
pub(crate) fn coordinate_input_requires_screenshot(
    tool: &str,
    agent: &Value,
) -> Result<bool, CuaError> {
    if tool == TOOL_DRAG {
        return Ok(true);
    }
    if tool != TOOL_CLICK {
        return Ok(false);
    }
    let normalized = normalize_tool_arguments(TOOL_CLICK, agent)?;
    Ok(normalized.get("x").is_some() && normalized.get("y").is_some())
}

/// The model-visible tool list, read from the generated contract so the
/// `inputSchema` the model sees has exactly one author (the generator).
pub fn agent_tools() -> Vec<ToolDefinition> {
    AGENT_TOOLS
        .iter()
        .map(|tool| ToolDefinition {
            name: tool.name.to_string(),
            description: tool.description.to_string(),
            input_schema: tool.input_schema(),
        })
        .collect()
}

/// The internal action table the broker routes by name (schema lives here, not
/// in the model-visible contract).
pub fn action_tools() -> Vec<ToolDefinition> {
    ACTION_TOOL_NAMES
        .iter()
        .map(|name| ToolDefinition {
            name: (*name).to_string(),
            description: action_description(name).to_string(),
            input_schema: action_input_schema(name),
        })
        .collect()
}

/// Look one internal action tool up by the method name a JS `cua.*` call used.
pub fn action_tool(name: &str) -> Option<ToolDefinition> {
    ACTION_TOOL_NAMES.contains(&name).then(|| ToolDefinition {
        name: name.to_string(),
        description: action_description(name).to_string(),
        input_schema: action_input_schema(name),
    })
}

/// True when the generated contract and this module agree on the tool surface.
/// Guards against the two lists drifting after a generator edit.
pub fn contract_matches_tool_table() -> bool {
    AGENT_TOOL_NAMES.as_slice() == CONTRACT_AGENT_TOOL_NAMES
        && ACTION_TOOL_NAMES.as_slice() == crate::contract::ACTION_TOOL_NAMES
        && MODEL_TOOL_NAMES.as_slice() == CONTRACT_AGENT_TOOL_NAMES
}

/// Validate an Agent-facing tool call and convert it into the snake_case shape
/// consumed by `cua-mcp`.
///
/// This function is intentionally strict. The bridge may not silently drop a
/// caller's field, coerce a string into an integer, or guess between coordinate
/// and element modes. Broker-owned checks (client/session ownership, approval,
/// policies, and sidecar health) happen after this conversion.
pub fn normalize_tool_arguments(tool: &str, agent: &Value) -> Result<Value, CuaError> {
    if !is_action_tool(tool) {
        return Err(protocol("tool is not an internal action tool"));
    }
    let object = agent
        .as_object()
        .ok_or_else(|| protocol("arguments must be a JSON object"))?;
    let mut args = Args::new(object.clone());

    let normalized = match tool {
        TOOL_LIST_APPS => normalize_list_apps(&mut args)?,
        TOOL_GET_APP_STATE => normalize_get_app_state(&mut args)?,
        TOOL_CLICK => normalize_click(&mut args)?,
        TOOL_PERFORM_SECONDARY_ACTION => normalize_secondary_action(&mut args)?,
        TOOL_SET_VALUE => normalize_set_value(&mut args)?,
        TOOL_SELECT_TEXT => normalize_select_text(&mut args)?,
        TOOL_SCROLL => normalize_scroll(&mut args)?,
        TOOL_DRAG => normalize_drag(&mut args)?,
        TOOL_PRESS_KEY => normalize_press_key(&mut args)?,
        TOOL_TYPE_TEXT => normalize_type_text(&mut args)?,
        TOOL_PASTE => normalize_paste(&mut args)?,
        TOOL_START_AUDIO_RECORDING => normalize_start_audio_recording(&mut args)?,
        TOOL_STOP_AUDIO_RECORDING => Value::Object(Map::new()),
        _ => unreachable!("is_action_tool checked above"),
    };

    args.finish()?;
    Ok(normalized)
}

fn action_description(name: &str) -> &'static str {
    match name {
        TOOL_LIST_APPS => "List apps and windows visible to Computer Use.",
        TOOL_GET_APP_STATE => {
            "Read one exact app/window state and establish a fresh stateEpoch and snapshotId."
        }
        TOOL_CLICK => {
            "Click an indexed element or a coordinate in the current screenshot snapshot."
        }
        TOOL_PERFORM_SECONDARY_ACTION => {
            "Perform an AX secondary action declared by the target element."
        }
        TOOL_SET_VALUE => "Set the value of a writable AX element.",
        TOOL_SELECT_TEXT => "Select text contained in the latest AX snapshot.",
        TOOL_SCROLL => "Scroll the current window or indexed scrollable element.",
        TOOL_DRAG => "Drag between coordinates in the current screenshot snapshot.",
        TOOL_PRESS_KEY => "Press a parsed key or key combination.",
        TOOL_TYPE_TEXT => "Type text into the current input target.",
        TOOL_PASTE => "Paste text, Markdown, or HTML through the controlled clipboard.",
        TOOL_START_AUDIO_RECORDING => {
            "Start recording computer audio (system audio first, default microphone fallback)."
        }
        TOOL_STOP_AUDIO_RECORDING => "Stop the audio recording and return the written WAV file.",
        _ => "Unknown internal action tool.",
    }
}

fn action_input_schema(name: &str) -> Value {
    match name {
        TOOL_LIST_APPS => object_schema(
            json!({
                "includeInstalled": {
                    "type": "boolean",
                    "description": "Include installed, non-running apps. Defaults to true."
                }
            }),
            &[],
        ),
        TOOL_GET_APP_STATE => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "query": { "type": "string", "minLength": 1 },
                "includeScreenshot": { "type": "boolean", "default": true },
                "disableDiff": { "type": "boolean", "default": false },
                "maxDepth": { "type": "integer", "minimum": 1, "maximum": 200, "default": 40 },
                "maxNodes": { "type": "integer", "minimum": 1, "maximum": 10000, "default": 3000 }
            }),
            &["appBundleId", "windowId"],
        ),
        TOOL_CLICK => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "elementIndex": { "type": "integer", "minimum": 0 },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "clickCount": { "type": "integer", "minimum": 1, "maximum": 3, "default": 1 },
                "mouseButton": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                "key": { "type": "string", "minLength": 1 }
            }),
            &["appBundleId", "windowId", "stateEpoch", "snapshotId"],
        ),
        TOOL_PERFORM_SECONDARY_ACTION => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "elementIndex": { "type": "integer", "minimum": 0 },
                "action": { "type": "string", "minLength": 1 }
            }),
            &[
                "appBundleId",
                "windowId",
                "stateEpoch",
                "snapshotId",
                "elementIndex",
                "action",
            ],
        ),
        TOOL_SET_VALUE => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "elementIndex": { "type": "integer", "minimum": 0 },
                "value": { "type": "string" }
            }),
            &[
                "appBundleId",
                "windowId",
                "stateEpoch",
                "snapshotId",
                "elementIndex",
                "value",
            ],
        ),
        TOOL_SELECT_TEXT => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "elementIndex": { "type": "integer", "minimum": 0 },
                "text": { "type": "string", "minLength": 1 },
                "prefix": { "type": "string" },
                "suffix": { "type": "string" },
                "selection": {
                    "type": "string",
                    "enum": ["text", "cursor_before", "cursor_after"],
                    "default": "text"
                }
            }),
            &[
                "appBundleId",
                "windowId",
                "stateEpoch",
                "snapshotId",
                "elementIndex",
                "text",
            ],
        ),
        TOOL_SCROLL => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "elementIndex": { "type": "integer", "minimum": 0 },
                "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                "pages": { "type": "number", "exclusiveMinimum": 0, "maximum": 100, "default": 1 }
            }),
            &[
                "appBundleId",
                "windowId",
                "stateEpoch",
                "snapshotId",
                "elementIndex",
                "direction",
            ],
        ),
        TOOL_DRAG => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "fromX": { "type": "number" },
                "fromY": { "type": "number" },
                "toX": { "type": "number" },
                "toY": { "type": "number" },
                "key": { "type": "string", "minLength": 1 }
            }),
            &[
                "appBundleId",
                "windowId",
                "stateEpoch",
                "snapshotId",
                "fromX",
                "fromY",
                "toX",
                "toY",
            ],
        ),
        TOOL_PRESS_KEY => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "key": { "type": "string", "minLength": 1 }
            }),
            &["appBundleId", "windowId", "stateEpoch", "snapshotId", "key"],
        ),
        TOOL_TYPE_TEXT => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "text": { "type": "string" }
            }),
            &[
                "appBundleId",
                "windowId",
                "stateEpoch",
                "snapshotId",
                "text",
            ],
        ),
        TOOL_START_AUDIO_RECORDING => object_schema(
            json!({
                "maxDurationMs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 300000,
                    "default": 60000,
                    "description": "Maximum recording duration in milliseconds."
                }
            }),
            &[],
        ),
        TOOL_STOP_AUDIO_RECORDING => object_schema(json!({}), &[]),
        TOOL_PASTE => object_schema(
            json!({
                "appBundleId": bundle_id_schema(),
                "windowId": window_id_schema(),
                "stateEpoch": state_epoch_schema(),
                "snapshotId": snapshot_id_schema(),
                "text": { "type": "string" },
                "format": { "type": "string", "enum": ["text", "markdown", "html"], "default": "text" },
                "elementIndex": { "type": "integer", "minimum": 0 },
                "restoreClipboard": { "type": "boolean", "default": true }
            }),
            &[
                "appBundleId",
                "windowId",
                "stateEpoch",
                "snapshotId",
                "text",
            ],
        ),
        _ => object_schema(json!({}), &[]),
    }
}

fn bundle_id_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "description": "Exact, case-sensitive application bundle identifier."
    })
}

fn window_id_schema() -> Value {
    json!({
        "type": "integer",
        "minimum": 1,
        "maximum": 4294967295u64,
        "description": "CGWindowID as a positive integer."
    })
}

fn state_epoch_schema() -> Value {
    json!({
        "type": "integer",
        "minimum": 1,
        "description": "stateEpoch returned by the latest get_app_state call."
    })
}

fn snapshot_id_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "description": "Opaque snapshotId returned by the latest get_app_state call."
    })
}

fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

struct Args {
    values: Map<String, Value>,
    consumed: BTreeMap<String, ()>,
}

impl Args {
    fn new(values: Map<String, Value>) -> Self {
        Self {
            values,
            consumed: BTreeMap::new(),
        }
    }

    fn required_bundle_id(&mut self) -> Result<String, CuaError> {
        let value = self.required_string("appBundleId")?;
        if value.trim() != value
            || value.is_empty()
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
            || value.contains('/')
        {
            return Err(protocol(
                "appBundleId must be an exact bundle identifier, not an app name or path",
            ));
        }
        Ok(value)
    }

    fn required_window_id(&mut self) -> Result<u64, CuaError> {
        let value = self.required_u64("windowId")?;
        if value == 0 || value > u32::MAX as u64 {
            return Err(protocol("windowId must be an integer in 1...4294967295"));
        }
        Ok(value)
    }

    fn required_state_epoch(&mut self) -> Result<u64, CuaError> {
        let value = self.required_u64("stateEpoch")?;
        if value == 0 {
            return Err(protocol("stateEpoch must be a positive integer"));
        }
        Ok(value)
    }

    fn required_snapshot_id(&mut self) -> Result<String, CuaError> {
        let value = self.required_string("snapshotId")?;
        if value.is_empty() {
            return Err(protocol("snapshotId must not be empty"));
        }
        Ok(value)
    }

    fn required_string(&mut self, key: &str) -> Result<String, CuaError> {
        self.take(key)?;
        self.values
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| protocol(format!("{key} must be a string")))
    }

    fn optional_string(&mut self, key: &str) -> Result<Option<String>, CuaError> {
        if !self.values.contains_key(key) {
            return Ok(None);
        }
        self.take(key)?;
        self.values
            .get(key)
            .and_then(Value::as_str)
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| protocol(format!("{key} must be a string")))
    }

    fn required_u64(&mut self, key: &str) -> Result<u64, CuaError> {
        self.take(key)?;
        self.values
            .get(key)
            .and_then(Value::as_u64)
            .ok_or_else(|| protocol(format!("{key} must be a JSON integer")))
    }

    fn optional_u64(&mut self, key: &str) -> Result<Option<u64>, CuaError> {
        if !self.values.contains_key(key) {
            return Ok(None);
        }
        self.take(key)?;
        self.values
            .get(key)
            .and_then(Value::as_u64)
            .map(Some)
            .ok_or_else(|| protocol(format!("{key} must be a JSON integer")))
    }

    fn optional_bool(&mut self, key: &str) -> Result<Option<bool>, CuaError> {
        if !self.values.contains_key(key) {
            return Ok(None);
        }
        self.take(key)?;
        self.values
            .get(key)
            .and_then(Value::as_bool)
            .map(Some)
            .ok_or_else(|| protocol(format!("{key} must be a boolean")))
    }

    fn optional_number(&mut self, key: &str) -> Result<Option<f64>, CuaError> {
        if !self.values.contains_key(key) {
            return Ok(None);
        }
        self.take(key)?;
        self.values
            .get(key)
            .and_then(Value::as_f64)
            .map(Some)
            .ok_or_else(|| protocol(format!("{key} must be a number")))
    }

    fn take(&mut self, key: &str) -> Result<(), CuaError> {
        if self.consumed.contains_key(key) {
            return Err(protocol(format!("duplicate field {key}")));
        }
        if !self.values.contains_key(key) {
            return Err(protocol(format!("missing required field {key}")));
        }
        self.consumed.insert(key.to_string(), ());
        Ok(())
    }

    fn finish(self) -> Result<(), CuaError> {
        let unknown: Vec<&str> = self
            .values
            .keys()
            .filter(|key| !self.consumed.contains_key(*key))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return Err(protocol(format!(
                "unknown field(s): {}",
                unknown.join(", ")
            )));
        }
        Ok(())
    }
}

fn bound_output(
    app_bundle_id: String,
    window_id: u64,
    state_epoch: u64,
    snapshot_id: String,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("app".to_string(), Value::String(app_bundle_id));
    out.insert("window_id".to_string(), json!(window_id));
    out.insert("state_epoch".to_string(), json!(state_epoch));
    out.insert("snapshot_id".to_string(), Value::String(snapshot_id));
    out
}

fn take_bound(args: &mut Args) -> Result<Map<String, Value>, CuaError> {
    Ok(bound_output(
        args.required_bundle_id()?,
        args.required_window_id()?,
        args.required_state_epoch()?,
        args.required_snapshot_id()?,
    ))
}

fn normalize_list_apps(args: &mut Args) -> Result<Value, CuaError> {
    let include_installed = args.optional_bool("includeInstalled")?.unwrap_or(true);
    Ok(json!({ "include_installed": include_installed }))
}

fn normalize_get_app_state(args: &mut Args) -> Result<Value, CuaError> {
    let app_bundle_id = args.required_bundle_id()?;
    let window_id = args.required_window_id()?;
    let query = args.optional_string("query")?;
    if query.as_deref().is_some_and(str::is_empty) {
        return Err(protocol("query must not be empty when provided"));
    }
    let include_screenshot = args.optional_bool("includeScreenshot")?.unwrap_or(true);
    let disable_diff = args.optional_bool("disableDiff")?.unwrap_or(false);
    let max_depth = args.optional_u64("maxDepth")?.unwrap_or(40);
    let max_nodes = args.optional_u64("maxNodes")?.unwrap_or(3000);
    if !(1..=200).contains(&max_depth) {
        return Err(protocol("maxDepth must be in 1...200"));
    }
    if !(1..=10000).contains(&max_nodes) {
        return Err(protocol("maxNodes must be in 1...10000"));
    }

    let mut out = Map::new();
    out.insert("app".to_string(), Value::String(app_bundle_id));
    out.insert("window_id".to_string(), json!(window_id));
    out.insert("include_screenshot".to_string(), json!(include_screenshot));
    out.insert("disable_diff".to_string(), json!(disable_diff));
    out.insert("max_depth".to_string(), json!(max_depth));
    out.insert("max_nodes".to_string(), json!(max_nodes));
    if let Some(query) = query {
        out.insert("query".to_string(), Value::String(query));
    }
    Ok(Value::Object(out))
}

fn normalize_click(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let element = args.optional_u64("elementIndex")?;
    let x = args.optional_number("x")?;
    let y = args.optional_number("y")?;
    match (element, x, y) {
        (Some(index), None, None) => {
            out.insert("element_index".to_string(), json!(index.to_string()));
        }
        (None, Some(x), Some(y)) => {
            out.insert("x".to_string(), json!(x));
            out.insert("y".to_string(), json!(y));
        }
        (Some(_), _, _) => {
            return Err(protocol(
                "click accepts either elementIndex or x/y, not both",
            ));
        }
        (None, Some(_), None) | (None, None, Some(_)) => {
            return Err(protocol("click requires both x and y"));
        }
        (None, None, None) => {
            return Err(protocol("click requires elementIndex or x/y"));
        }
    }
    let click_count = args.optional_u64("clickCount")?.unwrap_or(1);
    if !(1..=3).contains(&click_count) {
        return Err(protocol("clickCount must be in 1...3"));
    }
    let mouse_button = args
        .optional_string("mouseButton")?
        .unwrap_or_else(|| "left".to_string());
    if !matches!(mouse_button.as_str(), "left" | "right" | "middle") {
        return Err(protocol("mouseButton must be left, right, or middle"));
    }
    let key = args.optional_string("key")?;
    if key.as_deref().is_some_and(str::is_empty) {
        return Err(protocol("key must not be empty when provided"));
    }
    out.insert("click_count".to_string(), json!(click_count));
    out.insert("mouse_button".to_string(), Value::String(mouse_button));
    if let Some(key) = key {
        out.insert("key".to_string(), Value::String(key));
    }
    Ok(Value::Object(out))
}

fn required_element(args: &mut Args) -> Result<u64, CuaError> {
    args.optional_u64("elementIndex")?
        .ok_or_else(|| protocol("missing required field elementIndex"))
}

fn normalize_secondary_action(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let element = required_element(args)?;
    let action = args.required_string("action")?;
    if action.is_empty() {
        return Err(protocol("action must not be empty"));
    }
    out.insert("element_index".to_string(), json!(element.to_string()));
    out.insert("action".to_string(), Value::String(action));
    Ok(Value::Object(out))
}

fn normalize_set_value(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let element = required_element(args)?;
    let value = args.required_string("value")?;
    out.insert("element_index".to_string(), json!(element.to_string()));
    out.insert("value".to_string(), Value::String(value));
    Ok(Value::Object(out))
}

fn normalize_select_text(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let element = required_element(args)?;
    let text = args.required_string("text")?;
    let prefix = args.optional_string("prefix")?;
    let suffix = args.optional_string("suffix")?;
    let selection = args
        .optional_string("selection")?
        .unwrap_or_else(|| "text".to_string());
    if text.is_empty() {
        return Err(protocol("text must not be empty"));
    }
    if !matches!(
        selection.as_str(),
        "text" | "cursor_before" | "cursor_after"
    ) {
        return Err(protocol(
            "selection must be text, cursor_before, or cursor_after",
        ));
    }
    out.insert("element_index".to_string(), json!(element.to_string()));
    out.insert("text".to_string(), Value::String(text));
    out.insert("selection".to_string(), Value::String(selection));
    if let Some(prefix) = prefix {
        out.insert("prefix".to_string(), Value::String(prefix));
    }
    if let Some(suffix) = suffix {
        out.insert("suffix".to_string(), Value::String(suffix));
    }
    Ok(Value::Object(out))
}

fn normalize_scroll(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let element = required_element(args)?;
    let direction = args.required_string("direction")?;
    let pages = args.optional_number("pages")?.unwrap_or(1.0);
    if !matches!(direction.as_str(), "up" | "down" | "left" | "right") {
        return Err(protocol("direction must be up, down, left, or right"));
    }
    if !pages.is_finite() || pages <= 0.0 || pages > 100.0 {
        return Err(protocol("pages must be a finite number in (0, 100]"));
    }
    out.insert("element_index".to_string(), json!(element.to_string()));
    out.insert("direction".to_string(), Value::String(direction));
    out.insert("pages".to_string(), json!(pages));
    Ok(Value::Object(out))
}

fn normalize_drag(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    for agent_key in ["fromX", "fromY", "toX", "toY"] {
        let value = args
            .optional_number(agent_key)?
            .ok_or_else(|| protocol(format!("missing required field {agent_key}")))?;
        if !value.is_finite() {
            return Err(protocol(format!("{agent_key} must be finite")));
        }
        let swift_key = match agent_key {
            "fromX" => "from_x",
            "fromY" => "from_y",
            "toX" => "to_x",
            "toY" => "to_y",
            _ => unreachable!(),
        };
        out.insert(swift_key.to_string(), json!(value));
    }
    let key = args.optional_string("key")?;
    if key.as_deref().is_some_and(str::is_empty) {
        return Err(protocol("key must not be empty when provided"));
    }
    if let Some(key) = key {
        out.insert("key".to_string(), Value::String(key));
    }
    Ok(Value::Object(out))
}

fn normalize_press_key(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let key = args.required_string("key")?;
    if key.is_empty() {
        return Err(protocol("key must not be empty"));
    }
    out.insert("key".to_string(), Value::String(key));
    Ok(Value::Object(out))
}

fn normalize_type_text(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let text = args.required_string("text")?;
    out.insert("text".to_string(), Value::String(text));
    Ok(Value::Object(out))
}

fn normalize_start_audio_recording(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = Map::new();
    if let Some(max_duration_ms) = args.optional_u64("maxDurationMs")? {
        if !(1..=300_000).contains(&max_duration_ms) {
            return Err(protocol("maxDurationMs must be in 1...300000"));
        }
        out.insert("max_duration_ms".to_string(), json!(max_duration_ms));
    }
    Ok(Value::Object(out))
}

fn normalize_paste(args: &mut Args) -> Result<Value, CuaError> {
    let mut out = take_bound(args)?;
    let text = args.required_string("text")?;
    let format = args
        .optional_string("format")?
        .unwrap_or_else(|| "text".to_string());
    let element = args.optional_u64("elementIndex")?;
    let restore_clipboard = args.optional_bool("restoreClipboard")?.unwrap_or(true);
    if !matches!(format.as_str(), "text" | "markdown" | "html") {
        return Err(protocol("format must be text, markdown, or html"));
    }
    out.insert("text".to_string(), Value::String(text));
    out.insert("format".to_string(), Value::String(format));
    out.insert(
        "restore_clipboard".to_string(),
        Value::Bool(restore_clipboard),
    );
    if let Some(element) = element {
        out.insert("element_index".to_string(), json!(element.to_string()));
    }
    Ok(Value::Object(out))
}

fn protocol(message: impl Into<String>) -> CuaError {
    CuaError::new(CuaErrorCode::ProtocolMismatch, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound() -> Value {
        json!({
            "appBundleId": "com.apple.Notes",
            "windowId": 42,
            "stateEpoch": 7,
            "snapshotId": "snapshot-7"
        })
    }

    fn merge(extra: Value) -> Value {
        let mut value = bound();
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        value
    }

    #[test]
    fn agent_tool_list_is_exactly_the_three_code_mode_tools() {
        let tools = agent_tools();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, AGENT_TOOL_NAMES.to_vec());
        assert_eq!(names, MODEL_TOOL_NAMES.to_vec());
        assert_eq!(names, CONTRACT_AGENT_TOOL_NAMES.to_vec());
        assert_eq!(tools.len(), 3);
        assert_eq!(names, vec!["js", "js_reset", "turn_ended"]);
        // The old 11-tool surface must be gone from the model-visible list.
        assert!(ACTION_TOOL_NAMES
            .iter()
            .all(|action| !names.contains(action)));
        assert!(tools.iter().all(|tool| !tool.name.starts_with("cua_")));
        assert!(tools
            .iter()
            .all(|tool| tool.input_schema["additionalProperties"] == Value::Bool(false)));
        assert_eq!(tools[0].input_schema["required"], json!(["code"]));
        assert_eq!(tools[2].input_schema["required"], json!(["hookEventName"]));
    }

    #[test]
    fn internal_action_table_stays_complete_and_routable() {
        let tools = action_tools();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ACTION_TOOL_NAMES.to_vec());
        assert_eq!(tools.len(), 13);
        for name in ACTION_TOOL_NAMES {
            let tool = action_tool(name).unwrap_or_else(|| panic!("missing action tool {name}"));
            assert_eq!(tool.name, name);
            assert_eq!(tool, *tools.iter().find(|tool| tool.name == name).unwrap());
            assert!(is_action_tool(name));
            assert!(is_agent_tool(name));
            assert!(!is_model_tool(name));
        }
        assert!(action_tool("js").is_none());
        assert!(action_tool("cua_stop").is_none());
    }

    #[test]
    fn approval_gate_is_off_for_code_mode_and_on_for_actions() {
        for name in MODEL_TOOL_NAMES {
            assert!(!tool_requires_approval(name), "{name} must not ask");
        }
        assert!(!tool_requires_approval(TOOL_LIST_APPS));
        assert!(tool_requires_approval(TOOL_START_AUDIO_RECORDING));
        // Stopping must never wait for a fresh approval.
        assert!(!tool_requires_approval(TOOL_STOP_AUDIO_RECORDING));
        for name in ACTION_TOOL_NAMES
            .iter()
            .filter(|name| !matches!(**name, TOOL_LIST_APPS | TOOL_STOP_AUDIO_RECORDING))
        {
            assert!(tool_requires_approval(name), "{name} must ask");
        }
    }

    #[test]
    fn tool_tables_match_the_generated_contract() {
        assert!(contract_matches_tool_table());
    }

    #[test]
    fn schemas_mark_exact_bound_context_required() {
        for tool in action_tools().into_iter().filter(|tool| {
            !matches!(
                tool.name.as_str(),
                TOOL_LIST_APPS | TOOL_START_AUDIO_RECORDING | TOOL_STOP_AUDIO_RECORDING
            )
        }) {
            let required = tool.input_schema["required"].as_array().unwrap();
            assert!(required.iter().any(|v| v == "appBundleId"));
            assert!(required.iter().any(|v| v == "windowId"));
            if tool.name != TOOL_GET_APP_STATE {
                assert!(required.iter().any(|v| v == "stateEpoch"));
                assert!(required.iter().any(|v| v == "snapshotId"));
            }
            assert_eq!(
                tool.input_schema["properties"]["windowId"]["type"],
                "integer"
            );
            assert_eq!(
                tool.input_schema["additionalProperties"],
                Value::Bool(false)
            );
        }
    }

    #[test]
    fn get_app_state_converts_to_swift_shape() {
        let normalized = normalize_tool_arguments(
            TOOL_GET_APP_STATE,
            &json!({
                "appBundleId": "com.apple.Notes",
                "windowId": 99,
                "query": "Save",
                "includeScreenshot": false,
                "disableDiff": true,
                "maxDepth": 12,
                "maxNodes": 500
            }),
        )
        .unwrap();
        assert_eq!(normalized["app"], "com.apple.Notes");
        assert_eq!(normalized["window_id"], 99);
        assert_eq!(normalized["include_screenshot"], false);
        assert_eq!(normalized["disable_diff"], true);
        assert_eq!(normalized["max_depth"], 12);
        assert_eq!(normalized["max_nodes"], 500);
        assert_eq!(normalized["query"], "Save");
    }

    #[test]
    fn get_app_state_default_remains_schema_compatible_but_requests_screenshot() {
        let state = action_tools()
            .into_iter()
            .find(|tool| tool.name == TOOL_GET_APP_STATE)
            .expect("get_app_state schema");
        assert_eq!(
            state.input_schema["properties"]["includeScreenshot"]["default"],
            true
        );

        let arguments = json!({
            "appBundleId": "com.apple.Notes",
            "windowId": 99
        });
        let normalized = normalize_tool_arguments(TOOL_GET_APP_STATE, &arguments).unwrap();
        assert_eq!(normalized["include_screenshot"], true);
        assert!(get_app_state_requests_screenshot(&arguments).unwrap());
    }

    #[test]
    fn coordinate_preflight_distinguishes_click_and_drag_paths() {
        let element_click = merge(json!({"elementIndex": 3}));
        assert!(!coordinate_input_requires_screenshot(TOOL_CLICK, &element_click).unwrap());

        let coordinate_click = merge(json!({"x": 10.5, "y": 20}));
        assert!(coordinate_input_requires_screenshot(TOOL_CLICK, &coordinate_click).unwrap());

        let drag = merge(json!({
            "fromX": 1.0,
            "fromY": 2.0,
            "toX": 3.0,
            "toY": 4.0
        }));
        assert!(coordinate_input_requires_screenshot(TOOL_DRAG, &drag).unwrap());
        assert!(!coordinate_input_requires_screenshot(
            TOOL_TYPE_TEXT,
            &merge(json!({"text": "x"}))
        )
        .unwrap());
    }

    #[test]
    fn click_requires_one_exact_target_mode() {
        let element = normalize_tool_arguments(
            TOOL_CLICK,
            &merge(json!({"elementIndex": 3, "clickCount": 2})),
        )
        .unwrap();
        assert_eq!(element["element_index"], "3");
        assert_eq!(element["click_count"], 2);

        let coords =
            normalize_tool_arguments(TOOL_CLICK, &merge(json!({"x": 10.5, "y": 20}))).unwrap();
        assert_eq!(coords["x"], 10.5);
        assert_eq!(coords["y"], 20.0);

        let both = normalize_tool_arguments(
            TOOL_CLICK,
            &merge(json!({"elementIndex": 3, "x": 10, "y": 20})),
        )
        .unwrap_err();
        assert_eq!(both.code, CuaErrorCode::ProtocolMismatch);
        assert!(both.message.contains("not both"));

        let neither = normalize_tool_arguments(TOOL_CLICK, &bound()).unwrap_err();
        assert!(neither.message.contains("requires elementIndex or x/y"));
    }

    #[test]
    fn exact_app_and_window_types_are_not_coerced() {
        let string_window = normalize_tool_arguments(
            TOOL_CLICK,
            &merge(json!({"windowId": "42", "elementIndex": 1})),
        )
        .unwrap_err();
        assert!(string_window.message.contains("windowId"));

        let float_window = normalize_tool_arguments(
            TOOL_CLICK,
            &merge(json!({"windowId": 42.5, "elementIndex": 1})),
        )
        .unwrap_err();
        assert!(float_window.message.contains("windowId"));

        let path_app = normalize_tool_arguments(
            TOOL_CLICK,
            &merge(json!({"appBundleId": "/Applications/Notes.app", "elementIndex": 1})),
        )
        .unwrap_err();
        assert!(path_app.message.contains("not an app name or path"));
    }

    #[test]
    fn missing_epoch_and_unknown_fields_are_rejected() {
        let missing_epoch = normalize_tool_arguments(
            TOOL_TYPE_TEXT,
            &json!({
                "appBundleId": "com.apple.Notes",
                "windowId": 42,
                "snapshotId": "snapshot-7",
                "text": "hello"
            }),
        )
        .unwrap_err();
        assert!(missing_epoch.message.contains("stateEpoch"));

        let unknown = normalize_tool_arguments(
            TOOL_TYPE_TEXT,
            &merge(json!({"text": "hello", "app": "Notes"})),
        )
        .unwrap_err();
        assert!(unknown.message.contains("unknown field"));
    }

    #[test]
    fn drag_and_scroll_match_swift_tool_shape() {
        let drag = normalize_tool_arguments(
            TOOL_DRAG,
            &merge(json!({
                "fromX": 1.0,
                "fromY": 2.0,
                "toX": 3.0,
                "toY": 4.0
            })),
        )
        .unwrap();
        assert_eq!(drag["from_x"], 1.0);
        assert_eq!(drag["from_y"], 2.0);
        assert_eq!(drag["to_x"], 3.0);
        assert_eq!(drag["to_y"], 4.0);

        let scroll = normalize_tool_arguments(
            TOOL_SCROLL,
            &merge(json!({"elementIndex": 8, "direction": "down"})),
        )
        .unwrap();
        assert_eq!(scroll["element_index"], "8");
        assert_eq!(scroll["direction"], "down");
        assert_eq!(scroll["pages"], 1.0);
    }

    #[test]
    fn audio_tools_are_in_the_action_table_and_map_to_swift_names() {
        for name in [TOOL_START_AUDIO_RECORDING, TOOL_STOP_AUDIO_RECORDING] {
            assert!(ACTION_TOOL_NAMES.contains(&name));
            assert!(is_action_tool(name));
            assert!(action_tool(name).is_some());
        }

        let start = normalize_tool_arguments(
            TOOL_START_AUDIO_RECORDING,
            &json!({ "maxDurationMs": 60000 }),
        )
        .unwrap();
        assert_eq!(start["max_duration_ms"], 60000);

        let defaulted = normalize_tool_arguments(TOOL_START_AUDIO_RECORDING, &json!({})).unwrap();
        assert_eq!(defaulted, json!({}));

        let out_of_range = normalize_tool_arguments(
            TOOL_START_AUDIO_RECORDING,
            &json!({ "maxDurationMs": 300001 }),
        )
        .unwrap_err();
        assert_eq!(out_of_range.code, CuaErrorCode::ProtocolMismatch);

        let unknown =
            normalize_tool_arguments(TOOL_START_AUDIO_RECORDING, &json!({ "maxDuration": 1000 }))
                .unwrap_err();
        assert!(unknown.message.contains("unknown field"));

        let stop = normalize_tool_arguments(TOOL_STOP_AUDIO_RECORDING, &json!({})).unwrap();
        assert_eq!(stop, json!({}));
    }

    #[test]
    fn paste_keeps_real_swift_options() {
        let paste = normalize_tool_arguments(
            TOOL_PASTE,
            &merge(json!({
                "text": "**hello**",
                "format": "markdown",
                "elementIndex": 4,
                "restoreClipboard": false
            })),
        )
        .unwrap();
        assert_eq!(paste["format"], "markdown");
        assert_eq!(paste["element_index"], "4");
        assert_eq!(paste["restore_clipboard"], false);
    }
}
