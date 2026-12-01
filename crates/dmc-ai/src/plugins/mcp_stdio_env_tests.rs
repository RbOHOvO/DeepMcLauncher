//! 在独立测试进程中设置宿主凭据，验证真正启动的子进程只得到白名单和显式配置。

use std::collections::BTreeMap;
use std::process::Command;
use tokio::process::Command as TokioCommand;

use super::build_minimal_stdio_env;

const STAGE: &str = "DMC_TEST_MCP_ENV_STAGE";
const TEST_NAME: &str =
    "plugins::mcp_stdio::env_tests::stdio_env_filters_inherited_credentials_and_allows_overrides";

#[test]
fn stdio_env_filters_inherited_credentials_and_allows_overrides() {
    // 各分支均运行同一个极小测试。通过进程传递测试环境，避免改写并行测试共享的宿主环境。
    let executable = std::env::current_exe().unwrap();
    match std::env::var(STAGE).as_deref() {
        Ok("probe") => {
            for secret in ["OPENAI_API_KEY", "DMC_MS_CLIENT_ID", "SECRET_TOKEN"] {
                assert!(
                    std::env::var_os(secret).is_none(),
                    "发生宿主变量泄漏 {secret}"
                );
            }
            assert_eq!(
                std::env::var("PATH").as_deref(),
                Ok("inherited-system-path")
            );
            assert_eq!(std::env::var("TZ").as_deref(), Ok("explicit-timezone"));
            assert_eq!(std::env::var("EXPLICIT_MCP").as_deref(), Ok("configured"));
        }
        Ok("launcher") => {
            let mut probe = TokioCommand::new(executable);
            build_minimal_stdio_env(
                &mut probe,
                &BTreeMap::from([
                    (STAGE.to_owned(), "probe".to_owned()),
                    ("TZ".to_owned(), "explicit-timezone".to_owned()),
                    ("EXPLICIT_MCP".to_owned(), "configured".to_owned()),
                ]),
            );
            assert!(probe
                .into_std()
                .args(["--exact", TEST_NAME])
                .status()
                .unwrap()
                .success());
        }
        _ => {
            let status = Command::new(executable)
                .args(["--exact", TEST_NAME])
                .env(STAGE, "launcher")
                .env("OPENAI_API_KEY", "test-only")
                .env("DMC_MS_CLIENT_ID", "test-only")
                .env("SECRET_TOKEN", "test-only")
                .env("TZ", "inherited-timezone")
                .env("PATH", "inherited-system-path")
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
}
