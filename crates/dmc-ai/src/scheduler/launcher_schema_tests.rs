//! Check that launcher discovery and dispatch agree with the session's built-in vocabulary.

use super::{direct_tool_redirect, launcher_schema_payload, FrozenTools};
use crate::{scheduler::policy::validate_launcher_command, tools::BuiltinCatalogVersion};
use serde_json::json;

#[test]
fn revision_specific_discovery_preserves_direct_gates() {
    let old = FrozenTools::build_default();
    let current = FrozenTools::for_version(BuiltinCatalogVersion::V2);
    let old_all = launcher_schema_payload(&old, &json!({})).unwrap();
    let new_all = launcher_schema_payload(&current, &json!({})).unwrap();
    for command in ["mc.preflight", "mod.bisect"] {
        let tool = direct_tool_redirect(command).unwrap();
        assert!(validate_launcher_command(&old, command).is_err());
        assert!(validate_launcher_command(&current, command).is_err());
        assert!(old_all["commands"].get(command).is_none());
        assert!(launcher_schema_payload(&old, &json!({"command":command})).is_err());
        assert!(new_all["commands"][command]
            .as_str()
            .unwrap()
            .contains(tool));
        let entry = launcher_schema_payload(&current, &json!({"command":command})).unwrap();
        assert_eq!(entry["direct_tool"], tool);
        assert_eq!(
            entry["schema"]["params_schema"],
            *current.parameters(tool).unwrap()
        );
    }
}
