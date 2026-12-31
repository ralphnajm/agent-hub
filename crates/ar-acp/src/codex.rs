//! Codex's own program, and how its ACP adapter names skills.

use std::path::{Path, PathBuf};

/// What npm's packages for this machine are named after, and the folder their program is in.
fn platform() -> Option<(&'static str, &'static str)> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => ("linux-x64", "x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => ("linux-arm64", "aarch64-unknown-linux-musl"),
        ("macos", "x86_64") => ("darwin-x64", "x86_64-apple-darwin"),
        ("macos", "aarch64") => ("darwin-arm64", "aarch64-apple-darwin"),
        ("windows", "x86_64") => ("win32-x64", "x86_64-pc-windows-msvc"),
        ("windows", "aarch64") => ("win32-arm64", "aarch64-pc-windows-msvc"),
        _ => return None,
    })
}

/// The program itself for a `codex` that npm installed, which is a script that needs Node to find it;
/// `installed` as it is for any other.
pub fn native(installed: &Path) -> PathBuf {
    in_package(installed).unwrap_or_else(|| installed.to_path_buf())
}

fn in_package(installed: &Path) -> Option<PathBuf> {
    let (package, target) = platform()?;
    let program = if cfg!(windows) { "codex.exe" } else { "codex" };
    // On Windows npm puts a `.cmd` beside its packages, elsewhere a link to the script in one.
    let root = if cfg!(windows) {
        installed.parent()?.join("node_modules/@openai/codex")
    } else {
        let script = installed.canonicalize().ok()?;
        (script.file_name()? == "codex.js").then(|| script.parent()?.parent().map(Path::to_path_buf))??
    };
    // In the package's own packages, or beside it where they're all kept together.
    let platform = format!("codex-{package}");
    let beside = root.parent()?.join(&platform);
    let folders = [root.join("node_modules/@openai").join(&platform), beside, root];
    folders
        .iter()
        .map(|folder| folder.join("vendor").join(target).join("bin").join(program))
        .find(|path| path.is_file())
}

/// `text` as the adapter takes it: a skill's name at its start, `/name` in the app, is `$name` there.
/// `skills` are their names.
pub fn with_skill(text: &str, skills: &[String]) -> Option<String> {
    let rest = text.strip_prefix('/')?;
    let name = rest.split_whitespace().next()?;
    skills.iter().any(|skill| skill == name).then(|| format!("${rest}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn npms_script_stands_for_the_program_in_its_package() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let Some((package, target)) = platform() else { return };
        let write = |path: PathBuf| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            path
        };
        let scope = dir.join("lib/node_modules/@openai");
        let script = write(scope.join("codex/bin/codex.js"));
        std::fs::create_dir(dir.join("bin")).unwrap();
        let link = dir.join("bin/codex");
        std::os::unix::fs::symlink(&script, &link).unwrap();
        // Without its package it's what there is.
        assert_eq!(native(&link), link);
        let inside = format!("codex-{package}/vendor/{target}/bin/codex");
        let beside = write(scope.join(&inside));
        assert_eq!(native(&link), beside);
        let nested = write(scope.join("codex/node_modules/@openai").join(&inside));
        assert_eq!(native(&link), nested);
        // Installed another way, it's the program.
        let own = write(dir.join("own/codex"));
        assert_eq!(native(&own), own);
    }

    #[test]
    fn a_skill_goes_by_the_adapters_name_for_it() {
        let skills = ["review".to_owned()];
        assert_eq!(with_skill("/review the diff", &skills).as_deref(), Some("$review the diff"));
        assert_eq!(with_skill("/compact", &skills), None);
        assert_eq!(with_skill("review /review", &skills), None);
    }
}
