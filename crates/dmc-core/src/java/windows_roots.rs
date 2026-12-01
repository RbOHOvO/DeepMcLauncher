//! Bounded search roots for machine-wide, user-local and official launcher JVM installs.

use std::collections::BTreeSet;
use std::path::PathBuf;

const VENDORS: &[&str] = &["Java", "Eclipse Adoptium", "Microsoft", "Zulu", "BellSoft"];

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

pub(super) fn install_roots() -> BTreeSet<(PathBuf, usize)> {
    let mut roots = BTreeSet::new();
    let machine_dirs = [
        Some(PathBuf::from(r"C:\Program Files")),
        Some(PathBuf::from(r"C:\Program Files (x86)")),
        env_path("ProgramFiles"),
        env_path("ProgramFiles(x86)"),
    ];
    for base in machine_dirs.into_iter().flatten() {
        for vendor in VENDORS {
            roots.insert((base.join(vendor), 3));
        }
        roots.insert((base.join("Minecraft Launcher/runtime"), 4));
    }
    if let Some(local) = env_path("LOCALAPPDATA") {
        for vendor in VENDORS {
            roots.insert((local.join("Programs").join(vendor), 3));
        }
        roots.insert((local.join("Minecraft Launcher/runtime"), 4));
        roots.insert((
            local.join("Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime"),
            4,
        ));
    }
    if let Some(roaming) = env_path("APPDATA") {
        roots.insert((roaming.join(".minecraft/runtime"), 4));
    }
    if let Some(profile) = env_path("USERPROFILE") {
        roots.insert((profile.join("scoop/apps"), 3));
    }
    roots
}
