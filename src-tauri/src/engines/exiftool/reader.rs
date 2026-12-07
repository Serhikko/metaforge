//! The persistent ExifTool reader (`-stay_open`), for the reads the user waits for (E11, T5).
//!
//! One ExifTool process takes commands on standard input, one argument per line. Each command ends with
//! `-echo4 {done<N>}` and `-execute<N>`, where `N` is a new random number: ExifTool then writes
//! `{ready<N>}` to standard output and `{done<N>}` to its messages, and a command is over only when both
//! have arrived, last, with the right number. Anything else (output after the marker, another number, a
//! process that exits, a deadline passed, output over its cap) ends the process; the next command starts a
//! new one. Commands hold only fixed arguments and the names of MetaForge's own private files, which never
//! contain a line break, so nothing a file or the user supplies is ever an argument.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::process::ChildStdin;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use super::sidecar::{Sidecar, SidecarSpec, spawn_sidecar};

/// Most standard output one command may produce: as much as the PDF engine reads from ExifTool.
pub const OUTPUT_CAP: usize = 64 * 1024 * 1024;
/// Most messages one command may produce.
const MESSAGE_CAP: usize = 1024 * 1024;
/// Commands a process serves before it is replaced, so memory Perl keeps after a large file is returned.
const COMMANDS_PER_PROCESS: u32 = 200;

/// Why a command did not complete. The process has been stopped in every case.
#[derive(Debug)]
pub enum ReadError {
    /// ExifTool could not be started, or its input could not be written.
    Start(io::Error),
    /// The deadline passed first.
    TimedOut,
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

struct Running {
    /// Field order matters: the pipe closes before the job, which kills the process.
    stdin: ChildStdin,
    chunks: Receiver<Chunk>,
    served: u32,
    _sidecar: Sidecar,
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

    /// Runs one command, `args` (each a single line), and returns its output once both end markers arrived.
    pub fn run(&mut self, args: &[&str], timeout: Duration) -> Result<ReadOutput, ReadError> {
        if args.iter().any(|arg| !is_plain_argument(arg)) {
            // A bug, not a file's fault: arguments are fixed text and private names.
            return Err(ReadError::Desync);
        }
        let deadline = Instant::now() + timeout;
        let running = match self.running.take() {
            Some(running) if running.served < COMMANDS_PER_PROCESS => running,
            _ => start(&self.spec)?,
        };
        let (result, running) = command(running, args, deadline);
        // A process that failed a command is dropped here, which kills it.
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
    let (sender, chunks) = mpsc::channel();
    pump(stdout, sender.clone(), Chunk::Out, Chunk::OutClosed);
    pump(stderr, sender, Chunk::Err, Chunk::ErrClosed);
    Ok(Running {
        stdin,
        chunks,
        served: 0,
        _sidecar: sidecar,
    })
}

/// Forwards what `source` yields as chunks until it closes. The thread ends when the pipe closes, which
/// happens when the process exits or is killed.
fn pump<R: Read + Send + 'static>(
    source: Option<R>,
    sender: Sender<Chunk>,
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
) -> (Result<ReadOutput, ReadError>, Option<Running>) {
    let nonce = match nonce() {
        Ok(nonce) => nonce,
        Err(error) => return (Err(ReadError::Start(error)), Some(running)),
    };
    let ready = format!("{{ready{nonce}}}");
    let done = format!("{{done{nonce}}}");
    let mut request = String::new();
    for arg in args {
        request.push_str(arg);
        request.push('\n');
    }
    request.push_str(&format!("-echo4\n{done}\n-execute{nonce}\n"));
    if running.stdin.write_all(request.as_bytes()).is_err() || running.stdin.flush().is_err() {
        return (Err(ReadError::Desync), None);
    }
    running.served += 1;

    let mut output = ReadOutput::default();
    let (mut out_done, mut err_done) = (false, false);
    while !(out_done && err_done) {
        let left = deadline.saturating_duration_since(Instant::now());
        let chunk = match running.chunks.recv_timeout(left) {
            Ok(chunk) => chunk,
            Err(RecvTimeoutError::Timeout) => return (Err(ReadError::TimedOut), None),
            Err(RecvTimeoutError::Disconnected) => return (Err(ReadError::Desync), None),
        };
        match chunk {
            Chunk::Out(bytes) => {
                if out_done {
                    return (Err(ReadError::Desync), None);
                }
                output.stdout.extend_from_slice(&bytes);
                if output.stdout.len() > OUTPUT_CAP + ready.len() + 2 {
                    return (Err(ReadError::OverCap), None);
                }
                match ends_with_marker(&output.stdout, &ready) {
                    Marker::Absent => {}
                    Marker::Ends(at) => {
                        output.stdout.truncate(at);
                        out_done = true;
                    }
                    Marker::Wrong => return (Err(ReadError::Desync), None),
                }
            }
            Chunk::Err(bytes) => {
                if err_done {
                    return (Err(ReadError::Desync), None);
                }
                output.stderr.extend_from_slice(&bytes);
                if output.stderr.len() > MESSAGE_CAP + done.len() + 2 {
                    return (Err(ReadError::OverCap), None);
                }
                match ends_with_marker(&output.stderr, &done) {
                    Marker::Absent => {}
                    Marker::Ends(at) => {
                        output.stderr.truncate(at);
                        err_done = true;
                    }
                    Marker::Wrong => return (Err(ReadError::Desync), None),
                }
            }
            Chunk::OutClosed | Chunk::ErrClosed => return (Err(ReadError::Desync), None),
        }
    }
    (Ok(output), Some(running))
}

enum Marker {
    Absent,
    /// The text ends with the marker line, which starts at this offset.
    Ends(usize),
    /// A marker line for another command, or anything after the marker line.
    Wrong,
}

/// Whether `text` ends with `marker` on a line of its own (ended by `\n` or `\r\n`). A `{ready` or `{done`
/// line with another number anywhere is a desync, as is any text after the right marker.
fn ends_with_marker(text: &[u8], marker: &str) -> Marker {
    let marker = marker.as_bytes();
    // "{ready" or "{done": the marker up to its number.
    let digits = marker
        .iter()
        .position(u8::is_ascii_digit)
        .unwrap_or(marker.len());
    let prefix = &marker[..digits];
    let mut line_start = 0;
    let mut found = None;
    for (index, byte) in text.iter().enumerate() {
        if *byte != b'\n' {
            continue;
        }
        let line = &text[line_start..index];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line == marker {
            if found.is_some() {
                return Marker::Wrong;
            }
            found = Some((line_start, index + 1));
        } else if found.is_some() || (line.starts_with(prefix) && line.ends_with(b"}")) {
            // Text after the marker, or another command's marker.
            return Marker::Wrong;
        }
        line_start = index + 1;
    }
    match found {
        Some((start, end)) if end == text.len() => Marker::Ends(start),
        Some(_) => Marker::Wrong,
        None => Marker::Absent,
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

    #[test]
    fn markers_must_end_the_output_on_their_own_line() {
        let marker = "{ready123}";
        assert!(matches!(
            ends_with_marker(b"[{}]\n{ready123}\n", marker),
            Marker::Ends(5)
        ));
        assert!(matches!(
            ends_with_marker(b"[{}]\r\n{ready123}\r\n", marker),
            Marker::Ends(6)
        ));
        assert!(matches!(
            ends_with_marker(b"{ready123}\n", marker),
            Marker::Ends(0)
        ));
        // Not yet complete.
        assert!(matches!(
            ends_with_marker(b"[{}]\n{ready12", marker),
            Marker::Absent
        ));
        assert!(matches!(
            ends_with_marker(b"[{}]\n{ready123}", marker),
            Marker::Absent
        ));
        // Another command's marker, the marker twice, or text after it.
        assert!(matches!(
            ends_with_marker(b"{ready999}\n", marker),
            Marker::Wrong
        ));
        assert!(matches!(
            ends_with_marker(b"{ready}\n", marker),
            Marker::Wrong
        ));
        assert!(matches!(
            ends_with_marker(b"{done42}\n", "{done7}"),
            Marker::Wrong
        ));
        assert!(matches!(
            ends_with_marker(b"Warning: x\n{done7}\n", "{done7}"),
            Marker::Ends(11)
        ));
        assert!(matches!(
            ends_with_marker(b"{ready123}\n{ready123}\n", marker),
            Marker::Wrong
        ));
        assert!(matches!(
            ends_with_marker(b"{ready123}\nmore\n", marker),
            Marker::Wrong
        ));
        // Inside a line it is just text.
        assert!(matches!(
            ends_with_marker(b"\"{ready123}\"\n", marker),
            Marker::Absent
        ));
    }

    #[test]
    fn nonces_are_fifteen_digits() {
        for _ in 0..100 {
            let n = nonce().unwrap();
            assert_eq!(n.to_string().len(), 15, "{n}");
        }
    }
}
