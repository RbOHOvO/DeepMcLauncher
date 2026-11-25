//! 宿主机操作系统、CPU 架构描述与 Apple Silicon Rosetta 2 状态探测。
//!
//! 负责将当前运行环境统一映射为 Mojang / Adoptium 所需的平台标识，并在 Apple Silicon
//! Mac 上探测 Rosetta 2 转译层是否就绪（供 `MC <= 1.18.2` 旧版兼容提示使用）。

use std::{path::Path, sync::OnceLock};

use crate::types::TargetArch;

/// 宿主机操作系统分类，用于统一 Java 与 Minecraft 运行时及清单 `rules` 匹配。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostOs {
    /// macOS 系统。
    MacOs,
    /// Windows 系统。
    Windows,
    /// Linux 及其他类 Unix 桌面系统。
    Linux,
}

impl HostOs {
    /// 返回编译目标对应的当前宿主机操作系统。
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }

    /// 返回 Mojang 版本清单 `rules.os.name` 使用的系统名（`osx` / `windows` / `linux`）。
    pub const fn mojang_os_name(self) -> &'static str {
        match self {
            Self::MacOs => "osx",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }

    /// 返回 Adoptium Temurin v3 API 使用的系统名（`mac` / `windows` / `linux`）。
    pub const fn adoptium_os_name(self) -> &'static str {
        match self {
            Self::MacOs => "mac",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }

    /// 返回当前平台上 Java 主可执行文件名（Windows 为 `java.exe`，其余为 `java`）。
    pub const fn java_executable_name(self) -> &'static str {
        match self {
            Self::Windows => "java.exe",
            Self::MacOs | Self::Linux => "java",
        }
    }
}

/// 宿主机操作系统与 CPU 架构组合描述符。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostPlatform {
    /// 宿主机操作系统。
    pub os: HostOs,
    /// 宿主机 CPU 架构（当前仅支持 64 位 `Arm64` 与 `X86_64`）。
    pub arch: TargetArch,
}

impl HostPlatform {
    /// 以指定的操作系统和 CPU 架构构造平台描述符（常用于跨平台单测）。
    pub const fn new(os: HostOs, arch: TargetArch) -> Self {
        Self { os, arch }
    }

    /// 返回当前宿主机真实的操作系统与 CPU 架构。
    pub const fn current() -> Self {
        let arch = if cfg!(target_arch = "aarch64") {
            TargetArch::Arm64
        } else {
            TargetArch::X86_64
        };
        Self {
            os: HostOs::current(),
            arch,
        }
    }

    /// 判断宿主机是否为 Apple Silicon（macOS + ARM64），用于触发 Rosetta 2 兼容判断。
    pub const fn is_apple_silicon(self) -> bool {
        matches!(self.os, HostOs::MacOs) && matches!(self.arch, TargetArch::Arm64)
    }
}

/// Apple Silicon Mac 上 Rosetta 2（x86_64 转译层）的安装状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RosettaStatus {
    /// 非 Apple Silicon 宿主机，不需要 Rosetta 2。
    NotApplicable,
    /// 已检测到 Rosetta 2，可直接运行 x86_64 Java（用于 `MC <= 1.18.2`）。
    Installed,
    /// 未安装 Rosetta 2，附带给用户的终端安装指引命令。
    Missing {
        /// 推荐在终端执行的官方安装命令。
        install_command: String,
    },
}

/// macOS 官方安装 Rosetta 2 的终端命令。
pub const ROSETTA_INSTALL_CMD: &str = "softwareupdate --install-rosetta";

/// 探测 Apple Silicon 宿主机是否已安装 Rosetta 2。
///
/// 非 Apple Silicon 平台直接返回 `RosettaStatus::NotApplicable`。
pub fn detect_rosetta_status(platform: HostPlatform) -> RosettaStatus {
    if !platform.is_apple_silicon() {
        return RosettaStatus::NotApplicable;
    }

    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.get().is_some() || rosetta_available() {
        INSTALLED.get_or_init(|| ());
        RosettaStatus::Installed
    } else {
        RosettaStatus::Missing {
            install_command: ROSETTA_INSTALL_CMD.to_string(),
        }
    }
}

/// 将 Rosetta 系统文件与子进程探测移至阻塞线程，缓存已安装状态。
pub(crate) async fn detect_rosetta_status_async(
    platform: HostPlatform,
) -> crate::DmcResult<RosettaStatus> {
    if !platform.is_apple_silicon() {
        return Ok(RosettaStatus::NotApplicable);
    }
    tokio::task::spawn_blocking(move || detect_rosetta_status(platform))
        .await
        .map_err(|err| crate::DmcError::internal(format!("Rosetta 状态探测任务失败: {err}")))
}

fn rosetta_available() -> bool {
    // 优先检查系统固定路径，零子进程开销即可确认大多数已装环境。
    let rosetta_paths = [
        "/Library/Apple/usr/share/rosetta/rosetta",
        "/Library/Apple/System/Library/LaunchDaemons/com.apple.oahd.plist",
    ];
    if rosetta_paths.iter().any(|p| Path::new(p).exists()) {
        return true;
    }

    // 若系统升级调整了内部文件路径，则回退实际执行一次极轻量的 x86_64 `/usr/bin/true` 探测。
    #[cfg(target_os = "macos")]
    {
        if let Ok(status) = std::process::Command::new("/usr/bin/arch")
            .args(["-x86_64", "/usr/bin/true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            if status.success() {
                return true;
            }
        }
    }

    false
}
