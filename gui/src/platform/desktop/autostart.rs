//! Starts the app together with the computer, and undoes it. The system keeps
//! this, so there is no setting for it.

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(not(any(target_os = "linux", windows)))]
pub use nowhere::*;
#[cfg(windows)]
pub use registry::*;

/// An entry in a folder of the user, see
/// <https://specifications.freedesktop.org/autostart-spec/latest/>.
#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::path::{Path, PathBuf};

    use super::super::{exec_of, write_if_changed, APP_ID};

    fn path(config: &Path) -> PathBuf {
        config.join(format!("autostart/{APP_ID}.desktop"))
    }

    fn line<'a>(entry: &'a str, name: &str) -> Option<&'a str> {
        let mut lines = entry.lines().filter_map(|line| line.split_once('='));
        lines
            .find(|(key, _)| key.trim() == name)
            .map(|(_, v)| v.trim())
    }

    /// Desktops turn entries off without removing them.
    pub fn is_on(config: &Path) -> bool {
        std::fs::read_to_string(path(config)).is_ok_and(|entry| {
            line(&entry, "Hidden") != Some("true")
                && line(&entry, "X-GNOME-Autostart-enabled") != Some("false")
        })
    }

    pub fn set(config: &Path, program: &Path, on: bool) -> io::Result<()> {
        let path = path(config);
        if !on {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let unusable = || io::Error::other("the path of the app cannot be used");
        let exec = exec_of(program).ok_or_else(unusable)?;
        let program = program.display().to_string().replace('\\', "\\\\");
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=spotiplayer\nTryExec={program}\n\
             Exec={exec}\nIcon={APP_ID}\nTerminal=false\n"
        );
        write_if_changed(&path, &entry)
    }

    /// Follows the app to another place. Another build that is still there
    /// stays the one that starts.
    pub fn follow(config: &Path, program: &Path) -> io::Result<()> {
        let entry = std::fs::read_to_string(path(config)).unwrap_or_default();
        let gone = line(&entry, "TryExec")
            .is_some_and(|old| !Path::new(&old.replace("\\\\", "\\")).exists());
        if gone && is_on(config) {
            set(config, program, true)?;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn starts_with_the_computer() {
            let dir = std::env::temp_dir().join(format!("autostart-test-{}", std::process::id()));
            let (old, new) = (dir.join("a b/app"), dir.join("app"));
            std::fs::create_dir_all(dir.join("a b")).unwrap();
            std::fs::write(&old, "").unwrap();
            assert!(!is_on(&dir));
            follow(&dir, &new).unwrap();
            assert!(!is_on(&dir));
            set(&dir, &old, true).unwrap();
            assert!(is_on(&dir));
            let entry = || std::fs::read_to_string(path(&dir)).unwrap();
            assert!(entry().contains(&format!("\nExec=\"{}\"\n", old.display())));

            follow(&dir, &new).unwrap();
            assert!(entry().contains("a b"));
            std::fs::remove_file(&old).unwrap();
            follow(&dir, &new).unwrap();
            assert!(entry().contains(&format!("\nExec={}\n", new.display())));

            std::fs::write(path(&dir), entry() + "Hidden=true\n").unwrap();
            assert!(!is_on(&dir));
            set(&dir, &new, true).unwrap();
            assert!(is_on(&dir));
            set(&dir, &new, false).unwrap();
            set(&dir, &new, false).unwrap();
            assert!(!is_on(&dir));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}

#[cfg(windows)]
mod registry {
    use std::path::Path;

    use windows_registry::{Result, CURRENT_USER};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where the task manager notes what the user turned off there.
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const NAME: &str = "spotiplayer";

    fn command(program: &Path) -> String {
        format!("\"{}\"", program.display())
    }

    fn entry() -> Option<String> {
        CURRENT_USER.open(RUN).ok()?.get_string(NAME).ok()
    }

    pub fn is_on(_: &Path) -> bool {
        let noted = CURRENT_USER
            .open(APPROVED)
            .and_then(|key| key.get_value(NAME));
        let off = noted.is_ok_and(|note| note.first().is_some_and(|first| first % 2 == 1));
        entry().is_some() && !off
    }

    pub fn set(_: &Path, program: &Path, on: bool) -> Result<()> {
        if let Ok(key) = CURRENT_USER.options().write().open(APPROVED) {
            // There is a note only if it was turned off once.
            let _ = key.remove_value(NAME);
        }
        let key = CURRENT_USER.create(RUN)?;
        if on {
            key.set_string(NAME, command(program))
        } else if entry().is_some() {
            key.remove_value(NAME)
        } else {
            Ok(())
        }
    }

    /// Follows the app to another place. Another build that is still there
    /// stays the one that starts.
    pub fn follow(_: &Path, program: &Path) -> Result<()> {
        match entry() {
            Some(old) if !Path::new(old.trim_matches('"')).exists() => {
                CURRENT_USER.create(RUN)?.set_string(NAME, command(program))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod nowhere {
    use std::path::Path;

    pub fn is_on(_: &Path) -> bool {
        false
    }

    pub fn set(_: &Path, _: &Path, _: bool) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    pub fn follow(_: &Path, _: &Path) -> std::io::Result<()> {
        Ok(())
    }
}
