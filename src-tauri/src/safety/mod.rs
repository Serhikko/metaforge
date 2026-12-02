//! Safe file staging, pre-replace verification, Windows `ReplaceFileW` placement and orphan cleanup
//! (ADR-004, ADR-010, F1–F7).

pub mod replace;
pub mod staging;
