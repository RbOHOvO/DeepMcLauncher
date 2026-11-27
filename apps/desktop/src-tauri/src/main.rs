//! DeepMinecraft 桌面端二进制入口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    dmc_desktop_lib::run();
}
