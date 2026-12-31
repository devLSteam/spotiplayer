//! What the devices of a user do for each other: a computer downloads what
//! another device asks for, and tells how its player can be worked.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, ModelRc, VecModel};
use spotiplayer_core::cloud::{Computer, State as OrderState, Task};
use spotiplayer_core::realtime::Find;

use super::{cloud, user};
use crate::account::{load, now, save};
use crate::{demo, desk, library, App, Away, Cloud, Controller, DownloadList, TrackState};

/// Whether the account still offers this computer.
const OFFERED: &str = "offered.json";
/// In seconds.
const EVERY: i64 = 60;

#[derive(Default)]
struct State {
    computers: Vec<Computer>,
    /// Tasks that run here, with their collections.
    running: HashMap<String, i32>,
    /// What the account knows about this computer.
    told: bool,
    due: i64,
    asking: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn device() -> String {
    super::STATE.with_borrow(|state| state.agreed.device.clone())
}

/// This device, and the way to the others.
pub fn way() -> Option<(String, Find)> {
    let cloud = cloud().filter(|_| user().is_some())?;
    Some((device(), Arc::new(move || cloud.way())))
}

/// Other devices that take orders.
pub fn computers() -> Vec<Computer> {
    if demo::active() {
        return vec![desk::demo_computer()];
    }
    if user().is_none() {
        return Vec::new();
    }
    let own = device();
    let mut all = STATE.with_borrow(|state| state.computers.clone());
    all.retain(|computer| computer.id != own);
    all
}

/// Asks the account which there are.
pub fn look(c: &Rc<Controller>) {
    let Some(cloud) = cloud().filter(|_| user().is_some()) else {
        return;
    };
    let ask = move || cloud.computers();
    c.worker.handle().blocking(ask, |app, found| match found {
        Ok(found) => {
            STATE.with_borrow_mut(|state| state.computers = found);
            desk::show_targets(app);
        }
        Err(e) => log::warn!("cannot ask for other devices: {e}"),
    });
}

/// Only what has an address of its own can be sent to another device.
pub fn can_send(uri: &str) -> bool {
    let mut parts = uri.split(':');
    let known = ["track", "album", "playlist", "artist", "episode", "show"];
    parts.next() == Some("spotify")
        && parts.next().is_some_and(|kind| known.contains(&kind))
        && parts.next().is_some_and(|id| id.len() == 22)
        && parts.next().is_none()
}

/// Asks another device to download this.
pub fn send(c: &Rc<Controller>, app: &App, to: &str, uri: &str, title: &str) {
    let name = computers().into_iter().find(|computer| computer.id == to);
    let Some(name) = name.map(|computer| computer.name) else {
        return;
    };
    crate::usage::used("orders");
    let (to, uri) = (to.to_string(), uri.to_string());
    let title: String = title.chars().take(200).collect();
    let send = move |cloud: &spotiplayer_core::cloud::Cloud| cloud.send_order(&to, &uri, &title);
    super::work(c, app, send, move |_, app, result| match result {
        Ok(()) => {
            app.set_notice(format!("{name} will download this").into());
            crate::look::play(crate::Feel::Done);
        }
        Err(e) => app.set_notice(super::explain(&e).into()),
    });
}

/// Shows what other devices were asked for.
pub fn show_sent(c: &Rc<Controller>) {
    let Some(cloud) = cloud().filter(|_| user().is_some()) else {
        return;
    };
    let own = device();
    let ask = move || Ok::<_, spotiplayer_core::Error>((cloud.computers()?, cloud.orders()?));
    c.worker.handle().blocking(ask, move |app, found| {
        let Ok((computers, orders)) = found else {
            return;
        };
        let names: HashMap<_, _> = computers.iter().map(|c| (&c.id, &c.name)).collect();
        let others = orders.iter().filter(|order| order.device != own);
        let rows = others.filter_map(|order| {
            let name = names.get(&order.device)?;
            let state = match order.state {
                OrderState::New => "Waiting for",
                OrderState::Taken => "Downloading on",
                OrderState::Done => "Downloaded on",
                OrderState::Failed => "Failed on",
            };
            Some(Away {
                title: order.title.as_str().into(),
                detail: format!("{state} {name}").into(),
                failed: order.state == OrderState::Failed,
            })
        });
        let rows = ModelRc::new(VecModel::from_iter(rows.take(50)));
        app.global::<DownloadList>().set_away(rows);
    });
}

/// How a task that was started here went, once it is over.
fn result(collection: i32) -> Option<bool> {
    let Some(list) = library::find(collection) else {
        return Some(false);
    };
    if list.loading || list.busy {
        return None;
    }
    let ids = library::first(collection, usize::MAX);
    let states: Vec<TrackState> = ids
        .into_iter()
        .filter_map(|id| Some(library::track(id)?.state))
        .collect();
    let bad = |state: &TrackState| matches!(state, TrackState::Failed | TrackState::Cancelled);
    Some(states.contains(&TrackState::Done) && !states.iter().any(bad))
}

/// Starts what is new, as if it was pasted here.
fn take(c: &Rc<Controller>, app: &App, tasks: Vec<Task>) {
    if !app.get_signed_in() {
        return;
    }
    // The other device may have taken it back.
    let wanted: HashSet<&String> = tasks.iter().map(|task| &task.id).collect();
    STATE.with_borrow_mut(|state| state.running.retain(|id, _| wanted.contains(id)));
    for task in tasks {
        let known = STATE.with_borrow(|state| state.running.contains_key(&task.id));
        if known || !can_send(&task.uri) {
            continue;
        }
        let id = c.download_link(app, &task.uri);
        STATE.with_borrow_mut(|state| state.running.insert(task.id, id));
    }
}

fn finished() -> Vec<(String, bool)> {
    STATE.with_borrow(|state| {
        let over = |(task, id): (&String, &i32)| Some((task.clone(), result(*id)?));
        state.running.iter().filter_map(over).collect()
    })
}

pub fn show(c: &Controller, app: &App) {
    let ui = app.global::<Cloud>();
    ui.set_can_offer(!cfg!(target_os = "android"));
    ui.set_offered(c.settings.borrow().remote);
}

/// The user lets other devices work this computer, or no longer.
pub fn toggle(c: &Rc<Controller>, app: &App) {
    c.change_settings(|settings| settings.remote = !settings.remote);
    show(c, app);
    STATE.with_borrow_mut(|state| state.due = 0);
    tick(c);
}

/// Withdraws the offer. Blocking.
pub fn withdraw(cloud: &spotiplayer_core::cloud::Cloud, device: &str) {
    match cloud.offer(device, None) {
        Ok(()) => save(OFFERED, &false),
        Err(e) => log::warn!("the account still offers this computer: {e}"),
    }
}

/// Before signing out.
pub fn leaving() -> Option<String> {
    STATE.with_borrow_mut(|state| *state = State::default());
    desk::leave_account();
    load::<bool>(OFFERED).then(device)
}

/// Runs every few seconds.
pub fn tick(c: &Rc<Controller>) {
    if demo::active() || cfg!(target_os = "android") {
        return;
    }
    let on = c.settings.borrow().remote && user().is_some();
    desk::host(on);
    let ready = STATE.with_borrow(|state| !state.asking && state.due <= now());
    let Some(cloud) = cloud().filter(|_| ready && user().is_some()) else {
        return;
    };
    if !on && !load::<bool>(OFFERED) {
        return;
    }
    let device = device();
    let told = STATE.with_borrow_mut(|state| {
        (state.asking, state.due) = (true, now() + EVERY);
        state.told
    });
    let done = finished();
    let name: String = desk::own_name().chars().take(60).collect();
    let ask = move || -> spotiplayer_core::Result<_> {
        if !on {
            withdraw(&cloud, &device);
            return Ok(None);
        }
        if !told {
            // Also if the answer gets lost.
            save(OFFERED, &true);
            cloud.offer(&device, Some(&name))?;
        }
        for (id, well) in &done {
            cloud.finish_order(id, *well)?;
        }
        Ok(Some(cloud.take_orders(&device)?))
    };
    c.worker.handle().blocking(ask, |app, answer| {
        STATE.with_borrow_mut(|state| state.asking = false);
        match answer {
            Ok(Some(tasks)) => {
                STATE.with_borrow_mut(|state| state.told = true);
                crate::playback::with_controller(|c| take(c, app, tasks));
            }
            Ok(None) => STATE.with_borrow_mut(|state| state.told = false),
            Err(e) => log::warn!("cannot ask for orders: {e}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_can_be_sent() {
        assert!(can_send("spotify:album:0123456789abcdefABCDEF"));
        for no in [
            "spotify:user:0123456789abcdefABCDEF",
            "spotify:album:short",
            "spotify:album:0123456789abcdefABCDEF:x",
            "",
        ] {
            assert!(!can_send(no), "{no}");
        }
    }
}
