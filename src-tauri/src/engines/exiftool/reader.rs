//! The persistent ExifTool reader (`-stay_open`), for the reads the user waits for (E11, T5).
//!
//! One ExifTool process takes commands on standard input, one argument per line. Each command ends with
//! `-echo4 {done<N>}` and `-execute<N>`, where `N` is a new random number: ExifTool then writes
//! `{ready<N>}` to standard output and `{done<N>}` to its messages, and a command is over only when both
//! have arrived, last, with the right number. Anything else (output after the marker, another number, a
//! process that exits, a deadline passed, a cancel request, output over its cap) stops the process, and
//! the command returns only once it has exited, so it no longer holds the file it was reading; the next
//! command starts a new process. Commands hold only fixed arguments and the names of MetaForge's own
//! private files, which never contain a line break, so nothing a file or the user supplies is ever an
//! argument.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::process::ChildStdin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use super::sidecar::{Sidecar, SidecarSpec, spawn_sidecar};

/// Most standard output one command may produce: as much as the PDF engine reads from ExifTool.
pub const OUTPUT_CAP: usize = 64 * 1024 * 1024;
/// Most messages one command may produce.
const MESSAGE_CAP: usize = 1024 * 1024;
/// Commands a process serves before it is replaced, so memory Perl keeps after a large file is returned.
const COMMANDS_PER_PROCESS: u32 = 200;
/// Pieces of output the pipe readers may hold before they wait for the command to take them. ExifTool
/// then waits too, so its output never piles up in MetaForge faster than a command takes it.
const QUEUED_CHUNKS: usize = 16;
/// How often a command that waits for output looks at its deadline and its cancel flag.
const POLL: Duration = Duration::from_millis(50);
/// Longest a stopped process is waited for.
const EXIT_WAIT: Duration = Duration::from_secs(5);

/// Why a command did not complete. The process has been stopped in every case.
#[derive(Debug)]
pub enum ReadError {
    /// ExifTool could not be started, or no random number was available for the command.
    Start(io::Error),
    /// The deadline passed first.
    TimedOut,
    /// The cancel flag was set first.
    Cancelled,
    /// The command produced more output than [`OUTPUT_CAP`] or more messages than its cap.
    OverCap,
    /// The process exited, or wrote something other than the protocol expects.
    Desync,
}

/// What one command produced: its standard output and messages, without the end markers.
#[derive(Debug, Default)]
pub struct ReadOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

enum Chunk {
    Out(Vec<u8>),
    Err(Vec<u8>),
    OutClosed,
    ErrClosed,
}

/// A running process. Dropping it stops the process and waits for it to exit.
struct Running {
    stdin: ChildStdin,
    chunks: Receiver<Chunk>,
    served: u32,
    sidecar: Sidecar,
}

impl Running {
    /// Whether the process can take another command: it is still running, has served fewer than
    /// [`COMMANDS_PER_PROCESS`], and has written nothing since its last command ended.
    fn reusable(&mut self) -> bool {
        self.served < COMMANDS_PER_PROCESS
            && matches!(self.sidecar.child.try_wait(), Ok(None))
            && matches!(self.chunks.try_recv(), Err(TryRecvError::Empty))
    }
}

impl Drop for Running {
    /// Stops the process and waits until it has exited, so the private file it was reading can be deleted
    /// as soon as this returns. (Closing its job afterwards would stop it too, but without waiting.)
    fn drop(&mut self) {
        let child = &mut self.sidecar.child;
        let _ = child.kill();
        let stopped = Instant::now();
        while matches!(child.try_wait(), Ok(None)) && stopped.elapsed() < EXIT_WAIT {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The reader. Not shared by itself: the service holds it behind a lock, so one command runs at a time.
pub struct Reader {
    spec: SidecarSpec,
    running: Option<Running>,
}

impl Reader {
    /// `spec.work_dir` must be the private folder whose files the commands name.
    pub fn new(spec: SidecarSpec) -> Self {
        Self {
            spec,
            running: None,
        }
    }

    /// Runs one command, `args` (each a single line), and returns its output once both end markers
    /// arrived. It is stopped when `timeout` passes or `cancel` is set first.
    pub fn run(
        &mut self,
        args: &[&str],
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<ReadOutput, ReadError> {
        if args.iter().any(|arg| !is_plain_argument(arg)) {
            // A bug, not a file's fault: arguments are fixed text and private names.
            return Err(ReadError::Desync);
        }
        let deadline = Instant::now() + timeout;
        // A process that cannot take the command is stopped here.
        let reused = self
            .running
            .take()
            .and_then(|mut running| running.reusable().then_some(running));
        let running = match reused {
            Some(running) => running,
            None => start(&self.spec)?,
        };
        let (result, running) = command(running, args, deadline, cancel);
        // A process that failed a command is dropped here, which stops it.
        self.running = running;
        result
    }
}

/// Fixed text and private file names: no line break or NUL (which would split or end the line), no leading
/// space (which ExifTool drops) and no leading `#` (a comment).
fn is_plain_argument(arg: &str) -> bool {
    !arg.is_empty() && !arg.starts_with([' ', '\t', '#']) && !arg.contains(['\n', '\r', '\0'])
}

fn start(spec: &SidecarSpec) -> Result<Running, ReadError> {
    let args = ["-stay_open", "True", "-@", "-"].map(OsStr::new);
    let mut sidecar = spawn_sidecar(spec, &args).map_err(ReadError::Start)?;
    let stdin = sidecar
        .child
        .stdin
        .take()
        .ok_or_else(|| ReadError::Start(io::Error::other("no input pipe")))?;
    let stdout = sidecar.child.stdout.take();
    let stderr = sidecar.child.stderr.take();
    let (sender, chunks) = mpsc::sync_channel(QUEUED_CHUNKS);
    pump(stdout, sender.clone(), Chunk::Out, Chunk::OutClosed);
    pump(stderr, sender, Chunk::Err, Chunk::ErrClosed);
    Ok(Running {
        stdin,
        chunks,
        served: 0,
        sidecar,
    })
}

/// Forwards what `source` yields as chunks until it closes, waiting while [`QUEUED_CHUNKS`] are queued.
/// The thread ends when the pipe closes, which happens when the process exits or is stopped, or when
/// the process's [`Running`] is dropped.
fn pump<R: Read + Send + 'static>(
    source: Option<R>,
    sender: SyncSender<Chunk>,
    wrap: fn(Vec<u8>) -> Chunk,
    closed: Chunk,
) {
    let Some(mut source) = source else {
        let _ = sender.send(closed);
        return;
    };
    thread::spawn(move || {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match source.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if sender.send(wrap(buffer[..read].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = sender.send(closed);
    });
}

/// Sends one command and collects its output. Returns the process back only when the command ended as
/// the protocol says.
fn command(
    mut running: Running,
    args: &[&str],
    deadline: Instant,
    cancel: &AtomicBool,
) -> (Result<ReadOutput, ReadError>, Option<Running>) {
    let nonce = match nonce() {
        Ok(nonce) => nonce,
        Err(error) => return (Err(ReadError::Start(error)), Some(running)),
    };
    let mut request = String::new();
    for arg in args {
        request.push_str(arg);
        request.push('\n');
    }
    request.push_str(&format!("-echo4\n{{done{nonce}}}\n-execute{nonce}\n"));
    if running.stdin.write_all(request.as_bytes()).is_err() || running.stdin.flush().is_err() {
        return (Err(ReadError::Desync), None);
    }
    running.served += 1;
    match collect(&running.chunks, nonce, deadline, cancel) {
        Ok(output) => (Ok(output), Some(running)),
        Err(error) => (Err(error), None),
    }
}

/// Collects the output of the command numbered `nonce` until both of its end markers have arrived.
fn collect(
    chunks: &Receiver<Chunk>,
    nonce: u64,
    deadline: Instant,
    cancel: &AtomicBool,
) -> Result<ReadOutput, ReadError> {
    let mut output = ReadOutput::default();
    let mut ready = MarkerScan::new(&format!("{{ready{nonce}}}"));
    let mut done = MarkerScan::new(&format!("{{done{nonce}}}"));
    let (mut out_done, mut err_done) = (false, false);
    while !(out_done && err_done) {
        // Looked at before every chunk, so output that keeps arriving cannot keep a command going.
        if cancel.load(Ordering::Relaxed) {
            return Err(ReadError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadError::TimedOut);
        }
        let chunk = match chunks.recv_timeout(left.min(POLL)) {
            Ok(chunk) => chunk,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err(ReadError::Desync),
        };
        let (text, scan, finished, cap, bytes) = match chunk {
            Chunk::Out(bytes) => (
                &mut output.stdout,
                &mut ready,
                &mut out_done,
                OUTPUT_CAP,
                bytes,
            ),
            Chunk::Err(bytes) => (
                &mut output.stderr,
                &mut done,
                &mut err_done,
                MESSAGE_CAP,
                bytes,
            ),
            Chunk::OutClosed | Chunk::ErrClosed => return Err(ReadError::Desync),
        };
        if *finished {
            return Err(ReadError::Desync);
        }
        text.extend_from_slice(&bytes);
        if text.len() > cap + scan.marker.len() + 2 {
            return Err(ReadError::OverCap);
        }
        match scan.feed(text) {
            Marker::Absent => {}
            Marker::Ends(at) => {
                text.truncate(at);
                *finished = true;
            }
            Marker::Wrong => return Err(ReadError::Desync),
        }
    }
    Ok(output)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    Absent,
    /// The text ends with the marker line, which starts at this offset.
    Ends(usize),
    /// A marker line for another command, or anything after the marker line.
    Wrong,
}

/// Looks for a command's end marker in output that arrives in pieces, reading each byte once.
struct MarkerScan {
    marker: Vec<u8>,
    /// The length of `{ready` or `{done`: the marker up to its number.
    prefix: usize,
    /// Where the line being read starts.
    line_start: usize,
    /// How much of the output has been read.
    read: usize,
    /// Where the marker line starts and ends (after its line break), once read.
    found: Option<(usize, usize)>,
}

impl MarkerScan {
    fn new(marker: &str) -> Self {
        let marker = marker.as_bytes().to_vec();
        let prefix = marker
            .iter()
            .position(u8::is_ascii_digit)
            .unwrap_or(marker.len());
        Self {
            marker,
            prefix,
            line_start: 0,
            read: 0,
            found: None,
        }
    }

    /// Whether `text` ends with the marker on a line of its own (ended by `\n` or `\r\n`). A `{ready` or
    /// `{done` line with another number anywhere is a desync, as is any text after the right marker.
    /// `text` is all the output so far, which starts with what the previous call was given; only the
    /// bytes added since are read.
    fn feed(&mut self, text: &[u8]) -> Marker {
        let Some(added) = text.get(self.read..) else {
            return Marker::Wrong;
        };
        let prefix = &self.marker[..self.prefix];
        for (offset, _) in added.iter().enumerate().filter(|(_, byte)| **byte == b'\n') {
            let end = self.read + offset;
            let line = &text[self.line_start..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line == self.marker.as_slice() {
                if self.found.is_some() {
                    return Marker::Wrong;
                }
                self.found = Some((self.line_start, end + 1));
            } else if self.found.is_some() || (line.starts_with(prefix) && line.ends_with(b"}")) {
                // Text after the marker, or another command's marker.
                return Marker::Wrong;
            }
            self.line_start = end + 1;
        }
        self.read = text.len();
        match self.found {
            Some((start, end)) if end == text.len() => Marker::Ends(start),
            Some(_) => Marker::Wrong,
            None => Marker::Absent,
        }
    }
}

/// A random number for one command, never 0 (ExifTool prints `{ready}` without a number for 0).
fn nonce() -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no random numbers"))?;
    // At most 15 digits, so the number is always written in full.
    Ok(u64::from_le_bytes(bytes) % 899_999_999_999_999 + 100_000_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ends_with_marker(text: &[u8], marker: &str) -> Marker {
        MarkerScan::new(marker).feed(text)
    }

    #[test]
    fn plain_arguments_only() {
        for good in [
            "-j",
            "-G:0:1:2:3:4",
            "x.metaforge.tmp.0123456789abcdef",
            "-XMP:all",
        ] {
            assert!(is_plain_argument(good), "{good}");
        }
        for bad in [
            "",
            " -j",
            "\t-j",
            "#[CSTR]-x",
            "-j\n-FileName=x",
            "-j\r",
            "a\0b",
        ] {
            assert!(!is_plain_argument(bad), "{bad:?}");
        }
    }

    /// Outputs and the marker each must end with, as the tests below read them.
    const MARKER_CASES: [(&[u8], &str, Marker); 13] = [
        (b"[{}]\n{ready123}\n", "{ready123}", Marker::Ends(5)),
        (b"[{}]\r\n{ready123}\r\n", "{ready123}", Marker::Ends(6)),
        (b"{ready123}\n", "{ready123}", Marker::Ends(0)),
        // Not yet complete.
        (b"[{}]\n{ready12", "{ready123}", Marker::Absent),
        (b"[{}]\n{ready123}", "{ready123}", Marker::Absent),
        // Another command's marker, the marker twice, or text after it.
        (b"{ready999}\n", "{ready123}", Marker::Wrong),
        (b"{ready}\n", "{ready123}", Marker::Wrong),
        (b"{done42}\n", "{done7}", Marker::Wrong),
        (b"Warning: x\n{done7}\n", "{done7}", Marker::Ends(11)),
        (b"{ready123}\n{ready123}\n", "{ready123}", Marker::Wrong),
        (b"{ready123}\nmore\n", "{ready123}", Marker::Wrong),
        (b"{ready123}\nmore", "{ready123}", Marker::Wrong),
        // Inside a line it is just text.
        (b"\"{ready123}\"\n", "{ready123}", Marker::Absent),
    ];

    #[test]
    fn markers_must_end_the_output_on_their_own_line() {
        for (text, marker, expected) in MARKER_CASES {
            assert_eq!(
                ends_with_marker(text, marker),
                expected,
                "{:?}",
                String::from_utf8_lossy(text)
            );
        }
    }

    /// What the scan says when the output arrives in the pieces `ends` marks, as a command reads it: it
    /// stops at the first wrong answer, and output after the marker is a desync.
    fn fed_in_pieces(text: &[u8], marker: &str, ends: impl Iterator<Item = usize>) -> Marker {
        let mut scan = MarkerScan::new(marker);
        let mut answer = Marker::Absent;
        for end in ends {
            answer = scan.feed(&text[..end]);
            match answer {
                Marker::Wrong => return Marker::Wrong,
                Marker::Ends(_) if end < text.len() => return Marker::Wrong,
                _ => {}
            }
        }
        answer
    }

    #[test]
    fn markers_read_in_pieces_give_the_whole_output_s_answer() {
        for (text, marker, expected) in MARKER_CASES {
            let shown = String::from_utf8_lossy(text);
            assert_eq!(
                fed_in_pieces(text, marker, 1..=text.len()),
                expected,
                "{shown:?} a byte at a time"
            );
            for split in 0..=text.len() {
                assert_eq!(
                    fed_in_pieces(text, marker, [split, text.len()].into_iter()),
                    expected,
                    "{shown:?} split at {split}"
                );
            }
        }
    }

    /// Sends `stdout` and `stderr` one byte per chunk, in turn, as fast as a command takes them; then
    /// the channel closes, as when the process exits.
    fn byte_by_byte(stdout: &'static [u8], stderr: &'static [u8]) -> Receiver<Chunk> {
        let (sender, chunks) = mpsc::sync_channel(QUEUED_CHUNKS);
        thread::spawn(move || {
            for index in 0..stdout.len().max(stderr.len()) {
                if let Some(byte) = stdout.get(index) {
                    let _ = sender.send(Chunk::Out(vec![*byte]));
                }
                if let Some(byte) = stderr.get(index) {
                    let _ = sender.send(Chunk::Err(vec![*byte]));
                }
            }
        });
        chunks
    }

    #[test]
    fn a_command_ends_when_both_markers_have_arrived() {
        let never = AtomicBool::new(false);
        let later = Instant::now() + Duration::from_secs(60);
        let chunks = byte_by_byte(b"[{\"a\":1}]\n{ready123}\n", b"Warning: x\n{done123}\n");
        let output = collect(&chunks, 123, later, &never).unwrap();
        assert_eq!(output.stdout, b"[{\"a\":1}]\n");
        assert_eq!(output.stderr, b"Warning: x\n");
        // A process that exits before its markers is a desync.
        let chunks = byte_by_byte(b"[{\"a\":1}]\n", b"");
        assert!(matches!(
            collect(&chunks, 123, later, &never),
            Err(ReadError::Desync)
        ));
    }

    #[test]
    fn a_command_past_its_deadline_or_cancelled_takes_no_more_output() {
        let queued = || {
            let (sender, chunks) = mpsc::sync_channel(QUEUED_CHUNKS);
            for _ in 0..QUEUED_CHUNKS {
                sender.send(Chunk::Out(b"x\n".to_vec())).unwrap();
            }
            (sender, chunks)
        };
        let never = AtomicBool::new(false);
        let (_sender, chunks) = queued();
        let result = collect(&chunks, 123, Instant::now(), &never);
        assert!(matches!(result, Err(ReadError::TimedOut)), "{result:?}");
        assert_eq!(chunks.try_iter().count(), QUEUED_CHUNKS);

        let cancelled = AtomicBool::new(true);
        let (_sender, chunks) = queued();
        let later = Instant::now() + Duration::from_secs(2);
        let result = collect(&chunks, 123, later, &cancelled);
        assert!(matches!(result, Err(ReadError::Cancelled)), "{result:?}");
        assert_eq!(chunks.try_iter().count(), QUEUED_CHUNKS);
    }

    #[test]
    fn output_that_keeps_arriving_cannot_keep_a_command_past_its_deadline_or_a_cancel() {
        let flood = || {
            let (sender, chunks) = mpsc::sync_channel(QUEUED_CHUNKS);
            thread::spawn(move || while sender.send(Chunk::Out(vec![b'x'; 16])).is_ok() {});
            chunks
        };
        let never = AtomicBool::new(false);
        let started = Instant::now();
        let result = collect(&flood(), 123, started + Duration::from_millis(200), &never);
        assert!(matches!(result, Err(ReadError::TimedOut)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(5));

        // Cancelled while output keeps arriving, and while there is none.
        let (_quiet_sender, quiet) = mpsc::sync_channel(QUEUED_CHUNKS);
        for chunks in [flood(), quiet] {
            let cancel = AtomicBool::new(false);
            let started = Instant::now();
            let result = thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(100));
                    cancel.store(true, Ordering::Relaxed);
                });
                collect(&chunks, 123, started + Duration::from_secs(30), &cancel)
            });
            assert!(matches!(result, Err(ReadError::Cancelled)), "{result:?}");
            assert!(started.elapsed() < Duration::from_secs(5));
        }
    }

    /// The bundled ExifTool's launch settings, with private folders in a scratch folder; `None` (the test
    /// is skipped) when ExifTool is not installed, which CI does not allow.
    #[cfg(windows)]
    fn exiftool(label: &str) -> Option<(SidecarSpec, std::path::PathBuf)> {
        let program = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("exiftool")
            .join("exiftool.exe");
        if !program.is_file() {
            assert!(
                std::env::var_os("CI").is_none(),
                "ExifTool must be installed in CI (scripts/fetch-exiftool.ps1)"
            );
            return None;
        }
        let dir =
            std::env::temp_dir().join(format!("metaforge-reader-{label}-{}", std::process::id()));
        let spec = super::super::launch_spec(&program, &dir).unwrap();
        Some((spec, dir))
    }

    #[cfg(windows)]
    #[test]
    fn a_process_that_ended_while_idle_is_replaced() {
        let Some((spec, dir)) = exiftool("idle") else {
            return;
        };
        let never = AtomicBool::new(false);
        let mut reader = Reader::new(spec);
        let first = reader
            .run(&["-ver"], Duration::from_secs(60), &never)
            .unwrap();
        let running = reader.running.as_mut().unwrap();
        running.sidecar.child.kill().unwrap();
        running.sidecar.child.wait().unwrap();
        let second = reader
            .run(&["-ver"], Duration::from_secs(60), &never)
            .unwrap();
        assert_eq!(first.stdout, second.stdout);
        drop(reader);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nonces_are_fifteen_digits() {
        for _ in 0..100 {
            let n = nonce().unwrap();
            assert_eq!(n.to_string().len(), 15, "{n}");
        }
    }
}
