//! Detection helpers for the fnOS host that Flux Music is running on.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

/// fnOS serves its web UI and the Music API on the same local port by default.
pub const FNOS_MUSIC_DEFAULT_URL: &str = "http://127.0.0.1:5666";

/// Returns true when the process is running inside fnOS.  The package
/// lifecycle scripts inherit `TRIM_*` variables from the fnOS app center, and
/// `/etc/fnos-release` identifies the host even when Flux is started manually.
pub fn is_running_on_fnos() -> bool {
    const TRIM_VARS: [&str; 3] = ["TRIM_APPDEST", "TRIM_PKGVAR", "TRIM_PKGETC"];
    if TRIM_VARS.iter().any(|name| {
        env::var_os(name)
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    }) {
        return true;
    }
    if Path::new("/etc/fnos-release").exists() || Path::new("/etc/fnos_version").exists() {
        return true;
    }
    fs::read_to_string("/etc/os-release")
        .map(|body| {
            let body = body.to_ascii_lowercase();
            body.contains("fnos") || body.contains("fnnas")
        })
        .unwrap_or(false)
}

/// Root directory of the installed fnOS package. `TRIM_APPDEST` points at the
/// package's `target` directory, whose parent holds `cmd/main` and `manifest`.
pub fn package_root() -> Option<PathBuf> {
    let dest = env::var_os("TRIM_APPDEST")?;
    let dest = Path::new(&dest);
    if dest.as_os_str().is_empty() {
        return None;
    }
    dest.parent().map(Path::to_path_buf)
}

/// The shared library directory created by the fnOS package's `config/resource`
/// declaration. Used as the suggested value on the first-run setup page.
pub fn default_share_root() -> Option<PathBuf> {
    if !is_running_on_fnos() {
        return None;
    }
    let app_dest = env::var_os("TRIM_APPDEST")?;
    let package_root = Path::new(&app_dest).parent()?;
    let share = package_root.join("shares").join("flux-music");
    share.is_dir().then_some(share)
}

/// The local Music API address to use when the user has not entered one.
/// Only fnOS has this loopback service, so other systems must configure it.
pub fn default_music_url() -> Option<&'static str> {
    is_running_on_fnos().then_some(FNOS_MUSIC_DEFAULT_URL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_the_loopback_music_address() {
        assert_eq!(FNOS_MUSIC_DEFAULT_URL, "http://127.0.0.1:5666");
    }
}
