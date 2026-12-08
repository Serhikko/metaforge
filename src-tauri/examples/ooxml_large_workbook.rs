//! Builds a workbook whose sheets are each larger than one part MetaForge reads whole (256 MiB) and
//! together larger than everything it reads whole in one pass (1 GiB), every sheet carrying Excel's
//! revision identifiers before and after its cells, then inspects it, runs Corporate Clean, verifies the
//! cleaned copy and inspects that copy. It prints each step's time and the process's peak memory, and
//! fails if a step fails, if the identifiers are not found and then removed, or if the peak working set
//! reaches the size of one sheet (the sign that a sheet was held whole).
//!
//! Usage: `cargo run --release --example ooxml_large_workbook -- <work-dir> [sheets] [MiB per sheet]`.
//! The work folder gets the workbook and its cleaned copy: with the defaults, about 350 MiB and 160 MiB.

use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use metaforge_lib::engines::ooxml::presets::OoxmlEditRequest;
use metaforge_lib::engines::ooxml::{
    inspect_ooxml_path, rewrite_ooxml_stream, verify_ooxml_staged,
};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

type AnyResult<T> = Result<T, Box<dyn Error>>;

const MIB: u64 = 1024 * 1024;
const COLUMNS: [&str; 12] = ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L"];
const NS_MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const NS_MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
const NS_XR: &str = "http://schemas.microsoft.com/office/spreadsheetml/2014/revision";
const NS_X15AC: &str = "http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac";
const REL_OFFICE_DOC: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
const REL_WORKSHEET: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";

fn main() -> AnyResult<()> {
    let usage = "usage: ooxml_large_workbook <work-dir> [sheets] [MiB per sheet]";
    let mut args = env::args_os().skip(1);
    let work = PathBuf::from(args.next().ok_or(usage)?);
    let sheets: usize = match args.next() {
        Some(a) => a.to_str().ok_or(usage)?.parse()?,
        None => 5,
    };
    let sheet_mib: u64 = match args.next() {
        Some(a) => a.to_str().ok_or(usage)?.parse()?,
        None => 300,
    };
    if sheets == 0 || sheet_mib == 0 {
        return Err(usage.into());
    }
    fs::create_dir_all(&work)?;
    let input = work.join("large-workbook.xlsx");
    let output = work.join("large-workbook-cleaned.xlsx");

    let started = Instant::now();
    let sheet_bytes = write_workbook(&input, sheets, sheet_mib * MIB)?;
    let total: u64 = sheet_bytes.iter().sum();
    println!(
        "BUILT {sheets} sheets, smallest {} MiB, all {} MiB of XML, file {} MiB, {} ms",
        sheet_bytes.iter().min().copied().unwrap_or(0) / MIB,
        total / MIB,
        fs::metadata(&input)?.len() / MIB,
        started.elapsed().as_millis()
    );
    report_memory("after building")?;

    let started = Instant::now();
    let report = inspect_ooxml_path(&input)?;
    let ids = report
        .findings
        .iter()
        .find(|f| f.id == "ooxml_excel_revision_ids")
        .ok_or("inspection did not report Excel's identifiers")?;
    for n in 1..=sheets {
        if !ids
            .location
            .contains(&format!("xl/worksheets/sheet{n}.xml"))
        {
            return Err(format!("inspection did not report the identifiers of sheet {n}").into());
        }
    }
    if report
        .findings
        .iter()
        .any(|f| f.id == "ooxml_excel_parts_unread")
    {
        return Err("inspection could not read a sheet".into());
    }
    println!("INSPECTED {} ms", started.elapsed().as_millis());
    report_memory("after inspection")?;

    let started = Instant::now();
    let request = OoxmlEditRequest::corporate_clean(false);
    let (writer, invariants) = rewrite_ooxml_stream(
        File::open(&input)?,
        BufWriter::new(File::create(&output)?),
        &request,
    )?;
    writer
        .into_inner()
        .map_err(|e| e.into_error())?
        .sync_all()?;
    println!(
        "CLEANED {} ms, copy {} MiB",
        started.elapsed().as_millis(),
        fs::metadata(&output)?.len() / MIB
    );
    report_memory("after Corporate Clean")?;

    let started = Instant::now();
    verify_ooxml_staged(&output, &invariants)?;
    println!("VERIFIED {} ms", started.elapsed().as_millis());
    report_memory("after verification")?;

    let started = Instant::now();
    let after = inspect_ooxml_path(&output)?;
    if after
        .findings
        .iter()
        .any(|f| f.id == "ooxml_excel_revision_ids" || f.id == "ooxml_excel_parts_unread")
    {
        return Err("the cleaned copy still has identifiers, or a sheet could not be read".into());
    }
    println!(
        "REINSPECTED {} ms, no identifiers left",
        started.elapsed().as_millis()
    );
    let peak = report_memory("at the end")?;

    let smallest = sheet_bytes.iter().min().copied().unwrap_or(0);
    if let Some(peak) = peak
        && peak >= smallest
    {
        return Err(format!(
            "peak working set {} MiB reached the size of one sheet ({} MiB)",
            peak / MIB,
            smallest / MIB
        )
        .into());
    }
    println!("PASS");
    Ok(())
}

/// Writes the workbook and returns each sheet's size in bytes.
fn write_workbook(path: &Path, sheets: usize, bytes_per_sheet: u64) -> AnyResult<Vec<u64>> {
    let mut zip = ZipWriter::new(BufWriter::new(File::create(path)?));
    let options = SimpleFileOptions::default().compression_level(Some(1));

    let mut types = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
         <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>",
    );
    for n in 1..=sheets {
        types.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{n}.xml\" \
             ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
    }
    types.push_str("</Types>");
    zip.start_file("[Content_Types].xml", options)?;
    zip.write_all(types.as_bytes())?;

    zip.start_file("_rels/.rels", options)?;
    zip.write_all(
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
             <Relationship Id=\"rId1\" Type=\"{REL_OFFICE_DOC}\" Target=\"xl/workbook.xml\"/>\
             </Relationships>"
        )
        .as_bytes(),
    )?;

    let mut book_sheets = String::new();
    let mut book_rels = String::new();
    for n in 1..=sheets {
        book_sheets.push_str(&format!(
            "<sheet name=\"Sheet{n}\" sheetId=\"{n}\" r:id=\"rId{n}\"/>"
        ));
        book_rels.push_str(&format!(
            "<Relationship Id=\"rId{n}\" Type=\"{REL_WORKSHEET}\" Target=\"worksheets/sheet{n}.xml\"/>"
        ));
    }
    zip.start_file("xl/workbook.xml", options)?;
    zip.write_all(
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <workbook xmlns=\"{NS_MAIN}\" xmlns:r=\"{NS_R}\" xmlns:mc=\"{NS_MC}\" \
             mc:Ignorable=\"x15ac xr\" xmlns:x15ac=\"{NS_X15AC}\" xmlns:xr=\"{NS_XR}\">\
             <x15ac:absPath url=\"C:\\Work\\Example\\\"/>\
             <xr:revisionPtr revIDLastSave=\"0\" documentId=\"8_{{00000000-0000-0000-0000-000000000000}}\" \
             xr6:coauthVersionLast=\"47\" xr6:coauthVersionMax=\"47\" \
             xr10:uidLastSave=\"{{00000000-0000-0000-0000-000000000000}}\" \
             xmlns:xr6=\"http://schemas.microsoft.com/office/spreadsheetml/2016/revision6\" \
             xmlns:xr10=\"http://schemas.microsoft.com/office/spreadsheetml/2016/revision10\"/>\
             <bookViews><workbookView xWindow=\"0\" yWindow=\"0\" windowWidth=\"28800\" windowHeight=\"12000\" \
             xr2:uid=\"{{00000000-0000-0000-0000-000000000001}}\" \
             xmlns:xr2=\"http://schemas.microsoft.com/office/spreadsheetml/2015/revision2\"/></bookViews>\
             <sheets>{book_sheets}</sheets></workbook>"
        )
        .as_bytes(),
    )?;
    zip.start_file("xl/_rels/workbook.xml.rels", options)?;
    zip.write_all(
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
             {book_rels}</Relationships>"
        )
        .as_bytes(),
    )?;

    let mut sizes = Vec::with_capacity(sheets);
    for n in 1..=sheets {
        zip.start_file(format!("xl/worksheets/sheet{n}.xml"), options)?;
        let mut sheet = CountingWriter {
            inner: &mut zip,
            written: 0,
        };
        write_sheet(&mut sheet, n, bytes_per_sheet)?;
        sizes.push(sheet.written);
    }
    zip.finish()?
        .into_inner()
        .map_err(|e| e.into_error())?
        .sync_all()?;
    Ok(sizes)
}

/// Writes one sheet of at least `min_bytes`: the root and an AutoFilter after the cells carry `xr:uid`, so
/// a clean has to read to the end of the sheet to find them all.
fn write_sheet(out: &mut impl Write, n: usize, min_bytes: u64) -> AnyResult<()> {
    let mut buf = Vec::with_capacity(1 << 20);
    write!(
        buf,
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <worksheet xmlns=\"{NS_MAIN}\" xmlns:r=\"{NS_R}\" xmlns:mc=\"{NS_MC}\" mc:Ignorable=\"xr\" \
         xmlns:xr=\"{NS_XR}\" xr:uid=\"{{00000000-0000-0000-0001-{n:012}}}\"><sheetData>"
    )?;
    let mut written = 0u64;
    let mut row = 0u64;
    while written < min_bytes {
        row += 1;
        write!(buf, "<row r=\"{row}\">")?;
        for (i, col) in COLUMNS.iter().enumerate() {
            write!(
                buf,
                "<c r=\"{col}{row}\"><v>{}</v></c>",
                row * 13 + i as u64
            )?;
        }
        buf.extend_from_slice(b"</row>");
        if buf.len() >= 1 << 20 {
            out.write_all(&buf)?;
            written += buf.len() as u64;
            buf.clear();
        }
    }
    write!(
        buf,
        "</sheetData><autoFilter ref=\"A1:L{row}\" xr:uid=\"{{00000000-0000-0000-0002-{n:012}}}\"/></worksheet>"
    )?;
    out.write_all(&buf)?;
    Ok(())
}

struct CountingWriter<W> {
    inner: W,
    written: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Prints the process's peak working set and peak private memory so far, and returns the first.
fn report_memory(when: &str) -> AnyResult<Option<u64>> {
    let (working_set, private) = peak_memory();
    let mib = |v: Option<u64>| v.map_or_else(|| "?".to_owned(), |b| (b / MIB).to_string());
    println!(
        "MEMORY {when}: peak working set {} MiB, peak private {} MiB",
        mib(working_set),
        mib(private)
    );
    Ok(working_set)
}

#[cfg(windows)]
fn peak_memory() -> (Option<u64>, Option<u64>) {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap_or(u32::MAX);
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    // SAFETY: `counters` is a writable PROCESS_MEMORY_COUNTERS whose `cb` holds its size, and the
    // pseudo-handle returned by GetCurrentProcess is always valid for the calling process.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    if ok == 0 {
        (None, None)
    } else {
        (
            Some(counters.PeakWorkingSetSize as u64),
            Some(counters.PeakPagefileUsage as u64),
        )
    }
}

#[cfg(not(windows))]
fn peak_memory() -> (Option<u64>, Option<u64>) {
    (None, None)
}
