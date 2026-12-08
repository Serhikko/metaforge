//! Strict ZIP central-directory pre-validator, counting-reader byte budgets, and
//! order/CRC-preserving OOXML container reader & writer (ADR-011, O2, O3, O6, O7).
//!
//! Because `zip` 9.x disables header-consistency enforcement by default and has had parser-differential
//! advisories, every archive passes our own strict central-directory and local-header validation before
//! `zip::ZipArchive` reads any entry.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom, Write};

use zip::read::ZipFile;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::engines::timestamps::rules::ArchiveTimestampSummary;
use crate::engines::timestamps::typed_time::TypedTime;
use crate::error::AppError;

/// Maximum ZIP entries accepted in a single OOXML package (O7).
pub const MAX_ZIP_ENTRIES: usize = 10_000;
/// Maximum actual inflated bytes for any single XML part (256 MiB, O7).
pub const MAX_XML_PART_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum total actual inflated bytes read across one inspect/clean pass (1 GiB, O7).
pub const MAX_TOTAL_INFLATED_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum inflated bytes that the streamed reads of SpreadsheetML parts may take together in one
/// inspection, clean or verification (8 GiB, on top of [`MAX_TOTAL_INFLATED_BYTES`]). A streamed
/// read holds one XML event at a time, never the whole part, so this bounds time, not memory; each
/// read is also held to the size its directory entry declares ([`EntryStream`]).
pub const MAX_STREAMED_INFLATED_BYTES: u64 = 8 * 1024 * 1024 * 1024;

const SIG_LOCAL_HEADER: u32 = 0x0403_4B50;
const SIG_CENTRAL_HEADER: u32 = 0x0201_4B50;
const SIG_EOCD: u32 = 0x0605_4B50;
const SIG_ZIP64_EOCD: u32 = 0x0606_4B50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4B50;

const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;
const FLAG_STRONG_ENCRYPTION: u16 = 0x0040;
const FLAG_UTF8: u16 = 0x0800;

const EXTRA_ID_ZIP64: u16 = 0x0001;
const EXTRA_ID_UNICODE_PATH: u16 = 0x7075;
const EXTRA_ID_EXTENDED_TIMESTAMP: u16 = 0x5455;
const EXTRA_ID_NTFS_TIMESTAMP: u16 = 0x000A;
/// Info-ZIP "Unix (old)" extra field: access and modification times plus owner ids.
const EXTRA_ID_INFOZIP_UNIX_OLD: u16 = 0x5855;

/// DOS date for `1980-01-01`: `(0 << 9) | (1 << 5) | 1 = 0x0021`.
pub const OFFICE_1980_DOS_DATE: u16 = 0x0021;
/// DOS time for `00:00:00`.
pub const OFFICE_1980_DOS_TIME: u16 = 0x0000;

/// Validated metadata for one entry in the central directory, in exact archive order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedEntry {
    pub name: String,
    pub compression_method: u16,
    pub crc32: u32,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub dos_date: u16,
    pub dos_time: u16,
    /// True when either header carries a timestamp extra field (`0x5455`, `0x000A` or `0x5855`).
    pub has_extended_timestamp_extra: bool,
    /// Ids of every extra field other than ZIP64 found in the local or central header.
    pub extra_field_ids: Vec<u16>,
    /// True when the central directory stores a per-entry comment.
    pub has_comment: bool,
    pub local_header_offset: u64,
}

impl ValidatedEntry {
    /// True if the entry's DOS timestamp is `1980-01-01 00:00:00` and carries no extended timestamp extra.
    pub fn is_office_1980(&self) -> bool {
        self.dos_date == OFFICE_1980_DOS_DATE
            && self.dos_time == OFFICE_1980_DOS_TIME
            && !self.has_extended_timestamp_extra
    }

    /// True if the entry looks exactly like one written by Office: 1980-01-01 timestamp, no extra
    /// fields (other than ZIP64) and no entry comment.
    pub fn is_office_clean(&self) -> bool {
        self.is_office_1980() && self.extra_field_ids.is_empty() && !self.has_comment
    }

    pub fn dos_typed_time(&self) -> Option<TypedTime> {
        dos_to_typed_time(self.dos_date, self.dos_time)
    }
}

/// Output of strict pre-validation of an OOXML ZIP container.
#[derive(Clone, Debug)]
pub struct ValidatedContainer {
    pub entries: Vec<ValidatedEntry>,
    pub archive_timestamps: ArchiveTimestampSummary,
    /// Length in bytes of the archive-level comment stored after the end record.
    pub archive_comment_len: usize,
    /// ASCII-lowercased entry name -> index into `entries` (names are unique case-insensitively).
    index: HashMap<String, usize>,
}

impl ValidatedContainer {
    /// Case-insensitive (ASCII) lookup, matching OPC part-name equivalence.
    pub fn find_entry(&self, name: &str) -> Option<&ValidatedEntry> {
        let idx = *self.index.get(&name.to_ascii_lowercase())?;
        self.entries.get(idx)
    }

    /// True if any entry carries a per-entry comment or the archive carries a comment.
    pub fn has_zip_comments(&self) -> bool {
        self.archive_comment_len > 0 || self.entries.iter().any(|e| e.has_comment)
    }

    /// Snapshot of `(name, crc32, uncompressed_size)` keyed by exact entry name for post-write invariant checks (F2).
    pub fn crc_map(&self) -> HashMap<String, (u32, u64)> {
        self.entries
            .iter()
            .map(|e| (e.name.clone(), (e.crc32, e.uncompressed_size)))
            .collect()
    }
}

/// Shared total-inflated-bytes budget for one inspection or clean pass (O7).
#[derive(Debug)]
pub struct InflationBudget {
    remaining_total: u64,
}

impl InflationBudget {
    pub fn new(total_cap: u64) -> Self {
        Self {
            remaining_total: total_cap,
        }
    }

    pub fn default_ooxml() -> Self {
        Self::new(MAX_TOTAL_INFLATED_BYTES)
    }

    pub fn remaining(&self) -> u64 {
        self.remaining_total
    }

    /// Reserves `bytes` of the budget up front (used before decompressing an entry whose size the
    /// central directory declares). Fails with [`AppError::ArchiveLimitExceeded`] if not enough is left.
    pub fn charge(&mut self, bytes: u64) -> Result<(), AppError> {
        if bytes > self.remaining_total {
            return Err(AppError::ArchiveLimitExceeded);
        }
        self.remaining_total -= bytes;
        Ok(())
    }

    /// Reads all bytes from `reader` enforcing both `part_cap` and the shared `remaining_total` budget (O7).
    /// Fails with [`AppError::ArchiveLimitExceeded`] as soon as actual inflated bytes cross either limit.
    pub fn read_bounded<R: Read>(
        &mut self,
        reader: &mut R,
        part_cap: u64,
    ) -> Result<Vec<u8>, AppError> {
        let effective_cap = part_cap.min(self.remaining_total);
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        let mut read_this_part: u64 = 0;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let n64 = n as u64;
            if read_this_part.saturating_add(n64) > effective_cap {
                return Err(AppError::ArchiveLimitExceeded);
            }
            read_this_part += n64;
            self.remaining_total -= n64;
            out.extend_from_slice(&buf[..n]);
        }
        Ok(out)
    }
}

/// Validates a ZIP container strictly against O3, O6, and O7 before `zip::ZipArchive` reads it:
/// - Must start with `PK\x03\x04` at offset 0 (no leading garbage / SFX / polyglot).
/// - Must have no trailing garbage after the End of Central Directory (and comment).
/// - Must be single-disk (no multi-disk archives).
/// - Entry count must be in `1..=MAX_ZIP_ENTRIES`.
/// - Rejects duplicate entry names (case-insensitive), `\`, `..`, `.`, leading `/`, `:`, NUL, non-UTF-8.
/// - Rejects encrypted entries and methods other than Stored (0) or Deflate (8).
/// - Rejects mismatched Info-ZIP Unicode Path (`0x7075`) extra fields.
/// - Rejects local-vs-central header disagreements (name, method, critical flags, sizes/CRC when non-DD).
/// - Rejects overlapping entry data spans, and requires the first entry to start at offset 0
///   (gaps between entries are tolerated; nothing in them is ever read).
/// - Rejects an end record that is ambiguous: a second candidate that also reaches the end of the
///   file, or end-record signatures hidden inside the archive comment (parser differential).
pub fn validate_zip_container<R: Read + Seek>(
    reader: &mut R,
) -> Result<ValidatedContainer, AppError> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    if file_len < 22 {
        return Err(AppError::MalformedPackage);
    }

    // 1. Must start with a Local File Header at offset 0 (no leading garbage, P6/O6).
    reader.seek(SeekFrom::Start(0))?;
    let mut lead = [0u8; 4];
    reader.read_exact(&mut lead)?;
    if u32::from_le_bytes(lead) != SIG_LOCAL_HEADER {
        return Err(AppError::MalformedPackage);
    }

    // 2. Locate End of Central Directory (EOCD) scanning backwards up to max comment (65535) + 22 bytes.
    let tail_len = file_len.min(65_535 + 22) as usize;
    let tail_start = file_len - tail_len as u64;
    reader.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    reader.read_exact(&mut tail)?;

    let eocd_rel =
        find_valid_eocd(&tail, tail_start, file_len).ok_or(AppError::MalformedPackage)?;
    let eocd_offset = tail_start + eocd_rel as u64;
    let eocd = &tail[eocd_rel..eocd_rel + 22];
    let archive_comment_len = usize::from(read_u16(eocd, 20));

    let disk_num = read_u16(eocd, 4);
    let cd_start_disk = read_u16(eocd, 6);
    let entries_on_disk = read_u16(eocd, 8);
    let total_entries_16 = read_u16(eocd, 10);
    let cd_size_32 = read_u32(eocd, 12);
    let cd_offset_32 = read_u32(eocd, 16);

    // Reject multi-disk archives (O6).
    if disk_num != 0 || cd_start_disk != 0 || entries_on_disk != total_entries_16 {
        return Err(AppError::MalformedPackage);
    }

    let (total_entries, cd_size, cd_offset, cd_end_limit) =
        if total_entries_16 == u16::MAX || cd_size_32 == u32::MAX || cd_offset_32 == u32::MAX {
            parse_zip64_eocd(reader, eocd_offset)?
        } else {
            (
                u64::from(total_entries_16),
                u64::from(cd_size_32),
                u64::from(cd_offset_32),
                eocd_offset,
            )
        };

    if total_entries == 0 {
        return Err(AppError::MalformedPackage);
    }
    if total_entries > MAX_ZIP_ENTRIES as u64 {
        return Err(AppError::ArchiveLimitExceeded);
    }

    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or(AppError::MalformedPackage)?;
    // Central directory must end cleanly right at EOCD (or ZIP64 EOCD); no trailing/gap garbage.
    if cd_end != cd_end_limit {
        return Err(AppError::MalformedPackage);
    }
    if cd_size > 64 * 1024 * 1024 {
        return Err(AppError::ArchiveLimitExceeded);
    }

    // 3. Read entire central directory buffer and validate every entry + its local file header.
    reader.seek(SeekFrom::Start(cd_offset))?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    reader.read_exact(&mut cd_buf)?;

    let mut pos: usize = 0;
    let mut entries = Vec::with_capacity(total_entries as usize);
    let mut seen_lower: HashSet<String> = HashSet::with_capacity(total_entries as usize);
    let mut spans: Vec<(u64, u64)> = Vec::with_capacity(total_entries as usize);

    for _ in 0..total_entries {
        if pos + 46 > cd_buf.len() {
            return Err(AppError::MalformedPackage);
        }
        let hdr = &cd_buf[pos..pos + 46];
        if read_u32(hdr, 0) != SIG_CENTRAL_HEADER {
            return Err(AppError::MalformedPackage);
        }
        let cd_flags = read_u16(hdr, 8);
        let cd_method = read_u16(hdr, 10);
        let cd_time = read_u16(hdr, 12);
        let cd_date = read_u16(hdr, 14);
        let cd_crc = read_u32(hdr, 16);
        let cd_comp_32 = read_u32(hdr, 20);
        let cd_uncomp_32 = read_u32(hdr, 24);
        let name_len = read_u16(hdr, 28) as usize;
        let extra_len = read_u16(hdr, 30) as usize;
        let comment_len = read_u16(hdr, 32) as usize;
        let entry_disk = read_u16(hdr, 34);
        let lho_32 = read_u32(hdr, 42);

        if entry_disk != 0 {
            return Err(AppError::MalformedPackage);
        }
        // Reject encrypted entries and unsupported compression methods (O6).
        if (cd_flags & (FLAG_ENCRYPTED | FLAG_STRONG_ENCRYPTION)) != 0 {
            return Err(AppError::MalformedPackage);
        }
        if cd_method != 0 && cd_method != 8 {
            return Err(AppError::MalformedPackage);
        }

        let var_end = pos
            .checked_add(46)
            .and_then(|v| v.checked_add(name_len))
            .and_then(|v| v.checked_add(extra_len))
            .and_then(|v| v.checked_add(comment_len))
            .ok_or(AppError::MalformedPackage)?;
        if var_end > cd_buf.len() {
            return Err(AppError::MalformedPackage);
        }

        let name_bytes = &cd_buf[pos + 46..pos + 46 + name_len];
        let extra_bytes = &cd_buf[pos + 46 + name_len..pos + 46 + name_len + extra_len];
        pos = var_end;

        let name = validate_entry_name(name_bytes)?;
        let lower = name.to_ascii_lowercase();
        if !seen_lower.insert(lower) {
            return Err(AppError::MalformedPackage);
        }

        let cd_extra = inspect_extra_fields(
            extra_bytes,
            name_bytes,
            cd_uncomp_32 == u32::MAX,
            cd_comp_32 == u32::MAX,
            lho_32 == u32::MAX,
        )?;
        let cd_uncomp = cd_extra.uncomp_64.unwrap_or(u64::from(cd_uncomp_32));
        let cd_comp = cd_extra.comp_64.unwrap_or(u64::from(cd_comp_32));
        let lho = cd_extra.lho_64.unwrap_or(u64::from(lho_32));

        // 4. Cross-check the corresponding Local File Header (O6).
        if lho.saturating_add(30) > cd_offset {
            return Err(AppError::MalformedPackage);
        }
        reader.seek(SeekFrom::Start(lho))?;
        let mut lh = [0u8; 30];
        reader.read_exact(&mut lh)?;
        if read_u32(&lh, 0) != SIG_LOCAL_HEADER {
            return Err(AppError::MalformedPackage);
        }
        let lh_flags = read_u16(&lh, 6);
        let lh_method = read_u16(&lh, 8);
        let lh_time = read_u16(&lh, 10);
        let lh_date = read_u16(&lh, 12);
        let lh_crc = read_u32(&lh, 14);
        let lh_comp_32 = read_u32(&lh, 18);
        let lh_uncomp_32 = read_u32(&lh, 22);
        let lh_name_len = read_u16(&lh, 26) as usize;
        let lh_extra_len = read_u16(&lh, 28) as usize;

        // Critical flags, method, timestamps, and entry name must agree between local and central headers.
        let critical_flag_mask =
            FLAG_ENCRYPTED | FLAG_DATA_DESCRIPTOR | FLAG_STRONG_ENCRYPTION | FLAG_UTF8;
        if (lh_flags & critical_flag_mask) != (cd_flags & critical_flag_mask)
            || lh_method != cd_method
            || lh_time != cd_time
            || lh_date != cd_date
            || lh_name_len != name_len
        {
            return Err(AppError::MalformedPackage);
        }

        let lh_var_end = lho
            .checked_add(30)
            .and_then(|v| v.checked_add(lh_name_len as u64))
            .and_then(|v| v.checked_add(lh_extra_len as u64))
            .ok_or(AppError::MalformedPackage)?;
        if lh_var_end > cd_offset {
            return Err(AppError::MalformedPackage);
        }

        let mut lh_name = vec![0u8; lh_name_len];
        reader.read_exact(&mut lh_name)?;
        if lh_name != name_bytes {
            return Err(AppError::MalformedPackage);
        }
        let mut lh_extra_bytes = vec![0u8; lh_extra_len];
        reader.read_exact(&mut lh_extra_bytes)?;

        let lh_extra = inspect_extra_fields(
            &lh_extra_bytes,
            name_bytes,
            lh_uncomp_32 == u32::MAX,
            lh_comp_32 == u32::MAX,
            false,
        )?;
        let lh_uncomp = lh_extra.uncomp_64.unwrap_or(u64::from(lh_uncomp_32));
        let lh_comp = lh_extra.comp_64.unwrap_or(u64::from(lh_comp_32));

        let has_dd = (cd_flags & FLAG_DATA_DESCRIPTOR) != 0;
        if !has_dd {
            if lh_crc != cd_crc || lh_comp != cd_comp || lh_uncomp != cd_uncomp {
                return Err(AppError::MalformedPackage);
            }
        } else {
            // Data descriptor mode: local header sizes/CRC must be either zero or match the central directory.
            if (lh_crc != 0 && lh_crc != cd_crc)
                || (lh_comp != 0 && lh_comp != cd_comp)
                || (lh_uncomp != 0 && lh_uncomp != cd_uncomp)
            {
                return Err(AppError::MalformedPackage);
            }
        }

        let data_end = lh_var_end
            .checked_add(cd_comp)
            .ok_or(AppError::MalformedPackage)?;
        if data_end > cd_offset {
            return Err(AppError::MalformedPackage);
        }
        spans.push((lho, data_end));

        entries.push(ValidatedEntry {
            name,
            compression_method: cd_method,
            crc32: cd_crc,
            compressed_size: cd_comp,
            uncompressed_size: cd_uncomp,
            dos_date: cd_date,
            dos_time: cd_time,
            has_extended_timestamp_extra: cd_extra.has_ext_time || lh_extra.has_ext_time,
            extra_field_ids: {
                let mut ids = cd_extra.ids;
                for id in lh_extra.ids {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                ids
            },
            has_comment: comment_len > 0,
            local_header_offset: lho,
        });
    }

    // Must have consumed the central directory with zero trailing bytes inside it.
    if pos != cd_buf.len() {
        return Err(AppError::MalformedPackage);
    }

    // Reject overlapping entry ranges (a classic parser-differential vector).
    spans.sort_unstable_by_key(|&(start, _)| start);
    if spans.first().is_none_or(|&(start, _)| start != 0) {
        return Err(AppError::MalformedPackage);
    }
    for pair in spans.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(AppError::MalformedPackage);
        }
    }

    let archive_timestamps = summarize_archive_timestamps(&entries);
    let index = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (e.name.to_ascii_lowercase(), i))
        .collect();
    Ok(ValidatedContainer {
        entries,
        archive_timestamps,
        archive_comment_len,
        index,
    })
}

/// Opens `zip::ZipArchive` over an archive that already passed [`validate_zip_container`] and
/// confirms the library sees exactly the same entries (order, names, header offsets, CRC-32 and
/// sizes). Any disagreement means the two parsers read different central directories, so the
/// package is refused rather than inspected or rewritten from a view nobody validated.
pub fn open_validated_archive<R: Read + Seek>(
    mut reader: R,
    validated: &ValidatedContainer,
) -> Result<ZipArchive<R>, AppError> {
    reader.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(reader).map_err(|_| AppError::MalformedPackage)?;
    if archive.len() != validated.entries.len() || archive.offset() != 0 {
        return Err(AppError::MalformedPackage);
    }
    for (i, expected) in validated.entries.iter().enumerate() {
        let file = archive
            .by_index_raw(i)
            .map_err(|_| AppError::MalformedPackage)?;
        if file.name_raw() != expected.name.as_bytes()
            || file.header_start() != expected.local_header_offset
            || file.crc32() != expected.crc32
            || file.compressed_size() != expected.compressed_size
            || file.size() != expected.uncompressed_size
        {
            return Err(AppError::MalformedPackage);
        }
    }
    Ok(archive)
}

fn find_valid_eocd(tail: &[u8], tail_start: u64, file_len: u64) -> Option<usize> {
    if tail.len() < 22 {
        return None;
    }
    let mut found: Option<usize> = None;
    for i in (0..=tail.len() - 22).rev() {
        if read_u32(tail, i) == SIG_EOCD {
            let comment_len = u64::from(read_u16(tail, i + 20));
            let abs = tail_start + i as u64;
            if abs + 22 + comment_len == file_len {
                if found.is_some() {
                    // Two end records both reach the end of the file: parsers may pick different ones.
                    return None;
                }
                found = Some(i);
            }
        }
    }
    let i = found?;
    // Parsers that scan backwards for the last signature (without checking the comment length)
    // would stop at one that starts after the real record and still leaves room for a 22-byte
    // record before the end of the file: in the comment, or overlapping the record's own last
    // fields and the comment. A signature closer to the end than that cannot start a record, so
    // it is not checked (an archive whose central-directory offset happens to read as a signature
    // is valid).
    let last_record_start = tail.len() - 22;
    let hides_signature = (i + 1..=last_record_start).any(|j| {
        let sig = read_u32(tail, j);
        sig == SIG_EOCD || sig == SIG_ZIP64_EOCD || sig == SIG_ZIP64_LOCATOR
    });
    if hides_signature { None } else { Some(i) }
}

fn parse_zip64_eocd<R: Read + Seek>(
    reader: &mut R,
    eocd_offset: u64,
) -> Result<(u64, u64, u64, u64), AppError> {
    if eocd_offset < 20 {
        return Err(AppError::MalformedPackage);
    }
    let locator_offset = eocd_offset - 20;
    reader.seek(SeekFrom::Start(locator_offset))?;
    let mut loc = [0u8; 20];
    reader.read_exact(&mut loc)?;
    if read_u32(&loc, 0) != SIG_ZIP64_LOCATOR {
        return Err(AppError::MalformedPackage);
    }
    let disk_with_z64 = read_u32(&loc, 4);
    let z64_offset = read_u64(&loc, 8);
    let total_disks = read_u32(&loc, 16);
    if disk_with_z64 != 0 || total_disks > 1 || z64_offset.saturating_add(56) > locator_offset {
        return Err(AppError::MalformedPackage);
    }
    reader.seek(SeekFrom::Start(z64_offset))?;
    let mut z64 = [0u8; 56];
    reader.read_exact(&mut z64)?;
    if read_u32(&z64, 0) != SIG_ZIP64_EOCD {
        return Err(AppError::MalformedPackage);
    }
    // The ZIP64 end record must run exactly up to its locator (its size field excludes the
    // leading 12 bytes), leaving no room for a second, hidden record.
    let record_size = read_u64(&z64, 4);
    if z64_offset
        .checked_add(12)
        .and_then(|v| v.checked_add(record_size))
        != Some(locator_offset)
    {
        return Err(AppError::MalformedPackage);
    }
    let disk_num = read_u32(&z64, 16);
    let cd_start_disk = read_u32(&z64, 20);
    let entries_disk = read_u64(&z64, 24);
    let total_entries = read_u64(&z64, 32);
    let cd_size = read_u64(&z64, 40);
    let cd_offset = read_u64(&z64, 48);
    if disk_num != 0 || cd_start_disk != 0 || entries_disk != total_entries {
        return Err(AppError::MalformedPackage);
    }
    Ok((total_entries, cd_size, cd_offset, z64_offset))
}

struct ExtraInspect {
    uncomp_64: Option<u64>,
    comp_64: Option<u64>,
    lho_64: Option<u64>,
    has_ext_time: bool,
    /// Ids of all extra fields except ZIP64, in order of first appearance.
    ids: Vec<u16>,
}

fn inspect_extra_fields(
    extra: &[u8],
    raw_name: &[u8],
    need_uncomp64: bool,
    need_comp64: bool,
    need_lho64: bool,
) -> Result<ExtraInspect, AppError> {
    let mut out = ExtraInspect {
        uncomp_64: None,
        comp_64: None,
        lho_64: None,
        has_ext_time: false,
        ids: Vec::new(),
    };
    let mut i = 0;
    while i < extra.len() {
        if i + 4 > extra.len() {
            return Err(AppError::MalformedPackage);
        }
        let id = read_u16(extra, i);
        let len = read_u16(extra, i + 2) as usize;
        i += 4;
        if i + len > extra.len() {
            return Err(AppError::MalformedPackage);
        }
        let body = &extra[i..i + len];
        i += len;
        if id != EXTRA_ID_ZIP64 && !out.ids.contains(&id) {
            out.ids.push(id);
        }

        match id {
            EXTRA_ID_ZIP64 => {
                let mut cur = 0;
                if need_uncomp64 {
                    if cur + 8 > body.len() {
                        return Err(AppError::MalformedPackage);
                    }
                    out.uncomp_64 = Some(read_u64(body, cur));
                    cur += 8;
                }
                if need_comp64 {
                    if cur + 8 > body.len() {
                        return Err(AppError::MalformedPackage);
                    }
                    out.comp_64 = Some(read_u64(body, cur));
                    cur += 8;
                }
                if need_lho64 {
                    if cur + 8 > body.len() {
                        return Err(AppError::MalformedPackage);
                    }
                    out.lho_64 = Some(read_u64(body, cur));
                }
            }
            EXTRA_ID_UNICODE_PATH => {
                // O6 (Nov 2026 advisory): reject if 0x7075 Unicode name disagrees with raw entry name.
                if body.len() < 5 || body[0] != 1 {
                    return Err(AppError::MalformedPackage);
                }
                let unicode_name = &body[5..];
                if unicode_name != raw_name {
                    return Err(AppError::MalformedPackage);
                }
            }
            EXTRA_ID_EXTENDED_TIMESTAMP | EXTRA_ID_NTFS_TIMESTAMP | EXTRA_ID_INFOZIP_UNIX_OLD => {
                out.has_ext_time = true;
            }
            _ => {}
        }
    }
    Ok(out)
}

fn validate_entry_name(bytes: &[u8]) -> Result<String, AppError> {
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(AppError::MalformedPackage);
    }
    let name = std::str::from_utf8(bytes).map_err(|_| AppError::MalformedPackage)?;
    if name.starts_with('/') || name.contains('\\') || name.contains(':') {
        return Err(AppError::MalformedPackage);
    }
    // Reject empty segments (`//`) except an optional single trailing slash for directory entries,
    // and reject `.` or `..` segments.
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    if trimmed.is_empty() {
        return Err(AppError::MalformedPackage);
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(AppError::MalformedPackage);
        }
    }
    Ok(name.to_owned())
}

fn summarize_archive_timestamps(entries: &[ValidatedEntry]) -> ArchiveTimestampSummary {
    let mut all_office_1980 = true;
    let mut min_tuple: Option<(u16, u16, TypedTime)> = None;
    let mut max_tuple: Option<(u16, u16, TypedTime)> = None;

    for e in entries {
        if !e.is_office_1980() {
            all_office_1980 = false;
        }
        if let Some(tt) = e.dos_typed_time() {
            let key = (e.dos_date, e.dos_time);
            if min_tuple.as_ref().is_none_or(|(d, t, _)| key < (*d, *t)) {
                min_tuple = Some((e.dos_date, e.dos_time, tt));
            }
            if max_tuple.as_ref().is_none_or(|(d, t, _)| key > (*d, *t)) {
                max_tuple = Some((e.dos_date, e.dos_time, tt));
            }
        }
    }

    ArchiveTimestampSummary {
        entry_count: entries.len(),
        min: min_tuple.map(|(_, _, t)| t),
        max: max_tuple.map(|(_, _, t)| t),
        all_office_1980,
    }
}

/// Decodes a DOS date + time pair into a zone-less [`TypedTime::Local`].
pub fn dos_to_typed_time(dos_date: u16, dos_time: u16) -> Option<TypedTime> {
    let year = 1980 + i32::from(dos_date >> 9);
    let month = ((dos_date >> 5) & 0x0F) as u8;
    let day = (dos_date & 0x1F) as u8;
    let hour = (dos_time >> 11) as u8;
    let minute = ((dos_time >> 5) & 0x3F) as u8;
    let second = ((dos_time & 0x1F) * 2) as u8;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    Some(TypedTime::Local {
        year,
        month,
        day,
        hour,
        minute,
        second,
        nanos: 0,
    })
}

/// Reads an entry by exact name from an already-validated `ZipArchive` using the O7 counting budget.
pub fn read_entry_bounded<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    budget: &mut InflationBudget,
    part_cap: u64,
) -> Result<Vec<u8>, AppError> {
    let mut entry = archive
        .by_name(name)
        .map_err(|_| AppError::MalformedPackage)?;
    budget.read_bounded(&mut entry, part_cap)
}

/// An I/O error that carries an [`AppError`], so a reader can say why it stopped (a limit, or an
/// entry longer or shorter than declared) through code that only passes I/O errors on.
pub fn fault(error: AppError) -> io::Error {
    io::Error::other(error)
}

/// The [`AppError`] an I/O error carries, when [`fault`] made it.
pub fn app_error_in(error: &io::Error) -> Option<AppError> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<AppError>())
        .cloned()
}

/// One entry's inflated content, read as it arrives instead of being collected first. The stream
/// is held to the size the central directory declares: more bytes, or fewer by its end, fail as
/// [`AppError::MalformedPackage`]. Every byte is charged to `budget`, which fails as
/// [`AppError::ArchiveLimitExceeded`] once spent. Both failures travel as [`fault`]s. The `zip`
/// reader checks the entry's CRC-32 when the stream reaches its end.
pub struct EntryStream<'b, R> {
    inner: R,
    declared: u64,
    read: u64,
    budget: &'b mut InflationBudget,
}

impl<'b, R: Read> EntryStream<'b, R> {
    pub fn new(inner: R, declared: u64, budget: &'b mut InflationBudget) -> Self {
        Self {
            inner,
            declared,
            read: 0,
            budget,
        }
    }
}

impl<R: Read> Read for EntryStream<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        if n == 0 {
            if self.read != self.declared {
                return Err(fault(AppError::MalformedPackage));
            }
            return Ok(0);
        }
        let n64 = n as u64;
        self.read = self.read.saturating_add(n64);
        if self.read > self.declared {
            return Err(fault(AppError::MalformedPackage));
        }
        self.budget.charge(n64).map_err(fault)?;
        Ok(n)
    }
}

/// Opens an entry of an already-validated archive as an [`EntryStream`].
pub fn open_entry_stream<'a, R: Read + Seek>(
    archive: &'a mut ZipArchive<R>,
    validated: &ValidatedContainer,
    name: &str,
    budget: &'a mut InflationBudget,
) -> Result<EntryStream<'a, ZipFile<'a, R>>, AppError> {
    let meta = validated
        .find_entry(name)
        .ok_or(AppError::MalformedPackage)?;
    let entry = archive
        .by_name(&meta.name)
        .map_err(|_| AppError::MalformedPackage)?;
    Ok(EntryStream::new(entry, meta.uncompressed_size, budget))
}

/// Entries rewritten while the archive is copied, without ever being held whole in memory: each is
/// read from the source as it inflates (an [`EntryStream`] charged to `budget`), and `rewrite`
/// writes its new content straight into the output entry.
pub struct StreamedRewrites<'a> {
    /// Exact names of the entries to rewrite.
    pub names: &'a HashSet<String>,
    pub budget: &'a mut InflationBudget,
    pub rewrite: &'a mut RewriteEntry<'a>,
}

/// Writes the new content of the named entry from its original content.
pub type RewriteEntry<'a> =
    dyn FnMut(&str, &mut dyn Read, &mut dyn Write) -> Result<(), AppError> + 'a;

/// Rewrites an OOXML package preserving original entry order (O2):
/// - Entries in `remove` are omitted.
/// - Entries in `replace` are written with explicit `1980-01-01 00:00:00` timestamp and no extra fields.
/// - Untouched entries are copied raw (`raw_copy_file`), which keeps their compressed bytes, extra
///   fields and comments exactly.
/// - When `normalise` holds a budget, an untouched entry that does not already look like an Office
///   entry (a non-1980 time, any extra field other than ZIP64, or an entry comment) is re-written as
///   Office writes it: `1980-01-01`, no extra fields, no comment. An entry whose only differences
///   are its time and an extended-timestamp extra field (`0x5455`) is raw-copied with a new time,
///   which drops that field without decompressing. The `zip` crate's raw copy carries every other
///   extra field (such as NTFS times, `0x000A`) and the entry comment over, so those entries are
///   decompressed and recompressed instead, and the size the central directory declares for each is
///   charged to the budget first; their content (CRC-32 and size) is unchanged and is checked again
///   by the verifier.
/// - Entries named in `streamed` are rewritten as they are copied (see [`StreamedRewrites`]) and
///   written like replaced entries; whatever the rewrite leaves unread is still read, so the size
///   the directory declares and the CRC-32 are checked for every one of them.
/// - New entries in `add` (if any, not already in original) are appended at the end with `1980-01-01`.
/// - The archive-level comment is never copied.
#[allow(clippy::too_many_arguments)]
pub fn write_rebuilt_container<R: Read + Seek, W: Write + Seek>(
    src_reader: R,
    validated: &ValidatedContainer,
    dst_writer: W,
    remove: &HashSet<String>,
    replace: &HashMap<String, Vec<u8>>,
    add: &[(String, Vec<u8>)],
    mut normalise: Option<&mut InflationBudget>,
    mut streamed: Option<StreamedRewrites<'_>>,
) -> Result<W, AppError> {
    let mut src = open_validated_archive(src_reader, validated)?;
    let mut dst = ZipWriter::new(dst_writer);

    let office_options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::default());

    for entry_meta in &validated.entries {
        let lower = entry_meta.name.to_ascii_lowercase();
        if remove.contains(&lower) {
            continue;
        }
        if let Some(streamed) = streamed.as_mut()
            && streamed.names.contains(&entry_meta.name)
        {
            if replace.contains_key(&entry_meta.name) {
                return Err(AppError::Internal);
            }
            let entry = src
                .by_name(&entry_meta.name)
                .map_err(|_| AppError::MalformedPackage)?;
            let mut original =
                EntryStream::new(entry, entry_meta.uncompressed_size, streamed.budget);
            let options =
                office_options.large_file(entry_meta.uncompressed_size >= u64::from(u32::MAX));
            dst.start_file(&entry_meta.name, options)
                .map_err(zip_write_err)?;
            (streamed.rewrite)(&entry_meta.name, &mut original, &mut dst)?;
            io::copy(&mut original, &mut io::sink())
                .map_err(|e| app_error_in(&e).unwrap_or(AppError::MalformedPackage))?;
            continue;
        }
        if let Some(new_bytes) = replace.get(&entry_meta.name) {
            dst.start_file(&entry_meta.name, office_options)
                .map_err(zip_write_err)?;
            dst.write_all(new_bytes)?;
            continue;
        }
        let mut entry = src
            .by_name(&entry_meta.name)
            .map_err(|_| AppError::MalformedPackage)?;
        match normalise.as_deref_mut() {
            Some(_) if entry_meta.is_office_clean() => {
                dst.raw_copy_file(entry).map_err(zip_write_err)?;
            }
            Some(_) if only_time_differs(entry_meta) => {
                dst.raw_copy_file_touch(entry, DateTime::default(), None)
                    .map_err(zip_write_err)?;
            }
            Some(budget) => {
                budget.charge(entry_meta.uncompressed_size)?;
                copy_entry_as_office(&mut entry, entry_meta, &mut dst)?;
            }
            None => {
                dst.raw_copy_file(entry).map_err(zip_write_err)?;
            }
        }
    }

    for (name, bytes) in add {
        dst.start_file(name, office_options)
            .map_err(zip_write_err)?;
        dst.write_all(bytes)?;
    }

    dst.finish().map_err(zip_write_err)
}

/// True when an entry differs from the Office form only by its time and an extended-timestamp extra
/// field, which a raw copy with a new time removes.
fn only_time_differs(meta: &ValidatedEntry) -> bool {
    !meta.has_comment
        && meta
            .extra_field_ids
            .iter()
            .all(|id| *id == EXTRA_ID_EXTENDED_TIMESTAMP)
}

/// Streams one entry's content into a fresh entry written the way Office writes it (1980-01-01,
/// no extra fields, no comment), keeping its compression method. Reads stop one byte past the size
/// the central directory declared, so a lying entry cannot inflate without bound, and the `zip`
/// reader checks the CRC-32 at the end of the stream.
fn copy_entry_as_office<R: Read, W: Write + Seek>(
    entry: &mut R,
    meta: &ValidatedEntry,
    dst: &mut ZipWriter<W>,
) -> Result<(), AppError> {
    let method = if meta.compression_method == 0 {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    };
    let options = SimpleFileOptions::default()
        .compression_method(method)
        .last_modified_time(DateTime::default())
        .large_file(meta.uncompressed_size >= u64::from(u32::MAX));
    if meta.name.ends_with('/') {
        if meta.uncompressed_size != 0 {
            return Err(AppError::MalformedPackage);
        }
        dst.add_directory(meta.name.as_str(), options)
            .map_err(zip_write_err)?;
        return Ok(());
    }
    dst.start_file(meta.name.as_str(), options)
        .map_err(zip_write_err)?;
    let mut limited = entry.take(meta.uncompressed_size.saturating_add(1));
    let mut buf = vec![0u8; 64 * 1024];
    let mut copied: u64 = 0;
    loop {
        // A read failure here is corrupt or inconsistent entry data (including a CRC mismatch),
        // not a problem with the destination.
        let n = limited
            .read(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        if n == 0 {
            break;
        }
        copied += n as u64;
        if copied > meta.uncompressed_size {
            return Err(AppError::MalformedPackage);
        }
        dst.write_all(&buf[..n])?;
    }
    if copied != meta.uncompressed_size {
        return Err(AppError::MalformedPackage);
    }
    Ok(())
}

fn zip_write_err(error: zip::result::ZipError) -> AppError {
    match error {
        zip::result::ZipError::Io(io_err) => AppError::from(io_err),
        _ => AppError::MalformedPackage,
    }
}

fn read_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn an_entry_stream_is_held_to_its_declared_size_and_charges_every_byte() {
        let read_all = |data: &[u8], declared: u64, budget: &mut InflationBudget| {
            let mut out = Vec::new();
            EntryStream::new(data, declared, budget)
                .read_to_end(&mut out)
                .map(|_| out)
                .map_err(|e| app_error_in(&e))
        };
        let mut budget = InflationBudget::new(100);
        assert_eq!(read_all(b"abcdef", 6, &mut budget), Ok(b"abcdef".to_vec()));
        // More bytes than declared, or fewer by the end: the entry is not what the archive says.
        assert_eq!(
            read_all(b"abcdef", 5, &mut budget),
            Err(Some(AppError::MalformedPackage))
        );
        assert_eq!(
            read_all(b"abcdef", 7, &mut budget),
            Err(Some(AppError::MalformedPackage))
        );
        // Every byte is charged: 6 + 6 of the 100 are spent, and a smaller budget runs out.
        assert_eq!(budget.remaining(), 88);
        let mut small = InflationBudget::new(4);
        assert_eq!(
            read_all(b"abcdef", 6, &mut small),
            Err(Some(AppError::ArchiveLimitExceeded))
        );
    }

    fn make_minimal_zip(entries: &[(&str, &[u8])], stamp: DateTime) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(stamp);
            for (name, data) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn validates_clean_zip_and_detects_1980_vs_non_1980_stamps() {
        let bytes_1980 = make_minimal_zip(
            &[("a.xml", b"<a/>"), ("b.xml", b"<b/>")],
            DateTime::default(),
        );
        let valid = validate_zip_container(&mut Cursor::new(&bytes_1980)).unwrap();
        assert_eq!(valid.entries.len(), 2);
        assert!(valid.archive_timestamps.all_office_1980);

        let dt2025 = DateTime::from_date_and_time(2025, 6, 15, 10, 30, 0).unwrap();
        let bytes_2025 = make_minimal_zip(&[("a.xml", b"<a/>")], dt2025);
        let valid2 = validate_zip_container(&mut Cursor::new(&bytes_2025)).unwrap();
        assert!(!valid2.archive_timestamps.all_office_1980);
    }

    #[test]
    fn rejects_leading_and_trailing_garbage_and_traversal_and_duplicates() {
        let good = make_minimal_zip(
            &[("word/document.xml", b"<w:document/>")],
            DateTime::default(),
        );

        // Leading garbage
        let mut leading = b"JUNK".to_vec();
        leading.extend_from_slice(&good);
        assert_eq!(
            validate_zip_container(&mut Cursor::new(&leading)).unwrap_err(),
            AppError::MalformedPackage
        );

        // Trailing garbage
        let mut trailing = good.clone();
        trailing.extend_from_slice(b"EXTRA");
        assert_eq!(
            validate_zip_container(&mut Cursor::new(&trailing)).unwrap_err(),
            AppError::MalformedPackage
        );

        // Bad entry names
        for bad in [
            "../evil.xml",
            "/abs.xml",
            "a\\b.xml",
            "C:drive.xml",
            "a//b.xml",
        ] {
            assert_eq!(
                validate_entry_name(bad.as_bytes()),
                Err(AppError::MalformedPackage),
                "{bad}"
            );
        }

        // Case-insensitive duplicate entry crafted in central directory
        let dup = {
            let mut cursor = Cursor::new(Vec::new());
            let mut w = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().last_modified_time(DateTime::default());
            w.start_file("word/document.xml", opts).unwrap();
            w.write_all(b"<a/>").unwrap();
            w.start_file("WORD/Document.xml", opts).unwrap();
            w.write_all(b"<b/>").unwrap();
            w.finish().unwrap();
            cursor.into_inner()
        };
        assert_eq!(
            validate_zip_container(&mut Cursor::new(&dup)).unwrap_err(),
            AppError::MalformedPackage
        );
    }

    #[test]
    fn rejects_unicode_path_extra_field_mismatch() {
        // Build a ZIP with a 0x7075 Unicode Path extra field whose name differs from the raw name.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = ZipWriter::new(&mut cursor);
            let mut opts = zip::write::FullFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(DateTime::default());
            let mut payload = vec![1u8]; // version 1
            payload.extend_from_slice(&0u32.to_le_bytes()); // crc
            payload.extend_from_slice(b"evil/other.xml"); // mismatched name
            opts.add_extra_field(EXTRA_ID_UNICODE_PATH, payload, false)
                .unwrap();
            w.start_file("word/document.xml", opts).unwrap();
            w.write_all(b"<w:document/>").unwrap();
            w.finish().unwrap();
        }
        assert_eq!(
            validate_zip_container(&mut Cursor::new(cursor.into_inner())).unwrap_err(),
            AppError::MalformedPackage
        );
    }

    #[test]
    fn counting_budget_stops_zip_bomb_regardless_of_ratio() {
        // Highly compressible zeros (1000:1 ratio) must be accepted under cap and rejected over cap.
        let payload = vec![b'A'; 100_000];
        let z = make_minimal_zip(&[("big.xml", &payload)], DateTime::default());
        let mut arc = ZipArchive::new(Cursor::new(&z)).unwrap();

        let mut ok_budget = InflationBudget::new(200_000);
        let bytes = read_entry_bounded(&mut arc, "big.xml", &mut ok_budget, 150_000).unwrap();
        assert_eq!(bytes.len(), 100_000);

        let mut tight_budget = InflationBudget::new(50_000);
        assert_eq!(
            read_entry_bounded(&mut arc, "big.xml", &mut tight_budget, 200_000),
            Err(AppError::ArchiveLimitExceeded)
        );
    }

    #[test]
    fn rejects_end_record_signature_hidden_in_archive_comment() {
        let good = make_minimal_zip(&[("a.xml", b"<a/>")], DateTime::default());

        // An ordinary archive comment is accepted and reported.
        let mut with_comment = good.clone();
        let n = with_comment.len();
        with_comment[n - 2..n].copy_from_slice(&5u16.to_le_bytes());
        with_comment.extend_from_slice(b"hello");
        let v = validate_zip_container(&mut Cursor::new(&with_comment)).unwrap();
        assert_eq!(v.archive_comment_len, 5);
        assert!(v.has_zip_comments());

        // A copy of the end record inside the comment that also reaches the end of the file:
        // two candidates, so the archive is ambiguous.
        let eocd_copy = good[good.len() - 22..].to_vec();
        let mut ambiguous = good.clone();
        let n = ambiguous.len();
        ambiguous[n - 2..n].copy_from_slice(&22u16.to_le_bytes());
        ambiguous.extend_from_slice(&eocd_copy);
        assert_eq!(
            validate_zip_container(&mut Cursor::new(&ambiguous)).unwrap_err(),
            AppError::MalformedPackage
        );

        // A copy that does not reach the end of the file is still a signature hidden in the
        // comment, which backwards-scanning parsers would stop at.
        let mut hidden = good.clone();
        let n = hidden.len();
        hidden[n - 2..n].copy_from_slice(&23u16.to_le_bytes());
        hidden.extend_from_slice(&eocd_copy);
        hidden.push(b'X');
        assert_eq!(
            validate_zip_container(&mut Cursor::new(&hidden)).unwrap_err(),
            AppError::MalformedPackage
        );

        // A central-directory offset that reads as a signature (0x06054B50) is part of the real
        // record, not a second one: with no comment nothing can start after it.
        let mut record = good[good.len() - 22..].to_vec();
        record[16..20].copy_from_slice(&SIG_EOCD.to_le_bytes());
        let tail_start: u64 = 0x0605_4B50 + 46;
        assert_eq!(
            find_valid_eocd(&record, tail_start, tail_start + 22),
            Some(0)
        );
        // A 6-byte comment still leaves no room for a record to start there.
        let mut short = record.clone();
        short[20..22].copy_from_slice(&6u16.to_le_bytes());
        short.extend_from_slice(&[0u8; 6]);
        assert_eq!(
            find_valid_eocd(&short, tail_start, tail_start + 28),
            Some(0)
        );
        // With a 16-byte comment a record can start at that offset, so backwards scanners could
        // take it (its own comment length, FF FF, overruns the file, so it is not a candidate
        // that reaches the end): refused.
        let mut with_room = record.clone();
        with_room[20..22].copy_from_slice(&16u16.to_le_bytes());
        with_room.extend_from_slice(&[0u8; 14]);
        with_room.extend_from_slice(&[0xFF, 0xFF]);
        assert_eq!(
            find_valid_eocd(&with_room, tail_start, tail_start + 38),
            None
        );

        // A signature that starts in the end record's own comment-length field ("PK" = 0x4B50)
        // and runs into the comment (05 06): backwards-scanning parsers meet it first.
        let mut overlapping = good.clone();
        let n = overlapping.len();
        overlapping[n - 2..n].copy_from_slice(&0x4B50u16.to_le_bytes());
        overlapping.extend_from_slice(&[0x05, 0x06]);
        overlapping.resize(n + 0x4B50, b'X');
        assert_eq!(
            validate_zip_container(&mut Cursor::new(&overlapping)).unwrap_err(),
            AppError::MalformedPackage
        );
    }

    #[test]
    fn entry_lookup_is_case_insensitive_and_matches_the_zip_reader() {
        let bytes = make_minimal_zip(
            &[("Word/Document.xml", b"<a/>"), ("b.xml", b"<b/>")],
            DateTime::default(),
        );
        let validated = validate_zip_container(&mut Cursor::new(&bytes)).unwrap();
        assert_eq!(
            validated.find_entry("word/document.xml").unwrap().name,
            "Word/Document.xml"
        );
        assert!(validated.find_entry("missing.xml").is_none());
        let archive = open_validated_archive(Cursor::new(&bytes), &validated).unwrap();
        assert_eq!(archive.len(), 2);
    }

    #[test]
    fn normalisation_drops_ntfs_extras_and_entry_comments_keeping_content() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = ZipWriter::new(&mut cursor);
            // NTFS extra: 4 reserved bytes, attribute tag 1, size 24, then three FILETIMEs.
            let mut ntfs = vec![0u8; 4];
            ntfs.extend_from_slice(&1u16.to_le_bytes());
            ntfs.extend_from_slice(&24u16.to_le_bytes());
            for _ in 0..3 {
                ntfs.extend_from_slice(&133_000_000_000_000_000u64.to_le_bytes());
            }
            let mut opts = zip::write::FullFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(DateTime::default())
                .with_file_comment("reviewed");
            opts.add_extra_field(EXTRA_ID_NTFS_TIMESTAMP, ntfs, false)
                .unwrap();
            w.start_file("a.xml", opts).unwrap();
            w.write_all(b"<a>payload</a>").unwrap();
            let stored = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Stored)
                .last_modified_time(DateTime::default());
            w.start_file("b.bin", stored).unwrap();
            w.write_all(b"plain bytes").unwrap();
            w.finish().unwrap();
        }
        let src = cursor.into_inner();
        let validated = validate_zip_container(&mut Cursor::new(&src)).unwrap();
        let a = validated.find_entry("a.xml").unwrap();
        assert!(a.has_extended_timestamp_extra);
        assert!(a.has_comment);
        assert!(!a.is_office_clean());
        assert!(!validated.archive_timestamps.all_office_1980);
        assert!(validated.find_entry("b.bin").unwrap().is_office_clean());

        let out = write_rebuilt_container(
            Cursor::new(&src),
            &validated,
            Cursor::new(Vec::new()),
            &HashSet::new(),
            &HashMap::new(),
            &[],
            Some(&mut InflationBudget::default_ooxml()),
            None,
        )
        .unwrap()
        .into_inner();
        let out_valid = validate_zip_container(&mut Cursor::new(&out)).unwrap();
        assert!(
            out_valid
                .entries
                .iter()
                .all(ValidatedEntry::is_office_clean)
        );
        assert!(out_valid.archive_timestamps.all_office_1980);
        assert!(!out_valid.has_zip_comments());
        assert_eq!(out_valid.find_entry("b.bin").unwrap().compression_method, 0);
        let triples = |v: &ValidatedContainer| {
            v.entries
                .iter()
                .map(|e| (e.name.clone(), e.crc32, e.uncompressed_size))
                .collect::<Vec<_>>()
        };
        assert_eq!(triples(&out_valid), triples(&validated));
    }

    #[test]
    fn normalise_timestamps_preserves_order_and_content() {
        let dt2025 = DateTime::from_date_and_time(2025, 3, 14, 15, 9, 26).unwrap();
        let src = make_minimal_zip(
            &[("first.xml", b"<1/>"), ("second.bin", b"media-bytes")],
            dt2025,
        );
        let validated = validate_zip_container(&mut Cursor::new(&src)).unwrap();
        assert!(!validated.archive_timestamps.all_office_1980);

        let out = write_rebuilt_container(
            Cursor::new(&src),
            &validated,
            Cursor::new(Vec::new()),
            &HashSet::new(),
            &HashMap::new(),
            &[],
            Some(&mut InflationBudget::default_ooxml()),
            None,
        )
        .unwrap()
        .into_inner();

        let out_valid = validate_zip_container(&mut Cursor::new(&out)).unwrap();
        assert!(out_valid.archive_timestamps.all_office_1980);
        assert_eq!(
            out_valid
                .entries
                .iter()
                .map(|e| (&e.name, e.crc32, e.uncompressed_size))
                .collect::<Vec<_>>(),
            validated
                .entries
                .iter()
                .map(|e| (&e.name, e.crc32, e.uncompressed_size))
                .collect::<Vec<_>>()
        );
    }

    /// One entry with an NTFS extra field (needs decompressing to normalise) and one with only a
    /// non-1980 time and an extended-timestamp extra field (raw-copied with a new time).
    fn zip_needing_normalisation() -> Vec<u8> {
        let dt2025 = DateTime::from_date_and_time(2025, 3, 14, 15, 9, 26).unwrap();
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = ZipWriter::new(&mut cursor);
            let mut ut = vec![1u8];
            ut.extend_from_slice(&1_700_000_000u32.to_le_bytes());
            let mut timed = zip::write::FullFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(dt2025);
            timed
                .add_extra_field(EXTRA_ID_EXTENDED_TIMESTAMP, ut, false)
                .unwrap();
            w.start_file("timed.xml", timed).unwrap();
            w.write_all(&[b'a'; 4096]).unwrap();
            let mut ntfs = vec![0u8; 4];
            ntfs.extend_from_slice(&1u16.to_le_bytes());
            ntfs.extend_from_slice(&24u16.to_le_bytes());
            for _ in 0..3 {
                ntfs.extend_from_slice(&133_000_000_000_000_000u64.to_le_bytes());
            }
            let mut with_ntfs = zip::write::FullFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(DateTime::default());
            with_ntfs
                .add_extra_field(EXTRA_ID_NTFS_TIMESTAMP, ntfs, false)
                .unwrap();
            w.start_file("ntfs.xml", with_ntfs).unwrap();
            w.write_all(&[b'b'; 8192]).unwrap();
            w.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn rebuild_normalised(src: &[u8], budget: &mut InflationBudget) -> Result<Vec<u8>, AppError> {
        let validated = validate_zip_container(&mut Cursor::new(src))?;
        let remove: HashSet<String> = HashSet::new();
        Ok(write_rebuilt_container(
            Cursor::new(src),
            &validated,
            Cursor::new(Vec::new()),
            &remove,
            &HashMap::new(),
            &[],
            Some(budget),
            None,
        )?
        .into_inner())
    }

    #[test]
    fn normalisation_raw_copies_time_only_entries_and_charges_the_rest_to_the_budget() {
        let src = zip_needing_normalisation();
        let validated = validate_zip_container(&mut Cursor::new(&src)).unwrap();
        let timed = validated.find_entry("timed.xml").unwrap();
        assert_eq!(timed.extra_field_ids, vec![EXTRA_ID_EXTENDED_TIMESTAMP]);
        assert!(!timed.is_office_clean());

        // Enough budget for the NTFS entry only: the time-only entry is never decompressed.
        let mut budget = InflationBudget::new(8192);
        let out = rebuild_normalised(&src, &mut budget).unwrap();
        assert_eq!(budget.remaining(), 0);
        let out_valid = validate_zip_container(&mut Cursor::new(&out)).unwrap();
        assert!(
            out_valid
                .entries
                .iter()
                .all(ValidatedEntry::is_office_clean)
        );
        let pairs = |v: &ValidatedContainer| {
            v.entries
                .iter()
                .map(|e| (e.name.clone(), e.crc32, e.uncompressed_size))
                .collect::<Vec<_>>()
        };
        assert_eq!(pairs(&out_valid), pairs(&validated));

        // Less than the NTFS entry declares: refused before anything is decompressed.
        assert_eq!(
            rebuild_normalised(&src, &mut InflationBudget::new(8191)).unwrap_err(),
            AppError::ArchiveLimitExceeded
        );
    }
}
