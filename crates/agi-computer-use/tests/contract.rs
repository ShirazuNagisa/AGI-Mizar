use agi_computer_use::contract;
use serde_json::Value;

// Intentional contract changes must update this literal together with the
// regenerated artifacts: `node scripts/generate-cua-contract.mjs --write`.
const EXPECTED_FINGERPRINT: &str =
    "sha256:e69c528d473221d9683a80c6614bda4163e3dd5e9240b9099afd4e1d399d60c6";

#[test]
fn fingerprint_is_exact_and_schema_has_no_version() {
    assert_eq!(contract::PROTOCOL_FINGERPRINT, EXPECTED_FINGERPRINT);

    let source: Value = serde_json::from_str(include_str!("../cua-contract.json")).unwrap();
    assert_eq!(source["protocolFingerprint"], EXPECTED_FINGERPRINT);
    assert!(source["schema"].get("version").is_none());
}

#[test]
fn bridge_and_sidecar_capabilities_are_separate_sorted_and_required() {
    let mut bridge = contract::BRIDGE_CAPABILITIES.to_vec();
    bridge.sort_unstable();
    bridge.dedup();
    assert_eq!(contract::BRIDGE_CAPABILITIES, bridge);
    assert_eq!(
        contract::BRIDGE_CAPABILITIES,
        &["cancel", "original-result"]
    );

    let mut sidecar = contract::SIDECAR_CAPABILITIES.to_vec();
    sidecar.sort_unstable();
    sidecar.dedup();
    assert_eq!(contract::SIDECAR_CAPABILITIES, sidecar);
    assert_eq!(
        contract::SIDECAR_CAPABILITIES,
        &["approved-window-binding", "stdio-mcp"]
    );

    assert_eq!(
        contract::missing_capabilities(
            contract::BRIDGE_CAPABILITIES,
            &[" CANCEL ", "original-result"]
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        contract::missing_capabilities(contract::BRIDGE_CAPABILITIES, &["cancel"]),
        vec!["original-result".to_string()]
    );
    assert_eq!(
        contract::validate_sidecar_peer(
            Some(contract::PROTOCOL_FINGERPRINT),
            contract::SIDECAR_CAPABILITIES
        ),
        Ok(())
    );
}

#[test]
fn fingerprint_errors_are_typed() {
    assert_eq!(
        contract::validate_bridge_peer(None, contract::BRIDGE_CAPABILITIES),
        Err(contract::ContractError::MissingFingerprint)
    );

    let wrong = "sha256:wrong";
    assert_eq!(
        contract::validate_bridge_peer(Some(wrong), contract::BRIDGE_CAPABILITIES),
        Err(contract::ContractError::FingerprintMismatch {
            expected: contract::PROTOCOL_FINGERPRINT.to_string(),
            actual: wrong.to_string(),
        })
    );
}

#[test]
fn tool_order_and_snapshot_kinds_match_the_contract() {
    assert_eq!(
        contract::AGENT_TOOL_NAMES,
        &["js", "js_reset", "turn_ended"]
    );
    assert_eq!(
        contract::ACTION_TOOL_NAMES,
        &[
            "list_apps",
            "get_app_state",
            "click",
            "perform_secondary_action",
            "set_value",
            "select_text",
            "scroll",
            "drag",
            "press_key",
            "type_text",
            "paste",
            "start_audio_recording",
            "stop_audio_recording",
        ]
    );
    assert_eq!(
        contract::TAGGED_SNAPSHOT_KINDS,
        &["appState", "frame", "brokerSnapshot"]
    );
}

#[test]
fn audio_action_tools_are_advertised_with_the_expected_approval_flags() {
    assert!(contract::ACTION_TOOL_NAMES.contains(&"start_audio_recording"));
    assert!(contract::ACTION_TOOL_NAMES.contains(&"stop_audio_recording"));

    let source: Value = serde_json::from_str(include_str!("../cua-contract.json")).unwrap();
    let actions = source["schema"]["actionTools"].as_array().unwrap();
    let start = actions
        .iter()
        .find(|tool| tool["name"] == "start_audio_recording")
        .expect("start_audio_recording is in the action table");
    assert_eq!(start["requiresApproval"], true);
    let stop = actions
        .iter()
        .find(|tool| tool["name"] == "stop_audio_recording")
        .expect("stop_audio_recording is in the action table");
    assert_eq!(stop["requiresApproval"], false);
}

#[test]
fn generated_tool_schemas_are_the_model_visible_surface() {
    assert_eq!(contract::AGENT_TOOLS.len(), 3);
    for tool in contract::AGENT_TOOLS {
        assert!(contract::AGENT_TOOL_NAMES.contains(&tool.name));
        assert!(!tool.requires_approval, "{} must not ask", tool.name);
        let schema = tool.input_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema["properties"].is_object());
    }

    let js = contract::AGENT_TOOLS
        .iter()
        .find(|tool| tool.name == "js")
        .expect("js is model visible");
    assert_eq!(js.input_schema()["required"], serde_json::json!(["code"]));
    assert_eq!(js.input_schema()["properties"]["code"]["type"], "string");

    let reset = contract::AGENT_TOOLS
        .iter()
        .find(|tool| tool.name == "js_reset")
        .expect("js_reset is model visible");
    assert_eq!(reset.input_schema()["required"], serde_json::json!([]));

    let turn_ended = contract::AGENT_TOOLS
        .iter()
        .find(|tool| tool.name == "turn_ended")
        .expect("turn_ended is model visible");
    assert_eq!(
        turn_ended.input_schema()["required"],
        serde_json::json!(["hookEventName"])
    );
}

#[test]
fn error_codes_in_the_contract_match_the_rust_enum() {
    assert_eq!(contract::ERROR_CODES.len(), 15);
    for code in contract::ERROR_CODES {
        let parsed: agi_computer_use::error::CuaErrorCode =
            serde_json::from_value(serde_json::json!(code)).unwrap();
        assert_eq!(parsed.as_str(), *code);
    }
    for code in agi_computer_use::error::CuaErrorCode::ALL {
        assert!(contract::ERROR_CODES.contains(&code.as_str()));
    }
}

#[test]
fn golden_vectors_cover_advertised_capabilities_and_snapshots() {
    let source: Value = serde_json::from_str(include_str!("../cua-contract.json")).unwrap();
    let schema = &source["schema"];
    let vectors = &source["goldenVectors"];

    assert_eq!(
        vectors["toolOrdering"],
        serde_json::to_value(
            schema["agentTools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].clone())
                .collect::<Vec<_>>()
        )
        .unwrap()
    );
    assert_eq!(vectors["snapshotKinds"], schema["taggedSnapshots"]["kinds"]);
    for kind in contract::TAGGED_SNAPSHOT_KINDS {
        assert!(vectors.as_object().unwrap().contains_key(*kind));
    }

    let normalization = &vectors["capabilityNormalization"];
    assert_eq!(
        normalization["bridgeNormalized"],
        serde_json::to_value(contract::BRIDGE_CAPABILITIES).unwrap()
    );
    assert_eq!(
        normalization["sidecarNormalized"],
        serde_json::to_value(contract::SIDECAR_CAPABILITIES).unwrap()
    );
    assert_eq!(
        normalization["bridgeMissing"],
        serde_json::to_value(contract::missing_capabilities(
            contract::BRIDGE_CAPABILITIES,
            &normalization["bridgeMissingInput"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect::<Vec<_>>()
        ))
        .unwrap()
    );
    assert_eq!(
        normalization["sidecarMissing"],
        serde_json::to_value(contract::missing_capabilities(
            contract::SIDECAR_CAPABILITIES,
            &normalization["sidecarMissingInput"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect::<Vec<_>>()
        ))
        .unwrap()
    );

    for target in schema["capabilities"]["targets"].as_array().unwrap() {
        assert_eq!(target["advertised"], false);
        assert!(!contract::BRIDGE_CAPABILITIES.contains(&target["name"].as_str().unwrap()));
        assert!(!contract::SIDECAR_CAPABILITIES.contains(&target["name"].as_str().unwrap()));
    }
    assert_eq!(
        schema["sidecarStdio"]["approvedWindowBinding"]["requiredToolFields"],
        serde_json::json!(["app", "window_id", "state_epoch", "snapshot_id"])
    );
    assert_eq!(
        schema["sidecarStdio"]["approvedWindowBinding"]["getAppStateFields"],
        serde_json::json!(["app", "window_id"])
    );
    assert_eq!(schema["sidecarStdio"]["toolArgumentNaming"], "snake_case");

    assert_eq!(
        vectors["contractErrors"]["wrongFingerprint"]["expected"]["expected"],
        contract::PROTOCOL_FINGERPRINT
    );
    assert_eq!(
        vectors["contractErrors"]["missingFingerprint"]["expected"]["kind"],
        "MissingFingerprint"
    );
}

#[test]
fn generated_swift_contains_only_runtime_contract_constants() {
    let swift =
        include_str!("../../../computer-use-kernel/Sources/CUACore/MCP/GeneratedCUAContract.swift");
    assert!(swift.contains(&format!(
        "public static let protocolFingerprint = \"{}\"",
        contract::PROTOCOL_FINGERPRINT
    )));
    assert!(!swift.contains("canonicalSchemaJSON"));
    for capability in contract::BRIDGE_CAPABILITIES
        .iter()
        .chain(contract::SIDECAR_CAPABILITIES)
    {
        assert!(swift.contains(&format!("\"{capability}\"")));
    }
    for tool in contract::AGENT_TOOL_NAMES {
        assert!(swift.contains(&format!("\"{tool}\"")));
    }
}
