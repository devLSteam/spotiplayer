//! The account of spotiplayer: signing in, and keeping everything the same on
//! all devices. Nothing of that leaves the device before somebody signs in.

mod merge;
pub mod orders;
mod slots;
mod sync;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use chrono::{Local, NaiveDate, TimeZone};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use spotiplayer_core::cloud::{self as core, User, Ways, PROVIDERS};
use spotiplayer_core::{CancellationToken, Error, Result};

use crate::account::{load, now, save};
use crate::diary::Diary;
use crate::{demo, look, menu, platform, recap, App, Cloud, Controller, Feel};
use sync::{Agreed, Change, Round};

const FILE: &str = "synced.json";
const OTHERS: &str = "listened-elsewhere.json";
/// How long to wait for more changes, in seconds.
const SOON: i64 = 15;
/// While there is music, statistics change all the time.
const LATER: i64 = 10 * 60;
/// How often to look for changes of other devices.
const LOOK_EVERY: i64 = 10 * 60;
/// How long the app waits for the last changes when it is closed.
const LAST: Duration = Duration::from_secs(3);

/// When to sync next. Any thread may have changed something.
static DUE: AtomicI64 = AtomicI64::new(i64::MAX);

#[derive(Default)]
struct State {
    cloud: Option<Arc<core::Cloud>>,
    agreed: Agreed,
    running: bool,
    ways: Option<Ways>,
    cancel: CancellationToken,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// A file was written that others may want to know about.
pub fn changed(file: &str) {
    let wait = match file {
        "blocked.json" | "mix.json" | "orders.json" | "history.json" | "settings.json" => SOON,
        "listening.json" | "listened-before.json" | "tempo.json" | "dramas.json" => LATER,
        _ => return,
    };
    DUE.fetch_min(now() + wait, Ordering::Relaxed);
}

fn cloud() -> Option<Arc<core::Cloud>> {
    STATE.with_borrow(|state| state.cloud.clone())
}

/// The system's key storage is locked, so nobody knows yet who is signed in.
fn unread() -> bool {
    !demo::active() && cloud().is_some_and(|cloud| cloud.unread())
}

/// Goes on once it is known. Returns whether to ask again.
fn read_late(c: &Rc<Controller>, app: &App) -> bool {
    if unread() {
        if let Some(cloud) = cloud() {
            c.worker.handle().blocking(move || cloud.read(), |_, ()| {});
        }
        return true;
    }
    if let Some(user) = user() {
        belong_to(&user);
        DUE.store(now() + 3, Ordering::Relaxed);
    }
    show(app);
    false
}

/// The server, if somebody is signed in there.
pub fn server() -> Option<Arc<core::Cloud>> {
    user()?;
    cloud()
}

fn user() -> Option<User> {
    match demo::active() {
        true => None,
        false => cloud()?.user(),
    }
}

fn explain(error: &Error) -> String {
    match error {
        Error::Http(_) => "No connection to the account".into(),
        error => error.to_string(),
    }
}

/// Shows who is signed in and when it was synced.
fn show(app: &App) {
    let ui = app.global::<Cloud>();
    let user = user();
    ui.set_signed_in(user.is_some());
    let user = user.unwrap_or_default();
    let name = match user.name.is_empty() {
        true => &user.email,
        false => &user.name,
    };
    ui.set_name(name.into());
    ui.set_has_password(user.password);
    let letter = name.chars().next().map(char::to_uppercase);
    ui.set_letter(letter.into_iter().flatten().collect::<String>().into());
    let (at, running) = STATE.with_borrow(|state| (state.agreed.at, state.running));
    let time = Local.timestamp_opt(at, 0).earliest().filter(|_| at > 0);
    ui.set_synced(match time {
        Some(time) if time.date_naive() == Local::now().date_naive() => {
            time.format("Synced at %H:%M").to_string().into()
        }
        Some(time) => time.format("Synced on %-d %B").to_string().into(),
        None => SharedString::default(),
    });
    ui.set_syncing(running);
}

fn problem(app: &App, error: &Error) {
    if !matches!(error, Error::Cancelled) {
        app.global::<Cloud>().set_problem(explain(error).into());
    }
}

/// Everything that a round needs, taken from the UI thread.
struct Ready {
    cloud: Arc<core::Cloud>,
    agreed: Agreed,
    mine: BTreeMap<String, serde_json::Value>,
    diary: Diary,
}

struct Done {
    agreed: Agreed,
    others: BTreeMap<String, Diary>,
    changes: Vec<Change>,
    result: Result<()>,
}

impl Ready {
    fn new(c: &Controller) -> Option<Self> {
        user()?;
        Some(Self {
            cloud: cloud()?,
            agreed: STATE.with_borrow(|state| state.agreed.clone()),
            mine: slots::all(c),
            diary: recap::own(),
        })
    }

    fn run(self) -> Done {
        let mut round = Round {
            store: &*self.cloud,
            agreed: self.agreed,
            mine: self.mine,
            diary: self.diary,
            others: load(OTHERS),
            changes: Vec::new(),
        };
        let result = round.run(recap::add_to_archive);
        save(OTHERS, &round.others);
        Done {
            agreed: round.agreed,
            others: round.others,
            changes: round.changes,
            result,
        }
    }
}

/// Syncs now, or right after what is running.
fn start(c: &Rc<Controller>, app: &App) {
    if STATE.with_borrow(|state| state.running) {
        DUE.store(now(), Ordering::Relaxed);
        return;
    }
    let Some(ready) = Ready::new(c) else {
        DUE.store(i64::MAX, Ordering::Relaxed);
        return;
    };
    STATE.with_borrow_mut(|state| state.running = true);
    DUE.store(now() + LOOK_EVERY, Ordering::Relaxed);
    show(app);
    let work = move || ready.run();
    c.worker.handle().blocking(work, |app, done| {
        crate::playback::with_controller(|c| finish(c, app, done));
    });
}

fn finish(c: &Rc<Controller>, app: &App, mut done: Done) {
    // Someone else may have signed in meanwhile.
    let same = STATE.with_borrow_mut(|state| {
        state.running = false;
        state.agreed.user == done.agreed.user
    });
    if !same || user().is_none_or(|user| user.id != done.agreed.user) {
        if let Err(e) = &done.result {
            problem(app, e);
        }
        return show(app);
    }
    for change in done.changes {
        if !slots::apply(c, app, &change.name, &change.before, &change.new) {
            done.agreed.saves.remove(&change.name);
        }
    }
    recap::set_others(done.others.into_values().collect());
    match &done.result {
        Ok(()) => {
            done.agreed.at = now();
            app.global::<Cloud>().set_problem(SharedString::default());
            orders::look(c);
        }
        Err(e) => {
            log::warn!("cannot sync: {e}");
            problem(app, e);
        }
    }
    save(FILE, &done.agreed);
    STATE.with_borrow_mut(|state| state.agreed = done.agreed);
    show(app);
}

/// Sends the last changes before the app is gone.
pub fn leave(c: &Controller) {
    if DUE.load(Ordering::Relaxed) > now() + LATER {
        return;
    }
    let Some(ready) = Ready::new(c).filter(|_| STATE.with_borrow(|state| !state.running)) else {
        return;
    };
    let (sender, done) = mpsc::channel();
    std::thread::spawn(move || {
        // What others changed is found again with the next start.
        let _ = ready.run();
        let _ = sender.send(());
    });
    let _ = done.recv_timeout(LAST);
}

/// Forgets what was synced with the account of someone else.
fn belong_to(user: &User) {
    STATE.with_borrow_mut(|state| {
        if state.agreed.user == user.id {
            return;
        }
        // What is here now is added to that account.
        state.agreed = Agreed {
            user: user.id.clone(),
            device: std::mem::take(&mut state.agreed.device),
            ..Default::default()
        };
        save(FILE, &state.agreed);
        save(OTHERS, &BTreeMap::<String, Diary>::new());
        recap::set_others(Vec::new());
    });
}

/// Somebody has signed in.
fn welcome(c: &Rc<Controller>, app: &App, result: Result<User>) {
    let ui = app.global::<Cloud>();
    ui.set_busy(false);
    ui.set_waiting(false);
    crate::update_work(app);
    let user = match result {
        Ok(user) => user,
        Err(e) => return problem(app, &e),
    };
    belong_to(&user);
    ui.set_problem(SharedString::default());
    look::play(Feel::Done);
    if ui.get_recovery_code().is_empty() {
        finish_welcome(c, app);
    }
    start(c, app);
    crate::notes::account_changed(c, app);
}

/// Like [`welcome`], for a password that is new. It comes with a recovery
/// code, which has to be seen before anything goes on.
fn welcome_with_code(c: &Rc<Controller>, app: &App, result: Result<(User, Result<String>)>) {
    let (user, code) = match result {
        Ok((user, code)) => (Ok(user), Some(code)),
        Err(e) => (Err(e), None),
    };
    if let Some(Ok(code)) = &code {
        app.global::<Cloud>().set_recovery_code(code.into());
    }
    welcome(c, app, user);
    if let Some(Err(e)) = code {
        problem(app, &e);
    }
}

fn finish_welcome(c: &Controller, app: &App) {
    app.global::<Cloud>().set_step(0);
    if !c.settings.borrow().welcomed {
        c.change_settings(|settings| settings.welcomed = true);
    }
}

/// Learns how one can sign in, and then goes on.
fn ask_ways(c: &Rc<Controller>, app: &App, then: impl FnOnce(&App, bool) + Send + 'static) {
    let show = |app: &App, ways: &Ways| {
        let ui = app.global::<Cloud>();
        let names = ways
            .providers
            .iter()
            .map(|index| PROVIDERS[*index].1.into());
        ui.set_providers(ModelRc::new(VecModel::from_iter(names)));
        ui.set_password_on(ways.password);
    };
    let known = match demo::active() {
        true => Some(Ways {
            providers: vec![0, 1],
            password: true,
        }),
        false => STATE.with_borrow(|state| state.ways.clone()),
    };
    if let Some(ways) = known {
        show(app, &ways);
        return then(app, true);
    }
    let Some(cloud) = cloud() else { return };
    let ask = move || cloud.ways();
    c.worker
        .handle()
        .blocking(ask, move |app, ways| match ways {
            Ok(ways) => {
                show(app, &ways);
                let any = ways.password || !ways.providers.is_empty();
                STATE.with_borrow_mut(|state| state.ways = Some(ways));
                app.global::<Cloud>().set_problem(SharedString::default());
                then(app, any);
            }
            Err(e) => {
                log::warn!("cannot ask how to sign in: {e}");
                problem(app, &e);
                then(app, false);
            }
        });
}

/// Enough to send something there.
fn is_address(text: &str) -> bool {
    let parts = text.trim().split_once('@');
    let is_host = |host: &str| {
        host.split_once('.')
            .is_some_and(|(name, end)| !name.is_empty() && end.len() > 1)
    };
    parts.is_some_and(|(name, host)| !name.is_empty() && is_host(host))
        && !text.trim().contains(' ')
}

/// How people write a day like 2027-01-31.
pub fn day_name(day: &str) -> String {
    let date = NaiveDate::parse_from_str(day, "%Y-%m-%d");
    date.map_or_else(|_| day.into(), |date| date.format("%-d %B").to_string())
}

/// Works at the server and then does something with the answer.
fn work<T: Send + 'static>(
    c: &Rc<Controller>,
    app: &App,
    work: impl FnOnce(&core::Cloud) -> Result<T> + Send + 'static,
    done: impl FnOnce(&Rc<Controller>, &App, Result<T>) + Send + 'static,
) {
    let Some(cloud) = cloud().filter(|_| !demo::active()) else {
        return;
    };
    let ui = app.global::<Cloud>();
    ui.set_busy(true);
    ui.set_problem(SharedString::default());
    let work = move || work(&cloud);
    c.worker.handle().blocking(work, move |app, result| {
        app.global::<Cloud>().set_busy(false);
        crate::playback::with_controller(|c| done(c, app, result));
    });
}

fn sign_in(c: &Rc<Controller>, app: &App, index: i32) {
    let provider = STATE.with_borrow(|state| {
        let ways = state.ways.as_ref()?;
        Some(PROVIDERS[*ways.providers.get(index as usize)?].0)
    });
    let Some(provider) = provider else { return };
    let cancel = CancellationToken::new();
    STATE.with_borrow_mut(|state| state.cancel = cancel.clone());
    app.global::<Cloud>().set_waiting(true);
    // Keeps the app alive while the browser is in front of it.
    crate::update_work(app);
    let open = |url: &str| {
        if let Err(e) = platform::open_url(url) {
            log::warn!("cannot open a browser: {e}");
        }
    };
    let sign_in = move |cloud: &core::Cloud| cloud.sign_in(provider, &cancel, &open);
    work(c, app, sign_in, welcome);
}

fn connect_sign_in(app: &App, controller: &Rc<Controller>) {
    let ui = app.global::<Cloud>();
    ui.on_is_address(|text| is_address(&text));
    on!(ui.on_show_ways, controller, |c, app| {
        ask_ways(&c, &app, |_, _| {});
    });
    on!(ui.on_sign_in, controller, |c, app, index| sign_in(
        &c, &app, index
    ));
    on!(ui.on_clear, controller, |_c, app| {
        app.global::<Cloud>().set_problem(SharedString::default());
    });
    on!(ui.on_cancel, controller, |_c, _app| {
        STATE.with_borrow(|state| state.cancel.cancel());
    });
    on!(
        ui.on_enter_password,
        controller,
        |c, app, email, password| {
            let enter = move |cloud: &core::Cloud| cloud.enter_password(email.trim(), &password);
            work(&c, &app, enter, welcome);
        }
    );
    on!(
        ui.on_create_account,
        controller,
        |c, app, email, password| {
            let create = move |cloud: &core::Cloud| {
                let user = cloud.create_account(email.trim(), &password)?;
                Ok((user, cloud.new_recovery_code()))
            };
            work(&c, &app, create, welcome_with_code);
        }
    );
    on!(
        ui.on_recover,
        controller,
        |c, app, email, code, password| {
            let recover = move |cloud: &core::Cloud| {
                let user = cloud.recover(email.trim(), &code, &password)?;
                Ok((user, cloud.new_recovery_code()))
            };
            work(&c, &app, recover, welcome_with_code);
        }
    );
    on!(ui.on_code_seen, controller, |c, app| {
        app.global::<Cloud>()
            .set_recovery_code(SharedString::default());
        finish_welcome(&c, &app);
    });
    on!(ui.on_skip, controller, |c, app| finish_welcome(&c, &app));
    on!(ui.on_spotify_changed, controller, |c, app, signed_in| {
        let asked = c.settings.borrow().welcomed || user().is_some();
        if !signed_in || demo::active() {
            return;
        }
        if asked {
            return app.global::<Cloud>().set_step(0);
        }
        // Without a connection there is nothing to ask.
        ask_ways(&c, &app, |app, any| {
            app.global::<Cloud>().set_step(if any { 2 } else { 0 });
        });
    });
}

fn connect_account(app: &App, controller: &Rc<Controller>) {
    let ui = app.global::<Cloud>();
    on!(ui.on_sync, controller, |c, app| start(&c, &app));
    on!(ui.on_sign_out, controller, |c, app| {
        let offered = orders::leaving();
        let leave = move |cloud: &core::Cloud| {
            if let Some(device) = offered {
                orders::withdraw(cloud, &device);
            }
            cloud.sign_out();
            Ok(())
        };
        work(&c, &app, leave, |c, app, _| {
            show(app);
            crate::notes::account_changed(c, app);
        });
    });
    on!(ui.on_new_recovery_code, controller, |c, app| {
        let ask = |cloud: &core::Cloud| cloud.new_recovery_code();
        work(&c, &app, ask, |_, app, code| match code {
            Ok(code) => app.global::<Cloud>().set_recovery_code(code.into()),
            Err(e) => problem(app, &e),
        });
    });
    on!(ui.on_toggle_offer, controller, |c, app| orders::toggle(
        &c, &app
    ));
    on!(ui.on_forget_partners, controller, |_c, app| {
        crate::desk::forget_partners();
        app.set_notice("All devices have to be paired again".into());
    });
    on!(ui.on_delete, controller, |_c, app| menu::delete_menu(
        &app, false
    ));
    on!(ui.on_ask_days, controller, |c, app| {
        let ask = |cloud: &core::Cloud| cloud.days();
        work(&c, &app, ask, |_, app, days| match days {
            Ok(days) if days.is_empty() => app.set_notice("There is no earlier day yet".into()),
            Ok(days) => menu::day_menu(app, &days),
            Err(e) => problem(app, &e),
        });
    });
}

/// Makes everything as it was at the beginning of that day.
pub fn go_back(c: &Rc<Controller>, app: &App, day: &str) {
    let (name, day) = (day_name(day), day.to_string());
    let go_back = move |cloud: &core::Cloud| cloud.go_back(&day);
    work(c, app, go_back, move |c, app, result| match result {
        Ok(()) => {
            app.set_notice(format!("Back to {name}").into());
            start(c, app);
        }
        Err(e) => problem(app, &e),
    });
}

pub fn delete_account(c: &Rc<Controller>, app: &App) {
    let delete = |cloud: &core::Cloud| cloud.delete_account();
    work(c, app, delete, |c, app, result| match result {
        Ok(()) => {
            crate::notes::account_changed(c, app);
            app.set_notice("Account deleted".into());
            show(app);
        }
        Err(e) => problem(app, &e),
    });
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let mut agreed: Agreed = load(FILE);
    if agreed.device.is_empty() {
        agreed.device = core::new_device();
    }
    let path = platform::settings_path().with_file_name("cloud.json");
    let others: BTreeMap<String, Diary> = load(OTHERS);
    recap::set_others(others.into_values().collect());
    STATE.with_borrow_mut(|state| {
        state.cloud = Some(core::Cloud::new(path));
        state.agreed = agreed;
    });
    connect_sign_in(app, controller);
    connect_account(app, controller);
    let ui = app.global::<Cloud>();
    // Asked first, as it may be read any moment.
    let late = unread();
    if let Some(user) = user() {
        belong_to(&user);
        DUE.store(now() + 3, Ordering::Relaxed);
    } else if !late && !app.get_signed_in() && !controller.settings.borrow().welcomed {
        ui.set_step(1);
    }
    show(app);
    orders::show(controller, app);

    let late = Cell::new(late);
    let timer = slint::Timer::default();
    let weak = Rc::downgrade(controller);
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(5),
        move || {
            let Some(c) = weak.upgrade() else { return };
            let Some(app) = c.app.upgrade() else { return };
            if late.get() {
                late.set(read_late(&c, &app));
            }
            orders::tick(&c);
            if DUE.load(Ordering::Relaxed) <= now() {
                start(&c, &app);
            }
        },
    );
    // Runs as long as the app.
    std::mem::forget(timer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_an_address() {
        assert!(is_address(" ada@mail.example.org "));
        for no in [
            "",
            "ada",
            "ada@",
            "@example.org",
            "ada@example",
            "ada@example.",
            "a b@c.de",
        ] {
            assert!(!is_address(no), "{no}");
        }
    }
}
