//! Metadata engines: ExifTool sidecar (M1/M5), 3-layer timestamps (M2), native OOXML (M3), and PDF (M4).

use serde::{Deserialize, Serialize};

pub mod exiftool;
pub mod ooxml;
pub mod pdf;
pub mod timestamps;

/// Tri-state field edit, shared by the engines' edit requests: leave untouched, clear/remove, or set to a
/// new value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum FieldEdit<T> {
    #[default]
    Leave,
    Clear,
    Set {
        value: T,
    },
}
