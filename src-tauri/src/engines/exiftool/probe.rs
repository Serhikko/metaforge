//! Startup `exiftool -ver` probe (ADR-007: presence and version only, no runtime hash check).

use std::ffi::OsStr;
use std::time::Duration;

use super::ExifToolStatus;
use super::sidecar::{SidecarSpec, run_once};

const OUTPUT_CAP: usize = 64 * 1024;

pub fn probe_version(spec: &SidecarSpec, timeout: Duration) -> ExifToolStatus {
    let ran = match run_once(spec, &[OsStr::new("-ver")], timeout, OUTPUT_CAP) {
        Ok(ran) => ran,
        Err(error) => {
            return ExifToolStatus::Failed {
                reason: format!("ExifTool could not be started ({}).", error.kind()),
            };
        }
    };
    let stdout = String::from_utf8_lossy(&ran.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&ran.stderr).into_owned();

    // ExifTool's own text can contain install paths (and so the Windows user name); the UI gets fixed
    // sentences only, and debug builds print the raw first lines for developers.
    if cfg!(debug_assertions) && (!stderr.is_empty() || parse_version(&stdout).is_none()) {
        eprintln!(
            "[metaforge] ExifTool probe output: stdout={:?} stderr={:?}",
            first_line(&stdout),
            first_line(&stderr)
        );
    }
    match ran.status {
        None => ExifToolStatus::Failed {
            reason: format!(
                "ExifTool did not answer within {} seconds.",
                timeout.as_secs()
            ),
        },
        Some(status) if !status.success() => ExifToolStatus::Failed {
            reason: match status.code() {
                Some(code) => format!("ExifTool stopped with exit code {code}."),
                None => "ExifTool stopped unexpectedly.".to_owned(),
            },
        },
        Some(_) => match parse_version(&stdout) {
            Some(version) => ExifToolStatus::Ready {
                version,
                warning: None,
            },
            None => ExifToolStatus::Failed {
                reason: "ExifTool gave an unexpected answer to the version check.".to_owned(),
            },
        },
    }
}

/// A warning for the status when the registry holds Perl settings that reach the bundled Perl whatever
/// MetaForge sets in its environment (see sidecar.rs), naming them; `None` when there are none.
pub fn perl_settings_warning(settings: &[String]) -> Option<String> {
    if settings.is_empty() {
        return None;
    }
    let names: Vec<String> = settings
        .iter()
        .take(8)
        .map(|name| name.chars().filter(|c| !c.is_control()).take(80).collect())
        .collect();
    let more = settings.len().saturating_sub(names.len());
    let mut list = names.join(", ");
    if more > 0 {
        list.push_str(&format!(" and {more} more"));
    }
    Some(format!(
        "The Windows registry holds Perl settings ({list}) that reach the Perl inside the bundled ExifTool, \
         and MetaForge cannot block them. If you did not set them up for a Perl installation, remove them."
    ))
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

/// Accepts only a plain version number such as "13.64" (digits separated by single dots).
pub fn parse_version(stdout: &str) -> Option<String> {
    let version = stdout.trim();
    let valid = !version.is_empty()
        && version.len() <= 16
        && version.split('.').count() >= 2
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    valid.then(|| version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parses_plain_version_numbers_only() {
        assert_eq!(parse_version("13.64\r\n"), Some("13.64".into()));
        assert_eq!(parse_version("13.64.1"), Some("13.64.1".into()));
        for bad in [
            "",
            "13",
            "13.",
            ".64",
            "13.64 beta",
            "Error: File not found",
            "13..64",
            "1234567890.1234567",
        ] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
    }

    /// Runs the real bundled ExifTool when scripts/fetch-exiftool.ps1 has installed it (always in CI).
    /// Exercises the whole launch path: `-config ""`, cleared environment, private directories, job object.
    #[test]
    fn bundled_exiftool_answers_the_probe() {
        let program = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("exiftool")
            .join("exiftool.exe");
        if !program.is_file() {
            eprintln!("skipped: run scripts/fetch-exiftool.ps1 to install the bundled ExifTool");
            return;
        }
        let scratch =
            std::env::temp_dir().join(format!("metaforge-probe-test-{}", std::process::id()));
        let work_dir = scratch.join("cwd");
        let temp_dir = scratch.join("tmp");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&temp_dir).unwrap();
        let spec = SidecarSpec {
            program,
            leading_args: Vec::new(),
            work_dir: work_dir.clone(),
            temp_dir,
        };

        let status = probe_version(&spec, Duration::from_secs(60));
        let leftovers = std::fs::read_dir(&work_dir).unwrap().count();
        let _ = std::fs::remove_dir_all(&scratch);
        match status {
            ExifToolStatus::Ready { version, .. } => {
                assert!(version.starts_with("13."), "unexpected version {version}")
            }
            other => panic!("probe failed: {other:?}"),
        }
        assert_eq!(
            leftovers, 0,
            "ExifTool must not write into its working directory"
        );
    }
}
