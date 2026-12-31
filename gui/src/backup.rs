//! Settings, statistics and the list of what never plays in one file, for a
//! new phone. Nothing in it gives access to the account.

use std::path::Path;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use spotiplayer_core::settings::Settings;

use crate::diary::Diary;
use crate::{drama, mix, platform, recap, tempo, wishes, App, Backup, Controller};

/// Still the old name, so that older backups can be read.
const APP: &str = "spotidownloader";
const NAME: &str = "spotiplayer-backup.json";

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    app: String,
    settings: Settings,
    wishes: wishes::Kept,
    listened: Diary,
    tempo: tempo::Kept,
    mix: mix::Kept,
    dramas: drama::Kept,
}

fn read(path: &Path) -> Result<File, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    match serde_json::from_slice::<File>(&bytes) {
        Ok(file) if file.app == APP => Ok(file),
        Ok(_) => Err("this is not a backup of spotiplayer".into()),
        Err(e) => {
            log::warn!("cannot read the backup: {e}");
            Err("this is not a backup of spotiplayer".into())
        }
    }
}

/// Folders of another phone mean nothing here.
fn here(mut settings: Settings, now: &Settings) -> Settings {
    settings.output_dir.clone_from(&now.output_dir);
    settings.local_dir.clone_from(&now.local_dir);
    settings.lag_ms = now.lag_ms;
    settings
}

fn save(c: &Controller, app: &App) {
    crate::usage::used("backup");
    let file = File {
        app: APP.into(),
        settings: Settings {
            output_dir: None,
            local_dir: None,
            ..c.settings.borrow().clone()
        },
        wishes: wishes::kept(),
        listened: recap::kept(),
        tempo: tempo::kept(),
        mix: mix::kept(),
        dramas: drama::kept(),
    };
    let text = match serde_json::to_vec(&file) {
        Ok(text) => text,
        Err(e) => return app.set_message(format!("Cannot make a backup: {e}").into()),
    };
    let weak = app.as_weak();
    platform::save_as(NAME, text, move |result| {
        let Some(app) = weak.upgrade() else { return };
        match result {
            Ok(()) => {
                app.set_notice("Backup saved".into());
                crate::look::play(crate::Feel::Done);
            }
            Err(e) => app.set_message(format!("Cannot save the backup: {e}").into()),
        }
    });
}

fn restore(c: &Rc<Controller>) {
    let c = c.clone();
    platform::choose_backup(move |path| {
        let Some(app) = c.app.upgrade() else { return };
        match read(&path) {
            Ok(file) => {
                recap::merge(file.wishes.diary.clone());
                recap::merge(file.listened);
                wishes::merge(&app, file.wishes);
                tempo::merge(file.tempo);
                mix::merge(&app, file.mix);
                drama::merge(file.dramas);
                c.change_settings(|settings| *settings = here(file.settings, settings));
                app.set_notice("Backup restored".into());
                crate::look::play(crate::Feel::Done);
            }
            Err(e) => app.set_message(format!("Cannot restore: {e}").into()),
        }
    });
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let backup = app.global::<Backup>();
    let c = controller.clone();
    backup.on_save(move || {
        if let Some(app) = c.app.upgrade() {
            save(&c, &app);
        }
    });
    let c = controller.clone();
    backup.on_restore(move || restore(&c));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_backups() {
        let path = std::env::temp_dir().join(format!("backup-test-{}", std::process::id()));
        std::fs::write(&path, "{}").unwrap();
        assert!(read(&path).is_err());
        std::fs::write(&path, "no").unwrap();
        assert!(read(&path).is_err());
        let settings = Settings {
            crossfade: 7,
            output_dir: Some("/old".into()),
            ..Default::default()
        };
        let file = File {
            app: APP.into(),
            settings,
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let file = read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let now = Settings {
            output_dir: Some("/new".into()),
            ..Default::default()
        };
        let settings = here(file.settings, &now);
        assert_eq!(settings.crossfade, 7);
        assert_eq!(settings.output_dir, Some("/new".into()));
    }
}
