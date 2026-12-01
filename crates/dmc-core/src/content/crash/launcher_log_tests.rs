//! 验证启动器日志选择、归档边界及二次脱敏。

use super::*;
use std::io::{Read, Write};

#[test]
fn launcher_log_archive_selects_regular_file_clips_tail_and_redacts_again() {
    let tmp = tempfile::tempdir().unwrap();
    let logs = tmp.path().join("logs");
    fs::create_dir(&logs).unwrap();
    let older = logs.join("launcher-20000101.log");
    fs::write(&older, "WRONG_LOG").unwrap();
    File::options()
        .write(true)
        .open(older)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    let newer = logs.join("launcher-20000102.log");
    let mut file = File::create(newer).unwrap();
    file.write_all(&vec![b'x'; EXPORT_LIMIT as usize]).unwrap();
    writeln!(file, "\n/unit/home recent registered-demo-secret").unwrap();
    drop(file);
    #[cfg(unix)]
    {
        let link = logs.join("launcher-newer.log");
        std::os::unix::fs::symlink(tmp.path().join("outside"), &link).unwrap();
        fs::write(tmp.path().join("outside"), "PRIVATE_OUTSIDE").unwrap();
        let linked_dir = tmp.path().join("other-logs");
        std::os::unix::fs::symlink(&logs, &linked_dir).unwrap();
        assert!(newest_log(&linked_dir).unwrap().is_none());
    }
    let redactor = Redactor::with_home("/unit/home");
    redactor.register("test", "registered-demo-secret");
    let output = tmp.path().join("export.zip");
    let staging = StagingDir::new(&output).unwrap();
    let mut zip = ZipWriter::new(File::create(staging.0.join("bundle.zip")).unwrap());
    entry(&mut zip, "summary.txt").unwrap();
    zip.finish().unwrap();
    let result = publish(
        staging,
        output.clone(),
        newest_log(&logs).unwrap().unwrap(),
        &redactor,
        1,
    )
    .unwrap();
    let mut zip = zip::ZipArchive::new(File::open(output).unwrap()).unwrap();
    assert_eq!(zip.len(), result.file_count);
    let mut body = String::new();
    zip.by_name("crash_and_logs/launcher.log")
        .unwrap()
        .read_to_string(&mut body)
        .unwrap();
    assert_eq!(body.trim(), "<USER_HOME> recent <REDACTED:test>");
}
