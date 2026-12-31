//! Starting the program again, for what takes effect at a start only.
//!
//! The window closes on the one normal exit path. Its last step ([`go`]) starts the new process,
//! once the backend is stopped and its port and files are free. The new process is a successor
//! and no child to wait for: this one is gone a moment later.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

static NEXT: Mutex<Option<Command>> = Mutex::new(None);

/// The AppImage this program runs from, and where it is mounted.
pub struct AppImage {
    pub file: PathBuf,
    mount: PathBuf,
}

/// `None` when this is no AppImage. One that a terminal or an editor runs from hands its
/// variables down to what is started in it, and those name another program.
pub fn appimage() -> Option<AppImage> {
    let exe = std::env::current_exe().ok()?;
    own_appimage(&exe, std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR"))
}

fn own_appimage(exe: &Path, file: Option<OsString>, mount: Option<OsString>) -> Option<AppImage> {
    let (file, mount) = (PathBuf::from(file?), PathBuf::from(mount?));
    // `exe` has its links resolved, the variable may not.
    let real = mount.canonicalize().unwrap_or_else(|_| mount.clone());
    let inside = !mount.as_os_str().is_empty() && (exe.starts_with(&mount) || exe.starts_with(real));
    inside.then_some(AppImage { file, mount })
}

/// Makes the end of this process start the program again. An error when there is nothing to
/// start, and then the window should stay.
pub fn prepare() -> Result<(), String> {
    let appimage = appimage();
    let program = match &appimage {
        Some(image) => image.file.clone(),
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    if !program.is_file() {
        return Err(format!("{} is not there any more", program.display()));
    }
    let next = command(
        &program,
        std::env::args_os().skip(1),
        appimage.as_ref().map(|a| a.mount.as_path()),
        std::env::var_os("LD_LIBRARY_PATH").as_deref(),
    );
    *NEXT.lock().unwrap_or_else(|e| e.into_inner()) = Some(next);
    Ok(())
}

/// `mount` is where the AppImage this runs from is mounted. It goes away with this process, so
/// nothing of the new one may point into it.
fn command(
    program: &Path,
    args: impl Iterator<Item = OsString>,
    mount: Option<&Path>,
    libraries: Option<&OsStr>,
) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    if let Some(mount) = mount {
        for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
            c.env_remove(key);
        }
        let left = std::env::split_paths(libraries.unwrap_or_default())
            .filter(|p| !p.as_os_str().is_empty() && !p.starts_with(mount));
        match std::env::join_paths(left) {
            Ok(paths) if !paths.is_empty() => c.env("LD_LIBRARY_PATH", paths),
            _ => c.env_remove("LD_LIBRARY_PATH"),
        };
        if let Some(folder) = program.parent() {
            c.current_dir(folder);
        }
    }
    c
}

/// Starts what was prepared. The last thing before the process ends.
pub fn go() {
    let next = NEXT.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut next) = next {
        if let Err(e) = next.spawn() {
            eprintln!("corvus-gcs: could not start again ({e})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(c: &Command, key: &str) -> Option<Option<OsString>> {
        c.get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(OsStr::to_os_string))
    }

    #[test]
    fn the_same_program_starts_with_the_same_arguments() {
        let args = ["--server", "http://h:8080"].map(OsString::from);
        let c = command(Path::new("/opt/corvus-gcs"), args.clone().into_iter(), None, None);
        assert_eq!(c.get_program(), "/opt/corvus-gcs");
        assert_eq!(c.get_args().collect::<Vec<_>>(), args.iter().collect::<Vec<_>>());
        assert!(c.get_current_dir().is_none() && c.get_envs().next().is_none());
    }

    #[test]
    fn the_appimage_of_the_terminal_it_was_started_from_is_not_its_own() {
        let of = |exe: &str, mount: Option<&str>| {
            own_appimage(
                Path::new(exe),
                Some("/home/p/Some.AppImage".into()),
                mount.map(OsString::from),
            )
            .map(|a| a.file)
        };
        let mount = Some("/tmp/.mount_abc");
        assert_eq!(
            of("/tmp/.mount_abc/usr/bin/corvus-gcs-ui", mount),
            Some("/home/p/Some.AppImage".into())
        );
        assert_eq!(of("/opt/corvus-gcs/corvus-gcs", mount), None);
        assert_eq!(of("/opt/corvus-gcs/corvus-gcs", Some("")), None);
        assert_eq!(of("/opt/corvus-gcs/corvus-gcs", None), None);
    }

    #[cfg(unix)]
    #[test]
    fn an_appimage_starts_from_its_file_and_not_from_the_mount_that_goes_away() {
        let mount = Path::new("/tmp/.mount_abc");
        let libs = OsStr::new("/tmp/.mount_abc/usr/lib:/usr/local/lib");
        let c = command(
            Path::new("/home/p/Corvus.AppImage"),
            std::iter::empty(),
            Some(mount),
            Some(libs),
        );
        assert_eq!(c.get_current_dir(), Some(Path::new("/home/p")));
        assert_eq!(env_of(&c, "APPDIR"), Some(None));
        assert_eq!(env_of(&c, "LD_LIBRARY_PATH"), Some(Some("/usr/local/lib".into())));
        let only = OsStr::new("/tmp/.mount_abc/usr/lib");
        let c = command(Path::new("/home/p/C"), std::iter::empty(), Some(mount), Some(only));
        assert_eq!(env_of(&c, "LD_LIBRARY_PATH"), Some(None));
    }
}
