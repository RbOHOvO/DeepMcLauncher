//! 设备码登录命令的参数解析测试。

use clap::Parser;

use super::Auth;
use crate::{Cli, Command};

#[test]
fn parses_login_microsoft_device() {
    let cli = Cli::try_parse_from([
        "dmc",
        "auth",
        "login-microsoft-device",
        "--client-id",
        "example-client",
        "--set-default",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Command::Auth(Auth::LoginMicrosoftDevice {
            client_id: Some(client_id),
            set_default: true,
        }) if client_id == "example-client"
    ));
}
