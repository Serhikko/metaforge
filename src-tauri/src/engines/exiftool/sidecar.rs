//! `spawn_sidecar()`: the only way MetaForge starts ExifTool (ADR-007, CONVENTIONS §2).
//!
//! - No shell: the program is started directly with an argument vector.
//! - `-config ""` is always the first ExifTool argument, so no `.ExifTool_config` (arbitrary Perl) is loaded
//!   from the user's home folder, the app folder or the current directory (E3).
//! - The environment is cleared and rebuilt from a short allow-list, so user variables such as EXIFTOOL_HOME
//!   and PERL5DB cannot reach the bundled runtime. Win32 Perl falls back to `HKCU\SOFTWARE\Perl` and
//!   `HKLM\SOFTWARE\Perl` for any `PERL*` variable that is absent, so PERL5LIB, PERLLIB and PERL5OPT are
//!   passed as empty values to stop that fallback. Perl also reads `lib`/`sitelib`/`vendorlib` folders from
//!   those keys, which no environment setting can block; M5 adds a probe warning when such keys exist.
//! - The working directory is an empty, app-private folder.
//! - On Windows: no console window, and a kill-on-close job object so the process dies with MetaForge.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use crate::platform::KillOnCloseJob;

/// How to launch ExifTool on this platform: `program leading_args... -config "" args...`.
/// On Windows `leading_args` is empty (exiftool.exe); on macOS/Linux (v1.1) it will hold the script path
/// for a system `perl`.
#[derive(Clone, Debug)]
pub struct SidecarSpec {
    pub program: PathBuf,
    pub leading_args: Vec<OsString>,
    /// Empty, app-private working directory.
    pub work_dir: PathBuf,
    /// App-private TEMP/TMP for the child.
    pub temp_dir: PathBuf,
}

/// A running sidecar. Field order matters: `child` is dropped before `_job`, and closing the job handle kills
/// whatever is still running in it.
pub struct Sidecar {
    pub child: Child,
    _job: KillOnCloseJob,
}

/// The full argument vector after the program name.
pub fn arguments(spec: &SidecarSpec, args: &[&OsStr]) -> Vec<OsString> {
    let mut all = spec.leading_args.clone();
    all.push("-config".into());
    all.push(OsString::new());
    all.extend(args.iter().map(|arg| arg.to_os_string()));
    all
}

/// Perl variables that could load or run code if they reached the bundled Perl from the registry.
#[cfg(windows)]
const PERL_VARIABLES_PINNED_EMPTY: &[&str] = &["PERL5LIB", "PERLLIB", "PERL5OPT"];

/// The complete environment the child sees.
pub fn minimal_env(spec: &SidecarSpec) -> Vec<(OsString, OsString)> {
    let mut env = Vec::new();
    #[cfg(windows)]
    {
        let system_root =
            std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
        let mut path = system_root.clone();
        path.push(r"\System32;");
        path.push(&system_root);
        env.push(("SystemRoot".into(), system_root.clone()));
        env.push(("windir".into(), system_root));
        env.push((
            "SystemDrive".into(),
            std::env::var_os("SystemDrive").unwrap_or_else(|| OsString::from("C:")),
        ));
        env.push(("PATH".into(), path));
        env.push(("TEMP".into(), spec.temp_dir.clone().into_os_string()));
        env.push(("TMP".into(), spec.temp_dir.clone().into_os_string()));
        // Present but empty: Win32 Perl only consults the registry for PERL* variables that are missing.
        // (Not PERL_UNICODE: an empty value there means -CSDL and would change ExifTool's I/O encoding.)
        for name in PERL_VARIABLES_PINNED_EMPTY {
            env.push(((*name).into(), OsString::new()));
        }
    }
    #[cfg(not(windows))]
    {
        env.push(("PATH".into(), OsString::from("/usr/bin:/bin")));
        env.push(("TMPDIR".into(), spec.temp_dir.clone().into_os_string()));
    }
    env
}

pub fn spawn_sidecar(spec: &SidecarSpec, args: &[&OsStr]) -> io::Result<Sidecar> {
    let job = KillOnCloseJob::new()?;
    let mut command = Command::new(&spec.program);
    command
        .args(arguments(spec, args))
        .env_clear()
        .envs(minimal_env(spec))
        .current_dir(&spec.work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::platform::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    if let Err(error) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(Sidecar { child, _job: job })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> SidecarSpec {
        SidecarSpec {
            program: PathBuf::from("exiftool.exe"),
            leading_args: Vec::new(),
            work_dir: std::env::temp_dir(),
            temp_dir: std::env::temp_dir(),
        }
    }

    #[test]
    fn config_disable_comes_first() {
        let args = arguments(&spec(), &[OsStr::new("-ver")]);
        assert_eq!(
            args,
            vec![
                OsString::from("-config"),
                OsString::new(),
                OsString::from("-ver")
            ]
        );

        let mut perl = spec();
        perl.leading_args = vec![OsString::from("/opt/exiftool/exiftool")];
        let args = arguments(&perl, &[OsStr::new("-ver")]);
        assert_eq!(&args[1..3], &[OsString::from("-config"), OsString::new()]);
    }

    #[test]
    fn environment_is_an_allow_list() {
        let env = minimal_env(&spec());
        let names: Vec<String> = env
            .iter()
            .map(|(name, _)| name.to_string_lossy().to_uppercase())
            .collect();
        for forbidden in [
            "EXIFTOOL_HOME",
            "HOME",
            "USERPROFILE",
            "HOMEPATH",
            "APPDATA",
            "PERL5DB",
            "PERL_UNICODE",
        ] {
            assert!(
                !names.iter().any(|name| name == forbidden),
                "{forbidden} must not reach the sidecar"
            );
        }
        assert!(names.iter().any(|name| name == "PATH"));
    }

    #[cfg(windows)]
    #[test]
    fn code_loading_perl_variables_are_pinned_empty() {
        let env = minimal_env(&spec());
        for name in ["PERL5LIB", "PERLLIB", "PERL5OPT"] {
            let value = env
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value);
            assert_eq!(
                value,
                Some(&OsString::new()),
                "{name} must be present and empty"
            );
        }
    }
}
