use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct HassRegistryEntity {
    pub area_id: Option<String>,
    pub categories: HashMap<String, Value>,
    pub config_entry_id: Option<String>,
    pub config_subentry_id: Option<String>,
    pub created_at: f64,
    pub device_id: Option<String>,
    pub disabled_by: Option<String>,
    pub entity_category: Option<String>,
    pub entity_id: String,
    /// Removed from the payload by recent Home Assistant versions, `false`
    /// when absent.
    #[serde(default)]
    pub has_entity_name: bool,
    pub hidden_by: Option<String>,
    pub icon: Option<String>,
    pub id: String,
    pub labels: Vec<String>,
    pub modified_at: f64,
    pub name: Option<String>,
    pub options: HashMap<String, Value>,
    pub original_name: Option<String>,
    pub platform: String,
    pub translation_key: Option<String>,
    pub unique_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry as sent by Home Assistant 2026.11, without `has_entity_name`.
    #[test]
    fn deserializes_current_home_assistant_payload() {
        let entity: HassRegistryEntity = serde_json::from_str(
            r#"{
                "area_id": null, "categories": {}, "config_entry_id": null,
                "config_subentry_id": null, "created_at": 1795844263.043143,
                "device_id": null, "disabled_by": null, "entity_category": null,
                "entity_id": "input_boolean.hass_rs_test", "hidden_by": null,
                "icon": null, "id": "6287069ae324215455e25dd0d3035f0a", "labels": [],
                "modified_at": 1795844263.502846, "name": null, "next_name_part": null,
                "options": {"conversation": {"should_expose": false}},
                "original_name": "hass-rs test switch", "platform": "input_boolean",
                "translation_key": null, "unique_id": "hass_rs_test"
            }"#,
        )
        .unwrap();
        assert_eq!(entity.entity_id, "input_boolean.hass_rs_test");
        assert!(!entity.has_entity_name);
    }
}
