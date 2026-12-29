//! Has what agents run give way to the user's apps.
//!
//! A Linux desktop shares the CPUs between groups of processes, and what the
//! app starts is in the app's own group, so an agent's builds count as much as
//! the window in use. With a systemd user session, agents and the commands the
//! app runs for them start in the user's `background.slice` instead, each in a
//! scope of its own that everything they start is in too. That slice weighs 30
//! to the apps' 100 as systemd ships it, so it only gives way when the CPUs are
//! contended. Elsewhere commands start as they are.
//!
//! `systemd-run --scope` makes the scope and becomes the program: the same
//! process, with its id, group, streams and environment, so stopping it is as
//! without it.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

/// How long the check that a scope can be made may take.
const CHECK_WITHIN: Duration = Duration::from_secs(5);

const ARGS: [&str; 8] = [
    "--user",
    "--scope",
    "--quiet",
    "--collect",
    "--slice=background.slice",
    // The journal names the scope by this; without it, by the whole command line, whatever it holds.
    "--description=Agent Hub command",
    // Or it would replace the `$` names in the command itself. (An older systemd-run, before 254,
    // doesn't know this and isn't used.)
    "--expand-environment=no",
    "--",
];

/// What goes before a program and its arguments to run it in the background
/// slice; empty where that can't be done. Found out once, by trying it: ask
/// ahead of the first command, off the main thread.
pub fn prefix() -> &'static [String] {
    static PREFIX: OnceLock<Vec<String>> = OnceLock::new();
    PREFIX.get_or_init(|| {
        if !cfg!(target_os = "linux") {
            return Vec::new();
        }
        // By its path, as a command may be given a `PATH` of its own.
        let Some(run) = crate::find_program("systemd-run", std::env::var_os("PATH").as_ref(), &[]) else {
            return Vec::new();
        };
        let tried = crate::supervisor::run_command(Command::new(&run).args(ARGS).arg("true"), CHECK_WITHIN, || false);
        if !tried.is_ok_and(|output| output.status.success()) {
            tracing::info!("Agents' commands share the CPUs as the app does: systemd-run can't make a scope here");
            return Vec::new();
        }
        std::iter::once(run.display().to_string()).chain(ARGS.map(str::to_owned)).collect()
    })
}

/// A command that runs `program` in the background slice, to give its
/// arguments and the rest to as to any.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let program = program.as_ref();
    // One that isn't there is started as it is, for the error that gives.
    match prefix() {
        [run, args @ ..] if exists(program) => {
            let mut command = Command::new(run);
            command.args(args).arg(program);
            command
        }
        _ => Command::new(program),
    }
}

/// `shell`, a shell's program and arguments that a command line follows (the
/// system's when empty), to run it in the background slice.
pub fn shell(shell: Vec<String>) -> Vec<String> {
    let prefix = prefix();
    if prefix.is_empty() {
        return shell;
    }
    let shell = if shell.is_empty() { vec!["sh".to_owned(), "-c".to_owned()] } else { shell };
    prefix.iter().cloned().chain(shell).collect()
}

fn exists(program: &OsStr) -> bool {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return crate::is_executable(path);
    }
    program.to_str().is_some_and(|name| crate::find_program(name, std::env::var_os("PATH").as_ref(), &[]).is_some())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::process::CommandExt as _;

    use super::*;

    /// Whether this machine can make scopes: a container or a build server may not.
    fn available() -> bool {
        !prefix().is_empty()
    }

    #[test]
    fn a_command_runs_in_the_background_slice_as_the_process_started() {
        if !available() {
            return;
        }
        let script = "echo $$ $(ps -o pgid= -p $$); cat /proc/self/cgroup";
        let mut command = command("sh");
        command.args(["-c", script]).process_group(0).stdout(std::process::Stdio::piped());
        let child = command.spawn().unwrap();
        let pid = child.id();
        let output = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
        let (ids, group) = output.split_once('\n').unwrap();
        assert_eq!(ids, format!("{pid} {pid}"));
        assert!(group.contains("/background.slice/"), "{group}");
    }

    #[test]
    fn what_it_runs_is_left_as_written() {
        let line = "printf '%s ' \"$1\" $((1 + 1)) \"${NAME}\" '$$ ${NAME}'";
        let shell = shell(vec!["sh".into(), "-c".into()]);
        let output =
            Command::new(&shell[0]).args(&shell[1..]).args([line, "sh", "$NAME %n"]).env("NAME", "me").output();
        assert_eq!(String::from_utf8(output.unwrap().stdout).unwrap(), "$NAME %n 2 me $$ ${NAME} ");
    }

    #[test]
    fn a_program_that_isnt_there_fails_to_start() {
        for program in ["/not/there", "not-there-at-all"] {
            assert_eq!(command(program).spawn().unwrap_err().kind(), std::io::ErrorKind::NotFound);
        }
    }

    #[test]
    fn the_systems_shell_stands_in_for_none() {
        let shell = shell(Vec::new());
        let end = shell.len().saturating_sub(3);
        assert_eq!(shell[end..], if available() { vec!["--", "sh", "-c"] } else { Vec::new() });
    }
}
