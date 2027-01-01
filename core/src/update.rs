//! Finds new versions of the app where it is published, and fetches them.
//! All blocking.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::{http, CancellationToken, Error, Result};

/// Asked first. By its number, which nobody else can get: a name is free for
/// others once the repository is gone.
const GITHUB: &str = "https://api.github.com/repositories/1520355454";
/// Has copies of everything, for when GitHub has nothing.
const GITLAB: &str = "https://gitlab.com/api/v4/projects/lsdevteam%2Fspotiplayer";
/// Where people can see and get it themselves.
pub const PAGE: &str = "https://gitlab.com/lsdevteam/spotiplayer/-/releases/permalink/latest";
const MOST_BYTES: u64 = 300 * 1024 * 1024;
const LONGEST: Duration = Duration::from_secs(30 * 60);
/// So many changes are told.
const MOST_NEWS: usize = 6;

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: String,
    /// What it brings, one sentence each.
    pub news: Vec<String>,
}

type Version = (u32, u32, u32);

/// Only plain numbers, as it becomes a part of addresses.
fn version(text: &str) -> Option<Version> {
    let mut parts = text.split('.').map(|part| {
        let plain = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        plain.then(|| part.parse().ok()).flatten()
    });
    let found = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(found)
}

/// The points below the first heading of the notes, or else before it.
fn news(notes: &str) -> Vec<String> {
    let mut parts = notes.split("\n## ");
    let intro = parts.next().unwrap_or_default();
    let has_points = intro.lines().any(|line| line.starts_with("- "));
    let part = if has_points {
        Some(intro)
    } else {
        parts.next()
    };
    let lines = part.unwrap_or_default().lines();
    let points = lines.filter_map(|line| line.trim().strip_prefix("- "));
    let short = |point: &str| {
        // The rest is on the page.
        let end = point.find([':', '.']).unwrap_or(point.len());
        point[..end].replace(['`', '*'], "")
    };
    points.take(MOST_NEWS).map(short).collect()
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    /// GitHub calls it the body.
    #[serde(default, alias = "body")]
    description: Option<String>,
    /// Only read from GitHub. GitLab has something else by this name.
    #[serde(default)]
    assets: serde_json::Value,
}

impl Release {
    fn at(url: &str) -> Result<Self> {
        let (status, answer) = http::json(url, &[], None)?;
        if status != 200 {
            return Err(Error::Other(format!("no answer about versions: {status}")));
        }
        serde_json::from_str(&answer)
            .map_err(|_| Error::Other("unreadable answer about versions".into()))
    }

    /// Where GitHub has a file of it.
    fn file(&self, name: &str) -> Option<&str> {
        let mut files = self.assets.as_array()?.iter();
        let file = files.find(|file| file["name"] == name)?;
        let url = file["browser_download_url"].as_str()?;
        url.starts_with("https://github.com/").then_some(url)
    }
}

/// What the first place says, or else the second.
fn either<T>(first: Result<T>, second: impl FnOnce() -> Result<T>) -> Result<T> {
    first.or_else(|e| {
        log::info!("GitHub has no new version, asking GitLab: {e}");
        second()
    })
}

/// The latest version, if it is newer than this one.
pub fn look(current: &str) -> Result<Option<Update>> {
    let release = either(Release::at(&format!("{GITHUB}/releases/latest")), || {
        Release::at(&format!("{GITLAB}/releases/permalink/latest"))
    })?;
    let tag = release.tag_name.trim_start_matches('v');
    let (Some(latest), Some(own)) = (version(tag), version(current)) else {
        return Ok(None);
    };
    Ok((latest > own).then(|| Update {
        version: tag.into(),
        news: news(&release.description.unwrap_or_default()),
    }))
}

/// Fetches a file of a version. `progress` gets a number from 0 to 1.
pub fn fetch(
    of: &str,
    name: &str,
    to: &Path,
    cancel: &CancellationToken,
    progress: impl Fn(f32),
) -> Result<()> {
    if version(of).is_none() {
        return Err(Error::Other("this is no version".into()));
    }
    let github = Release::at(&format!("{GITHUB}/releases/tags/v{of}")).and_then(|release| {
        let missing = || Error::Other(format!("no {name} there"));
        http::open(release.file(name).ok_or_else(missing)?, LONGEST)
    });
    let (length, reader) = either(github, || {
        let url = format!("{GITLAB}/packages/generic/spotiplayer/{of}/{name}");
        http::open(&url, LONGEST)
    })?;
    let result = File::create(to)
        .map_err(Error::from)
        .and_then(|file| copy(reader, file, length, cancel, progress));
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

fn copy(
    mut from: impl Read,
    mut to: File,
    length: Option<u64>,
    cancel: &CancellationToken,
    progress: impl Fn(f32),
) -> Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    let mut done = 0;
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let count = from.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        done += count as u64;
        if done > MOST_BYTES {
            return Err(Error::Other("the new version is far too large".into()));
        }
        to.write_all(&buffer[..count])?;
        if let Some(length) = length {
            progress(done as f32 / length.max(1) as f32);
        }
    }
    if done == 0 || length.is_some_and(|length| length != done) {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    Ok(to.sync_all()?)
}

/// Puts the new program in the place of the old one, which may be running.
/// Windows keeps that one next to it until [`tidy`].
pub fn replace(program: &Path, new: &Path) -> io::Result<()> {
    let mut start = [0; 4];
    File::open(new)?.read_exact(&mut start)?;
    let fits = match cfg!(windows) {
        true => start.starts_with(b"MZ"),
        false => start == *b"\x7fELF",
    };
    if !fits {
        return Err(io::Error::other("this is no program"));
    }
    std::fs::set_permissions(new, std::fs::metadata(program)?.permissions())?;
    if !cfg!(windows) {
        return std::fs::rename(new, program);
    }
    let old = program.with_extension("old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(program, &old)?;
    std::fs::rename(new, program).inspect_err(|_| {
        let _ = std::fs::rename(&old, program);
    })
}

/// Removes what an update has left.
pub fn tidy(program: &Path) {
    let _ = std::fs::remove_file(program.with_extension("old"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions() {
        assert!(version("2.10.0") > version("2.9.9"));
        for no in ["2.6", "2.6.0.1", "2.6.0-beta", "2.6./x", "+2.6.0", ""] {
            assert_eq!(version(no), None, "{no}");
        }
    }

    #[test]
    fn tells_what_is_new() {
        let notes = "Intro.\n\n## New in 2.6.0\n- DJ desk: many knobs\n**Android**\n- `Tilt` it\n\n## New in 2.5.0\n- Old";
        assert_eq!(news(notes), ["DJ desk", "Tilt it"]);
        assert_eq!(news("- One: a\n- Two\n\n## Files\n- app"), ["One", "Two"]);
        assert_eq!(news("## New\n- One\n## Old\n- Two"), ["One"]);
        assert!(news("Nothing").is_empty());
    }

    #[test]
    fn reads_both_places() {
        let github = r#"{"tag_name": "v2.6.0", "body": "- One", "assets": [
            {"name": "a", "browser_download_url": "https://github.com/x/y/a"},
            {"name": "b", "browser_download_url": "https://example.com/b"}]}"#;
        let release: Release = serde_json::from_str(github).unwrap();
        assert_eq!(release.description.as_deref(), Some("- One"));
        assert_eq!(release.file("a"), Some("https://github.com/x/y/a"));
        assert_eq!(release.file("b"), None);
        assert_eq!(release.file("c"), None);
        let gitlab = r#"{"tag_name": "v2.6.0", "description": "- Two", "assets": {"count": 0}}"#;
        let release: Release = serde_json::from_str(gitlab).unwrap();
        assert_eq!(release.description.as_deref(), Some("- Two"));
        assert_eq!(release.file("a"), None);
    }

    #[test]
    fn asks_the_second_place_only_if_the_first_fails() {
        let gone = || Err(Error::Other("404".into()));
        assert_eq!(either(Ok(1), || unreachable!()).unwrap(), 1);
        assert_eq!(either(gone(), || Ok(2)).unwrap(), 2);
        assert!(either::<i32>(gone(), gone).is_err());
    }

    #[test]
    fn copies_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let to = || File::create(dir.path().join("new")).unwrap();
        let cancel = CancellationToken::new();
        let from = &b"12345"[..];
        assert!(copy(from, to(), Some(5), &cancel, |_| {}).is_ok());
        assert!(copy(from, to(), Some(6), &cancel, |_| {}).is_err());
        assert!(copy(&b""[..], to(), None, &cancel, |_| {}).is_err());
        cancel.cancel();
        assert!(copy(from, to(), Some(5), &cancel, |_| {}).is_err());
    }

    #[test]
    fn only_a_program_replaces_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let (program, new) = (dir.path().join("app.exe"), dir.path().join("app.new"));
        std::fs::write(&program, "old").unwrap();
        std::fs::write(&new, "<html>").unwrap();
        assert!(replace(&program, &new).is_err());
        assert_eq!(std::fs::read(&program).unwrap(), b"old");
        let good: &[u8] = if cfg!(windows) {
            b"MZ new"
        } else {
            b"\x7fELF new"
        };
        std::fs::write(&new, good).unwrap();
        replace(&program, &new).unwrap();
        assert_eq!(std::fs::read(&program).unwrap(), good);
        tidy(&program);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
