//! Deterministic in-memory trial planning over loader dependency evidence.

mod planner;
#[cfg(test)]
mod tests;
mod units;

pub use planner::{BisectPlanner, BisectVerdict};
