//! 宿主机操作系统、CPU 架构描述与 Apple Silicon Rosetta 2 状态探测。
//! Host OS, CPU architecture descriptors, and Apple Silicon Rosetta 2 detection.

use std::path::Path;

use crate::types::TargetArch;

/// Host operating system classification for Java and Minecraft runtime matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostOs {
    MacOs,
    Windows,
    Linux,
}

impl HostOs {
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

    pub const fn mojang_os_name(self) -> &'static str {
        match self {
            Self::MacOs => "osx",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }

    pub const fn adoptium_os_name(self) -> &'static str {
        match self {
            Self::MacOs => "mac",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }

    pub const fn java_executable_name(self) -> &'static str {
        match self {
            Self::Windows => "java.exe",
            Self::MacOs | Self::Linux => "java",
        }
    }
}

/// Host OS + CPU architecture descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostPlatform {
    pub os: HostOs,
    pub arch: TargetArch,
}

impl HostPlatform {
    pub const fn new(os: HostOs, arch: TargetArch) -> Self {
        Self { os, arch }
    }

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

    pub const fn is_apple_silicon(self) -> bool {
        matches!(self.os, HostOs::MacOs) && matches!(self.arch, TargetArch::Arm64)
    }
}

/// Rosetta 2 availability on Apple Silicon macOS hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RosettaStatus {
    NotApplicable,
    Installed,
    Missing { install_command: String },
}

pub const ROSETTA_INSTALL_CMD: &str = "softwareupdate --install-rosetta";

/// Detects whether Rosetta 2 is installed when running on macOS Apple Silicon.
pub fn detect_rosetta_status(platform: HostPlatform) -> RosettaStatus {
    if !platform.is_apple_silicon() {
        return RosettaStatus::NotApplicable;
    }

    // Apple installs Rosetta 2 runtime binaries under /Library/Apple/usr/share/rosetta/rosetta
    // or /Library/Apple/System/Library/LaunchDaemons/com.apple.oahd.plist.
    let rosetta_paths = [
        "/Library/Apple/usr/share/rosetta/rosetta",
        "/Library/Apple/System/Library/LaunchDaemons/com.apple.oahd.plist",
    ];
    if rosetta_paths.iter().any(|p| Path::new(p).exists()) {
        return RosettaStatus::Installed;
    }

    // Fallback probe via `arch -x86_64 /usr/bin/true` on macOS.
    #[cfg(target_os = "macos")]
    {
        if let Ok(status) = std::process::Command::new("/usr/bin/arch")
            .args(["-x86_64", "/usr/bin/true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            if status.success() {
                return RosettaStatus::Installed;
            }
        }
    }

    RosettaStatus::Missing {
        install_command: ROSETTA_INSTALL_CMD.to_string(),
    }
}
