//! 独立脚本的脱敏、转义和落盘测试。

use std::fs;

use super::*;
use crate::error::ErrorCode;

#[test]
fn both_platforms_omit_tokens_proxy_credentials_api_keys_and_environment_values() {
    let redactor = Redactor::with_home("/private/test-home");
    redactor.register("custom", "registered-sensitive-value");
    let spec = LaunchCommandSpec {
        program: "/private/test-home/bin/java".into(),
        working_dir: "/private/test-home/game".into(),
        args: [
            "--accessToken",
            "opaque-login-token",
            "--accessToken=inline-login-token",
            "-Dduplicate=opaque-login-token",
            "-Denv-copy=opaque-environment-value",
            "-Dhttp.proxyPassword=separate-proxy-password",
            "https://proxy-user:odd@proxy-password@proxy.example.test",
            "--api-key",
            "provider-key-value",
            "-Dregistered=registered-sensitive-value",
            "--server",
            "127.0.0.1",
        ]
        .map(str::to_owned)
        .to_vec(),
        env: [(
            "UNRECOGNIZED_ENVIRONMENT".into(),
            "opaque-environment-value".into(),
        )]
        .into(),
    };
    for platform in [ScriptPlatform::PosixSh, ScriptPlatform::WindowsBat] {
        let script = export_launch_script(&spec, platform, &redactor).unwrap();
        for secret in [
            "opaque-login-token",
            "inline-login-token",
            "separate-proxy-password",
            "proxy-user",
            "proxy-password",
            "provider-key-value",
            "registered-sensitive-value",
            "opaque-environment-value",
            "/private/test-home",
        ] {
            assert!(!script.contains(secret), "secret leaked: {secret}");
        }
        assert!(script.contains("DMC_ACCESS_TOKEN"));
        assert!(script.contains("127.0.0.1"));
        assert!(script.contains("additional launch environment variables"));
    }
}

#[cfg(unix)]
#[test]
fn posix_script_runs_with_literal_argv_runtime_token_working_directory_and_mode() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("fake home");
    let working_dir = home.join("game's world");
    fs::create_dir_all(&working_dir).unwrap();
    let program = home.join("test java");
    fs::write(&program, "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\"\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let injection = "'; touch injected; $(touch injected); #\n`touch injected`";
    let spec = LaunchCommandSpec {
        program,
        working_dir: working_dir.clone(),
        args: [
            injection,
            "",
            "--accessToken",
            "secret-original",
            "--accessToken=other-original",
        ]
        .map(str::to_owned)
        .to_vec(),
        env: Default::default(),
    };
    let output = temp.path().join("launch.sh");
    fs::write(&output, "old script").unwrap();
    let redactor = Redactor::with_home(home.to_str().unwrap());
    write_launch_script_file(&output, &spec, ScriptPlatform::PosixSh, &redactor).unwrap();
    assert_eq!(
        fs::metadata(&output).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let run = |token: Option<&str>| {
        let mut cmd = Command::new("sh");
        cmd.arg(&output)
            .env("HOME", &home)
            .env_remove("DMC_ACCESS_TOKEN");
        if let Some(token) = token {
            cmd.env("DMC_ACCESS_TOKEN", token);
        }
        let result = cmd.output().unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    };
    let pwd = working_dir.canonicalize().unwrap();
    let token = "real runtime token & $(touch injected)";
    let actual = run(Some(token));
    assert!(actual.contains(&format!(
        "{injection}\n\n--accessToken\n{token}\n--accessToken={token}\n"
    )));
    assert_eq!(
        Path::new(actual.lines().next().unwrap())
            .canonicalize()
            .unwrap(),
        pwd
    );
    assert!(run(None).ends_with("--accessToken\n0\n--accessToken=0\n"));
    assert!(!working_dir.join("injected").exists());
}

#[test]
fn windows_script_escapes_metacharacters_and_rejects_multiline_arguments() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("launch.bat");
    let mut spec = LaunchCommandSpec {
        program: r"C:\Users\Player\Java & Mods\java.exe".into(),
        working_dir: r"C:\Users\Player\Minecraft".into(),
        args: [
            r#"literal%PATH% ^ \"&(echo danger)!END!\""#,
            r"C:\tail\",
            "--accessToken=password-here",
        ]
        .map(str::to_owned)
        .to_vec(),
        env: Default::default(),
    };
    let redactor = Redactor::with_home(r"C:\Users\Player");
    write_launch_script_file(&path, &spec, ScriptPlatform::WindowsBat, &redactor).unwrap();
    let script = fs::read_to_string(&path).unwrap();
    assert!(script.starts_with("@echo off\r\n"));
    assert!(script.contains("chcp 65001 >nul\r\n"));
    assert!(script.contains("literal%%PATH%% ^^"));
    assert!(script.contains("^&^(echo danger^)!END!"));
    assert!(script.contains("!USERPROFILE!"));
    assert!(!script.contains("password-here"));
    assert!(script.contains(r#"--accessToken=%DMC_ACCESS_TOKEN%"#));
    spec.args.push("unsafe\r\necho injection".into());
    assert_eq!(
        export_launch_script(&spec, ScriptPlatform::WindowsBat, &redactor)
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
    assert_eq!(fs::read_to_string(path).unwrap(), script);
}

#[test]
fn failed_publish_does_not_leave_temporary_file() {
    let temp = tempfile::tempdir().unwrap();
    let blocked = temp.path().join("blocked.sh");
    fs::create_dir(&blocked).unwrap();
    let spec = LaunchCommandSpec {
        program: "java".into(),
        working_dir: ".".into(),
        args: vec![],
        env: Default::default(),
    };
    assert!(write_launch_script_file(
        &blocked,
        &spec,
        ScriptPlatform::PosixSh,
        &Redactor::default()
    )
    .is_err());
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn short_benign_env_values_preserve_script_and_namespaced_secret_flags_redact() {
    let redactor = Redactor::with_home("/private/test-home");
    let spec = LaunchCommandSpec {
        program: "/usr/lib/jvm/java-21/bin/java".into(),
        working_dir: "/srv/mc/1.21.1".into(),
        args: [
            "-Xms512M",
            "-Xmx4096M",
            "-Djavax.net.ssl.keyStorePassword=keystore-secret-xyz",
            "-Dminecraft.api.accessToken=api-access-secret-xyz",
            "-Dserver.rcon.password=rcon-secret-xyz",
            "--version",
            "1.21.1",
            "--accessToken",
            "mc-login-token-xyz",
        ]
        .map(str::to_owned)
        .to_vec(),
        env: [
            ("DRI_PRIME".into(), "1".into()),
            ("LANG".into(), "C".into()),
            ("MESA_GL_VERSION_OVERRIDE".into(), "4.5".into()),
            ("CUSTOM_API_TOKEN".into(), "env-tok-secret".into()),
        ]
        .into(),
    };
    for platform in [ScriptPlatform::PosixSh, ScriptPlatform::WindowsBat] {
        let script = export_launch_script(&spec, platform, &redactor).unwrap();
        assert!(script.contains("java-21"));
        assert!(script.contains("1.21.1"));
        assert!(script.contains("-Xms512M"));
        assert!(!script.contains("<REDACTED:environment>"));
        for secret in [
            "keystore-secret-xyz",
            "api-access-secret-xyz",
            "rcon-secret-xyz",
            "mc-login-token-xyz",
            "env-tok-secret",
        ] {
            assert!(!script.contains(secret), "secret leaked: {secret}");
        }
    }
}

#[cfg(unix)]
#[test]
fn bound_script_refuses_a_directory_replaced_after_binding() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("approved");
    fs::create_dir(&path).unwrap();
    let target = BoundScriptTarget::bind(&path.join("launch.sh")).unwrap();
    let original = temp.path().join("original");
    fs::rename(&path, &original).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("launch.sh"), b"untouched attacker file").unwrap();
    let spec = LaunchCommandSpec {
        program: "java".into(),
        working_dir: ".".into(),
        args: vec![],
        env: Default::default(),
    };
    assert_eq!(
        write_launch_script_bound(
            &target,
            &spec,
            ScriptPlatform::PosixSh,
            &Redactor::default()
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        fs::read(path.join("launch.sh")).unwrap(),
        b"untouched attacker file"
    );
    assert!(!original.join("launch.sh").exists());
}
