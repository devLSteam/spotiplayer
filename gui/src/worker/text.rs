//! Numbers and errors in words.

use spotiplayer_core::Error;

pub(super) fn count(taken: usize, available: usize, what: &str) -> String {
    match (taken, available) {
        (1, 1) => format!("1 {what}"),
        (taken, available) if taken < available => {
            format!("first {taken} of {available} {what}s")
        }
        (_, available) => format!("{available} {what}s"),
    }
}

/// Error text that says what to do about it.
pub(super) fn explain(error: &Error) -> String {
    match error {
        e if e.is_rate_limit() => {
            "Spotify is limiting the requests. Wait a few hours before you go on.".to_string()
        }
        Error::PremiumRequired(kind) => format!(
            "Spotify Premium is required, but you are signed in with a '{kind}' account. \
             Log out and use a Premium account."
        ),
        Error::Connect(_) => "Could not connect to Spotify. Check your internet connection, or \
             log out and in again."
            .to_string(),
        Error::Http(_) => format!("{error}. Check your internet connection."),
        Error::Io(e) => match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                "No permission to write there. Choose another folder.".to_string()
            }
            std::io::ErrorKind::StorageFull => {
                "The disk is full. Free some space or choose another folder.".to_string()
            }
            _ => e.to_string(),
        },
        _ => error.to_string(),
    }
}

pub fn duration(ms: u32) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

pub(super) fn mib(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// "m:ss", or "h:mm:ss" for an hour or more, or "?" while unknown.
pub(super) fn eta_text(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "?".into();
    }
    let secs = secs.round() as u64;
    let (hours, minutes, seconds) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_values() {
        assert_eq!(duration(61_000), "1:01");
        assert_eq!(duration(3_600_000), "60:00");
        assert_eq!(mib(1024 * 1024 * 3 / 2), "1.5 MB");
    }

    #[test]
    fn describes_counts_and_errors() {
        assert_eq!(count(1, 1, "song"), "1 song");
        assert_eq!(count(12, 12, "episode"), "12 episodes");
        assert_eq!(count(5, 12, "song"), "first 5 of 12 songs");
        let error = Error::PremiumRequired("free".into());
        assert!(explain(&error).contains("Log out"));
    }
}
