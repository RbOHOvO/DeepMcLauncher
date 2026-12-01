//! Own and reap each MCP process and terminate its descendants on every exit path.

use dmc_core::{DmcError, DmcResult};
use std::time::Duration;
use tokio::process::{Child, Command};

#[cfg(windows)]
#[path = "process_tree_windows.rs"]
mod platform;
#[cfg(unix)]
mod platform {
    use super::*;
    pub(super) struct Tree(i32);
    impl Tree {
        pub(super) fn spawn(cmd: &mut Command) -> std::io::Result<(Child, Self)> {
            let child = cmd.process_group(0).spawn()?;
            let pgid = child.id().expect("freshly spawned child") as i32;
            Ok((child, Self(pgid)))
        }
    }
    impl Drop for Tree {
        fn drop(&mut self) {
            unsafe extern "C" {
                fn killpg(group: i32, signal: i32) -> i32;
            }
            // setpgid(0,0) completed before spawn returned; descendants inherit this group.
            unsafe {
                killpg(self.0, 9);
            }
        }
    }
}

pub(super) struct ProcessTree {
    child: Option<Child>,
    group: Option<platform::Tree>,
}

impl ProcessTree {
    pub(super) fn spawn(cmd: &mut Command) -> DmcResult<Self> {
        let (child, group) = platform::Tree::spawn(cmd)
            .map_err(|e| DmcError::internal(format!("无法启动 MCP 进程：{e}")))?;
        Ok(Self {
            child: Some(child),
            group: Some(group),
        })
    }

    pub(super) fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("owned child")
    }

    pub(super) async fn shutdown(mut self) -> DmcResult<()> {
        // The JSON-RPC session has already dropped its pipes. Give the server time to exit.
        // Keep the child PID reserved until the process group has been signalled.
        tokio::time::sleep(Duration::from_millis(150)).await;
        drop(self.group.take());
        self.child().wait().await?;
        self.child.take();
        Ok(())
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        drop(self.group.take());
        if let Some(mut child) = self.child.take() {
            // Covers cancellation by dropping the outer future, including during grace.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}
