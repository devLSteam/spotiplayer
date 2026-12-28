//! Makes this the app that opens `spotify:` links, and undoes it.

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(not(any(target_os = "linux", windows)))]
pub use nowhere::*;
#[cfg(windows)]
pub use registry::*;

/// Desktops choose by a file of the user, see
/// <https://specifications.freedesktop.org/mime-apps-spec/latest/>.
#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::path::Path;

    const GROUP: &str = "[Default Applications]";
    pub const KIND: &str = "x-scheme-handler/spotify";
    const FILE: &str = "mimeapps.list";

    fn entry() -> String {
        format!("{}.desktop", super::super::APP_ID)
    }

    /// Whether they come here, going by the settings folder of the user.
    pub fn are_taken(config: &Path) -> bool {
        let list = std::fs::read_to_string(config.join(FILE)).unwrap_or_default();
        apps(&list).first() == Some(&entry())
    }

    pub fn take(config: &Path, on: bool) -> io::Result<()> {
        let path = config.join(FILE);
        let old = match std::fs::read_to_string(&path) {
            Ok(old) => old,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let new = changed(&old, &entry(), on);
        if new == old {
            return Ok(());
        }
        std::fs::create_dir_all(config)?;
        std::fs::write(path, new)
    }

    /// The number of the line that chooses, and where its group begins.
    fn find(list: &str) -> (Option<usize>, Option<usize>) {
        let (mut group, mut inside) = (None, false);
        for (number, line) in list.lines().enumerate() {
            let line = line.trim();
            if line.starts_with('[') {
                inside = line == GROUP;
                if inside {
                    group = group.or(Some(number));
                }
            } else if inside && line.split('=').next().map(str::trim) == Some(KIND) {
                return (Some(number), group);
            }
        }
        (None, group)
    }

    /// The first one that is installed opens the links.
    fn apps(list: &str) -> Vec<String> {
        let line = find(list).0.and_then(|number| list.lines().nth(number));
        let apps = line.and_then(|line| line.split_once('='));
        let apps = apps.map_or("", |(_, apps)| apps).split(';').map(str::trim);
        apps.filter(|app| !app.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Puts an app before the others or takes it out, so that the one before
    /// gets the links again.
    fn changed(list: &str, app: &str, on: bool) -> String {
        let mut apps = apps(list);
        apps.retain(|other| other != app);
        if on {
            apps.insert(0, app.into());
        }
        let mut lines: Vec<String> = list.lines().map(str::to_string).collect();
        let choice = format!("{KIND}={}", apps.join(";"));
        match find(list) {
            (Some(line), _) if apps.is_empty() => drop(lines.remove(line)),
            (Some(line), _) => lines[line] = choice,
            (None, _) if apps.is_empty() => {}
            (None, Some(group)) => lines.insert(group + 1, choice),
            (None, None) => lines.extend([GROUP.to_string(), choice]),
        }
        lines.into_iter().map(|line| line + "\n").collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn gives_the_links_back() {
            let old = "[Added Associations]\nx-scheme-handler/spotify=a.desktop;\n\n\
                       [Default Applications]\ntext/html=b.desktop\n\
                       x-scheme-handler/spotify=spotify.desktop\n";
            let on = changed(old, "own.desktop", true);
            assert_eq!(apps(&on), ["own.desktop", "spotify.desktop"]);
            assert_eq!(changed(&on, "own.desktop", true), on);
            assert_eq!(changed(&on, "own.desktop", false), old);

            let on = changed("", "own.desktop", true);
            assert_eq!(
                on,
                "[Default Applications]\nx-scheme-handler/spotify=own.desktop\n"
            );
            assert_eq!(
                changed(&on, "own.desktop", false),
                "[Default Applications]\n"
            );
            assert_eq!(changed("", "own.desktop", false), "");
        }
    }
}

#[cfg(windows)]
mod registry {
    use std::path::Path;

    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    use windows_registry::{Result, CURRENT_USER};

    const SCHEME: &str = r"Software\Classes\spotify";
    const COMMAND: &str = r"shell\open\command";
    /// What this app has written there, and what it found.
    const OURS: &str = "spotidownloader";
    const BEFORE: &str = "spotidownloader before";

    /// A program does not know when it is moved.
    fn command(exe: &Path) -> String {
        format!("\"{}\" \"%1\"", exe.display())
    }

    /// Whether they come here. Also follows the app to another folder.
    pub fn are_taken(exe: &Path) -> bool {
        let read = |name| {
            let key = CURRENT_USER.open(format!(r"{SCHEME}\{COMMAND}")).ok()?;
            key.get_string(name).ok()
        };
        let taken = read(OURS).is_some_and(|ours| read("") == Some(ours));
        if taken && read(OURS) != Some(command(exe)) {
            if let Err(e) = write(exe) {
                log::warn!("links still open the old place of the app: {e}");
            }
        }
        taken
    }

    fn write(exe: &Path) -> Result<()> {
        let key = CURRENT_USER.create(format!(r"{SCHEME}\{COMMAND}"))?;
        key.set_string("", command(exe))?;
        key.set_string(OURS, command(exe))
    }

    pub fn take(exe: &Path, on: bool) -> Result<()> {
        if on == are_taken(exe) {
            return Ok(());
        }
        let scheme = CURRENT_USER.create(SCHEME)?;
        let key = scheme.create(COMMAND)?;
        if on {
            match key.get_string("") {
                Ok(before) => key.set_string(BEFORE, before)?,
                Err(_) => {
                    scheme.set_string("", "URL:Spotify")?;
                    scheme.set_string("URL Protocol", "")?;
                }
            }
            write(exe)?;
        } else if let Ok(before) = key.get_string(BEFORE) {
            key.set_string("", before)?;
            key.remove_value(BEFORE)?;
            key.remove_value(OURS)?;
        } else {
            CURRENT_USER.remove_tree(SCHEME)?;
        }
        // SAFETY: without addresses, it only says that something changed.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Changes the user's settings, so only on request, as in Wine.
        #[test]
        #[ignore]
        fn gives_the_links_back() {
            let (exe, moved) = (Path::new(r"C:\a b\app.exe"), Path::new(r"D:\app.exe"));
            let _ = CURRENT_USER.remove_tree(SCHEME);
            let path = format!(r"{SCHEME}\{COMMAND}");
            let now = || CURRENT_USER.open(&path).and_then(|key| key.get_string(""));
            assert!(!are_taken(exe));
            take(exe, true).unwrap();
            assert!(are_taken(exe));
            assert!(are_taken(moved));
            assert_eq!(now().unwrap(), "\"D:\\app.exe\" \"%1\"");
            take(moved, false).unwrap();
            assert!(CURRENT_USER.open(SCHEME).is_err());

            let key = CURRENT_USER.create(&path).unwrap();
            key.set_string("", "official").unwrap();
            take(exe, true).unwrap();
            take(exe, false).unwrap();
            assert_eq!(now().unwrap(), "official");
            CURRENT_USER.remove_tree(SCHEME).unwrap();
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod nowhere {
    use std::path::Path;

    pub fn are_taken(_: &Path) -> bool {
        false
    }

    pub fn take(_: &Path, _: bool) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}
