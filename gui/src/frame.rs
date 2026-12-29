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
    frame.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
}

fn stay(app: &App, on: bool) {
    // Phones do as the system wants.
    let on = on && platform::FOLDER_IS_PATH;
    app.global::<Frame>().set_stays(on);
    platform::set_stays(on);
}
