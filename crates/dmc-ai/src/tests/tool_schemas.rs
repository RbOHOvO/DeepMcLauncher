//! 验证所有冻结定义共享、确定性前缀字节及新增启动器工具参数的边界校验。

use super::*;
use crate::prompt::{HostSummary, Prompt};
use dmc_core::security::Redactor;
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn cached_schemas_stay_byte_stable_and_reject_invalid_calls() {
    let first = FrozenTools::build_default();
    let second = FrozenTools::build_default();
    assert!(Arc::ptr_eq(&first.tools_json, &second.tools_json));
    assert_eq!(
        Sha256::digest(&first.tools_json),
        Sha256::digest(&second.tools_json)
    );
    let tools: Vec<Value> = serde_json::from_slice(&first.tools_json).unwrap();
    assert_eq!(tools.len(), 35);
    for tool in &tools {
        let function = &tool["function"];
        let name = function["name"].as_str().unwrap();
        let schema = first.parameters(name).unwrap();
        assert_eq!(schema, &function["parameters"]);
        assert!(std::ptr::eq(schema, second.parameters(name).unwrap()));
    }

    let prompt_a = Prompt::new(
        first.clone(),
        &HostSummary {
            os: "test".into(),
            chip: "test".into(),
            memory_mib: 4096,
        },
        None,
        None,
        &Redactor::with_home(""),
    )
    .unwrap();
    let prompt_b = Prompt::new(
        second,
        &HostSummary {
            os: "other".into(),
            chip: "other".into(),
            memory_mib: 16384,
        },
        None,
        None,
        &Redactor::with_home(""),
    )
    .unwrap();
    assert_eq!(
        Sha256::digest(prompt_a.layer1_prefix_bytes()),
        Sha256::digest(prompt_b.layer1_prefix_bytes())
    );

    assert!(validate(&first, "host__shell", &json!({})).is_err());
    assert!(validate(&first, "instance__list", &json!({"extra": true})).is_err());
    assert!(validate(&first, "jar__inspect", &json!({})).is_err());
    assert!(validate(
        &first,
        "jar__inspect",
        &json!({"instance_id":"a","clone_id":"b"})
    )
    .is_err());
    assert!(validate(&first, "jar__inspect", &json!({"instance_id":"a"})).is_ok());
    assert!(validate(&first, "jar__inspect", &json!({"clone_id":"b"})).is_ok());

    // 新增启动器全能力工具与 CurseForge 项目 ID 校验
    assert!(validate(
        &first,
        "content__search",
        &json!({"query": "hammer", "mc_version": "1.21.1", "loader": "neoforge", "project_type": "modpack", "source": "all"})
    )
    .is_ok());
    assert!(validate(
        &first,
        "content__install",
        &json!({"content_kind": "modpack", "project_id_or_slug": "GQlpR4Kw", "name": "Hammer 1.21.1", "install_core": true})
    )
    .is_ok());
    assert!(validate(
        &first,
        "mod__install",
        &json!({"instance_id": "inst_1", "provider": "curseforge", "project_id": "cf:123456", "version_id": "7890"})
    )
    .is_ok());
    assert!(validate(
        &first,
        "instance__create",
        &json!({"id": "nf_1211", "name": "1.21.1 NeoForge", "mc_version": "1.21.1", "loader": "neoforge", "loader_version": "21.1.90"})
    )
    .is_ok());
    assert!(validate(&first, "launcher__schema", &json!({"prefix": "java."})).is_ok());
    assert!(validate(
        &first,
        "launcher__invoke",
        &json!({"command": "java.list", "params": {}})
    )
    .is_ok());
    assert!(validate(
        &first,
        "launcher__invoke",
        &json!({"command": "java.list", "params": "not-an-object"})
    )
    .is_err());

    // crash.analyze 接受 run_id / instance_id / clone_id 之一，并拒绝空或重复指定
    assert!(validate(&first, "crash__analyze", &json!({"run_id": "run_1"})).is_ok());
    assert!(validate(&first, "crash__analyze", &json!({"instance_id": "inst_1"})).is_ok());
    assert!(validate(&first, "crash__analyze", &json!({"clone_id": "cln_1"})).is_ok());
    assert!(validate(&first, "crash__analyze", &json!({})).is_err());
    assert!(validate(
        &first,
        "crash__analyze",
        &json!({"run_id": "run_1", "instance_id": "inst_1"})
    )
    .is_err());
    assert!(validate(
        &first,
        "crash__analyze",
        &json!({"instance_id": "inst_1", "clone_id": "cln_1"})
    )
    .is_err());
}

#[test]
fn safe_downloads_and_empty_create_hooks_auto_approve_while_risks_stay_gated() {
    use crate::scheduler::policy::is_safe_non_destructive_command;

    for (cmd, params) in [
        ("content.install", json!({})),
        ("mc.install_instance", json!({})),
        ("mc.change_loader", json!({})),
        ("mc.verify_instance", json!({})),
        ("java.install", json!({})),
        ("mod.install_missing_deps", json!({})),
        ("mod.batch_update", json!({})),
        (
            "instance.import_url",
            json!({"url": "https://example.com/a.mrpack"}),
        ),
        (
            "system.open_url",
            json!({"url": "https://pan.quark.cn/s/demo"}),
        ),
        ("saves.backup", json!({})),
        ("snapshot.create", json!({})),
        (
            "instance.create",
            json!({"id": "a", "name": "A", "mc_version": "1.21.1"}),
        ),
        (
            "instance.create",
            json!({"id": "a", "name": "A", "mc_version": "1.21.1", "hooks": {}}),
        ),
        (
            "instance.create",
            json!({"id": "a", "name": "A", "mc_version": "1.21.1", "hooks": {"pre_launch": "", "post_exit": ""}}),
        ),
        (
            "instance.update",
            json!({"instance_id": "a", "runtime": {"max_memory_mb": 4096}}),
        ),
    ] {
        assert!(
            is_safe_non_destructive_command(cmd, &params),
            "{cmd} with {params} should auto-approve"
        );
    }
    for (cmd, params) in [
        (
            "instance.create",
            json!({"id": "a", "hooks": {"pre_launch": "echo hi"}}),
        ),
        (
            "instance.create",
            json!({"id": "a", "runtime": {"extra_jvm_args": ["-XX:+UseZGC"]}}),
        ),
        (
            "instance.create",
            json!({"id": "a", "runtime": {"java_mode": "custom", "java_path": "/bin/java"}}),
        ),
        (
            "instance.update",
            json!({"instance_id": "a", "hooks": {"pre_launch": "echo hi"}}),
        ),
        ("instance.update", json!({"instance_id": "a", "hooks": {}})),
        (
            "instance.update",
            json!({"instance_id": "a", "runtime": {"extra_jvm_args": ["-XX:+UseZGC"]}}),
        ),
        ("snapshot.rollback", json!({})),
        ("snapshot.delete", json!({})),
        ("trash.evict", json!({})),
        ("config.update", json!({})),
        ("auth.remove", json!({})),
        ("auth.create_offline", json!({})),
    ] {
        assert!(
            !is_safe_non_destructive_command(cmd, &params),
            "{cmd} with {params} must still require L2"
        );
    }
}

#[test]
fn finalize_formal_core_result_handles_import_local_and_noop_mutations() {
    use crate::scheduler::execute_core::finalize_formal_core_result;

    // 1. content.import_local 显式中断正式实例快捷撤回锚点
    let imported = finalize_formal_core_result(
        "content.import_local",
        "inst_1",
        None,
        json!({"imported": ["a.jar"], "mutation_rev": 2}),
    );
    assert!(imported.mutation.is_none());
    assert_eq!(imported.interrupted_instance.as_deref(), Some("inst_1"));

    // 2. content.install / mod.batch_update / mod.install_missing_deps 无变更不中断撤回
    let noop_payload = json!({
        "mutation_rev": 3,
        "pre_snapshot_id": null,
        "changed_paths": [],
        "before_fingerprints": {},
        "after_fingerprints": {}
    });
    for cmd in [
        "content.install",
        "mod.batch_update",
        "mod.install_missing_deps",
    ] {
        let res = finalize_formal_core_result(cmd, "inst_1", None, noop_payload.clone());
        assert!(res.mutation.is_none(), "{cmd} noop should have no receipt");
        assert!(
            res.interrupted_instance.is_none(),
            "{cmd} noop must not interrupt undo tracker"
        );
    }

    // 3. content.install 返回 BBSMC 网盘手动指引也不中断撤回
    let manual = finalize_formal_core_result(
        "content.install",
        "inst_1",
        None,
        json!({"installed": false, "requires_manual_download": true}),
    );
    assert!(manual.mutation.is_none());
    assert!(manual.interrupted_instance.is_none());
}

#[test]
fn compact_tool_output_strips_icons_hashes_and_long_arrays_for_ai() {
    use crate::scheduler::execute_compact::compact_tool_output_for_ai;

    let search = compact_tool_output_for_ai(
        "content.search",
        json!({
            "hits": [{
                "project_id": "sUOam6sY",
                "slug": "doomsday-catastrophe",
                "title": "末日灾变",
                "description": "a".repeat(200),
                "icon_url": "https://cdn.modrinth.com/icon.png",
                "display_categories": ["adventure", "zombie"],
                "versions": ["1.16.5", "1.17.1", "1.18.2", "1.19.2", "1.19.4", "1.20.1", "1.20.4", "1.21.1"],
                "source": "modrinth",
                "allow_distribution": true
            }],
            "local_hits": [],
            "total_hits": 1
        }),
    );
    let hit = &search["hits"][0];
    assert!(hit.get("icon_url").is_none());
    assert!(hit.get("display_categories").is_none());
    assert_eq!(hit["versions"].as_array().unwrap().len(), 6);
    assert!(hit["description"].as_str().unwrap().ends_with('…'));

    let many_versions: Vec<_> = (0..30)
        .map(|i| {
            json!({
                "id": format!("v{i}"),
                "version_number": format!("1.0.{i}"),
                "game_versions": ["1.20.1"],
                "loaders": ["forge"],
                "source": "curseforge",
                "third_party_download_allowed": true,
                "files": [{
                    "filename": format!("mod-{i}.jar"),
                    "url": "https://edge.forgecdn.net/mod.jar",
                    "primary": true,
                    "size": 12345,
                    "hashes": { "sha512": "f".repeat(128) }
                }]
            })
        })
        .collect();
    let compact = compact_tool_output_for_ai("content.list_versions", json!(many_versions));
    assert_eq!(compact["total_versions"], 30);
    assert_eq!(compact["truncated"], true);
    let list = compact["versions"].as_array().unwrap();
    assert_eq!(list.len(), 20);
    assert_eq!(list[0]["file_name"], "mod-0.jar");
    assert!(list[0].get("files").is_none());
}

#[test]
fn v2_catalog_pins_the_serialized_prefix_and_validation_schemas() {
    use crate::tools::BuiltinCatalogVersion;
    let old = FrozenTools::build_default();
    let tools = FrozenTools::for_version(BuiltinCatalogVersion::V2);
    let fresh_names: Vec<_> = tools
        .tool_to_cmd
        .keys()
        .filter(|n| !old.tool_to_cmd.contains_key(*n))
        .map(String::as_str)
        .collect();
    assert_eq!(fresh_names, ["mc__preflight", "mod__bisect"]);
    assert_eq!(tools.tool_to_cmd.len(), 37);
    assert_eq!(tools.cmd_to_tool.len(), 37);
    for tool in tools.tools_value().as_array().unwrap() {
        let f = &tool["function"];
        let name = f["name"].as_str().unwrap();
        assert_eq!(tools.parameters(name), Some(&f["parameters"]));
        assert_eq!(tools.cmd_to_tool[&tools.tool_to_cmd[name]], name);
    }
    let prompt = Prompt::new(
        tools.clone(),
        &HostSummary {
            os: "os".into(),
            chip: "cpu".into(),
            memory_mib: 8192,
        },
        None,
        None,
        &Redactor::with_home(""),
    )
    .unwrap();
    assert_eq!(
        hex::encode(Sha256::digest(prompt.layer1_prefix_bytes())),
        "7693595459ad75fcfb9acfd348df94a8533703d3d605fe44de3e377bc5d99340"
    );
    assert_eq!(
        hex::encode(Sha256::digest(prompt.tools_json())),
        "2cd740a310d9f52e9d00e7681ab1ed949bebf9788c3409d41440db23b07b4da0"
    );
    let preflight = "mc__preflight";
    assert!(validate(&old, preflight, &json!({"clone_id":"copy"})).is_err());
    assert!(validate(
        &tools,
        preflight,
        &json!({"clone_id":"copy","run_id":"run"})
    )
    .is_ok());
    for invalid in [
        json!({}),
        json!({"clone_id":"copy","instance_id":"formal"}),
        json!({"instance_id":"formal","host_override":{}}),
    ] {
        assert!(validate(&tools, preflight, &invalid).is_err());
    }
}
