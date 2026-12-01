//! Offline Minecraft repair workflows through the desktop bridge and a loopback model.

mod common;

#[path = "mc_harness_e2e/artifacts.rs"]
mod artifacts;
#[path = "mc_harness_e2e/bisect.rs"]
mod bisect;
#[path = "mc_harness_e2e/compaction.rs"]
mod compaction;
#[path = "mc_harness_e2e/fixture.rs"]
mod fixture;
#[path = "mc_harness_e2e/governance.rs"]
mod governance;
#[path = "mc_harness_e2e/preflight.rs"]
mod preflight;
#[path = "mc_harness_e2e/presets.rs"]
mod presets;
#[path = "mc_harness_e2e/recovery.rs"]
mod recovery;
#[path = "mc_harness_e2e/repair.rs"]
mod repair;
#[path = "mc_harness_e2e/sse.rs"]
mod sse;
