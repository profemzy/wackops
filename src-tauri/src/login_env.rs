//! Apps opened from Finder or a Linux desktop do not get what the user's shell profile sets, such as
//! `KUBECONFIG`, or a `PATH` with the login helpers that a kubeconfig names.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const MARKER: &[u8] = b"__WACKOPS_ENV__";
const TIME_LIMIT: Duration = Duration::from_secs(10);
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

/// Takes over the environment of the user's login shell, unless the app was started in a terminal.
///
/// # Safety
/// No other thread may be running, because this changes the environment of the process.
pub unsafe fn import() -> Result<(), String> {
    if std::env::var_os("TERM").is_some() {
        return Ok(());
    }
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    for (name, value) in read_from(&shell, TIME_LIMIT)? {
        if should_set(&name, std::env::var_os(&name).is_some()) {
            unsafe { std::env::set_var(name, value) };
        }
    }
    Ok(())
}

fn should_set(name: &OsStr, already_set: bool) -> bool {
    match name.to_str() {
        Some("PATH") => true,
        // These describe the shell itself
        Some("_" | "PWD" | "OLDPWD" | "SHLVL" | "TERM") => false,
        // The app would look for its own data in another folder
        Some(name) if name.starts_with("XDG_") => false,
        // The Kubernetes client is built without support for a proxy and refuses to connect with one
        Some(name) if name.to_ascii_lowercase().ends_with("_proxy") => false,
        _ => !already_set,
    }
}

fn read_from(shell: &OsStr, limit: Duration) -> Result<Vec<(OsString, OsString)>, String> {
    let marker = String::from_utf8_lossy(MARKER);
    // csh and tcsh accept -l only on its own
    let is_csh = matches!(
        Path::new(shell).file_name().and_then(OsStr::to_str),
        Some("csh" | "tcsh")
    );
    let options: &[&str] = if is_csh { &["-i"] } else { &["-i", "-l"] };
    let mut child = Command::new(shell)
        .args(options)
        .arg("-c")
        .arg(format!("printf {marker}; /usr/bin/env -0; printf {marker}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|err| format!("could not start {}: {err}", shell.display()))?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut chunk = [0u8; 8192];
        // Not until the end of the output: a program started by the profile can keep it open
        let found = loop {
            let seen = output.len().saturating_sub(MARKER.len());
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break None,
                Ok(n) => output.extend_from_slice(&chunk[..n]),
            }
            if find(&output, MARKER, seen).is_some()
                && let Some(variables) = parse(&output)
            {
                break Some(variables);
            }
            if output.len() > MAX_OUTPUT {
                break None;
            }
        };
        let _ = sender.send(found);
    });
    let answer = receiver.recv_timeout(limit);
    if !matches!(answer, Ok(Some(_))) {
        // Also what the profile started, which may be what hangs
        let group = format!("-{}", child.id());
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &group])
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
    match answer {
        Ok(found) => {
            let _ = reader.join();
            found
                .filter(|variables| variables.iter().any(|(name, _)| name == "PATH"))
                .ok_or_else(|| format!("{} did not print its environment", shell.display()))
        }
        Err(_) => Err(format!(
            "{} took longer than {} seconds",
            shell.display(),
            limit.as_secs()
        )),
    }
}

fn find(output: &[u8], text: &[u8], from: usize) -> Option<usize> {
    let mut windows = output[from..].windows(text.len());
    windows
        .position(|window| window == text)
        .map(|at| from + at)
}

/// `None` until both markers are there. Profiles can print text of their own before the first one.
/// The second one follows a complete entry, because some shells put the command into a variable.
fn parse(output: &[u8]) -> Option<Vec<(OsString, OsString)>> {
    let start = find(output, MARKER, 0)? + MARKER.len();
    let end = find(output, &[b"\0", MARKER].concat(), start)?;
    let variables = output[start..end]
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let equals = entry.iter().position(|byte| *byte == b'=')?;
            let (name, value) = (&entry[..equals], &entry[equals + 1..]);
            (!name.is_empty()).then(|| {
                (
                    OsString::from_vec(name.to_vec()),
                    OsString::from_vec(value.to_vec()),
                )
            })
        })
        .collect();
    Some(variables)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::Instant;

    /// A script that was just written cannot be started while another test starts a process.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// Uses a shell whose profile does `profile`, and that then runs the given command.
    fn read_with(profile: &str, limit: Duration) -> Result<Vec<(OsString, OsString)>, String> {
        let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|err| err.into_inner());
        let dir = std::env::temp_dir().join(format!("wackops-shell-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shell = dir.join("shell");
        std::fs::write(&shell, format!("#!/bin/sh\n{profile}\neval \"$4\"\n")).unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let result = read_from(shell.as_os_str(), limit);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    fn value<'a>(variables: &'a [(OsString, OsString)], name: &str) -> Option<&'a str> {
        let found = variables.iter().find(|(key, _)| key == name)?;
        found.1.to_str()
    }

    /// Whether the program whose ID the profile wrote to `pid_file` runs. Ends it afterwards.
    fn still_runs(pid_file: &Path) -> bool {
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let _ = std::fs::remove_file(pid_file);
        let state = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .unwrap();
        let _ = Command::new("/bin/kill").arg(pid.trim()).output();
        // Z: it has ended, and its parent has not noticed yet
        let state = String::from_utf8_lossy(&state.stdout).trim().to_string();
        !state.is_empty() && !state.starts_with('Z')
    }

    fn pid_file(test: &str) -> PathBuf {
        std::env::temp_dir().join(format!("wackops-{test}-{}", std::process::id()))
    }

    #[test]
    fn reads_what_the_profile_sets_and_ignores_what_it_prints() {
        let agent = pid_file("agent");
        let profile = format!(
            "echo 'Welcome = home'
            export KUBECONFIG=/a:/b COMMAND=__WACKOPS_ENV__ TWO_LINES='x
Y=z'
            export LONG=$(printf '%020000d' 7)
            sleep 60 & echo $! > '{}'",
            agent.display()
        );
        let started = Instant::now();
        let variables = read_with(&profile, Duration::from_secs(30)).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "waited for the background program"
        );
        assert!(still_runs(&agent), "ended a program that the user wants");
        assert_eq!(value(&variables, "KUBECONFIG"), Some("/a:/b"));
        assert_eq!(value(&variables, "COMMAND"), Some("__WACKOPS_ENV__"));
        assert_eq!(value(&variables, "TWO_LINES"), Some("x\nY=z"));
        assert_eq!(value(&variables, "LONG").unwrap().len(), 20_000);
        assert!(value(&variables, "PATH").is_some());
        assert!(value(&variables, "Welcome ").is_none());
        assert!(value(&variables, "Y").is_none());
    }

    #[test]
    fn a_shell_that_hangs_or_fails_does_not_stop_the_app() {
        let hanging = pid_file("hanging");
        let profile = format!("sleep 60 & echo $! > '{}'; wait", hanging.display());
        let started = Instant::now();
        let error = read_with(&profile, Duration::from_secs(5)).unwrap_err();
        assert!(error.contains("took longer"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(40));
        assert!(!still_runs(&hanging));

        for profile in ["exit 1", "unset PATH", "exec yes"] {
            let error = read_with(profile, Duration::from_secs(30)).unwrap_err();
            assert!(error.contains("did not print"), "{profile}: {error}");
        }
        assert!(read_from(OsStr::new("/no/such/shell"), TIME_LIMIT).is_err());
    }

    #[test]
    fn only_path_replaces_what_the_app_already_has() {
        assert!(should_set(OsStr::new("PATH"), true));
        assert!(should_set(OsStr::new("KUBECONFIG"), false));
        assert!(!should_set(OsStr::new("KUBECONFIG"), true));
        assert!(!should_set(OsStr::new("PWD"), false));
        for name in ["XDG_CONFIG_HOME", "HTTPS_PROXY", "no_proxy"] {
            assert!(!should_set(OsStr::new(name), false), "{name}");
        }
    }
}
