//! Java 暂存发布与 Rosetta 阻塞探测封装的本地回归测试。

use super::*;

#[tokio::test]
async fn non_apple_silicon_skips_rosetta_probe() {
    use crate::java::platform::{detect_rosetta_status_async, RosettaStatus};
    let host = HostPlatform::new(HostOs::Linux, TargetArch::Arm64);
    assert_eq!(
        detect_rosetta_status_async(host).await.unwrap(),
        RosettaStatus::NotApplicable
    );
}

#[cfg(unix)]
#[tokio::test]
async fn staged_java_must_probe_and_match_before_replacing_installed_runtime() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let destination = root.path().join("runtime");
    std::fs::create_dir(&destination).unwrap();
    std::fs::write(destination.join("keep"), b"existing runtime").unwrap();

    for (major_reported, status) in [(21, 0), (25, 1)] {
        let stage = make_runtime_stage(&destination).await.unwrap();
        let java = stage.join("java");
        std::fs::write(
            &java,
            format!(
                "#!/bin/sh\necho 'openjdk version \"{major_reported}.0.1\"' >&2\nexit {status}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = check_and_publish_runtime(
            Ok(java),
            &stage,
            &destination,
            25,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);
        assert!(destination.join("keep").is_file());
        assert!(!stage.exists());
    }
}
