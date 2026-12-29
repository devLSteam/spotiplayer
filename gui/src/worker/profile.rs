//! The picture and name of the account, and the name of this device.

use std::path::PathBuf;

use slint::Image;
use spotiplayer_core::{Client, Result};

use super::{in_time, Ui};
use crate::{artwork, platform, App};

/// Twice the size on screen, for dense displays.
const PROFILE_PICTURE: u32 = 64;

/// The last profile picture, to show it before the next connection.
fn profile_path() -> PathBuf {
    platform::settings_path().with_file_name("profile-picture")
}

/// Shows the saved profile picture, or none.
pub fn show_saved_profile(app: &App) {
    let picture = std::fs::read(profile_path())
        .ok()
        .and_then(|bytes| artwork::round(&bytes, PROFILE_PICTURE).ok());
    app.set_profile_picture(picture.map(Image::from_rgba8).unwrap_or_default());
}

/// Made up once, so that Spotify does not see a new device every time.
pub(super) fn device_id() -> Option<String> {
    let path = platform::settings_path().with_file_name("device");
    if let Ok(id) = std::fs::read_to_string(&path) {
        if id.len() == 32 {
            return Some(id);
        }
    }
    let id = format!("{:032x}", rand::random::<u128>());
    std::fs::write(&path, &id)
        .inspect_err(|e| log::warn!("cannot keep the device id: {e}"))
        .ok()?;
    Some(id)
}

pub(super) fn forget_profile() {
    let _ = std::fs::remove_file(profile_path());
}

/// Loads the profile picture. Only decoration, so failures are just logged.
pub(super) async fn update_profile(ui: Ui, client: Client) {
    let url = match in_time(client.profile_picture()).await {
        Ok(url) => url,
        Err(e) => return log::warn!("cannot load the profile: {e}"),
    };
    let saved = tokio::task::spawn_blocking(move || -> Result<()> {
        let Some(url) = url else {
            forget_profile();
            return Ok(());
        };
        let bytes = spotiplayer_core::fetch_image(&url)?;
        let path = profile_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(std::fs::write(path, bytes)?)
    });
    match saved.await {
        Ok(Ok(())) => ui.run(show_saved_profile),
        Ok(Err(e)) => log::warn!("cannot load the profile picture: {e}"),
        Err(e) => log::warn!("cannot load the profile picture: {e}"),
    }
}
