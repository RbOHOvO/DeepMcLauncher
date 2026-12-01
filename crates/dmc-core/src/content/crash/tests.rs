//! 离线规则、堆栈归属、证据读取边界与崩溃 ZIP 脱敏回归。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use tempfile::tempdir;
use zip::ZipArchive;

use super::rules::{evaluate, Evidence};
use super::*;

fn findings(log: &str) -> Vec<CrashFinding> {
    evaluate(&[Evidence {
        text: log.to_owned(),
        native_report: false,
    }])
}

#[test]
fn all_fifteen_rules_detect_and_extract() {
    use CrashRuleId::*;
    use SuggestedActionKind::*;

    let cases: &[(CrashRuleId, _, _, &[_])] = &[
        (HeapOom, "java.lang.OutOfMemoryError: Java heap space", IncreaseHeap, &[]),
        (MetaspaceOrDirectOom, "java.lang.OutOfMemoryError: Metaspace", TuneJvmArguments, &[]),
        (JavaVersionMismatch, "UnsupportedClassVersionError: compiled by a more recent version (class file version 69.0), this version only recognizes class file versions up to 65.0", AutoSelectJava, &[("class_major", "69"), ("required_java_major", "25")]),
        (MissingDependency, "net.fabricmc.loader.impl.discovery.ModResolutionException\n- Mod 'Example' requires version 2.0 or later of mod 'Fabric API' (fabric-api), which is missing!", InstallMissingDependency, &[("mod_id", "fabric-api"), ("version_requirement", "version 2.0 or later")]),
        (LoaderOrMcTooOld, "Missing or unsupported mandatory dependencies\nMod ID: 'neoforge', Requested by: 'example', Expected range: '[21.1,)', Actual version: '21.0'", UpgradeLoader, &[("mod_id", "neoforge"), ("version_requirement", "[21.1,)")]),
        (DuplicateModId, "Duplicate mod ID: sample\nmods/sample-1.jar and mods/sample-2.jar", DisableOlderMod, &[("mod_id", "sample"), ("jar", "sample-1.jar"), ("second_jar", "sample-2.jar")]),
        (CorruptedJar, "java.util.zip.ZipException: zip END header not found for ./mods/bad.jar", TrashAndRedownload, &[("jar", "bad.jar")]),
        (MixinConflict, "MixinApplyError: sample.mixins.json:Render -> net.minecraft.Render", CheckModCompatibility, &[("mixin_source", "sample.mixins.json:Render"), ("target_class", "net.minecraft.Render")]),
        (MissingClassOrMethod, "java.lang.NoSuchMethodError: 'void example.lib.Tools.run()'", CheckModCompatibility, &[("symbol", "void example.lib.Tools.run()")]),
        (GpuOrOpenGlError, "GLFW error 65542: WGL: The driver does not appear to support OpenGL", UpdateGpuDriver, &[]),
        (MacOsThreadOrArchMismatch, "java.lang.IllegalStateException: On macOS please add -XstartOnFirstThread", AddFirstThreadArgument, &[]),
        (SaveSessionLocked, "net.minecraft.world.level.storage.SessionLockException: already locked (possibly by other Minecraft instance)", CloseDuplicateGame, &[]),
        (TickingEntityOrBlock, "Description: Ticking entity\nEntity Type: minecraft:zombie (Zombie)\nEntity's Exact location: 12.5, 64.00, -8.25", RestoreSaveBackup, &[("entity", "minecraft:zombie (Zombie)"), ("coordinates", "(12.5, 64.00, -8.25)")]),
        (BrokenConfigSyntax, "Failed loading config file 'config/My Mod/common.toml'\nCaused by: com.electronwill.nightconfig.core.io.ParsingException: invalid value", OpenConfig, &[("config_path", "config/My Mod/common.toml")]),
        (NativeJvmCrash, "# EXCEPTION_ACCESS_VIOLATION (0xc0000005)\n# Problematic frame:\n# C  [nvoglv64.dll+0x12345]", CheckNativeDriver, &[("native_library", "nvoglv64.dll")]),
    ];
    for (id, text, action, extracted) in cases {
        let output = findings(text);
        assert_eq!(output.len(), 1, "{id:?}: {output:?}");
        let finding = &output[0];
        assert_eq!(finding.rule_id, *id);
        assert!(!finding.evidence.is_empty());
        assert_eq!(finding.suggested_actions[0].kind, *action);
        for (key, expected) in *extracted {
            assert_eq!(
                finding.extracted.get(*key).map(String::as_str),
                Some(*expected),
                "{id:?}: {key}"
            );
        }
    }
}

#[test]
fn recognizes_variants_without_matching_ordinary_startup() {
    use CrashRuleId::*;
    let ordinary = "Java options: [-XstartOnFirstThread]\nLoading Minecraft with Fabric Loader\nOpenGL vendor: Example\nUsing WGL-independent renderer";
    assert!(findings(ordinary).is_empty());
    assert!(findings("Installing signal handler for SIGSEGV").is_empty());
    let unquoted_fabric = findings(
        "net.fabricmc.loader.impl.discovery.ModResolutionException\n\t- Mod 'Iris' (iris) 1.8.0 requires any version of fabric-api, which is missing!",
    );
    assert_eq!(unquoted_fabric.len(), 1);
    assert_eq!(unquoted_fabric[0].rule_id, MissingDependency);
    assert_eq!(unquoted_fabric[0].extracted["mod_id"], "fabric-api");
    assert_eq!(
        unquoted_fabric[0].extracted["version_requirement"],
        "any version"
    );

    let unquoted_mc = findings(
        "ModResolutionException: Unmet dependency listing\n- Mod 'Sodium' (sodium) 0.6.0 requires version 1.21.1 or later of minecraft, but only 1.21 is present!",
    );
    assert_eq!(unquoted_mc.len(), 1);
    assert_eq!(unquoted_mc[0].rule_id, LoaderOrMcTooOld);
    assert_eq!(unquoted_mc[0].extracted["mod_id"], "minecraft");

    let multiline_fml = findings(
        "Mod example requires cloth_config 15.0.0 or above\nCurrently, cloth_config is not installed",
    );
    assert_eq!(multiline_fml.len(), 1);
    assert_eq!(multiline_fml[0].rule_id, MissingDependency);
    assert_eq!(multiline_fml[0].extracted["mod_id"], "cloth_config");
    assert_eq!(
        multiline_fml[0].extracted["version_requirement"],
        "15.0.0 or above"
    );
    for (major, java) in [(52, "8"), (61, "17"), (65, "21"), (69, "25")] {
        assert_eq!(
            findings(&format!("class file version {major}.0"))[0].extracted["required_java_major"],
            java
        );
    }
    let indirect = findings("Caused by: java.lang.OutOfMemoryError: Direct buffer memory");
    assert_eq!(indirect[0].rule_id, MetaspaceOrDirectOom);
    let arch =
        findings("UnsatisfiedLinkError: dlopen\n mach-o, but wrong architecture (have 'x86_64')");
    assert_eq!(
        arch[0].suggested_actions[0].kind,
        SuggestedActionKind::UseRosettaJava
    );
    let ticking = findings("Ticking block entity\nBlock: Block{minecraft:chest}\nBlock location: World: (12,64,-8), Section: (0,4,-1)");
    assert_eq!(ticking[0].extracted["coordinates"], "(12, 64, -8)");
}

fn put(root: &Path, relative: &str, text: impl AsRef<[u8]>) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn input(root: &Path) -> CrashAnalyzeInput {
    CrashAnalyzeInput {
        instance_root: root.to_owned(),
        exit_code: Some(1),
        run_id: Some("run_test".to_owned()),
        ..Default::default()
    }
}

fn mapping(id: &str, packages: &[&str]) -> ModPackageMapping {
    ModPackageMapping {
        mod_id: id.to_owned(),
        file_name: format!("{id}.jar"),
        display_name: None,
        packages: packages
            .iter()
            .map(|package| (*package).to_owned())
            .collect(),
    }
}

#[test]
fn attributes_only_unique_longest_mod_package_and_removes_secrets() {
    let dir = tempdir().unwrap();
    let redactor = Redactor::with_home("/home/crash-player");
    redactor.register("api_key", "private-config-value");
    let mut input = input(dir.path());
    input.package_index = vec![
        mapping("base", &["dev.sample"]),
        mapping("render", &["dev.sample.render."]),
        mapping("fake", &["net.minecraft", "java", "org.spongepowered.asm"]),
        mapping("one", &["dev.sample.shared"]),
        mapping("two", &["dev.sample.shared"]),
    ];
    put(dir.path(), "logs/latest.log", concat!(
        "at net.minecraft.client.Client.run(Client.java:1)\n",
        "at java.base/java.lang.Thread.run(Thread.java:2)\n",
        "at org.spongepowered.asm.mixin.Mixin.run(Mixin.java:3)\n",
        "at dev.samplex.Class.run(Class.java:4)\n",
        "ordinary status at dev.sample.render.Render.run(Render.java:1)\n",
        "at dev.sample.shared.Shared.run(Shared.java:5)\n",
        "[12:34:56] [Render thread/ERROR]: at TRANSFORMER/render@1.0/dev.sample.render.Render.run(/home/crash-player/Render.java:7)\n",
        "Caused by: dev.sample.render.RenderException: private-config-value\n",
    ));
    put(
        dir.path(),
        ".dmc/game_logs/run_test.log",
        "Caused by: dev.sample.render.RenderException: private-config-value",
    );
    let report = analyze_crash(&input, &redactor).unwrap();
    assert_eq!(report.suspect_mods.len(), 1);
    let suspect = &report.suspect_mods[0];
    assert_eq!(suspect.mod_id, "render");
    assert_eq!(suspect.hit_count, 2);
    assert_eq!(suspect.confidence_label, "高度嫌疑 Mod");
    assert!(suspect
        .matched_frames
        .iter()
        .any(|line| line.contains("<USER_HOME>")));
    assert!(suspect
        .matched_frames
        .iter()
        .any(|line| line.contains("<REDACTED:api_key>")));
    assert!(report.ai_handoff_recommended);
}

#[test]
fn combines_fresh_files_and_prioritizes_exact_roots() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    put(root, "crash-reports/z-old.txt", "Duplicate mod ID: old");
    File::open(root.join("crash-reports/z-old.txt"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    put(
        root,
        "crash-reports/a-new.txt",
        "Caused by: MixinApplyError",
    );
    put(
        root,
        "logs/hs_err_pid2345.log",
        "# SIGSEGV\n# Problematic frame:\n# C  [nvoglv64.dll+0x12345]",
    );
    put(root, "hs_err_pid0001.log", "Duplicate mod ID: old");
    File::open(root.join("hs_err_pid0001.log"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    put(
        root,
        ".dmc/game_logs/run_test.log",
        "UnsupportedClassVersionError (class file version 69.0)",
    );
    let report = analyze_crash(&input(root), &Redactor::with_home("")).unwrap();
    assert_eq!(report.exit_code, Some(1));
    assert_eq!(
        report
            .findings
            .iter()
            .map(|finding| finding.rule_id)
            .collect::<Vec<_>>(),
        [
            CrashRuleId::JavaVersionMismatch,
            CrashRuleId::NativeJvmCrash,
            CrashRuleId::MixinConflict
        ]
    );
    assert_eq!(
        report.findings[1].extracted["native_library"],
        "nvoglv64.dll"
    );
    assert!(report.ai_handoff_recommended);
    let mut input = input(root);
    let empty = tempdir().unwrap();
    input.instance_root = empty.path().to_owned();
    input.extra_log_tail = Some("OutOfMemoryError: Java heap space".to_owned());
    let isolated = analyze_crash(&input, &Redactor::with_home("")).unwrap();
    assert!(!isolated.ai_handoff_recommended);
}

fn request(root: &Path, redactor: &Redactor) -> CrashBundleRequest {
    CrashBundleRequest {
        instance_root: root.to_owned(),
        output_zip_path: root.join("export.zip"),
        run_id: None,
        exit_code: Some(1),
        analysis: analyze_crash(&input(root), redactor).unwrap(),
        mods_report_text: None,
    }
}

fn unzip(path: &Path) -> BTreeMap<String, String> {
    let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
    let mut text = BTreeMap::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).unwrap();
        assert!(entry.enclosed_name().is_some());
        let mut body = String::new();
        entry.read_to_string(&mut body).unwrap();
        assert!(text.insert(entry.name().to_owned(), body).is_none());
    }
    text
}

#[test]
fn golden_bundle_redacts_all_entries_and_structured_config() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let redactor = Redactor::with_home(r"C:\Users\张三");
    redactor.register("secret", "sk-abc123");
    redactor.register("secret", "sk-abc123XYZ999");
    redactor.register("api_key", r#"provider"key\value"#);
    let private = concat!(
        "key=sk-abc123XYZ999 --accessToken eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig_part_12345\n",
        "proxy=http://user:p'ass@p@ss@proxy:8080 Authorization: Bearer tok_98765\n",
        "C:\\Users\\张三\\mods {\"p\":\"C:\\\\Users\\\\张三\"} file:///C:/Users/%E5%BC%A0%E4%B8%89/a",
    );
    for file in [
        "logs/latest.log",
        "crash-reports/crash-1.txt",
        "hs_err_pid1234.log",
        ".dmc/game_logs/run_test.log",
    ] {
        put(
            root,
            file,
            format!("OutOfMemoryError: Java heap space {private}"),
        );
    }
    let mut table = toml::Table::new();
    table.insert("name".to_owned(), toml::Value::String(private.to_owned()));
    table.insert(
        "custom_field".to_owned(),
        toml::Value::String(r#"provider"key\value"#.to_owned()),
    );
    table.extend("[hooks]\npre_launch = 'PRIVATE_HOOK_START'\npost_exit = 'PRIVATE_HOOK_END'\n[account]\noverride_account_id = 'LOCAL_ACCOUNT_BINDING'\n".parse::<toml::Table>().unwrap());
    put(root, "instance.toml", toml::to_string(&table).unwrap());
    let mut req = request(root, &redactor);
    req.run_id = Some("run_test".into());
    req.analysis.summary_zh = private.to_owned();
    req.mods_report_text = Some(private.to_owned());
    let result = export_redacted_crash_bundle(&req, &redactor).unwrap();
    assert_eq!(result.file_count, 7);
    let files = unzip(&result.output_zip_path);
    assert_eq!(files.len(), 8);
    assert!(files.contains_key("crash_and_logs/"));
    for path in [
        "summary.txt",
        "mods_list.txt",
        "instance_safe.toml",
        "crash_and_logs/crash-reports/crash-1.txt",
        "crash_and_logs/logs/latest.log",
        "crash_and_logs/hs_err_pid1234.log",
        "crash_and_logs/game_log.txt",
    ] {
        let body = &files[path];
        assert!(body.contains("key=<REDACTED:secret>"), "{path}");
        assert!(body.contains("--accessToken <REDACTED:mc_token>"), "{path}");
        assert!(
            body.contains("http://<REDACTED:proxy_auth>@proxy:8080"),
            "{path}"
        );
        assert!(body.contains("Bearer <REDACTED:token>"), "{path}");
        assert!(body.contains("<USER_HOME>"), "{path}");
        for secret in [
            "eyJhbGciOiJIUzI1NiJ9",
            "sk-abc123",
            "XYZ999",
            "provider",
            "user:p'ass",
            "tok_98765",
            "张三",
            "%E5%BC%A0%E4%B8%89",
            "[hooks]",
            "PRIVATE_HOOK_START",
            "PRIVATE_HOOK_END",
            "override_account_id",
            "LOCAL_ACCOUNT_BINDING",
        ] {
            assert!(!body.contains(secret), "{path} contains {secret}");
        }
    }
    let config = files["instance_safe.toml"].parse::<toml::Table>().unwrap();
    assert_eq!(config["custom_field"].as_str(), Some("<REDACTED:api_key>"));
}

#[test]
fn bundle_limits_file_count_and_selects_recent_reports() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for file in ["crash-reports/z-old.txt", "hs_err_pid9999.log"] {
        put(root, file, "STALE_DIAGNOSTIC");
        File::open(root.join(file))
            .unwrap()
            .set_modified(old_time)
            .unwrap();
    }
    for file in [
        "crash-reports/a.txt",
        "crash-reports/b.txt",
        "crash-reports/c.txt",
        "hs_err_pid0010.log",
        "logs/hs_err_pid0011.log",
    ] {
        put(root, file, "RECENT_DIAGNOSTIC");
    }
    put(root, "mods/enabled.jar", [1, 2, 3]);
    put(root, "mods/disabled.jar.disabled", [1, 2]);
    put(root, "mods/readme.txt", []);
    let redactor = Redactor::with_home("");
    let result = export_redacted_crash_bundle(&request(root, &redactor), &redactor).unwrap();
    assert_eq!(result.file_count, 8);
    let files = unzip(&result.output_zip_path);
    assert!(!files.values().any(|text| text.contains("STALE_DIAGNOSTIC")));
    assert_eq!(
        files["mods_list.txt"],
        "disabled.jar.disabled\t2 B\nenabled.jar\t3 B\n"
    );
}

#[test]
fn byte_and_line_caps_hide_fragments_and_preserve_log_tail() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut head = vec![b'a'; (4 * 1024 * 1024) - 12];
    head.extend(b"\nprivate-boundary-key\nignored remainder");
    put(root, "crash-reports/crash.txt", &head);
    let mut tail = File::create({
        fs::create_dir_all(root.join("logs")).unwrap();
        root.join("logs/latest.log")
    })
    .unwrap();
    tail.write_all(b"Missing dependency: outside_tail\n")
        .unwrap();
    for _ in 0..8 {
        tail.write_all(&vec![b'x'; 700 * 1024]).unwrap();
    }
    tail.write_all(b"\nCaused by: OutOfMemoryError: Java heap space\n")
        .unwrap();
    drop(tail);
    put(
        root,
        ".dmc/game_logs/run_test.log",
        "launcher log initialized",
    );
    let redactor = Redactor::with_home("");
    redactor.register("api_key", "private-boundary-key");
    let req = request(root, &redactor);
    assert_eq!(req.analysis.findings[0].rule_id, CrashRuleId::HeapOom);
    assert_eq!(req.analysis.findings.len(), 1);
    let result = export_redacted_crash_bundle(&req, &redactor).unwrap();
    let files = unzip(&result.output_zip_path);
    assert!(!files["crash_and_logs/crash-reports/crash.txt"].contains("private"));
    assert!(files["crash_and_logs/crash-reports/crash.txt"].contains("<REDACTED:oversized_line>"));
    assert!(files["crash_and_logs/logs/latest.log"].contains("Java heap space"));
    assert!(!files["crash_and_logs/logs/latest.log"].contains("outside_tail"));
}

#[test]
fn malformed_config_omits_raw_content_and_utf16_secrets() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let redactor = Redactor::with_home("");
    let bad = "name = [ \"http://user:p@ss@proxy:8080\"\n[hooks]\npre_launch = 'SENSITIVE_SCRIPT'";
    for bytes in [
        bad.as_bytes().to_vec(),
        encode_utf16(bad, false, true),
        encode_utf16(bad, true, true),
        b"name = 'private'\0\x96".to_vec(),
    ] {
        put(root, "instance.toml", bytes);
        let result = export_redacted_crash_bundle(&request(root, &redactor), &redactor).unwrap();
        let files = unzip(&result.output_zip_path);
        let config = &files["instance_safe.toml"];
        assert_eq!(
            config,
            "# instance.toml failed to parse cleanly; raw content omitted for safety\n"
        );
        for secret in ["p@ss", "SENSITIVE_SCRIPT", "private", "\0"] {
            assert!(!config.contains(secret));
        }
    }
}

#[cfg(unix)]
#[test]
fn skips_link_files_and_link_ancestors_and_rejects_invalid_run_id() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let other = tempdir().unwrap();
    let root = dir.path();
    put(
        other.path(),
        "latest.log",
        "OutOfMemoryError: Java heap space",
    );
    put(other.path(), "crash.txt", "Duplicate mod ID: external");
    put(other.path(), "example.jar", [1, 2, 3]);
    symlink(other.path(), root.join("logs")).unwrap();
    symlink(other.path(), root.join("mods")).unwrap();
    fs::create_dir(root.join("crash-reports")).unwrap();
    symlink(
        other.path().join("crash.txt"),
        root.join("crash-reports/crash.txt"),
    )
    .unwrap();
    let redactor = Redactor::with_home("");
    let req = request(root, &redactor);
    assert!(req.analysis.findings.is_empty());
    let result = export_redacted_crash_bundle(&req, &redactor).unwrap();
    assert_eq!(result.file_count, 3);
    let mut input = input(root);
    input.run_id = Some("..\\outside".to_owned());
    assert_eq!(
        analyze_crash(&input, &redactor).unwrap_err().code,
        crate::error::ErrorCode::InvalidParams
    );
}

#[test]
fn zip_publish_error_cleans_same_directory_temporary_file() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let redactor = Redactor::with_home("");
    let req = request(root, &redactor);
    fs::create_dir(&req.output_zip_path).unwrap();
    assert!(export_redacted_crash_bundle(&req, &redactor).is_err());
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert!(req.output_zip_path.is_dir());
}

fn encode_utf16(text: &str, little_endian: bool, bom: bool) -> Vec<u8> {
    bom.then_some(0xfeff)
        .into_iter()
        .chain(text.encode_utf16())
        .flat_map(|unit| {
            if little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            }
        })
        .collect()
}

#[test]
fn zip_decodes_utf16_and_redacts_bearer_and_registered_secrets() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let redactor = Redactor::with_home("");
    let registered = "secret-that-only-dictionary-matches";
    let bearer = "word_of_unregistered_bearer_token";
    redactor.register("api_key", registered);
    let text = format!("Authorization: Bearer {bearer}\r\nsecret={registered}\n中文日志😀\n");
    let files = [
        ("crash-reports/utf16le-bom.txt", true, true),
        ("crash-reports/utf16le.txt", true, false),
        ("crash-reports/utf16be-bom.txt", false, true),
        ("logs/latest.log", false, false),
    ];
    for (path, little, bom) in files {
        put(root, path, encode_utf16(&text, little, bom));
    }
    let result = export_redacted_crash_bundle(&request(root, &redactor), &redactor).unwrap();
    let zip = unzip(&result.output_zip_path);
    for (path, _, _) in files {
        let entry = &zip[&format!("crash_and_logs/{path}")];
        assert_eq!(
            entry.as_bytes(),
            "Authorization: Bearer <REDACTED:token>\r\nsecret=<REDACTED:api_key>\n中文日志😀\n"
                .as_bytes()
        );
    }
    for entry in zip.values() {
        assert!(!entry.contains(registered));
        assert!(!entry.contains(bearer));
    }
}

#[test]
fn zip_omits_binary_logs_with_nuls_even_after_encoding_probe() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let redactor = Redactor::with_home("");
    let secret = "binary-private-token";
    let mut binary = b"ordinary looking header\n".repeat(700);
    binary.extend_from_slice(b"\0\x01\x96");
    binary.extend_from_slice(secret.as_bytes());
    put(root, "logs/latest.log", binary);
    let result = export_redacted_crash_bundle(&request(root, &redactor), &redactor).unwrap();
    let entries = unzip(&result.output_zip_path);
    assert_eq!(
        entries["crash_and_logs/logs/latest.log"],
        "<REDACTED:binary_or_unrecognized_encoding_omitted>\n"
    );
    assert!(!entries.values().any(|entry| entry.contains(secret)));
}

#[test]
fn utf16_tail_aligns_units_and_skips_partial_first_line() {
    let dir = tempdir().unwrap();
    let path = "logs/latest.log";
    let secret = "partial-tail-private-token";
    let text = format!("Discard {secret} 😀\r\nAuthorization: Bearer still_secret\r\n保留😀\n");
    for little_endian in [false, true] {
        let bytes = encode_utf16(&text, little_endian, true);
        put(dir.path(), path, &bytes);
        let mut output = Vec::new();
        write_redacted_lines(
            File::open(dir.path().join(path)).unwrap(),
            &mut output,
            bytes.len() as u64 - 5,
            true,
            &Redactor::with_home(""),
            ToolResult,
        )
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(
            text.starts_with("Authorization: Bearer <REDACTED:"),
            "{text}"
        );
        assert!(text.ends_with("保留😀\n"), "{text}");
        assert!(!text.contains(secret));
        assert!(!text.contains("still_secret"));
    }
}

#[test]
fn run_specific_game_log_excludes_stale_out_of_memory_report() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    put(
        root,
        "crash-reports/old-oom.txt",
        "OutOfMemoryError: Java heap space",
    );
    File::open(root.join("crash-reports/old-oom.txt"))
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(60))
        .unwrap();
    put(
        root,
        ".dmc/game_logs/run_test.log",
        "Caused by: MixinApplyError",
    );
    let report = analyze_crash(&input(root), &Redactor::with_home("")).unwrap();
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].rule_id, CrashRuleId::MixinConflict);
}

#[tokio::test]
async fn instance_crash_uses_active_run_timestamp_and_jvm_pid() {
    use crate::storage::FsPaths;
    use crate::types::{GameSpec, InstanceConfig, LoaderKind};
    use crate::AppCore;

    let dir = tempdir().unwrap();
    let core = AppCore::open(FsPaths::from_roots(
        dir.path().join("app"),
        dir.path().join("data"),
    ))
    .unwrap();
    let instance_id = "run_instance";
    let config = InstanceConfig::new(
        instance_id,
        "崩溃证据测试",
        "2025-01-01T00:00:00Z",
        GameSpec {
            mc_version: "1.21.1".into(),
            loader: LoaderKind::Vanilla,
            loader_version: String::new(),
        },
    );
    core.create_instance(&config).await.unwrap();
    let root = core.instance_dir(instance_id).unwrap();
    let db = core.db().unwrap();
    db.insert_run_starting("run_test", instance_id, None)
        .unwrap();
    db.record_run_starting_pid("run_test", 1234).unwrap();
    put(
        &root,
        "crash-reports/old-oom.txt",
        "OutOfMemoryError: Java heap space",
    );
    File::open(root.join("crash-reports/old-oom.txt"))
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(60))
        .unwrap();
    put(
        &root,
        "hs_err_pid9876.log",
        "# SIGSEGV\nOutOfMemoryError: Java heap space",
    );
    put(
        &root,
        "hs_err_pid1234.log",
        "# SIGSEGV\n# Problematic frame:\n# C [matching.dll+0x42]",
    );
    put(&root, ".dmc/game_logs/run_test.log", "finished");
    let report = core
        .analyze_instance_crash(instance_id, Some(1), Some("run_test".into()), None)
        .await
        .unwrap();
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].rule_id, CrashRuleId::NativeJvmCrash);
    assert_eq!(
        report.findings[0].extracted["native_library"],
        "matching.dll"
    );
}

#[test]
fn explicit_be_bom_wins_over_misleading_le_header() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let header = "\u{4100}".repeat(260);
    let text = format!("{header}\nAuthorization: Bearer be-private-value\n");
    put(
        root,
        "crash-reports/explicit-be.txt",
        encode_utf16(&text, false, true),
    );
    let redactor = Redactor::with_home("");
    let exported = export_redacted_crash_bundle(&request(root, &redactor), &redactor).unwrap();
    let files = unzip(&exported.output_zip_path);
    let report = &files["crash_and_logs/crash-reports/explicit-be.txt"];
    assert!(report.starts_with(&header));
    assert!(report.contains("Authorization: Bearer <REDACTED:token>"));
    assert!(!report.contains("be-private-value"));
}

#[test]
fn explicit_run_bundle_omits_later_and_unattributed_reports() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let redactor = Redactor::with_home("");
    put(root, ".dmc/game_logs/run_test.log", "original session log");
    put(
        root,
        "crash-reports/next.txt",
        "OutOfMemoryError: Java heap space",
    );
    put(
        root,
        "logs/latest.log",
        "java.lang.NoSuchMethodError: later run",
    );
    let current = fs::metadata(root.join(".dmc/game_logs/run_test.log"))
        .unwrap()
        .modified()
        .unwrap();
    for path in ["crash-reports/next.txt", "logs/latest.log"] {
        File::open(root.join(path))
            .unwrap()
            .set_modified(current + Duration::from_secs(1))
            .unwrap();
    }
    let mut req = request(root, &redactor);
    req.run_id = Some("run_test".into());
    assert!(req.analysis.findings.is_empty());
    let bundle = export_redacted_crash_bundle(&req, &redactor).unwrap();
    let files = unzip(&bundle.output_zip_path);
    assert!(files.contains_key("crash_and_logs/game_log.txt"));
    assert!(!files.contains_key("crash_and_logs/crash-reports/next.txt"));
    assert!(!files.contains_key("crash_and_logs/logs/latest.log"));

    req.run_id = Some("missing_run".into());
    let bundle = export_redacted_crash_bundle(&req, &redactor).unwrap();
    assert_eq!(bundle.file_count, 3);
}

#[test]
fn crash_bundle_scrubs_multiline_secrets_across_utf8_utf16_and_window_boundaries() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let redactor = Redactor::with_home("");

    let pem_line1 = "-----BEGIN DMC TEST KEY-----";
    let pem_line2 = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A_ROW_ALPHA";
    let pem_line3 = "9f8e7d6c5b4a3210_ROW_OMEGA\r\n-----END DMC TEST KEY-----";
    let multiline_secret = format!("{pem_line1}\n{pem_line2}\n{pem_line3}");
    redactor.register("pem_key", &multiline_secret);

    let straddle_l1 = "STRADDLE_MULTI_PART_ONE_9911";
    let straddle_l2 = "STRADDLE_MULTI_PART_TWO_8822";
    let straddle_secret = format!("{straddle_l1}\n{straddle_l2}");
    redactor.register("straddle", &straddle_secret);

    // 1. Head-clipped crash report (4 MiB): multiline secret straddles exact 4 MiB cut after `\n`.
    let head_prefix_len = (4 * 1024 * 1024) - (straddle_l1.len() + 2);
    let mut head_bytes = b"ok_line\n".repeat(head_prefix_len / 8);
    while head_bytes.len() < head_prefix_len {
        head_bytes.push(b'h');
    }
    head_bytes.push(b'\n');
    head_bytes.extend_from_slice(straddle_secret.as_bytes());
    head_bytes.extend_from_slice(b"\nafter_cut_line\n");
    put(root, "crash-reports/straddle-head.txt", &head_bytes);

    // 2. UTF-16LE crash report containing multiline secret.
    let utf16_body = format!("Crash header 中文😀\r\n{multiline_secret}\r\nFooter line\r\n");
    put(
        root,
        "crash-reports/utf16-multiline.txt",
        encode_utf16(&utf16_body, true, true),
    );

    // 3. Tail-clipped latest.log (> 4 MiB): multiline secret straddles exact `size - 4 MiB` start!
    // Put `straddle_l1\n` right BEFORE `size - 4 MiB` and `straddle_l2\n` right AT `size - 4 MiB`,
    // plus `multiline_secret` inside the tail window.
    let tail_body_after = format!(
        "{straddle_l2}\nmid_line 中文边界\n{multiline_secret}\nOutOfMemoryError: Java heap space\n"
    );
    let pad_inside_tail = (4 * 1024 * 1024) - tail_body_after.len();
    let mut latest = Vec::new();
    latest.extend_from_slice(b"early_prefix_line\n");
    latest.extend_from_slice(straddle_l1.as_bytes());
    latest.push(b'\n');
    latest.extend_from_slice(tail_body_after.as_bytes());
    let filler_chunk = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    while latest.len() < 18 + straddle_l1.len() + 1 + 4 * 1024 * 1024 {
        let rem = (18 + straddle_l1.len() + 1 + 4 * 1024 * 1024) - latest.len();
        if rem >= filler_chunk.len() {
            latest.extend_from_slice(filler_chunk);
        } else {
            latest.extend(std::iter::repeat_n(b'z', rem.saturating_sub(1)));
            latest.push(b'\n');
        }
    }
    let _ = pad_inside_tail;
    put(root, "logs/latest.log", &latest);
    put(
        root,
        ".dmc/game_logs/run_multi.log",
        format!("start\n{multiline_secret}\nend\n"),
    );

    let mut req = request(root, &redactor);
    req.run_id = Some("run_multi".into());
    req.analysis.summary_zh = format!("Summary with {multiline_secret}");
    req.mods_report_text = Some(format!("Mods with {straddle_secret}\n"));
    let exported = export_redacted_crash_bundle(&req, &redactor).unwrap();
    let files = unzip(&exported.output_zip_path);

    for (entry_name, content) in &files {
        for forbidden in [
            pem_line1,
            pem_line2,
            "9f8e7d6c5b4a3210_ROW_OMEGA",
            "-----END DMC TEST KEY-----",
            straddle_l1,
            straddle_l2,
        ] {
            assert!(
                !content.contains(forbidden),
                "entry {entry_name} leaked multiline fragment {forbidden}"
            );
        }
    }
    assert!(
        files["crash_and_logs/crash-reports/utf16-multiline.txt"].contains("<REDACTED:pem_key>")
    );
    assert!(files["crash_and_logs/game_log.txt"].contains("<REDACTED:pem_key>"));
    assert!(files["crash_and_logs/logs/latest.log"].contains("<REDACTED:pem_key>"));
    assert!(files["summary.txt"].contains("<REDACTED:pem_key>"));
    assert!(files["mods_list.txt"].contains("<REDACTED:straddle>"));
}

#[test]
fn detects_macos_jna_dispatch_abort_and_ignores_benign_mixin_class_warnings() {
    let real_log = concat!(
        "[18:19:50] [main/WARN] [mixin/]: Error loading class: betteradvancements/common/gui/BetterAdvancementsScreen (java.lang.ClassNotFoundException: betteradvancements.common.gui.BetterAdvancementsScreen)\n",
        "[18:19:51] [main/WARN] [mixin/]: Error loading class: com/mojang/blaze3d/platform/OptionalTarget (java.lang.ClassNotFoundException: com.mojang.blaze3d.platform.OptionalTarget)\n",
        "Assertion failed: (count <= len && \"snprintf() output has been truncated\"), function LOAD_ERROR, file dispatch.c, line 74.\n",
    );
    let out = findings(real_log);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].rule_id, CrashRuleId::MacOsThreadOrArchMismatch);
    assert!(out[0].extracted.contains_key("jna_compat"));
    assert!(out[0].summary_zh.contains("JNA"));

    // Only benign mixin compat warnings must produce zero findings.
    let warn_only = "[18:19:50] [main/WARN] [mixin/]: Error loading class: foo/Bar (java.lang.ClassNotFoundException: foo.Bar)\n";
    assert!(findings(warn_only).is_empty());

    // Genuine fatal ClassNotFoundException still triggers MissingClassOrMethod.
    let fatal_cnf =
        "[18:19:52] [main/ERROR]: java.lang.ClassNotFoundException: net.example.RequiredApi\n";
    let fatal_out = findings(fatal_cnf);
    assert_eq!(fatal_out.len(), 1);
    assert_eq!(fatal_out[0].rule_id, CrashRuleId::MissingClassOrMethod);
    assert_eq!(fatal_out[0].extracted["symbol"], "net.example.RequiredApi");
}
