pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Spotify Premium is required, but this is a '{0}' account")]
    PremiumRequired(String),
    /// Could not reach or log in to Spotify.
    #[error("{0}")]
    Connect(librespot_core::Error),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    SignIn(String),
    /// Without it the file is useless. Happens for single tracks, but also
    /// after too many downloads.
    #[error("Spotify did not send the key for this track, try again later")]
    NoKey,
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Unsupported(String),
    #[error(transparent)]
    Spotify(#[from] librespot_core::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("network request failed: {0}")]
    Http(#[from] ureq::Error),
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// Spotify wants fewer requests.
    pub fn is_rate_limit(&self) -> bool {
        use librespot_core::error::ErrorKind::ResourceExhausted;
        matches!(self, Self::Spotify(e) | Self::Connect(e) if e.kind == ResourceExhausted)
    }
}
