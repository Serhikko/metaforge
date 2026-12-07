//! MetaForge's own checks that a write left a file's picture or media data alone, for the formats whose
//! data ExifTool does not hash (GIF, PSD) and for video, where all media data is compared (E13).
//!
//! Each check lists, for both files, the byte ranges that hold that data, and compares their contents in
//! order. A file whose structure cannot be followed fails the check.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// Most boxes, blocks or sections a check follows.
const MAX_PARTS: usize = 1_000_000;

/// A byte range of a file: start and length.
type Range = (u64, u64);

/// Whether two MP4 or MOV files carry the same media data: the payload of their top-level `mdat` boxes,
/// in order. A file with none fails.
pub fn same_video_data(a: &Path, b: &Path) -> io::Result<bool> {
    compare(a, b, mdat_ranges)
}

/// Whether two GIF files show the same pictures: the header and screen, colour tables, image blocks,
/// graphic controls, plain text and the animation loop setting. Comments and other application data
/// (XMP, colour profiles) are left out.
pub fn same_gif_data(a: &Path, b: &Path) -> io::Result<bool> {
    compare(a, b, gif_ranges)
}

/// Whether two Photoshop files hold the same picture: everything but their image resources section,
/// which is where ExifTool writes.
pub fn same_psd_data(a: &Path, b: &Path) -> io::Result<bool> {
    compare(a, b, psd_ranges)
}

fn compare(
    a: &Path,
    b: &Path,
    ranges: fn(&mut File, u64) -> io::Result<Vec<Range>>,
) -> io::Result<bool> {
    let (mut file_a, mut file_b) = (File::open(a)?, File::open(b)?);
    let (len_a, len_b) = (file_a.metadata()?.len(), file_b.metadata()?.len());
    let (Ok(ranges_a), Ok(ranges_b)) = (ranges(&mut file_a, len_a), ranges(&mut file_b, len_b))
    else {
        return Ok(false);
    };
    if ranges_a.is_empty() || ranges_b.is_empty() {
        return Ok(false);
    }
    let total = |ranges: &[Range]| ranges.iter().map(|(_, len)| *len).sum::<u64>();
    if total(&ranges_a) != total(&ranges_b) {
        return Ok(false);
    }
    let mut stream_a = Ranges::new(&mut file_a, ranges_a);
    let mut stream_b = Ranges::new(&mut file_b, ranges_b);
    let (mut left, mut right) = (vec![0u8; 1024 * 1024], vec![0u8; 1024 * 1024]);
    loop {
        let read = stream_a.read(&mut left)?;
        if read == 0 {
            return Ok(stream_b.read(&mut right[..1])? == 0);
        }
        stream_b.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

/// The contents of several ranges of a file, one after the other.
struct Ranges<'a> {
    file: &'a mut File,
    ranges: std::vec::IntoIter<Range>,
    current: Option<Range>,
}

impl<'a> Ranges<'a> {
    fn new(file: &'a mut File, ranges: Vec<Range>) -> Self {
        Self {
            file,
            ranges: ranges.into_iter(),
            current: None,
        }
    }
}

impl Read for Ranges<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.current {
                Some((_, 0)) | None => match self.ranges.next() {
                    Some((start, len)) => {
                        self.file.seek(SeekFrom::Start(start))?;
                        self.current = Some((start, len));
                    }
                    None => return Ok(0),
                },
                Some((start, left)) => {
                    let want = usize::try_from(left)
                        .unwrap_or(usize::MAX)
                        .min(buffer.len());
                    let read = self.file.read(&mut buffer[..want])?;
                    if read == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    self.current = Some((start + read as u64, left - read as u64));
                    return Ok(read);
                }
            }
        }
    }
}

fn read_at<const N: usize>(file: &mut File, offset: u64) -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected structure")
}

/// The payloads of the top-level `mdat` boxes of an ISO base media file (MP4, MOV).
fn mdat_ranges(file: &mut File, len: u64) -> io::Result<Vec<Range>> {
    let mut ranges = Vec::new();
    let mut offset = 0u64;
    for _ in 0..MAX_PARTS {
        if offset == len {
            return Ok(ranges);
        }
        if len - offset < 8 {
            return Err(malformed());
        }
        let head: [u8; 8] = read_at(file, offset)?;
        let size32 = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let (size, header) = match size32 {
            0 => (len - offset, 8),
            1 => {
                if len - offset < 16 {
                    return Err(malformed());
                }
                (u64::from_be_bytes(read_at(file, offset + 8)?), 16)
            }
            size => (size, 8),
        };
        if size < header || size > len - offset {
            return Err(malformed());
        }
        if &head[4..8] == b"mdat" {
            ranges.push((offset + header, size - header));
        }
        offset += size;
    }
    Err(malformed())
}

/// The parts of a GIF file that decide how it looks.
fn gif_ranges(file: &mut File, len: u64) -> io::Result<Vec<Range>> {
    let header: [u8; 13] = read_at(file, 0)?;
    if !(header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a")) {
        return Err(malformed());
    }
    let mut ranges = vec![(0, 13)];
    let mut offset = 13u64;
    if header[10] & 0x80 != 0 {
        let table = 3u64 << ((header[10] & 0x07) + 1);
        ranges.push((offset, table));
        offset += table;
    }
    for _ in 0..MAX_PARTS {
        if offset >= len {
            return Err(malformed());
        }
        let [introducer]: [u8; 1] = read_at(file, offset)?;
        match introducer {
            0x3B => {
                ranges.push((offset, 1));
                return Ok(ranges);
            }
            0x2C => {
                let descriptor: [u8; 10] = read_at(file, offset)?;
                let mut end = offset + 10;
                if descriptor[9] & 0x80 != 0 {
                    end += 3u64 << ((descriptor[9] & 0x07) + 1);
                }
                // LZW minimum code size, then the data sub-blocks.
                end = sub_blocks_end(file, end + 1, len)?;
                ranges.push((offset, end - offset));
                offset = end;
            }
            0x21 => {
                let label: [u8; 2] = read_at(file, offset)?;
                let end = sub_blocks_end(file, offset + 2, len)?;
                let keep = match label[1] {
                    0xF9 | 0x01 => true,
                    0xFF => {
                        let block: [u8; 12] = read_at(file, offset + 2)?;
                        block[0] == 11
                            && (&block[1..] == b"NETSCAPE2.0" || &block[1..] == b"ANIMEXTS1.0")
                    }
                    _ => false,
                };
                if keep {
                    ranges.push((offset, end - offset));
                }
                offset = end;
            }
            _ => return Err(malformed()),
        }
    }
    Err(malformed())
}

/// The offset after a run of GIF sub-blocks (each a length byte and that many bytes, ended by a zero
/// length) that starts at `offset`.
fn sub_blocks_end(file: &mut File, mut offset: u64, len: u64) -> io::Result<u64> {
    for _ in 0..MAX_PARTS {
        if offset >= len {
            return Err(malformed());
        }
        let [size]: [u8; 1] = read_at(file, offset)?;
        offset += 1 + u64::from(size);
        if size == 0 {
            return Ok(offset);
        }
    }
    Err(malformed())
}

/// Everything in a Photoshop file (PSD, or PSB with version 2) but its image resources section.
fn psd_ranges(file: &mut File, len: u64) -> io::Result<Vec<Range>> {
    let header: [u8; 26] = read_at(file, 0)?;
    if &header[..4] != b"8BPS" || !matches!(header[4..6], [0, 1] | [0, 2]) {
        return Err(malformed());
    }
    let section = |file: &mut File, offset: u64| -> io::Result<u64> {
        let size: [u8; 4] = read_at(file, offset)?;
        Ok(4 + u64::from(u32::from_be_bytes(size)))
    };
    let colour = section(file, 26)?;
    let resources_at = 26 + colour;
    let resources = section(file, resources_at)?;
    let rest = resources_at + resources;
    if rest > len {
        return Err(malformed());
    }
    Ok(vec![(0, 26 + colour), (rest, len - rest)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("metaforge-structure-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn box_(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn video_data_is_compared_box_by_box() {
        let a = [
            box_(b"ftyp", b"isom"),
            box_(b"moov", b"meta-1"),
            box_(b"mdat", b"frames"),
        ]
        .concat();
        // Metadata changed and moved; media data the same.
        let b = [
            box_(b"ftyp", b"isom"),
            box_(b"mdat", b"frames"),
            box_(b"moov", b"other metadata"),
        ]
        .concat();
        // Media data changed.
        let c = [
            box_(b"ftyp", b"isom"),
            box_(b"moov", b"meta-1"),
            box_(b"mdat", b"frameZ"),
        ]
        .concat();
        // Truncated box.
        let mut d = a.clone();
        d.truncate(d.len() - 1);
        let (pa, pb, pc, pd) = (
            write("a.mp4", &a),
            write("b.mp4", &b),
            write("c.mp4", &c),
            write("d.mp4", &d),
        );
        assert!(same_video_data(&pa, &pb).unwrap());
        assert!(!same_video_data(&pa, &pc).unwrap());
        assert!(!same_video_data(&pa, &pd).unwrap());
        // A file with no media data cannot pass.
        let e = write(
            "e.mp4",
            &[box_(b"ftyp", b"isom"), box_(b"moov", b"x")].concat(),
        );
        assert!(!same_video_data(&e, &e).unwrap());
        for path in [pa, pb, pc, pd, e] {
            let _ = std::fs::remove_file(path);
        }
    }

    fn gif(comment: Option<&[u8]>, pixel: u8) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]); // 1x1, global table of 2 colours
        out.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        if let Some(text) = comment {
            out.extend_from_slice(&[0x21, 0xFE, text.len() as u8]);
            out.extend_from_slice(text);
            out.push(0);
        }
        out.extend_from_slice(&[0x21, 0xF9, 4, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        out.extend_from_slice(&[2, 2, 0x44, pixel, 0, 0x3B]);
        out
    }

    #[test]
    fn gif_pictures_are_compared_without_comments() {
        let a = write("a.gif", &gif(Some(b"secret"), 0x01));
        let b = write("b.gif", &gif(None, 0x01));
        let c = write("c.gif", &gif(None, 0x02));
        assert!(same_gif_data(&a, &b).unwrap());
        assert!(!same_gif_data(&b, &c).unwrap());
        let broken = write("d.gif", b"GIF89a\x01\x00");
        assert!(!same_gif_data(&broken, &broken).unwrap());
        for path in [a, b, c, broken] {
            let _ = std::fs::remove_file(path);
        }
    }

    fn psd(resources: &[u8], image: &[u8]) -> Vec<u8> {
        let mut out = b"8BPS\x00\x01".to_vec();
        out.extend_from_slice(&[0; 20]);
        out.extend_from_slice(&0u32.to_be_bytes()); // colour mode data
        out.extend_from_slice(&(resources.len() as u32).to_be_bytes());
        out.extend_from_slice(resources);
        out.extend_from_slice(&0u32.to_be_bytes()); // layers
        out.extend_from_slice(image);
        out
    }

    #[test]
    fn psd_pictures_are_compared_without_resources() {
        let a = write("a.psd", &psd(b"8BIM-with-exif", b"pixels"));
        let b = write("b.psd", &psd(b"", b"pixels"));
        let c = write("c.psd", &psd(b"", b"pixelz"));
        assert!(same_psd_data(&a, &b).unwrap());
        assert!(!same_psd_data(&b, &c).unwrap());
        let wrong = write("d.psd", b"8BPX\x00\x01");
        assert!(!same_psd_data(&wrong, &wrong).unwrap());
        for path in [a, b, c, wrong] {
            let _ = std::fs::remove_file(path);
        }
    }
}
