//! 解析 JVM 属性与版本输出，识别发行商并排除 32 位运行时。

use crate::types::TargetArch;

/// 从 `java -version` / `-XshowSettings:properties` 解析出的主版本、完整版本、64 位架构与发行商。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJavaVersion {
    /// 解析得到的 Java 主版本。
    pub major_version: u32,
    /// 完整的 Java 版本字符串。
    pub full_version: String,
    /// 探测到的 JVM 架构。
    pub arch: Option<TargetArch>,
    /// Java 运行时厂商。
    pub vendor: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchClassification {
    Supported(TargetArch),
    Unsupported32Bit,
    Unknown,
}

/// 从 Java 版本字符串提取主版本号（兼容旧式 `"1.8.0_412"` 与 JEP 223/322 `"17.0.12"`、`"25.0.1"`）。
pub fn parse_java_major_from_version_str(version: &str) -> Option<u32> {
    // Java 8 及更早以 1.x 表示主版本，Java 9+ 直接从主版本开始。
    let version = version.trim().trim_matches('"');
    let version = version.strip_prefix("1.").unwrap_or(version);
    version
        .split(['.', '_', '-', '+'])
        .next()?
        .parse::<u32>()
        .ok()
        .filter(|v| *v > 0)
}

/// 解析 `java -version` / `-XshowSettings:properties` 输出：显式丢弃 32 位 JVM 防大内存崩溃，
/// 并优先识别具体发行商（如 `Temurin`/`Zulu`）而非首行笼统的 `OpenJDK`。
pub fn parse_java_version_output(output: &str) -> Option<ParsedJavaVersion> {
    let mut info = VersionOutput::default();
    for line in output.lines().map(str::trim) {
        if !info.read_property(line) {
            info.read_banner(line);
        }
    }
    info.finish()
}

#[derive(Default)]
struct VersionOutput<'a> {
    full_version: Option<&'a str>,
    arch: Option<TargetArch>,
    saw_32bit: bool,
    property_vendor: Option<&'a str>,
    specific_vendor: Option<&'static str>,
    generic_openjdk: bool,
}

impl<'a> VersionOutput<'a> {
    fn read_property(&mut self, line: &'a str) -> bool {
        let Some((key, value)) = line.split_once(" =") else {
            return false;
        };
        let value = value.trim();
        match key {
            "java.version" if !value.is_empty() => self.full_version = Some(value),
            "java.vendor" if !value.is_empty() => self.property_vendor = Some(value),
            "java.version" | "java.vendor" => {}
            "os.arch" => match classify_arch_token(value) {
                ArchClassification::Supported(arch) => self.arch = Some(arch),
                ArchClassification::Unsupported32Bit => self.saw_32bit = true,
                ArchClassification::Unknown => {}
            },
            "sun.arch.data.model" => self.saw_32bit |= value == "32",
            _ => return false,
        }
        true
    }

    fn read_banner(&mut self, line: &'a str) {
        let lower = line.to_ascii_lowercase();
        if self.full_version.is_none() && lower.contains("version \"") {
            self.full_version = line
                .split_once('"')
                .and_then(|(_, rest)| rest.split_once('"'))
                .map(|(version, _)| version)
                .filter(|version| parse_java_major_from_version_str(version).is_some());
        }
        self.saw_32bit |= lower.contains("32-bit");
        if self.arch.is_none() {
            if lower.contains("aarch64") || lower.contains("arm64") {
                self.arch = Some(TargetArch::Arm64);
            } else if lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x64") {
                self.arch = Some(TargetArch::X86_64);
            }
        }
        self.specific_vendor = self
            .specific_vendor
            .or_else(|| detect_specific_vendor(&lower));
        self.generic_openjdk |= lower.contains("openjdk");
    }

    fn finish(self) -> Option<ParsedJavaVersion> {
        if self.saw_32bit {
            return None;
        }
        let full_version = self.full_version?;
        let vendor = self
            .property_vendor
            .filter(|v| !v.eq_ignore_ascii_case("openjdk") && !v.eq_ignore_ascii_case("n/a"))
            .or(self.specific_vendor)
            .or(self.generic_openjdk.then_some("OpenJDK"))
            .or(self.property_vendor)
            .unwrap_or("Unknown");
        Some(ParsedJavaVersion {
            major_version: parse_java_major_from_version_str(full_version)?,
            full_version: full_version.to_owned(),
            arch: self.arch,
            vendor: vendor.to_owned(),
        })
    }
}

fn detect_specific_vendor(lower: &str) -> Option<&'static str> {
    if lower.contains("temurin") || lower.contains("adoptium") {
        Some("Eclipse Adoptium")
    } else if lower.contains("zulu") || lower.contains("azul") {
        Some("Azul Zulu")
    } else if lower.contains("liberica") || lower.contains("bellsoft") {
        Some("BellSoft Liberica")
    } else if lower.contains("microsoft") {
        Some("Microsoft")
    } else if lower.contains("graalvm") {
        Some("GraalVM")
    } else if lower.contains("corretto") {
        Some("Amazon Corretto")
    } else if lower.contains("jetbrains") {
        Some("JetBrains")
    } else if lower.contains("dragonwell") {
        Some("Alibaba Dragonwell")
    } else if lower.contains("sapmachine") {
        Some("SAP SapMachine")
    } else if lower.contains("java(tm)") || lower.contains("oracle") {
        Some("Oracle")
    } else {
        None
    }
}

fn classify_arch_token(token: &str) -> ArchClassification {
    match token.trim().to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" => ArchClassification::Supported(TargetArch::Arm64),
        "x86_64" | "amd64" | "x64" => ArchClassification::Supported(TargetArch::X86_64),
        "x86" | "i386" | "i486" | "i586" | "i686" | "x86_32" | "arm" | "armv7" | "armv7l"
        | "ppc" => ArchClassification::Unsupported32Bit,
        _ => ArchClassification::Unknown,
    }
}
