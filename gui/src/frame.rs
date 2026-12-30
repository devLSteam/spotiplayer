//! What the user chose about the window.

use std::rc::Rc;

use slint::ComponentHandle;

use crate::{platform, App, Controller, Frame};

pub fn connect(app: &App, c: &Rc<Controller>) {
    let frame = app.global::<Frame>();
    {
        let settings = c.settings.borrow();
        frame.set_library(settings.library_width as f32);
        stay(app, settings.stays);
    }
    on!(frame.on_library_chosen, c, |c, app| {
        let width = app.global::<Frame>().get_library().round() as u32;
        if width != c.settings.borrow().library_width {
            c.change_settings(|s| s.library_width = width);
        }
    });
    on!(frame.on_toggle_stays, c, |c, app| {
        let on = !c.settings.borrow().stays;
        c.change_settings(|s| s.stays = on);
        stay(&app, on);
    });
    show_start(app);
    on!(frame.on_toggle_starts, c, |c, app| {
        if let Err(e) = platform::start_with_computer(!app.global::<Frame>().get_starts()) {
            app.set_message(format!("Could not change what starts with the computer: {e}").into());
        }
        show_start(&app)
    });
    frame.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
}

fn show_start(app: &App) {
    let starts = platform::starts_with_computer();
    let frame = app.global::<Frame>();
    frame.set_can_start(starts.is_some());
    frame.set_starts(starts == Some(true));
}

fn stay(app: &App, on: bool) {
    // Phones do as the system wants.
    let on = on && platform::FOLDER_IS_PATH;
    app.global::<Frame>().set_stays(on);
    platform::set_stays(on);
}
