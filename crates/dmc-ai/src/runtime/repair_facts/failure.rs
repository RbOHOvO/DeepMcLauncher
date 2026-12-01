//! Extract bounded evidence and stable argument digests for failed or inconclusive repairs.

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::diary::ToolResultStatus;
use crate::tools::{canonical_json, is_canonical_json};

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct FailedAttempt {
    clone_id: Option<String>,
    pub(super) trial_id: Option<String>,
    pub(super) run_id: Option<String>,
    tool: String,
    pub(super) args_digest: String,
    pub(super) outcome_code: String,
    pub(super) evidence_signature: Option<String>,
    artifact_id: Option<String>,
}

impl FailedAttempt {
    pub(super) fn from_result(
        name: &str,
        args: &Value,
        status: &ToolResultStatus,
        content: &Value,
        artifact_id: Option<&str>,
    ) -> Option<Self> {
        let receipt = &content["receipt"];
        let observation = if name == "mod.bisect" && args["action"] == "status" {
            &content["current_trial"]["observation"]
        } else {
            &receipt["observation"]
        };
        let outcome = failure_outcome(name, args, status, content)?;
        let text = |value: &Value| {
            value
                .as_str()
                .map(|s| s.chars().take(160).collect::<String>())
        };
        Some(Self {
            clone_id: text(&args["clone_id"]).or_else(|| text(&content["clone_id"])),
            trial_id: text(&args["trial_id"]).or_else(|| text(&observation["trial_id"])),
            run_id: text(&args["trial_run_id"])
                .or_else(|| text(&args["run_id"]))
                .or_else(|| text(&observation["run_id"])),
            tool: name.chars().take(128).collect(),
            args_digest: args_digest(args),
            outcome_code: outcome.chars().take(128).collect(),
            evidence_signature: text(&observation["evidence_signature"]),
            artifact_id: artifact_id.map(str::to_owned),
        })
    }
}

fn failure_outcome(
    name: &str,
    args: &Value,
    status: &ToolResultStatus,
    content: &Value,
) -> Option<String> {
    if *status != ToolResultStatus::Ok {
        let code = content["error"]["code"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| json!(status).as_str().unwrap_or("ERROR").to_owned());
        return Some(code);
    }
    let observed = match name {
        "mod.bisect" if args["action"] == "record" => content["receipt"]["outcome"].as_str(),
        "mod.bisect" if args["action"] == "status" => {
            content["current_trial"]["observed_outcome"].as_str()
        }
        "mc.stop" | "mc.launch" => content["observed_outcome"].as_str(),
        _ => None,
    };
    observed
        .filter(|code| matches!(*code, "reproduced" | "inconclusive"))
        .map(str::to_owned)
}

fn args_digest(args: &Value) -> String {
    let serialized = if is_canonical_json(args) {
        args.to_string()
    } else {
        canonical_json(args.clone()).to_string()
    };
    let digest = Sha256::digest(serialized.as_bytes());
    hex::encode(digest)
}
