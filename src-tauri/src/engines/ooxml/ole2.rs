//! Minimal read-only OLE2 Compound File Binary Format (CFBF) classifier (O12).
//!
//! Distinguishes password-encrypted OOXML (`EncryptionInfo`), Rights Management / IRM protected packages
//! (`DRMEncryptedDataSpace` / `DRMEncryptedTransform`), and legacy binary Office formats (`WordDocument`,
//! `Workbook`, `PowerPoint Document`) without trusting file extensions or invoking external parsers.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};

use serde::Serialize;

/// Standard 8-byte OLE2 CFBF signature (`D0 CF 11 E0 A1 B1 1A E1`).
pub const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Hard upper bound on directory sectors walked so a cyclic or huge crafted OLE2 file cannot stall.
const MAX_DIR_SECTORS: usize = 512;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const FREE_SECTOR: u32 = 0xFFFF_FFFF;
const FAT_SECTOR: u32 = 0xFFFF_FFFD;
const DIFAT_SECTOR: u32 = 0xFFFF_FFFC;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Ole2Kind {
    /// OOXML container wrapped in Agile/Standard password encryption (`EncryptionInfo`).
    EncryptedOoxml,
    /// Rights-managed (RMS / IRM) Office document.
    RightsManaged,
    /// Legacy binary Word 97–2003 (`.doc`).
    LegacyDoc,
    /// Legacy binary Excel 97–2003 (`.xls`).
    LegacyXls,
    /// Legacy binary PowerPoint 97–2003 (`.ppt`).
    LegacyPpt,
    /// Some other OLE2 compound file (e.g. `.msg`, `.msi`, or corrupt directory).
    OtherOle2,
}

impl Ole2Kind {
    /// Accurate, user-facing reason why MetaForge refuses to edit this OLE2 container (O12).
    pub fn explanation(self) -> &'static str {
        match self {
            Self::EncryptedOoxml => {
                "This Office file is password-encrypted. Remove the password in Microsoft Office before editing metadata."
            }
            Self::RightsManaged => {
                "This Office file is protected by Rights Management (RMS/IRM) and cannot be inspected or edited here."
            }
            Self::LegacyDoc => {
                "Legacy binary .doc files are not supported in v1. Save the document as .docx in Word first."
            }
            Self::LegacyXls => {
                "Legacy binary .xls files are not supported in v1. Save the workbook as .xlsx in Excel first."
            }
            Self::LegacyPpt => {
                "Legacy binary .ppt files are not supported in v1. Save the presentation as .pptx in PowerPoint first."
            }
            Self::OtherOle2 => {
                "This file uses the legacy OLE2 compound container format, which is not supported for metadata editing."
            }
        }
    }
}

/// Inspects the top-level / directory stream names of an OLE2 file and classifies it.
/// Never panics on malformed or truncated inputs; falls back to [`Ole2Kind::OtherOle2`].
pub fn classify_ole2<R: Read + Seek>(reader: &mut R) -> Ole2Kind {
    let Ok(names) = read_directory_entry_names(reader) else {
        return Ole2Kind::OtherOle2;
    };
    let has = |target: &str| names.iter().any(|n| n.eq_ignore_ascii_case(target));
    let has_contains = |needle: &str| {
        let low = needle.to_ascii_lowercase();
        names.iter().any(|n| n.to_ascii_lowercase().contains(&low))
    };

    // Password-encrypted OOXML (MS-OFFCRYPTO) also carries a `\x06DataSpaces` storage (with a
    // `StrongEncryptionDataSpace`), so that storage alone does not mean Rights Management. Only the
    // DRM-specific data-space and transform names identify an RMS/IRM-protected file, and they are
    // checked first because such files also contain `EncryptedPackage`.
    if has_contains("DRMEncryptedDataSpace")
        || has_contains("DRMEncryptedTransform")
        || has_contains("DRMContent")
        || has_contains("RMDataSpace")
    {
        return Ole2Kind::RightsManaged;
    }
    if has("EncryptionInfo") || has("EncryptedPackage") {
        return Ole2Kind::EncryptedOoxml;
    }
    if has("WordDocument") {
        return Ole2Kind::LegacyDoc;
    }
    if has("Workbook") || has("Book") {
        return Ole2Kind::LegacyXls;
    }
    if has("PowerPoint Document") {
        return Ole2Kind::LegacyPpt;
    }
    Ole2Kind::OtherOle2
}

fn read_directory_entry_names<R: Read + Seek>(reader: &mut R) -> Result<Vec<String>, ()> {
    let file_len = reader.seek(SeekFrom::End(0)).map_err(|_| ())?;
    if file_len < 512 {
        return Err(());
    }
    reader.seek(SeekFrom::Start(0)).map_err(|_| ())?;
    let mut header = [0u8; 512];
    reader.read_exact(&mut header).map_err(|_| ())?;
    if header[0..8] != OLE2_MAGIC {
        return Err(());
    }

    let sector_shift = u16::from_le_bytes([header[30], header[31]]);
    if sector_shift != 9 && sector_shift != 12 {
        return Err(());
    }
    let sector_size = 1u64 << sector_shift;
    let first_dir_sector = u32::from_le_bytes([header[48], header[49], header[50], header[51]]);

    // Load the initial 109 DIFAT entries stored directly in the 512-byte header (offsets 76..512).
    let mut fat_sector_ids = Vec::with_capacity(109);
    for chunk in header[76..512].as_chunks::<4>().0 {
        let sid = u32::from_le_bytes(*chunk);
        if sid == FREE_SECTOR || sid == END_OF_CHAIN || sid == FAT_SECTOR || sid == DIFAT_SECTOR {
            break;
        }
        fat_sector_ids.push(sid);
    }

    let entries_per_fat_sector = (sector_size / 4) as usize;
    let mut fat = Vec::new();
    let mut sector_buf = vec![0u8; sector_size as usize];
    for sid in fat_sector_ids.into_iter().take(64) {
        let Some(offset) = sector_offset(sid, sector_size) else {
            break;
        };
        if offset.saturating_add(sector_size) > file_len {
            break;
        }
        reader.seek(SeekFrom::Start(offset)).map_err(|_| ())?;
        reader.read_exact(&mut sector_buf).map_err(|_| ())?;
        for chunk in sector_buf
            .as_chunks::<4>()
            .0
            .iter()
            .take(entries_per_fat_sector)
        {
            fat.push(u32::from_le_bytes(*chunk));
        }
    }

    let mut names = Vec::new();
    let mut visited = HashSet::new();
    let mut current = first_dir_sector;
    for _ in 0..MAX_DIR_SECTORS {
        if current == END_OF_CHAIN
            || current == FREE_SECTOR
            || current == FAT_SECTOR
            || current == DIFAT_SECTOR
            || !visited.insert(current)
        {
            break;
        }
        let Some(offset) = sector_offset(current, sector_size) else {
            break;
        };
        if offset.saturating_add(sector_size) > file_len {
            break;
        }
        reader.seek(SeekFrom::Start(offset)).map_err(|_| ())?;
        reader.read_exact(&mut sector_buf).map_err(|_| ())?;

        for entry in sector_buf.as_chunks::<128>().0 {
            let obj_type = entry[66];
            if obj_type == 0 {
                continue;
            }
            let name_bytes_len = u16::from_le_bytes([entry[64], entry[65]]) as usize;
            if !(2..=64).contains(&name_bytes_len) || !name_bytes_len.is_multiple_of(2) {
                continue;
            }
            // Strip the trailing UTF-16 NUL code unit.
            let units: Vec<u16> = entry[0..name_bytes_len - 2]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let name = String::from_utf16_lossy(&units);
            if !name.is_empty() {
                names.push(name);
            }
        }

        match fat.get(current as usize).copied() {
            Some(next) => current = next,
            None => break,
        }
    }
    Ok(names)
}

fn sector_offset(sector_id: u32, sector_size: u64) -> Option<u64> {
    u64::from(sector_id)
        .checked_add(1)?
        .checked_mul(sector_size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn build_synthetic_ole2(stream_names: &[&str]) -> Vec<u8> {
        // Sector size = 512 bytes: header (512) + FAT sector 0 (512) + directory sector 1 (512).
        let mut buf = vec![0u8; 512 * 3];
        buf[0..8].copy_from_slice(&OLE2_MAGIC);
        buf[24..26].copy_from_slice(&0x003Eu16.to_le_bytes()); // minor version
        buf[26..28].copy_from_slice(&0x0003u16.to_le_bytes()); // major v3
        buf[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes()); // little-endian
        buf[30..32].copy_from_slice(&9u16.to_le_bytes()); // 512-byte sectors
        buf[44..48].copy_from_slice(&1u32.to_le_bytes()); // 1 FAT sector
        buf[48..52].copy_from_slice(&1u32.to_le_bytes()); // first dir sector = 1
        // DIFAT[0] = sector 0; rest FREE_SECTOR
        buf[76..80].copy_from_slice(&0u32.to_le_bytes());
        for off in (80..512).step_by(4) {
            buf[off..off + 4].copy_from_slice(&FREE_SECTOR.to_le_bytes());
        }
        // FAT sector 0 at offset 512: [0]=FAT_SECTOR, [1]=END_OF_CHAIN
        buf[512..516].copy_from_slice(&FAT_SECTOR.to_le_bytes());
        buf[516..520].copy_from_slice(&END_OF_CHAIN.to_le_bytes());
        for off in (520..1024).step_by(4) {
            buf[off..off + 4].copy_from_slice(&FREE_SECTOR.to_le_bytes());
        }
        // Directory sector 1 at offset 1024: up to 4 entries of 128 bytes.
        let mut all_names = vec!["Root Entry"];
        all_names.extend_from_slice(stream_names);
        for (idx, name) in all_names.into_iter().take(4).enumerate() {
            let base = 1024 + idx * 128;
            let utf16: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            for (i, u) in utf16.iter().take(32).enumerate() {
                buf[base + i * 2..base + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
            }
            let byte_len = (utf16.len().min(32) * 2) as u16;
            buf[base + 64..base + 66].copy_from_slice(&byte_len.to_le_bytes());
            buf[base + 66] = if idx == 0 { 5 } else { 2 }; // Root Storage or Stream
        }
        buf
    }

    #[test]
    fn classifies_encrypted_rms_and_legacy_office_ole2_containers() {
        let enc = build_synthetic_ole2(&["EncryptionInfo", "EncryptedPackage"]);
        assert_eq!(
            classify_ole2(&mut Cursor::new(enc)),
            Ole2Kind::EncryptedOoxml
        );

        // A password-encrypted file also has a DataSpaces storage; it must not be called RMS.
        let enc_with_dataspaces =
            build_synthetic_ole2(&["\x06DataSpaces", "EncryptionInfo", "EncryptedPackage"]);
        assert_eq!(
            classify_ole2(&mut Cursor::new(enc_with_dataspaces)),
            Ole2Kind::EncryptedOoxml
        );

        let rms = build_synthetic_ole2(&[
            "\x06DataSpaces",
            "\x09DRMEncryptedDataSpace",
            "EncryptedPackage",
        ]);
        assert_eq!(
            classify_ole2(&mut Cursor::new(rms)),
            Ole2Kind::RightsManaged
        );

        let doc = build_synthetic_ole2(&["WordDocument"]);
        assert_eq!(classify_ole2(&mut Cursor::new(doc)), Ole2Kind::LegacyDoc);

        let xls = build_synthetic_ole2(&["Workbook"]);
        assert_eq!(classify_ole2(&mut Cursor::new(xls)), Ole2Kind::LegacyXls);

        let ppt = build_synthetic_ole2(&["PowerPoint Document"]);
        assert_eq!(classify_ole2(&mut Cursor::new(ppt)), Ole2Kind::LegacyPpt);

        // Truncated or cyclic garbage must never panic.
        assert_eq!(
            classify_ole2(&mut Cursor::new(vec![0xD0; 20])),
            Ole2Kind::OtherOle2
        );
    }
}
