//! V2-only schemas for offline preflight and branch-owned bisection.

use serde_json::{json, Value};

use super::definitions::{count, schema, string};

pub(super) fn definitions() -> Vec<(&'static str, (&'static str, Value))> {
    let mut preflight = schema(
        &[
            ("instance_id", string("正式版本 ID")),
            ("clone_id", string("隔离副本 ID")),
            ("run_id", string("可选，同一目标的运行记录 ID")),
        ],
        &[],
    );
    preflight["oneOf"] = json!([{"required":["instance_id"]},{"required":["clone_id"]}]);
    let paths = json!({"type":"array","items":{"type":"string"},"description":"已盘点的外层 mods/*.jar 相对路径"});
    let mut bisect = schema(
        &[
            (
                "action",
                json!({"type":"string","enum":["start","record","status","reset"]}),
            ),
            ("clone_id", string("本会话分支创建的副本 ID")),
            ("baseline_run_id", string("已退出并复现问题的基线运行 ID")),
            ("suspect_paths", paths.clone()),
            ("pin_paths", paths),
            ("campaign_id", string("当前二分任务 ID")),
            ("expected_revision", count(0, "预期任务修订号")),
            ("trial_id", string("当前试验 ID")),
            ("trial_run_id", string("本次试验已退出的运行 ID")),
        ],
        &["action", "clone_id"],
    );
    bisect["oneOf"] = json!([
        action(
            "start",
            &["baseline_run_id"],
            &["suspect_paths", "pin_paths"]
        ),
        action(
            "record",
            &[
                "campaign_id",
                "expected_revision",
                "trial_id",
                "trial_run_id"
            ],
            &[]
        ),
        action("status", &[], &[]),
        action("reset", &["campaign_id", "expected_revision"], &[]),
    ]);
    vec![
        (
            "mc.preflight",
            (
                "离线检查指定版本或副本的渲染器、Java、堆、模组与日志证据。",
                preflight,
            ),
        ),
        (
            "mod.bisect",
            (
                "在分支拥有的隔离副本中二分定位模组问题。status 只读，其余动作只修改副本。",
                bisect,
            ),
        ),
    ]
}

fn action(name: &str, required: &[&str], optional: &[&str]) -> Value {
    let mut properties = json!({"action":{"const":name},"clone_id":{}});
    for key in required.iter().chain(optional) {
        properties[*key] = json!({});
    }
    json!({"properties":properties,"required":required,"additionalProperties":false})
}
