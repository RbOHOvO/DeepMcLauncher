//! 验证双出口脱敏、按日轮换、私有权限及过期日志清理。

use super::*;
use std::fs;

#[test]
fn logging_redacts_both_outputs_and_rotates_private_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("logs");
    let logging = Logging::default();
    logging.attach(&dir).unwrap();
    let mut stderr = Vec::new();
    logging
        .write_event(b"Authorization: Bearer fake_boot_token\n", &mut stderr)
        .unwrap();
    let redactor = Arc::new(Redactor::with_home("/unit/home"));
    logging.use_redactor(redactor.clone());
    redactor.register("test", "first-line\nsecond-line");
    logging
        .write_event(b"/unit/home first-line\nsecond-line\n", &mut stderr)
        .unwrap();
    let today = dir.join(format!("launcher-{}.log", utc_day().unwrap()));
    let disk = fs::read_to_string(&today).unwrap();
    assert_eq!(disk.as_bytes(), stderr);
    assert!(disk.contains("<REDACTED:test>") && disk.contains("<USER_HOME>"));
    assert!(!disk.contains("fake_boot_token"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&today).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let mut guard = logging.disk.lock().unwrap();
    let daily = guard.as_mut().unwrap();
    let mut old_file = daily.open("20000101").unwrap();
    old_file.write_all(b"older").unwrap();
    daily.current = Some((Some(0), old_file));
    daily.file().unwrap().write_all(b"today").unwrap();
    assert!(fs::read(&today).unwrap().ends_with(b"today"));
    let old = dir.join("launcher-20000101.log");
    File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(SystemTime::now() - KEEP - Duration::from_secs(1))
        .unwrap();
    fs::write(dir.join("keep.txt"), b"unrelated").unwrap();
    cleanup(&daily.dir, SystemTime::now());
    assert!(!old.exists() && today.exists() && dir.join("keep.txt").exists());
}

#[cfg(unix)]
#[test]
fn logging_rejects_linked_log_file() {
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    fs::write(&outside, "unmodified").unwrap();
    let dir = tmp.path().join("logs");
    fs::create_dir(&dir).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        dir.join(format!("launcher-{}.log", utc_day().unwrap())),
    )
    .unwrap();
    assert!(Logging::default().attach(&dir).is_err());
    assert_eq!(fs::read_to_string(outside).unwrap(), "unmodified");
}

#[cfg(unix)]
#[test]
fn log_rotation_and_retention_follow_held_directory_after_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("logs");
    let held = tmp.path().join("held");
    let logging = Logging::default();
    logging.attach(&path).unwrap();
    fs::rename(&path, &held).unwrap();
    fs::create_dir(&path).unwrap();
    let guard = logging.disk.lock().unwrap();
    let daily = guard.as_ref().unwrap();
    daily
        .open("20000101")
        .unwrap()
        .write_all(b"from logger")
        .unwrap();
    let old = "launcher-20000101.log";
    assert_eq!(fs::read(held.join(old)).unwrap(), b"from logger");
    assert!(!path.join(old).exists());
    fs::write(path.join(old), b"unrelated").unwrap();
    cleanup(
        &daily.dir,
        SystemTime::now() + KEEP + Duration::from_secs(1),
    );
    assert!(!held.join(old).exists());
    assert_eq!(fs::read(path.join(old)).unwrap(), b"unrelated");
}

#[cfg(windows)]
#[test]
fn rotation_holds_windows_directory_until_logger_is_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("logs");
    let moved = tmp.path().join("held");
    let logging = Logging::default();
    logging.attach(&path).unwrap();
    assert!(fs::rename(&path, &moved).is_err());
    drop(logging);
    fs::rename(path, moved).unwrap();
}
