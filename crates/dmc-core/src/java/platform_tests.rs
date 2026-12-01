//! Simulate both an Intel binary translated on Apple Silicon and an actual Intel Mac.

use super::*;

#[test]
fn translated_x86_launcher_selects_native_arm_for_modern_minecraft() {
    let host = HostPlatform::new(HostOs::MacOs, hardware_arch(false, true));
    assert_eq!(
        crate::java::select_target_arch("26.1", host),
        (TargetArch::Arm64, false)
    );
    assert_eq!(
        crate::java::select_target_arch("1.18.2", host),
        (TargetArch::X86_64, true)
    );
    assert_eq!(hardware_arch(false, false), TargetArch::X86_64);
}
