//! Ensure post-copy validation discards staged bytes after a same-length source edit.

use super::*;
use crate::drop_tickets::DropTicketStore;

#[test]
fn changed_mtime_after_copy_discards_stage_without_caching_it() {
    let temp = tempfile::tempdir().unwrap();
    let src = temp.path().join("source.jar");
    fs::write(&src, b"AAAA").unwrap();
    let store = DropTicketStore::new(temp.path());
    assert!(store.record_dropped_paths(std::slice::from_ref(&src)));
    let ticket = store.consume_one(&src).unwrap();
    ticket.verify_source().unwrap();
    let staged = ticket.stage_copy(store.staging_root()).unwrap();
    let path = staged.stage_dir.clone();
    let mut writer = OpenOptions::new().write(true).open(&src).unwrap();
    writer.write_all(b"BBBB").unwrap();
    writer
        .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
        .unwrap();
    drop(writer);
    assert_eq!(
        ticket.publish_copy(staged).unwrap_err().code,
        dmc_core::ErrorCode::Conflict
    );
    assert!(!path.exists());
    assert!(ticket.staged_slot.cached.lock().unwrap().is_none());
}
