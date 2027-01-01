use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::OnceLock;
#[cfg(target_os = "linux")]
use std::sync::{Mutex, PoisonError};

use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::ComponentHandle;
use spotiplayer_core::{auth, naming, Result};

use crate::App;

mod autostart;
mod instance;
mod links;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(windows)]
mod smtc;
mod tray;
mod video;

/// Folders are paths the user may also type in.
pub const FOLDER_IS_PATH: bool = true;

static DEMO: OnceLock<PathBuf> = OnceLock::new();

/// Keeps everything in this folder from now on.
pub fn use_folder(folder: PathBuf) {
    let _ = DEMO.set(folder);
}

pub fn protect_sign_ins() {
    spotiplayer_core::vault::protect_with_system();
}

pub fn token_path() -> PathBuf {
    match DEMO.get() {
        Some(folder) => folder.join("tokens.json"),
        None => auth::default_token_path(),
    }
}

/// The folders keep the old name of the app, so that nothing is lost.
pub fn settings_path() -> PathBuf {
    if let Some(folder) = DEMO.get() {
        return folder.join("settings.json");
    }
    dirs::config_dir()
        .unwrap_or_else(|| ".".into())
        .join("spotidownloader")
        .join("settings.json")
}

/// For music that was streamed.
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("spotidownloader")
        .join("audio")
}

/// Opens a finished download, given as it was delivered.
pub fn open_audio(chosen: Option<&Path>, file: &str) -> std::io::Result<std::fs::File> {
    std::fs::File::open(output_dir(chosen).join(file))
}

/// All files in a folder and those below it: where they are, and their names.
/// Blocking.
pub fn files_in(folder: &Path) -> std::io::Result<Vec<(String, String)>> {
    let mut files = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        let entries = match std::fs::read_dir(&next) {
            Ok(entries) => entries,
            Err(e) if next == folder => return Err(e),
            // Some may belong to somebody else.
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            // Links to folders could lead around in circles.
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(_) => {
                    let place = entry.path().into_os_string().into_string();
                    let name = entry.file_name().into_string();
                    files.extend(place.ok().zip(name.ok()));
                }
                Err(_) => {}
            }
        }
    }
    Ok(files)
}

/// Opens one of [`files_in`].
pub fn open_file(place: &str) -> std::io::Result<std::fs::File> {
    std::fs::File::open(place)
}

/// Whether this one of [`files_in`] is in the folder for downloads, the usual
/// or the chosen one. Blocking.
pub fn is_download(chosen: Option<&Path>, place: &str) -> bool {
    // Links may lead there, too.
    let Ok(place) = Path::new(place).canonicalize() else {
        return true;
    };
    let folders = [output_dir(None), output_dir(chosen)];
    let mut folders = folders.iter().filter_map(|dir| dir.canonicalize().ok());
    folders.any(|dir| place.starts_with(dir))
}

/// To the thread that talks to the system.
static PLAYER: OnceLock<mpsc::Sender<Option<super::NowPlaying>>> = OnceLock::new();

pub use tray::{run, set_stays};

/// Shows what is playing in the media controls of the system.
pub fn set_playback(now: Option<super::NowPlaying>) {
    tray::show(now.as_ref());
    let Some(player) = PLAYER.get() else { return };
    #[cfg(windows)]
    smtc::attach(window_handle);
    // It has ended if the system has no such controls.
    let _ = player.send(now);
}

/// Runs what media keys and the controls of the system ask for.
pub fn on_player_command(run: fn(super::Remote)) {
    tray::on_command(run);
    let (player, states) = mpsc::channel();
    if PLAYER.set(player).is_err() {
        return;
    }
    std::thread::spawn(move || {
        #[cfg(target_os = "linux")]
        mpris::run(states, run);
        #[cfg(windows)]
        smtc::run(states, run);
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = (states, run);
    });
}

#[cfg(windows)]
fn window_handle() -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = with_window(|window| match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    });
    handle.flatten()
}

static APP: OnceLock<slint::Weak<App>> = OnceLock::new();

/// Only on the UI thread, and once the window is there.
fn with_window<T>(run: impl FnOnce(&winit::window::Window) -> T) -> Option<T> {
    let app = APP.get()?.upgrade()?;
    app.window().with_winit_window(run)
}

/// Brings the window to the front.
fn raise() {
    // It may have been closed.
    if let Some(app) = APP.get().and_then(slint::Weak::upgrade) {
        if let Err(e) = app.show() {
            log::warn!("cannot show the window: {e}");
        }
    }
    with_window(|window| {
        window.set_minimized(false);
        window.focus_window();
        // Wayland only lets the user do so.
        #[cfg(target_os = "linux")]
        if !window.has_focus() {
            let wanted = winit::window::UserAttentionType::Informational;
            window.request_user_attention(Some(wanted));
        }
    });
}

/// Opens links from outside. From any thread.
#[cfg(target_os = "linux")]
fn received(text: String) {
    super::shared(text);
    let _ = slint::invoke_from_event_loop(raise);
}

/// The links this was started with.
fn links_of(args: impl Iterator<Item = std::ffi::OsString>) -> String {
    let words = args.filter_map(|arg| arg.into_string().ok());
    let words = words.filter(|word| !word.starts_with('-'));
    let words = words.map(|word| match word.starts_with("spotify:") {
        true => spotiplayer_core::uri::normalize_uri(&word),
        false => word,
    });
    // Browsers also open the app without saying more.
    let words = words.filter(|word| word != "spotify:");
    words.collect::<Vec<_>>().join(" ")
}

/// Where the first start is waiting for others.
fn meeting_point() -> PathBuf {
    let settings = settings_path();
    let folder = settings.parent().unwrap_or(Path::new("."));
    dirs::runtime_dir().unwrap_or_else(|| folder.into())
}

/// Whether to start. Otherwise the app runs already and has taken the links.
pub fn begin() -> bool {
    let links = links_of(std::env::args_os().skip(1));
    // The demo runs next to it.
    if DEMO.get().is_none() && !instance::is_first(&meeting_point(), &links) {
        return false;
    }
    if !links.is_empty() {
        super::shared(links);
    }
    true
}

fn output_dir(chosen: Option<&Path>) -> PathBuf {
    match chosen {
        Some(dir) => dir.to_path_buf(),
        None => dirs::audio_dir()
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| ".".into())
            .join("spotidownloader"),
    }
}

/// How the download folder is shown to the user.
pub fn folder_label(chosen: Option<&Path>) -> String {
    output_dir(chosen).display().to_string()
}

/// Where downloads are written first.
pub fn working_dir(chosen: Option<&Path>) -> PathBuf {
    output_dir(chosen)
}

/// Moves a finished file to its final place. It is already there.
/// Returns its name there.
pub fn deliver(file: &Path, _chosen: Option<&Path>, _folder: Option<&str>) -> Result<String> {
    let name = file.file_name().unwrap_or_default();
    Ok(name.to_string_lossy().into_owned())
}

/// The same for the lyrics of the track `_audio`.
pub fn deliver_lyrics(
    _file: &Path,
    _chosen: Option<&Path>,
    _folder: Option<&str>,
    _audio: &str,
) -> Result<()> {
    Ok(())
}

fn within(chosen: Option<&Path>, folder: Option<&str>) -> PathBuf {
    let output = output_dir(chosen);
    folder.map_or_else(|| output.clone(), |folder| output.join(folder))
}

/// Looks for an earlier download.
pub fn find_existing(
    chosen: Option<&Path>,
    folder: Option<&str>,
    base: &str,
    ext: &str,
    duration_ms: u32,
) -> Option<String> {
    naming::find_existing(&within(chosen, folder), base, ext, duration_ms)
}

/// Writes a playlist file, replacing an earlier one.
pub fn save_playlist(
    chosen: Option<&Path>,
    folder: Option<&str>,
    name: &str,
    text: &str,
) -> Result<()> {
    let dir = within(chosen, folder);
    std::fs::create_dir_all(&dir)?;
    Ok(std::fs::write(dir.join(name), text)?)
}

/// Bytes that are free for downloads; `None` if unknown.
pub fn free_space(chosen: Option<&Path>) -> Option<u64> {
    let dir = output_dir(chosen);
    // It may not have been created yet.
    let existing = dir.ancestors().find(|dir| dir.exists())?;
    fs4::available_space(existing).ok()
}

/// Shows a folder below the download folder in the file manager.
pub fn open_folder(chosen: Option<&Path>, folder: Option<&str>) -> std::io::Result<()> {
    let dir = within(chosen, folder);
    if !dir.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} does not exist",
            dir.display()
        )));
    }
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(program).arg(&dir).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Tells the user something while they do something else.
pub fn notify(text: &str) {
    let mut notification = notify_rust::Notification::new();
    notification
        .appname("spotiplayer")
        .summary("spotiplayer")
        .body(text);
    #[cfg(target_os = "linux")]
    notification.icon(APP_ID);
    // May wait for the notification service.
    std::thread::spawn(move || {
        if let Err(e) = notification.show() {
            log::warn!("cannot show a notification: {e}");
        }
    });
}

/// Only phones distinguish connections.
pub fn on_wifi() -> bool {
    true
}

/// The same for the cover of an album.
pub fn deliver_cover(_file: &Path, _chosen: Option<&Path>, _subdir: Option<&str>) -> Result<()> {
    Ok(())
}

/// Lets the user choose a folder; calls back on the UI thread.
pub fn choose_folder(title: &str, chosen: Option<&Path>, done: impl FnOnce(PathBuf) + 'static) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_directory(output_dir(chosen))
        .pick_folder();
    let _ = slint::spawn_local(async move {
        if let Some(folder) = dialog.await {
            done(folder.path().to_path_buf());
        }
    });
}

/// The window system decides.
pub fn frame_rates() -> Vec<u32> {
    Vec::new()
}

pub fn set_frame_rate(_rate: u32) {}

pub fn haptic(feel: crate::Feel, strength: u32) {
    log::debug!("feels {feel:?} {strength}");
}

/// The program that was started, if it is one that is published.
fn program() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::current_exe().ok()
    } else {
        std::env::var_os("APPIMAGE").map(PathBuf::from)
    }
}

/// The name of the file with a new version, and where it goes until then:
/// next to the program, as it can only take its place from there.
pub fn update_file() -> Option<(&'static str, PathBuf)> {
    let name = match cfg!(windows) {
        true => "spotiplayer-app-windows-x64.exe",
        false => "spotiplayer-x86_64.AppImage",
    };
    Some((name, program()?.with_extension("new")))
}

static UPDATED: AtomicBool = AtomicBool::new(false);

/// Replaces the program and starts it again.
pub fn install_update(file: &Path) -> Result<()> {
    let gone = || std::io::Error::from(std::io::ErrorKind::NotFound);
    let program = program().ok_or_else(gone)?;
    spotiplayer_core::update::replace(&program, file)?;
    UPDATED.store(true, Ordering::Relaxed);
    let _ = slint::quit_event_loop();
    Ok(())
}

/// Windows are open or not; a timer is enough.
pub fn on_return(_back: impl Fn() + 'static) {}

pub fn after_update() {
    if let Some(program) = program() {
        spotiplayer_core::update::tidy(&program);
    }
}

/// Starts the new version, if there is one. It waits until this one is gone.
pub fn end() {
    if !UPDATED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(program) = program() {
        if let Err(e) = std::process::Command::new(program).spawn() {
            log::warn!("cannot start the new version: {e}");
        }
    }
}

/// Computers are not tilted.
pub fn set_tilt(_: bool) {}

pub fn tilt() -> f32 {
    0.0
}

/// `strength` is from 0 to 1.
pub fn beat(strength: f32) {
    log::trace!("a beat, {strength}");
}

/// Lets the user choose what Spotify has sent; calls back on the UI thread.
pub fn choose_history(done: impl FnOnce(PathBuf) + 'static) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Choose what Spotify has sent you")
        .add_filter("Streaming history", &["zip", "json"])
        .pick_file();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.await {
            done(file.path().to_path_buf());
        }
    });
}

/// Lets the user choose a font file; calls back on the UI thread.
pub fn choose_font(done: impl FnOnce(PathBuf) + 'static) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Choose a font")
        .add_filter("Fonts", &["ttf", "otf", "ttc"])
        .pick_file();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.await {
            done(file.path().to_path_buf());
        }
    });
}

/// There is no car to show it.
pub fn set_queue(_next: &str) {}

pub fn lists_changed() {}

pub fn widgets_changed() {}

pub fn has_lyrics_widget() -> bool {
    false
}

/// Phones do not listen to calls to everyone in the network otherwise.
pub fn set_multicast(_on: bool) {}

/// Lets the user choose a backup; calls back on the UI thread.
pub fn choose_backup(done: impl FnOnce(PathBuf) + 'static) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Choose a backup")
        .add_filter("Backups", &["json"])
        .pick_file();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.await {
            done(file.path().to_path_buf());
        }
    });
}

/// Lets the user choose where to save something. Calls back on the UI thread
/// unless they change their mind.
pub fn save_as(
    name: &str,
    bytes: Vec<u8>,
    done: impl FnOnce(std::result::Result<(), String>) + 'static,
) {
    let dialog = rfd::AsyncFileDialog::new().set_file_name(name).save_file();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.await {
            done(std::fs::write(file.path(), bytes).map_err(|e| e.to_string()));
        }
    });
}

/// Lets the user choose a picture; calls back on the UI thread.
pub fn choose_picture(done: impl FnOnce(PathBuf) + 'static) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Choose a picture")
        .add_filter("Pictures", &["jpg", "jpeg", "png"])
        .pick_file();
    let _ = slint::spawn_local(async move {
        if let Some(file) = dialog.await {
            done(file.path().to_path_buf());
        }
    });
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    webbrowser::open(url)
}

/// What the computer calls itself.
#[cfg(target_os = "linux")]
pub fn device_name() -> Option<String> {
    let machine = std::fs::read_to_string("/etc/machine-info").unwrap_or_default();
    let mut lines = machine.lines();
    let pretty = lines.find_map(|line| line.strip_prefix("PRETTY_HOSTNAME="));
    let host = || std::fs::read_to_string("/proc/sys/kernel/hostname").ok();
    pretty
        .map(|name| name.trim_matches(['"', '\'']).to_string())
        .filter(|name| !name.is_empty())
        .or_else(host)
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

#[cfg(windows)]
pub fn device_name() -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW,
    };
    let mut name = [0; 256];
    let mut length = name.len() as u32;
    let text = PWSTR(name.as_mut_ptr());
    // SAFETY: the length is that of the buffer.
    unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(text), &mut length) }.ok()?;
    Some(String::from_utf16_lossy(&name[..length as usize])).filter(|name| !name.is_empty())
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn device_name() -> Option<String> {
    None
}

pub const IS_PHONE: bool = false;
pub const THIS_DEVICE: &str = "This computer";

/// What to say once something was shared.
pub const SHARED_NOTICE: &str = "Link copied";

/// Puts a link into the clipboard. Only on the UI thread.
pub fn share(text: &str) -> bool {
    use i_slint_core::platform::Clipboard;
    use i_slint_core::window::WindowInner;
    let Some(app) = APP.get().and_then(slint::Weak::upgrade) else {
        return false;
    };
    // The one of the text fields, which outlives this call.
    let context = WindowInner::from_pub(app.window()).context();
    context
        .platform()
        .set_clipboard_text(text, Clipboard::DefaultClipboard);
    true
}

/// What tells where links are opened.
#[cfg(not(windows))]
fn link_settings() -> Option<PathBuf> {
    DEMO.get().cloned().or_else(dirs::config_dir)
}

#[cfg(windows)]
fn link_settings() -> Option<PathBuf> {
    // There is no other place, so the demo leaves it alone.
    std::env::current_exe()
        .ok()
        .filter(|_| DEMO.get().is_none())
}

/// Whether links to Spotify open here; `None` if that cannot be changed.
pub fn opens_links() -> Option<bool> {
    cfg!(any(target_os = "linux", windows)).then_some(())?;
    link_settings().map(|settings| links::are_taken(&settings))
}

/// Lets links to Spotify open here, or where they did before. Only on the UI
/// thread.
pub fn choose_links() {
    let app = APP.get().and_then(slint::Weak::upgrade);
    let done = take_links(opens_links() != Some(true));
    if let (Err(e), Some(app)) = (done, app) {
        app.set_message(format!("Could not change where links open: {e}").into());
    }
}

fn take_links(on: bool) -> std::result::Result<(), String> {
    let settings = link_settings().ok_or("there is no folder for settings")?;
    // The system only knows apps with an entry.
    #[cfg(target_os = "linux")]
    if on {
        update_menu_entry(true).map_err(|e| e.to_string())?;
    }
    links::take(&settings, on).map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    if !on {
        update_menu_entry(false).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Whether the app starts together with the computer; `None` if that cannot be
/// changed.
pub fn starts_with_computer() -> Option<bool> {
    cfg!(any(target_os = "linux", windows)).then_some(())?;
    link_settings().map(|settings| autostart::is_on(&settings))
}

pub fn start_with_computer(on: bool) -> std::result::Result<(), String> {
    let settings = link_settings().ok_or("there is no folder for settings")?;
    let program = this_program().map_err(|e| e.to_string())?;
    autostart::set(&settings, &program, on).map_err(|e| e.to_string())
}

/// Also one that somebody built themselves.
fn this_program() -> std::io::Result<PathBuf> {
    program().map_or_else(std::env::current_exe, Ok)
}

/// Tells the system about background work; `None` once there is none.
pub fn set_work(_text: Option<&str>) {}

/// Matches the window to its menu entry. Still the old name, as systems know the
/// app by it.
const APP_ID: &str = "spotidownloader-app";

/// Makes the system and the app know each other.
pub fn integrate(app: &App) {
    #[cfg(target_os = "linux")]
    if let Err(e) = slint::set_xdg_app_id(APP_ID) {
        log::warn!("cannot set the app id: {e}");
    }
    attach(app);
    if let (Some(settings), Ok(program)) = (link_settings(), this_program()) {
        if let Err(e) = autostart::follow(&settings, &program) {
            log::warn!("the computer still starts the old place of the app: {e}");
        }
    }
    let links = opens_links() == Some(true);
    #[cfg(target_os = "linux")]
    if let Err(e) = update_menu_entry(links) {
        log::warn!("cannot add the menu entry: {e}");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = links;
}

fn attach(app: &App) {
    let _ = APP.set(app.as_weak());
    app.window().on_winit_window_event(|_, event| {
        if let winit::event::WindowEvent::Occluded(covered) = event {
            COVERED.store(*covered, Ordering::Relaxed);
        }
        if matches!(event, winit::event::WindowEvent::RedrawRequested) {
            crate::stats::draws();
        }
        EventResult::Propagate
    });
    instance::listen(&meeting_point(), |text| {
        let (done, taken) = mpsc::channel();
        let asked = slint::invoke_from_event_loop(move || {
            if !text.is_empty() {
                super::shared(text);
            }
            raise();
            let _ = done.send(());
        });
        // Not if the app is just ending.
        asked.is_ok() && taken.recv().is_ok()
    });
}

/// The icon for the menu entry.
#[cfg(target_os = "linux")]
static ICON: Mutex<&str> = Mutex::new(include_str!("../../ui/icons/app.svg"));

/// The window has its icon already, but where there is a menu entry, that needs
/// it, too.
#[cfg(target_os = "linux")]
pub fn set_icon(name: &str) {
    let picture = match name {
        "first" => include_str!("../../ui/icons/app-first.svg"),
        "classic" => include_str!("../../ui/icons/app-classic.svg"),
        "night" => include_str!("../../ui/icons/app-night.svg"),
        "snow" => include_str!("../../ui/icons/app-snow.svg"),
        "sunset" => include_str!("../../ui/icons/app-sunset.svg"),
        "violet" => include_str!("../../ui/icons/app-violet.svg"),
        _ => include_str!("../../ui/icons/app.svg"),
    };
    *ICON.lock().unwrap_or_else(PoisonError::into_inner) = picture;
    let data = DEMO.get().cloned().or_else(dirs::data_dir);
    let icon = data.map(|data| data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg")));
    if let Some(icon) = icon.filter(|icon| icon.exists()) {
        if let Err(e) = write_if_changed(&icon, picture) {
            log::warn!("cannot change the icon: {e}");
        }
    }
}

/// The window has its icon already, and that of the file cannot change.
#[cfg(not(target_os = "linux"))]
pub fn set_icon(_name: &str) {}

/// On Wayland, taskbars take the icon from the menu entry of an app instead of
/// from its window. An AppImage has none, so it adds its own for the user. Any
/// other build only needs one to open links.
#[cfg(target_os = "linux")]
fn update_menu_entry(links: bool) -> std::io::Result<()> {
    let data = match DEMO.get() {
        Some(folder) => Some(folder.clone()),
        None => dirs::data_dir(),
    };
    let Some(data) = data else { return Ok(()) };
    // Set by the AppImage runtime only.
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return add_menu_entry(&data, Path::new(&appimage), links);
    }
    let program = std::env::current_exe()?;
    if links {
        return add_menu_entry(&data, &program, true);
    }
    // One for another build, such as an AppImage, stays.
    let entry = data.join(format!("applications/{APP_ID}.desktop"));
    let own = exec_of(&program).map(|exec| format!("\nExec={exec} %u\n"));
    let text = std::fs::read_to_string(&entry).unwrap_or_default();
    if own.is_some_and(|own| text.contains(&own)) {
        std::fs::remove_file(entry)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn add_menu_entry(data: &Path, program: &Path, links: bool) -> std::io::Result<()> {
    let icon = data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"));
    write_if_changed(&icon, *ICON.lock().unwrap_or_else(PoisonError::into_inner))?;
    // Such a path cannot be written in there.
    let Some(exec) = exec_of(program) else {
        return Ok(());
    };
    let name = "spotiplayer";
    let types = if links {
        "MimeType=x-scheme-handler/spotify;\n"
    } else {
        ""
    };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nComment=Save music as files\n\
         Exec={exec} %u\nIcon={APP_ID}\nTerminal=false\nCategories=AudioVideo;Audio;\n\
         StartupWMClass={APP_ID}\n{types}"
    );
    let path = data.join(format!("applications/{APP_ID}.desktop"));
    write_if_changed(&path, &entry)
}

/// A program as the Exec line wants it, see the desktop entry specification.
#[cfg(target_os = "linux")]
fn exec_of(program: &Path) -> Option<String> {
    let program = program.to_str()?;
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
    // xdg-open does not understand quotes on every desktop.
    if program.chars().all(plain) {
        return Some(program.into());
    }
    let mut exec = String::from('"');
    for c in program.chars() {
        match c {
            '"' | '`' | '$' => exec.extend(['\\', '\\', c]),
            '\\' => exec.push_str("\\\\\\\\"),
            '%' => exec.push_str("%%"),
            '\n' | '\r' => return None,
            _ => exec.push(c),
        }
    }
    Some(exec + "\"")
}

#[cfg(target_os = "linux")]
fn write_if_changed(path: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

/// Puts a JPEG among the pictures of the user and returns where it is.
pub fn save_picture(jpeg: &[u8], name: &str) -> std::result::Result<String, String> {
    let dir = match DEMO.get() {
        Some(folder) => Some(folder.clone()),
        None => dirs::picture_dir().or_else(dirs::download_dir),
    };
    let dir = dir.ok_or("there is no folder for pictures")?;
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join(format!("{name}.jpg")), jpeg))
        .map_err(|e| e.to_string())?;
    Ok(dir.display().to_string())
}

pub fn open_video(
    file: &Path,
    width: u32,
) -> std::result::Result<Box<dyn crate::canvas::Pictures>, String> {
    Ok(Box::new(video::open(file, width)?))
}

static COVERED: AtomicBool = AtomicBool::new(false);
static MINIMIZED: AtomicBool = AtomicBool::new(false);

/// Whether anybody sees it. From any thread.
pub fn may_animate() -> bool {
    // Not every system tells when it is minimized, and only the UI thread may
    // ask, so this is what the window said last time.
    let _ = slint::invoke_from_event_loop(|| {
        let minimized = with_window(|window| window.is_minimized() == Some(true));
        MINIMIZED.store(minimized == Some(true), Ordering::Relaxed);
    });
    !COVERED.load(Ordering::Relaxed) && !MINIMIZED.load(Ordering::Relaxed)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn menu_entry_quotes_the_path() {
        let dir = std::env::temp_dir().join(format!("spotiplayer-test-{}", std::process::id()));
        let write = |links| {
            add_menu_entry(&dir, Path::new("/home/a b/100% $x.AppImage"), links).unwrap();
            std::fs::read_to_string(dir.join(format!("applications/{APP_ID}.desktop"))).unwrap()
        };
        let (entry, with_links) = (write(false), write(true));
        let icon = dir.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"));
        assert!(icon.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(entry.contains("Exec=\"/home/a b/100%% \\\\$x.AppImage\" %u\n"));
        assert!(!entry.contains("MimeType"));
        let plain = exec_of(Path::new("/opt/app-1.0/app"));
        assert_eq!(plain.as_deref(), Some("/opt/app-1.0/app"));
        assert!(with_links.contains("\nMimeType=x-scheme-handler/spotify;\n"));
    }
}
