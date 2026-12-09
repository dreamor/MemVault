use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .context("cannot determine the home directory (HOME/USERPROFILE is unset)")
}

fn exe_name(name: &str) -> String {
    if std::env::consts::EXE_SUFFIX.is_empty() || name.ends_with(std::env::consts::EXE_SUFFIX) {
        name.to_string()
    } else {
        format!("{name}{}", std::env::consts::EXE_SUFFIX)
    }
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resolve a MemVault binary without invoking a shell. Search order matches
/// the installers: MEMVAULT_BIN, ~/.memvault/bin, the running executable's
/// directory, ~/.cargo/bin, then PATH.
pub fn resolve_binary(name: &str) -> Option<PathBuf> {
    let exe = exe_name(name);
    if let Some(override_path) = std::env::var_os("MEMVAULT_BIN").map(PathBuf::from)
        && override_path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value == exe)
        && is_executable(&override_path)
    {
        return Some(override_path);
    }

    let home = home_dir().ok()?;
    let candidates = [
        home.join(".memvault").join("bin").join(&exe),
        std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.join(&exe)))
            .unwrap_or_default(),
        home.join(".cargo").join("bin").join(&exe),
    ];
    for candidate in candidates {
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }

    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(&exe))
            .find(|candidate| is_executable(candidate))
    })
}

pub fn command_exists(name: &str) -> bool {
    resolve_binary(name).is_some()
}

pub fn path_has_dir(home: &Path, relative: &str) -> bool {
    home.join(relative).is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_dir_is_available_in_tests() {
        assert!(home_dir().is_ok());
    }

    #[test]
    fn missing_program_is_not_reported_as_present() {
        assert!(!command_exists("memvault-definitely-not-a-real-binary-xyz"));
    }

    #[test]
    fn path_has_dir_checks_the_home_relative_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join(".memvault")).expect("mkdir");
        assert!(path_has_dir(dir.path(), ".memvault"));
        assert!(!path_has_dir(dir.path(), ".missing"));
    }
}
