//! Lossless session-setting wire types.

use serde::{Deserialize, Serialize};

use crate::usage::ModelSelection;

/// The settings that can be frozen into a queued operation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSettingsConfiguration {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_preset: Option<String>,
}

/// The authoritative current settings view returned to a phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSettingsView {
    pub configuration: SessionSettingsConfiguration,
    /// An opaque lossless revision, never parsed as a JSON number.
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_generation: Option<String>,
}
