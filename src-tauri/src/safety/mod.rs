//! Safe file staging with a crash journal, pre-replace verification and Windows `ReplaceFileW` placement
//! (ADR-004, ADR-010, F1–F7).

pub mod replace;
pub mod staging;
