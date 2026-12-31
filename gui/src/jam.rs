//! Jams: listening together over Spotify. What the core hears about them
//! arrives in [`heard`], and what a guest wants to change goes to the Jam
//! instead of the player here.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use qrcode::{Color, EcLevel, QrCode};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer};
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_core::connect::{Load, Order};
use spotiplayer_core::jam::{token_in, Ending, Jam, Member, News};
use spotiplayer_player::Command;

use crate::covers::{self, EntryModel, Row};
use crate::menu::{Menu, Target};
use crate::source::{Request, Source};
use crate::worker::Handle;
use crate::{
    account, connect, demo, pages, party, platform, playback, sharing, together, App, Controller,
    Icons, JamPage, JamState, Playback, Sheet,
};

/// The Jam this account is in. Buttons outside of the app ask for it, too.
static CURRENT: Mutex<Option<Jam>> = Mutex::new(None);
static WORKER: OnceLock<Handle> = OnceLock::new();
/// While a guest has paused only for themselves.
static HELD: Mutex<Option<Held>> = Mutex::new(None);

/// How far the others are ahead of the place where the player here stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Held {
    missed: Duration,
    /// Since when it grows; `None` while the Jam is paused as well.
    since: Option<Instant>,
}

impl Held {
    fn missed(&self, now: Instant) -> Duration {
        self.missed + self.since.map_or(Duration::ZERO, |since| now - since)
    }

    /// The player still does this, only without sound.
    fn follow(&mut self, order: &Order, now: Instant) {
        match order {
            Order::Pause => {
                self.missed = self.missed(now);
                self.since = None;
            }
            Order::Resume => self.since = self.since.or(Some(now)),
            Order::Load(load) => {
                self.missed = Duration::ZERO;
                self.since = (!load.paused).then_some(now);
            }
            Order::Next | Order::Previous | Order::Seek(_) => {
                self.missed = Duration::ZERO;
                self.since = self.since.map(|_| now);
            }
            _ => {}
        }
    }
}

thread_local! {
    static MEMBERS: RefCell<Option<Rc<EntryModel>>> = const { RefCell::new(None) };
    /// An invite that waits for the sign-in.
    static INVITE: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn is_running() -> bool {
    lock(&CURRENT).is_some()
}

/// Whether somebody else is the host.
pub fn is_guest() -> bool {
    lock(&CURRENT).as_ref().is_some_and(|jam| !jam.own)
}

pub fn connect(app: &App, c: &Rc<Controller>) {
    let _ = WORKER.set(c.worker.handle());
    let members = EntryModel::new(covers::ROW);
    let state = app.global::<JamState>();
    state.set_members(ModelRc::from(members.clone()));
    state.set_can_share(!platform::FOLDER_IS_PATH);
    MEMBERS.set(Some(members));
    look_at_links(app);
    let client = app.global::<crate::Client>();
    on!(client.on_choose_links, c, |_c, app| {
        platform::choose_links();
        look_at_links(&app)
    });
    on!(client.on_look_at_links, c, |_c, app| look_at_links(&app));
    let playing = app.global::<Playback>();
    on!(playing.on_open_jam, c, |c, app| show(&c, &app));
    on!(state.on_start, c, |c, app| {
        crate::usage::used("jam");
        let start = |source: Source| async move { source.start_jam().await };
        begin(&c, &app, "Cannot start a Jam", start)
    });
    on!(state.on_join, c, |c, app| {
        let c = c.clone();
        let hint = "Link of the invite";
        pages::ask_text(&app, "Join a Jam", "Join", hint, move |app, link| {
            if !link.is_empty() {
                join(&c, app, link);
            }
        })
    });
    on!(state.on_end, c, |c, app| end(&c, &app));
    on!(state.on_invite, c, |_c, app| {
        sharing::pass_on(&app, app.global::<JamState>().get_link().into())
    });
    on!(state.on_remove, c, |c, app, index| {
        let jam = lock(&CURRENT).clone();
        let member = jam.and_then(|jam| Some((jam.members.get(index as usize)?.clone(), jam)));
        if let Some((member, jam)) = member {
            let id = member.id.clone();
            let remove =
                move |source: Source| async move { source.remove_from_jam(&jam, &id).await };
            change(&c, &app, remove, move |jam| {
                jam.members.retain(|known| known.id != member.id)
            })
        }
    });
    on!(state.on_toggle_queue_only, c, |c, app| {
        let on = !app.global::<JamState>().get_queue_only();
        let set = move |source: Source| async move { source.set_jam_queue_only(on).await };
        change(&c, &app, set, move |jam| jam.queue_only = on)
    });
    on!(state.on_toggle_volume, c, |c, app| {
        let on = !app.global::<JamState>().get_guests_volume();
        let set = move |source: Source| async move { source.set_jam_volume(on).await };
        change(&c, &app, set, move |jam| jam.volume = on)
    });
    on!(state.on_add_songs, c, |_c, app| {
        app.global::<JamState>().set_open(false);
        app.global::<Playback>().set_open(false);
        app.global::<crate::Client>().invoke_switch_tab(1)
    });
    on!(state.on_in_time, c, |c, app| {
        app.global::<JamState>().set_open(false);
        together::open(&c, &app)
    });
    on!(state.on_open_links, c, |_c, app, yes| {
        app.global::<JamState>().set_offer_links(false);
        account::save(OFFERED, &true);
        if yes {
            platform::choose_links();
            look_at_links(&app)
        }
    });
}

/// Remembers that opening links here was offered.
const OFFERED: &str = "links-offered.json";

/// Shows the Jam this account is in, or how to get into one.
pub fn show(c: &Rc<Controller>, app: &App) {
    let state = app.global::<JamState>();
    state.set_page(JamPage::Main);
    state.set_open(true);
    if !is_running() && !state.get_busy() && app.get_signed_in() {
        // The news about it may not have come.
        c.worker.ask(
            |source| async move { source.jam().await },
            |app, answer| match answer {
                Ok(Some(jam)) => set(app, Some(jam)),
                Ok(None) => {}
                Err(e) => log::warn!("cannot ask for the Jam: {e}"),
            },
        );
    }
}

/// Starts or joins one and shows it.
fn begin<F: Request<Jam>>(
    c: &Controller,
    app: &App,
    failed: &'static str,
    request: impl FnOnce(Source) -> F + Send + 'static,
) {
    let state = app.global::<JamState>();
    if state.get_busy() {
        return;
    }
    state.set_busy(true);
    c.worker.ask(request, move |app, answer| {
        let state = app.global::<JamState>();
        state.set_busy(false);
        match answer {
            Ok(jam) => {
                state.set_page(if jam.own && jam.members.len() < 2 {
                    JamPage::Invite
                } else {
                    JamPage::Main
                });
                set(app, Some(jam));
                state.set_open(true);
                let offered: bool = account::load(OFFERED);
                state.set_offer_links(!offered && platform::opens_links() == Some(false));
            }
            Err(e) => {
                state.set_open(false);
                app.set_message(format!("{failed}: {e}").into());
            }
        }
    });
}

fn join(c: &Rc<Controller>, app: &App, link: String) {
    if !app.get_signed_in() {
        INVITE.set(Some(link));
        app.set_notice("Log in to join the Jam".into());
        return;
    }
    if app.global::<JamState>().get_open() {
        // Entered on the page of the Jam.
        return join_now(c, app, link);
    }
    // Any web page can open such a link.
    let mut menu = Menu::default();
    let icons = app.global::<Icons>();
    menu.add("join", icons.get_people(), "Join the Jam");
    menu.add("cancel", icons.get_close(), "Not now");
    let sheet = app.global::<Sheet>();
    sheet.set_cover(Default::default());
    sheet.set_title("Jam".into());
    sheet.set_subtitle("You were invited".into());
    menu.show(app, Target::Jam(link));
}

/// Joins after the user agreed.
pub fn join_now(c: &Rc<Controller>, app: &App, link: String) {
    crate::usage::used("jam");
    let state = app.global::<JamState>();
    state.set_page(JamPage::Main);
    state.set_open(true);
    begin(c, app, "Cannot join the Jam", |source| async move {
        source.join_jam(&link).await
    });
}

/// Hands over the link of the Jam, which begins if there is none.
pub fn for_invite(c: &Controller, app: &App, then: impl FnOnce(&App, String) + Send + 'static) {
    if let Some(jam) = lock(&CURRENT).clone() {
        return then(app, jam.link());
    }
    let state = app.global::<JamState>();
    if state.get_busy() {
        return;
    }
    crate::usage::used("jam");
    state.set_busy(true);
    c.worker.ask(
        |source| async move { source.start_jam().await },
        move |app, answer: Result<Jam, String>| {
            app.global::<JamState>().set_busy(false);
            match answer {
                Ok(jam) => {
                    let link = jam.link();
                    set(app, Some(jam));
                    then(app, link);
                }
                Err(e) => app.set_message(format!("Cannot start a Jam: {e}").into()),
            }
        },
    );
}

/// Offers to join if the text is an invite. Returns whether it was.
pub fn invited(c: &Rc<Controller>, app: &App, text: &str) -> bool {
    let mut words = text.split_whitespace();
    let Some(token) = words.find_map(token_in) else {
        return false;
    };
    let current = lock(&CURRENT).as_ref().map(|jam| jam.token.clone());
    if current.as_ref() == Some(&token) {
        // The link of the Jam that runs.
        show(c, app);
    } else {
        join(c, app, format!("spotify:socialsession:{token}"));
    }
    true
}

/// The user changes it outside of the app.
fn look_at_links(app: &App) {
    let state = platform::opens_links();
    let client = app.global::<crate::Client>();
    client.set_links_known(state.is_some());
    client.set_links_here(state == Some(true));
}

pub fn signed_in(c: &Rc<Controller>, app: &App) {
    if let Some(link) = INVITE.take() {
        join(c, app, link);
    }
}

/// After signing out.
pub fn forget(app: &App) {
    party::end(app);
    set(app, None);
}

fn end(c: &Controller, app: &App) {
    let Some(jam) = lock(&CURRENT).clone() else {
        return;
    };
    let done = if jam.own {
        "The Jam has ended"
    } else {
        "You left the Jam"
    };
    app.global::<JamState>().set_busy(true);
    c.worker.ask(
        move |source| async move { source.leave_jam(&jam).await },
        move |app, answer| {
            app.global::<JamState>().set_busy(false);
            match answer {
                Ok(()) => {
                    set(app, None);
                    app.global::<JamState>().set_open(false);
                    app.set_notice(done.into());
                }
                Err(e) => app.set_message(format!("Cannot leave the Jam: {e}").into()),
            }
        },
    );
}

/// Changes the Jam at once, and back if Spotify does not want it.
fn change<F: Request<()>>(
    c: &Controller,
    app: &App,
    request: impl FnOnce(Source) -> F + Send + 'static,
    change: impl FnOnce(&mut Jam),
) {
    let Some(before) = lock(&CURRENT).clone() else {
        return;
    };
    let mut after = before.clone();
    change(&mut after);
    set(app, Some(after));
    c.worker.ask(request, move |app, answer| {
        if let Err(e) = answer {
            if lock(&CURRENT)
                .as_ref()
                .is_some_and(|jam| jam.id == before.id)
            {
                set(app, Some(before));
            }
            app.set_message(e.into());
        }
    });
}

/// News that Spotify pushed. From any thread.
pub fn heard(worker: &Handle, news: News) {
    worker.show(move |app| {
        let Some(said) = follow(app, news) else {
            return;
        };
        app.set_notice(said.into());
    });
}

/// Returns what the user should know about it.
fn follow(app: &App, news: News) -> Option<String> {
    let current = lock(&CURRENT).clone();
    let is_current = |id: &str| current.as_ref().is_some_and(|jam| jam.id == id);
    match news {
        News::Now(jam) => {
            let ended = current.is_some() && jam.is_none();
            set(app, jam.map(|jam| *jam));
            ended.then(|| "The Jam has ended".into())
        }
        News::Update { jam, .. } if is_current(&jam.id) => {
            let mut new = current?;
            let before = new.members.clone();
            if !new.follow(*jam) {
                return None;
            }
            let said = joined(&before, &new.members);
            set(app, Some(new));
            said
        }
        News::Update { jam, begins } => {
            if begins {
                set(app, Some(*jam));
            }
            None
        }
        News::Over { id, how } => {
            if current.is_none() || !(id.is_empty() || is_current(&id)) {
                return None;
            }
            set(app, None);
            app.global::<JamState>().set_open(false);
            Some(
                match how {
                    Ending::Left => "You left the Jam",
                    Ending::Removed => "You were removed from the Jam",
                    Ending::Ended => "The Jam has ended",
                }
                .into(),
            )
        }
    }
}

fn joined(before: &[Member], now: &[Member]) -> Option<String> {
    let is_new = |member: &&Member| {
        !member.this && !member.name.is_empty() && before.iter().all(|old| old.id != member.id)
    };
    let new = now.iter().find(is_new)?;
    Some(format!("{} joined the Jam", new.name))
}

fn title(jam: &Jam) -> String {
    match jam.host().map(|host| host.name.as_str()) {
        None | Some("") => "Jam".into(),
        Some(name) => format!("Jam of {name}"),
    }
}

/// Keeps and shows it. Names that are missing follow.
fn set(app: &App, jam: Option<Jam>) {
    lock(&CURRENT).clone_from(&jam);
    let state = app.global::<JamState>();
    state.set_running(jam.is_some());
    app.global::<Playback>().set_jam(jam.is_some());
    app.global::<Playback>().set_jam_guest(is_guest());
    let Some(jam) = jam else {
        *lock(&HELD) = None;
        state.set_offer_links(false);
        state.set_page(JamPage::Main);
        return;
    };
    state.set_own(jam.own);
    state.set_title(title(&jam).into());
    state.set_device(jam.device_name.as_str().into());
    state.set_queue_only(jam.queue_only);
    state.set_guests_volume(jam.volume);
    let link = jam.link();
    if state.get_link() != link {
        state.set_code(code(&link).unwrap_or_default());
        state.set_link(link.into());
    }
    let rows = jam.members.iter().map(|member| Row {
        entry: Entry {
            uri: format!("spotify:user:{}", member.id),
            kind: Kind::Profile,
            title: member.name.clone(),
            cover_url: member.cover_url.clone(),
            ..Default::default()
        },
        // Marks the one who cannot be removed.
        id: member.this.into(),
        note: match (member.host, member.this) {
            (true, _) => "Host".into(),
            (_, true) => "You".into(),
            _ => String::new(),
        },
        ..Default::default()
    });
    MEMBERS.with_borrow(|members| {
        if let Some(members) = members {
            members.set(rows.collect());
        }
    });
    if jam.members.iter().any(|member| member.name.is_empty()) {
        if let Some(worker) = WORKER.get() {
            worker.ask(
                move |source| async move { source.name_members(jam).await },
                |app, answer| {
                    let named = answer.map(|jam| jam.members).unwrap_or_default();
                    add_names(app, &named);
                },
            );
        }
    }
}

fn add_names(app: &App, named: &[Member]) {
    let Some(mut jam) = lock(&CURRENT).clone() else {
        return;
    };
    let mut found = false;
    for member in jam.members.iter_mut().filter(|m| m.name.is_empty()) {
        if let Some(known) = named.iter().find(|known| known.id == member.id) {
            found |= !known.name.is_empty();
            *member = Member {
                host: member.host,
                ..known.clone()
            };
        }
    }
    if found {
        set(app, Some(jam));
    }
}

/// As black squares on white, with the empty border that readers need.
pub fn code(link: &str) -> Option<Image> {
    const BORDER: usize = 4;
    const SCALE: usize = 8;
    let code = QrCode::with_error_correction_level(link, EcLevel::M).ok()?;
    let width = code.width();
    let side = (width + 2 * BORDER) * SCALE;
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(side as u32, side as u32);
    for (index, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
        let place = |at: usize| (at / SCALE).checked_sub(BORDER).filter(|at| *at < width);
        let dark = match (place(index % side), place(index / side)) {
            (Some(x), Some(y)) => code[(x, y)] == Color::Dark,
            _ => false,
        };
        *pixel = if dark { [0; 3] } else { [255; 3] }.into();
    }
    Some(Image::from_rgb8(pixels))
}

/// What a guest wants, in the words of the Jam. `None` if only the host can
/// do it.
fn order(command: Command) -> Option<Vec<Order>> {
    Some(match command {
        Command::Play => vec![Order::Resume],
        Command::Pause => vec![Order::Pause],
        Command::Next => vec![Order::Next],
        Command::Previous | Command::Back => vec![Order::Previous],
        Command::Seek(to) => vec![Order::Seek(to)],
        Command::Enqueue(items) => {
            let uris = items.into_iter().map(|item| item.uri);
            uris.map(Order::Enqueue).collect()
        }
        Command::Open {
            context,
            items,
            start,
            position_ms,
        } => {
            let load = connect::load_of(&context, &items, start, position_ms);
            vec![Order::Load(load)]
        }
        Command::JumpTo(index) => {
            let track = playback::far_uri(index).or_else(|| connect::next_uri(index))?;
            vec![Order::Load(Load {
                track: Some(track),
                ..Default::default()
            })]
        }
        _ => return None,
    })
}

/// Whether this is about the player here, whatever the Jam does.
fn is_local(command: &Command) -> bool {
    matches!(
        command,
        Command::Restore { .. }
            | Command::Suggest(_)
            | Command::SetFile(..)
            | Command::Describe(_)
            | Command::StopAfterTrack(_)
            | Command::Stop
    )
}

/// Gives a command to the Jam if this account is a guest in one. Returns what
/// is left for the player. From any thread.
pub fn pass(command: Command) -> Vec<Command> {
    let guest = lock(&CURRENT).clone().filter(|jam| !jam.own);
    let Some(jam) = guest.filter(|_| !is_local(&command)) else {
        return vec![command];
    };
    let playing = connect::playing();
    let command = match command {
        Command::Toggle if jam.here && playing => Command::Pause,
        Command::Toggle if jam.here => Command::Play,
        Command::Toggle => match playback::shows_playing() {
            true => Command::Pause,
            false => Command::Play,
        },
        command => command,
    };
    // A pause is only for this device, and then it catches up.
    match command {
        Command::Pause if jam.here => {
            lock(&HELD).get_or_insert(Held {
                missed: Duration::ZERO,
                since: playing.then(Instant::now),
            });
            return vec![command];
        }
        Command::Play if jam.here => {
            if let Some(held) = lock(&HELD).take() {
                let missed = held.missed(Instant::now()).as_millis();
                let missed = i32::try_from(missed).unwrap_or(i32::MAX);
                return vec![Command::Skip(missed), command];
            }
        }
        _ => {}
    }
    let Some(worker) = WORKER.get() else {
        return Vec::new();
    };
    let adds = matches!(command, Command::Enqueue(_));
    let again = command.clone();
    let orders = order(command).filter(|_| adds || !jam.queue_only);
    let Some(orders) = orders else {
        worker.show(|app| app.set_notice("Only the host can do this".into()));
        return Vec::new();
    };
    if demo::active() {
        // What the Jam would send back.
        return vec![again];
    }
    worker.ask(
        move |source| async move {
            for order in &orders {
                source.order_in_jam(&jam, order).await?;
            }
            Ok(())
        },
        |app, answer| {
            if let Err(e) = answer {
                app.set_notice(format!("Not in the Jam: {e}").into());
            }
        },
    );
    Vec::new()
}

/// Whether what the Jam wants has to stay silent, as the user has paused.
pub fn holds(order: &Order) -> bool {
    let mut held = lock(&HELD);
    if let Some(held) = held.as_mut() {
        held.follow(order, Instant::now());
    }
    held.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotiplayer_player::{Context, Item};

    fn member(id: &str, name: &str) -> Member {
        Member {
            id: id.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn names_the_jam_after_its_host() {
        let host = Member {
            host: true,
            ..member("m1", "Mara")
        };
        let mut jam = Jam {
            members: vec![member("me", "Ida"), host],
            ..Default::default()
        };
        assert_eq!(title(&jam), "Jam of Mara");
        // Never an id.
        jam.members[1].name.clear();
        assert_eq!(title(&jam), "Jam");
    }

    #[test]
    fn says_who_joined() {
        let before = [member("a", "Ida")];
        let now = [member("a", "Ida"), member("b", "Jo")];
        assert_eq!(joined(&before, &now).unwrap(), "Jo joined the Jam");
        assert_eq!(joined(&now, &before), None);
        assert_eq!(joined(&before, &[member("c", "")]), None);
    }

    #[test]
    fn knows_what_guests_can_ask_for() {
        let item = |uri: &str| Item {
            uri: uri.into(),
            ..Default::default()
        };
        let orders = order(Command::Enqueue(vec![item("a"), item("b")])).unwrap();
        assert_eq!(orders.len(), 2);
        let open = Command::Open {
            context: Context::default(),
            items: vec![item("a"), item("b")],
            start: Some(1),
            position_ms: 0,
        };
        let Some([Order::Load(load)]) = order(open).as_deref().map(|o| [o[0].clone()]) else {
            panic!("not a list");
        };
        assert_eq!(load.track.as_deref(), Some("b"));
        assert_eq!(order(Command::RemoveNext(0)), None);
    }

    #[test]
    fn catches_up_after_a_pause() {
        let begin = Instant::now();
        let at = |seconds| begin + Duration::from_secs(seconds);
        let mut held = Held {
            missed: Duration::ZERO,
            since: Some(begin),
        };
        assert_eq!(held.missed(at(5)).as_secs(), 5);
        // The others stopped for a while, too.
        held.follow(&Order::Pause, at(10));
        assert_eq!(held.missed(at(60)).as_secs(), 10);
        held.follow(&Order::Resume, at(60));
        assert_eq!(held.missed(at(62)).as_secs(), 12);
        // From here, the player knows the place again.
        held.follow(&Order::Seek(0), at(70));
        assert_eq!(held.missed(at(73)).as_secs(), 3);
        held.follow(
            &Order::Load(Load {
                paused: true,
                ..Default::default()
            }),
            at(80),
        );
        assert_eq!(held.missed(at(99)), Duration::ZERO);
    }

    #[test]
    fn draws_a_code_with_a_border() {
        let jam = Jam {
            token: "4Zp0fTnFbdXHjbXKgmUwCw".into(),
            ..Default::default()
        };
        let image = code(&jam.link()).unwrap();
        let pixels = image.to_rgb8().unwrap();
        let side = pixels.width() as usize;
        assert_eq!(side % 8, 0);
        let at = |x: usize, y: usize| pixels.as_slice()[(y * 8 + 4) * side + x * 8 + 4].r;
        let modules = side / 8;
        // Nothing within four squares of the edge.
        for along in 0..modules {
            assert_eq!([at(along, 3), at(3, along)], [255, 255]);
            assert_eq!([at(along, modules - 4), at(modules - 4, along)], [255, 255]);
        }
        // The corner everybody knows: dark, light, dark.
        let corner: Vec<_> = (4..12).map(|x| at(x, 7) == 0).collect();
        let square = [true, false, true, true, true, false, true, false];
        assert_eq!(corner, square);
    }
}
