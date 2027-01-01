//! Calls into `MainActivity.java`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use slint::android::AndroidApp;
use slint::{Rgb8Pixel, SharedPixelBuffer};
use spotiplayer_core::vault::{self, Guard, Trouble};
use spotiplayer_core::{Error, Result};

/// Folders are document trees, which only the system's picker hands out.
pub const FOLDER_IS_PATH: bool = false;

struct Host {
    vm: JavaVM,
    activity: GlobalRef,
    data_dir: PathBuf,
}

static HOST: OnceLock<Host> = OnceLock::new();

type FolderCallback = Box<dyn FnOnce(PathBuf)>;

thread_local! {
    static ON_FOLDER: RefCell<Option<FolderCallback>> = const { RefCell::new(None) };
    static ON_FONT: RefCell<Option<FolderCallback>> = const { RefCell::new(None) };
    static ON_WANTED: RefCell<Option<super::SharedCallback>> = const { RefCell::new(None) };
    static ON_RETURN: RefCell<Vec<Rc<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("spotiplayer"),
    );
    if let Err(e) = start(app) {
        log::error!("cannot start: {e}");
    }
    // Slint can only be set up once per process, so start afresh next time.
    std::process::exit(0);
}

fn start(app: AndroidApp) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let data_dir = app.internal_data_path().ok_or("no data directory")?;
    // The fetch layer keeps its temporary files there; the default is not
    // writable for apps.
    let temp_dir = data_dir.join("tmp");
    // Leftovers of a process that was killed.
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir)?;
    std::env::set_var("TMPDIR", &temp_dir);

    // SAFETY: both pointers are valid while `android_main` runs, and the
    // activity is turned into a global reference right away.
    let (vm, activity) = unsafe {
        let vm = JavaVM::from_raw(app.vm_as_ptr().cast())?;
        let object = JObject::from_raw(app.activity_as_ptr().cast());
        let activity = vm
            .attach_current_thread_permanently()?
            .new_global_ref(object)?;
        (vm, activity)
    };
    let host = Host {
        vm,
        activity,
        data_dir,
    };
    HOST.set(host).map_err(|_| "started twice")?;
    slint::android::init(app)?;
    crate::run()?;
    Ok(())
}

fn host() -> &'static Host {
    HOST.get().expect("set before the UI starts")
}

/// Runs `call` with the activity and turns Java exceptions into errors.
fn with_activity<T>(
    call: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>,
) -> std::result::Result<T, String> {
    let host = host();
    let mut env = host.vm.attach_current_thread().map_err(|e| e.to_string())?;
    call(&mut env, host.activity.as_obj()).map_err(|e| {
        let Ok(exception) = env.exception_occurred() else {
            return e.to_string();
        };
        // No other Java call is allowed while an exception is pending.
        let _ = env.exception_clear();
        if exception.is_null() {
            return e.to_string();
        }
        let message = env
            .call_method(&exception, "toString", "()Ljava/lang/String;", &[])
            .and_then(|value| value.l())
            .and_then(|text| Ok(env.get_string(&JString::from(text))?.into()));
        message.unwrap_or_else(|_| e.to_string())
    })
}

/// A Java string, or null.
fn text<'a>(env: &mut JNIEnv<'a>, value: Option<&str>) -> jni::errors::Result<JObject<'a>> {
    match value {
        Some(value) => Ok(env.new_string(value)?.into()),
        None => Ok(JObject::null()),
    }
}

/// `Keys.java`
struct Keystore;

/// `None` if Java returned null.
fn with_keys(method: &str, bytes: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
    with_activity(|env, activity| {
        let bytes: JObject = env.byte_array_from_slice(bytes)?.into();
        let found = env
            .call_method(activity, method, "([B)[B", &[JValue::Object(&bytes)])?
            .l()?;
        if found.is_null() {
            return Ok(None);
        }
        env.convert_byte_array(JByteArray::from(found)).map(Some)
    })
}

impl Guard for Keystore {
    fn seal(&self, plain: &[u8]) -> std::result::Result<Vec<u8>, String> {
        with_keys("seal", plain)?.ok_or_else(|| "no key".into())
    }

    fn open(&self, sealed: &[u8], _: Duration) -> std::result::Result<Vec<u8>, Trouble> {
        let opened = with_keys("unseal", sealed).map_err(Trouble::Later)?;
        opened.ok_or(Trouble::Lost)
    }
}

pub fn protect_sign_ins() {
    vault::protect(Arc::new(Keystore));
}

pub fn token_path() -> PathBuf {
    host().data_dir.join("tokens.json")
}

pub fn settings_path() -> PathBuf {
    host().data_dir.join("settings.json")
}

pub fn folder_label(chosen: Option<&Path>) -> String {
    let Some(tree) = chosen.and_then(Path::to_str) else {
        return "Music/spotidownloader".to_string();
    };
    let name = with_activity(|env, activity| {
        let tree = text(env, Some(tree))?;
        let name = env
            .call_method(
                activity,
                "folderName",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&tree)],
            )?
            .l()?;
        Ok(env.get_string(&JString::from(name))?.into())
    });
    name.unwrap_or_else(|_| tree.to_string())
}

pub fn working_dir(_chosen: Option<&Path>) -> PathBuf {
    host().data_dir.join("tmp")
}

/// Copies the file out of the app's private storage and removes it there.
/// Returns its name there.
pub fn deliver(file: &Path, chosen: Option<&Path>, subdir: Option<&str>) -> Result<String> {
    let mime = match file.extension().and_then(|e| e.to_str()) {
        Some("ogg") => "audio/ogg",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("flac") => "audio/flac",
        _ => "application/octet-stream",
    };
    let copied = with_activity(|env, activity| {
        let path = text(env, file.to_str())?;
        let tree = text(env, chosen.and_then(Path::to_str))?;
        let subdir = text(env, subdir)?;
        let mime = text(env, Some(mime))?;
        let name = env
            .call_method(
                activity,
                "export",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[
                    JValue::Object(&path),
                    JValue::Object(&tree),
                    JValue::Object(&subdir),
                    JValue::Object(&mime),
                ],
            )?
            .l()?;
        Ok(env.get_string(&JString::from(name))?.into())
    });
    let _ = std::fs::remove_file(file);
    copied.map_err(|e| Error::Other(format!("Could not save to the download folder: {e}")))
}

/// Copies the cover of an album into the chosen folder. Without one, music goes
/// to the shared Music folder, where Android only lets apps create audio files.
/// The file stays in the private storage, so that it is loaded once per album.
pub fn deliver_cover(file: &Path, chosen: Option<&Path>, subdir: Option<&str>) -> Result<()> {
    let Some(chosen) = chosen else {
        return Ok(());
    };
    let copied = with_activity(|env, activity| {
        let path = text(env, file.to_str())?;
        let tree = text(env, chosen.to_str())?;
        let subdir = text(env, subdir)?;
        env.call_method(
            activity,
            "exportCover",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(&path),
                JValue::Object(&tree),
                JValue::Object(&subdir),
            ],
        )?;
        Ok(())
    });
    copied.map_err(|e| Error::Other(format!("Could not save the cover to the folder: {e}")))
}

/// Copies a file that is not audio into the chosen folder, for the same reason
/// as a cover only there.
fn deliver_extra(file: &Path, chosen: &Path, subdir: Option<&str>, name: &str) -> Result<()> {
    let copied = with_activity(|env, activity| {
        let path = text(env, file.to_str())?;
        let tree = text(env, chosen.to_str())?;
        let subdir = text(env, subdir)?;
        let name = text(env, Some(name))?;
        env.call_method(
            activity,
            "exportExtra",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
            &[
                JValue::Object(&path),
                JValue::Object(&tree),
                JValue::Object(&subdir),
                JValue::Object(&name),
            ],
        )?;
        Ok(())
    });
    copied.map_err(|e| Error::Other(format!("Could not save {name}: {e}")))
}

/// Copies the lyrics next to the track `audio` and removes them here.
pub fn deliver_lyrics(
    file: &Path,
    chosen: Option<&Path>,
    subdir: Option<&str>,
    audio: &str,
) -> Result<()> {
    let base = audio.rsplit_once('.').map_or(audio, |(base, _)| base);
    let copied = chosen.map_or(Ok(()), |chosen| {
        deliver_extra(file, chosen, subdir, &format!("{base}.lrc"))
    });
    let _ = std::fs::remove_file(file);
    copied
}

/// Writes a playlist file into the chosen folder, replacing an earlier one.
pub fn save_playlist(
    chosen: Option<&Path>,
    folder: Option<&str>,
    name: &str,
    text: &str,
) -> Result<()> {
    let Some(chosen) = chosen else {
        return Ok(());
    };
    let file = working_dir(None).join("playlist.part");
    std::fs::write(&file, text)?;
    let copied = deliver_extra(&file, chosen, folder, name);
    let _ = std::fs::remove_file(&file);
    copied
}

/// Looks for an earlier download.
pub fn find_existing(
    chosen: Option<&Path>,
    folder: Option<&str>,
    base: &str,
    ext: &str,
    duration_ms: u32,
) -> Option<String> {
    let found = with_activity(|env, activity| {
        let tree = text(env, chosen.and_then(Path::to_str))?;
        let folder = text(env, folder)?;
        let base = text(env, Some(base))?;
        let ext = text(env, Some(ext))?;
        let name = env
            .call_method(
                activity,
                "findExisting",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;I)Ljava/lang/String;",
                &[
                    JValue::Object(&tree),
                    JValue::Object(&folder),
                    JValue::Object(&base),
                    JValue::Object(&ext),
                    JValue::Int(duration_ms.try_into().unwrap_or(i32::MAX)),
                ],
            )?
            .l()?;
        if name.is_null() {
            return Ok(None);
        }
        Ok(Some(env.get_string(&JString::from(name))?.into()))
    });
    found.unwrap_or_else(|e| {
        log::warn!("cannot look for earlier downloads: {e}");
        None
    })
}

/// Bytes that are free for downloads; `None` if unknown.
pub fn free_space(chosen: Option<&Path>) -> Option<u64> {
    // Folders on memory cards or of other apps cannot be measured.
    let shared = chosen
        .and_then(Path::to_str)
        .is_none_or(|tree| tree.contains("/tree/primary%3A"));
    if !shared {
        return None;
    }
    // The app's own storage is on the same partition as the shared one.
    fs4::available_space(&host().data_dir).ok()
}

/// Shows a folder below the download folder in the system's file manager.
pub fn open_folder(chosen: Option<&Path>, folder: Option<&str>) -> std::io::Result<()> {
    let opened = with_activity(|env, activity| {
        let tree = text(env, chosen.and_then(Path::to_str))?;
        let folder = text(env, folder)?;
        env.call_method(
            activity,
            "openFolder",
            "(Ljava/lang/String;Ljava/lang/String;)V",
            &[JValue::Object(&tree), JValue::Object(&folder)],
        )?;
        Ok(())
    });
    opened.map_err(std::io::Error::other)
}

/// Shows a notification unless the app is on screen.
pub fn notify(text: &str) {
    if let Err(e) = call_with_text("notifyUser", Some(text)) {
        log::warn!("cannot show a notification: {e}");
    }
}

pub fn on_wifi() -> bool {
    with_activity(|env, activity| env.call_method(activity, "onWifi", "()Z", &[])?.z())
        .unwrap_or_else(|e| {
            log::warn!("cannot check the connection: {e}");
            true
        })
}

#[no_mangle]
extern "system" fn Java_app_spotidownloader_MainActivity_shared(
    mut env: JNIEnv,
    _class: JClass,
    text: JString,
) {
    let Ok(text) = env.get_string(&text).map(String::from) else {
        return;
    };
    super::shared(text);
}

/// What a car wants to hear, until the UI takes it. Only the last counts.
static WANTED: Mutex<Option<String>> = Mutex::new(None);

/// Calls back on the UI thread, also with what was wanted before.
pub fn on_wanted(wanted: impl Fn(String) + 'static) {
    ON_WANTED.set(Some(Rc::new(wanted)));
    take_wanted();
}

fn take_wanted() {
    let Some(wanted) = ON_WANTED.with_borrow(Clone::clone) else {
        return;
    };
    let what = WANTED.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(what) = what {
        wanted(what);
    }
}

#[no_mangle]
extern "system" fn Java_app_spotidownloader_MainActivity_wanted(
    mut env: JNIEnv,
    _class: JClass,
    what: JString,
) {
    let Ok(what) = env.get_string(&what).map(String::from) else {
        return;
    };
    *WANTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(what);
    let _ = slint::invoke_from_event_loop(take_wanted);
}

/// Calls back on the UI thread whenever the user comes back to the app.
pub fn on_return(back: impl Fn() + 'static) {
    ON_RETURN.with_borrow_mut(|all| all.push(Rc::new(back)));
}

#[no_mangle]
extern "system" fn Java_app_spotidownloader_MainActivity_returned(_env: JNIEnv, _class: JClass) {
    let _ = slint::invoke_from_event_loop(|| {
        for back in ON_RETURN.with_borrow(Clone::clone) {
            back();
        }
    });
}

/// Shows the next songs, given as JSON, in the car.
pub fn set_queue(next: &str) {
    if let Err(e) = call_with_text("setQueue", Some(next)) {
        log::warn!("cannot show the queue: {e}");
    }
}

pub fn lists_changed() {
    call_simple("listsChanged");
}

/// There is something new in the file of the widgets.
pub fn widgets_changed() {
    call_simple("widgetsChanged");
}

pub fn has_lyrics_widget() -> bool {
    with_activity(|env, activity| {
        env.call_method(activity, "hasLyricsWidget", "()Z", &[])?
            .z()
    })
    .unwrap_or(false)
}

/// For music that was streamed. The system may empty it when space is short.
pub fn cache_dir() -> PathBuf {
    let data = &host().data_dir;
    data.parent().unwrap_or(data).join("cache/audio")
}

/// Opens a finished download, given as it was delivered.
pub fn open_audio(chosen: Option<&Path>, file: &str) -> std::io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    let fd = with_activity(|env, activity| {
        let tree = text(env, chosen.and_then(Path::to_str))?;
        let file = text(env, Some(file))?;
        env.call_method(
            activity,
            "openAudio",
            "(Ljava/lang/String;Ljava/lang/String;)I",
            &[JValue::Object(&tree), JValue::Object(&file)],
        )?
        .i()
    })
    .map_err(std::io::Error::other)?;
    // SAFETY: Java detached the descriptor, so it belongs to nobody else.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// All files in a folder and those below it: where they are, and their names.
/// Blocking.
pub fn files_in(folder: &Path) -> std::io::Result<Vec<(String, String)>> {
    let files: std::result::Result<String, String> = with_activity(|env, activity| {
        let tree = text(env, folder.to_str())?;
        let files = env
            .call_method(
                activity,
                "filesIn",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&tree)],
            )?
            .l()?;
        Ok(env.get_string(&JString::from(files))?.into())
    });
    let files = files.map_err(std::io::Error::other)?;
    let files = files.lines().filter_map(|line| line.split_once('\t'));
    Ok(files.map(|(at, name)| (at.into(), name.into())).collect())
}

/// Opens one of [`files_in`].
pub fn open_file(place: &str) -> std::io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    let fd = with_activity(|env, activity| {
        let place = text(env, Some(place))?;
        env.call_method(
            activity,
            "openFile",
            "(Ljava/lang/String;)I",
            &[JValue::Object(&place)],
        )?
        .i()
    })
    .map_err(std::io::Error::other)?;
    // SAFETY: Java detached the descriptor, so it belongs to nobody else.
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Whether this one of [`files_in`] is in the folder for downloads, the usual
/// or the chosen one.
pub fn is_download(chosen: Option<&Path>, place: &str) -> bool {
    super::is_document_in(place, "/tree/primary%3AMusic%2Fspotidownloader")
        || chosen.is_some_and(|dir| super::is_document_in(place, &dir.to_string_lossy()))
}

/// Phones decide about that themselves.
pub fn starts_with_computer() -> Option<bool> {
    None
}

pub fn start_with_computer(_on: bool) -> std::result::Result<(), String> {
    Err("phones cannot do that".into())
}

/// Shows what is playing in a notification and on the lock screen.
pub fn set_playback(now: Option<super::NowPlaying>) {
    let done = with_activity(|env, activity| {
        let cover = now.as_ref().and_then(|now| now.cover.as_deref()?.to_str());
        let title = text(env, now.as_ref().map(|now| now.title.as_str()))?;
        let artist = text(env, now.as_ref().map(|now| now.artist.as_str()))?;
        let album = text(env, now.as_ref().map(|now| now.album.as_str()))?;
        let cover = text(env, cover)?;
        let duration = now.as_ref().map_or(0, |now| i64::from(now.duration_ms));
        let position = now.as_ref().map_or(0, |now| i64::from(now.position_ms));
        let playing = now.as_ref().is_some_and(|now| now.playing);
        env.call_method(
            activity,
            "setPlayback",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;JJZ)V",
            &[
                JValue::Object(&title),
                JValue::Object(&artist),
                JValue::Object(&album),
                JValue::Object(&cover),
                JValue::Long(duration),
                JValue::Long(position),
                JValue::Bool(playing.into()),
            ],
        )?;
        Ok(())
    });
    if let Err(e) = done {
        log::warn!("cannot show what is playing: {e}");
    }
}

/// Runs what the notification, the lock screen or a headset asks for.
static ON_COMMAND: OnceLock<fn(super::Remote)> = OnceLock::new();

pub fn on_player_command(run: fn(super::Remote)) {
    let _ = ON_COMMAND.set(run);
}

#[no_mangle]
extern "system" fn Java_app_spotidownloader_MainActivity_playerCommand(
    _env: JNIEnv,
    _class: JClass,
    command: i32,
    value: i64,
) {
    use super::Remote;
    // The same numbers as in PlaybackService.java.
    let command = match command {
        0 => Remote::Play,
        1 => Remote::Pause,
        2 => Remote::Next,
        3 => Remote::Previous,
        4 => Remote::Seek(value.clamp(0, i64::from(u32::MAX)) as u32),
        5 => Remote::Duck(true),
        6 => Remote::Duck(false),
        7 => Remote::Jump(usize::try_from(value).unwrap_or(0)),
        _ => return,
    };
    if let Some(run) = ON_COMMAND.get() {
        run(command);
    }
}

pub fn choose_folder(_title: &str, _chosen: Option<&Path>, done: impl FnOnce(PathBuf) + 'static) {
    ON_FOLDER.set(Some(Box::new(done)));
    call_simple("pickFolder");
}

#[no_mangle]
extern "system" fn Java_app_spotidownloader_MainActivity_folderPicked(
    mut env: JNIEnv,
    _class: JClass,
    uri: JString,
) {
    let Ok(uri) = env.get_string(&uri).map(String::from) else {
        return;
    };
    // Called on Java's UI thread, which is not Slint's.
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(done) = ON_FOLDER.take() {
            done(uri.into());
        }
    });
}

/// Lets the phone answer a touch.
/// What the display can show, from slow to fast.
pub fn frame_rates() -> Vec<u32> {
    match ask_text("frameRates") {
        Ok(rates) => rates.split(',').filter_map(|r| r.parse().ok()).collect(),
        Err(e) => {
            log::warn!("cannot ask the display: {e}");
            Vec::new()
        }
    }
}

/// 0 leaves it to the system.
pub fn set_frame_rate(rate: u32) {
    if let Err(e) = call_with_text("setFrameRate", Some(&rate.to_string())) {
        log::warn!("cannot set the frame rate: {e}");
    }
}

pub fn haptic(feel: crate::Feel, strength: u32) {
    if let Err(e) = call_with_text("haptic", Some(&format!("{feel:?} {strength}"))) {
        log::warn!("no haptic feedback: {e}");
    }
}

/// The name of the file with a new version, and where it goes until then.
pub fn update_file() -> Option<(&'static str, PathBuf)> {
    let name = "spotiplayer-android-arm64.apk";
    Some((name, cache_dir().join("update.apk")))
}

/// Lets the system ask the user about it.
pub fn install_update(file: &Path) -> Result<()> {
    call_with_text("installUpdate", Some(&file.to_string_lossy()))
        .map_err(spotiplayer_core::Error::Other)
}

/// Left if the app was ended before the system had it.
pub fn after_update() {
    let _ = std::fs::remove_file(cache_dir().join("update.apk"));
}

/// Watches how the phone is held, and keeps the screen on meanwhile.
pub fn set_tilt(on: bool) {
    TILT.store(0f32.to_bits(), Ordering::Relaxed);
    if let Err(e) = call_with_text("setTilt", Some(if on { "on" } else { "off" })) {
        log::warn!("cannot tell how the phone is held: {e}");
    }
}

/// From -1 for the left to 1 for the right.
pub fn tilt() -> f32 {
    f32::from_bits(TILT.load(Ordering::Relaxed))
}

static TILT: AtomicU32 = AtomicU32::new(0);

#[no_mangle]
extern "system" fn Java_app_spotidownloader_MainActivity_tilted(
    _env: JNIEnv,
    _class: JClass,
    tilt: f32,
) {
    TILT.store(tilt.to_bits(), Ordering::Relaxed);
}

/// Lets a beat be felt. `strength` is from 0 to 1.
pub fn beat(strength: f32) {
    if let Err(e) = call_with_text("beat", Some(&strength.to_string())) {
        log::warn!("no beat: {e}");
    }
}

/// Lets the user choose what Spotify has sent; calls back on the UI thread
/// with a copy, which is only there until then.
pub fn choose_history(done: impl FnOnce(PathBuf) + 'static) {
    ON_FONT.set(Some(Box::new(done)));
    call_simple("pickHistory");
}

/// Lets the user choose a font file; calls back on the UI thread with a copy.
pub fn choose_font(done: impl FnOnce(PathBuf) + 'static) {
    ON_FONT.set(Some(Box::new(done)));
    call_simple("pickFont");
}

/// Phones do not listen to calls to everyone in the network otherwise.
pub fn set_multicast(on: bool) {
    if let Err(e) = call_with_text("setMulticast", Some(if on { "on" } else { "off" })) {
        log::warn!("others may not find this phone: {e}");
    }
}

/// Lets the user choose a backup; calls back on the UI thread with a copy.
pub fn choose_backup(done: impl FnOnce(PathBuf) + 'static) {
    choose_font(done);
}

/// Lets the user choose where to save something. Calls back on the UI thread
/// unless they change their mind.
pub fn save_as(
    name: &str,
    bytes: Vec<u8>,
    done: impl FnOnce(std::result::Result<(), String>) + 'static,
) {
    let dir = working_dir(None);
    let file = dir.join(name);
    let written = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&file, bytes));
    if let Err(e) = written {
        return done(Err(e.to_string()));
    }
    // An empty address says that it did not work.
    ON_FONT.set(Some(Box::new(move |file| {
        done(match file.as_os_str().is_empty() {
            true => Err("the place cannot be written to".into()),
            false => Ok(()),
        })
    })));
    if let Err(e) = call_with_text("saveCopy", Some(&file.to_string_lossy())) {
        log::warn!("cannot save a copy: {e}");
    }
}

/// Lets the user choose a picture; calls back on the UI thread with a small
/// copy, which is only there until then.
pub fn choose_picture(done: impl FnOnce(PathBuf) + 'static) {
    ON_FONT.set(Some(Box::new(done)));
    call_simple("pickPicture");
}

#[no_mangle]
extern "system" fn Java_app_spotidownloader_MainActivity_fontPicked(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) {
    let Ok(path) = env.get_string(&path).map(String::from) else {
        return;
    };
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(done) = ON_FONT.take() {
            done(path.clone().into());
        }
        let _ = std::fs::remove_file(path);
    });
}

pub fn open_url(url: &str) -> std::io::Result<()> {
    call_with_text("openUrl", Some(url)).map_err(std::io::Error::other)
}

/// What the phone calls itself.
pub fn device_name() -> Option<String> {
    with_activity(|env, _| {
        let model = env.get_static_field("android/os/Build", "MODEL", "Ljava/lang/String;")?;
        let model = JString::from(model.l()?);
        let model = env.get_string(&model)?.into();
        Ok(model)
    })
    .ok()
}

pub const IS_PHONE: bool = true;
pub const THIS_DEVICE: &str = "This phone";

/// What to say once something was shared. The system shows enough.
pub const SHARED_NOTICE: &str = "";

/// Lets the user send a text to another app.
pub fn share(text: &str) -> bool {
    call_with_text("shareText", Some(text)).is_ok()
}

pub fn set_work(text: Option<&str>) {
    if let Err(e) = call_with_text("setWork", text) {
        log::warn!("cannot update the notification: {e}");
    }
}

/// The package already has an icon and a menu entry.
pub fn integrate(_app: &crate::App) {}

fn ask_text(method: &str) -> std::result::Result<String, String> {
    with_activity(|env, activity| {
        let answer = env.call_method(activity, method, "()Ljava/lang/String;", &[])?;
        let answer = JString::from(answer.l()?);
        let answer: String = env.get_string(&answer)?.into();
        Ok(answer)
    })
}

/// Whether links to Spotify open in this app. `None` if there is nothing the
/// user could change about it.
pub fn opens_links() -> Option<bool> {
    match ask_text("opensLinks").as_deref() {
        Ok("on") => Some(true),
        Ok("off") => Some(false),
        Ok(_) => None,
        Err(e) => {
            log::warn!("cannot see which links open here: {e}");
            None
        }
    }
}

/// Opens the system's page about it.
pub fn choose_links() {
    call_simple("chooseLinks");
}

fn call_simple(method: &str) {
    let called = with_activity(|env, activity| {
        env.call_method(activity, method, "()V", &[])?;
        Ok(())
    });
    if let Err(e) = called {
        log::warn!("{method} failed: {e}");
    }
}

fn call_with_text(method: &str, value: Option<&str>) -> std::result::Result<(), String> {
    with_activity(|env, activity| {
        let value = text(env, value)?;
        env.call_method(
            activity,
            method,
            "(Ljava/lang/String;)V",
            &[JValue::Object(&value)],
        )?;
        Ok(())
    })
}

/// The icon in the list of apps.
pub fn set_icon(name: &str) {
    let alias = match name {
        // Not named after its picture, as names must not change.
        "first" => "IconPlay",
        "classic" => "IconClassic",
        "night" => "IconNight",
        "snow" => "IconSnow",
        "sunset" => "IconSunset",
        "violet" => "IconViolet",
        // What it was called before there was a choice.
        _ => "MainActivity",
    };
    if let Err(e) = call_with_text("setIcon", Some(alias)) {
        log::warn!("cannot change the icon: {e}");
    }
}

/// Whether anybody sees it and the battery lasts.
pub fn may_animate() -> bool {
    with_activity(|env, activity| env.call_method(activity, "mayAnimate", "()Z", &[])?.z())
        .unwrap_or(false)
}

/// A video that `Canvas.java` decodes.
struct Video {
    canvas: GlobalRef,
    pixels: GlobalRef,
    width: u32,
    height: u32,
}

pub fn open_video(
    file: &Path,
    width: u32,
) -> std::result::Result<Box<dyn crate::canvas::Pictures>, String> {
    // Many calls follow, all of which leave no references behind.
    let vm = &host().vm;
    vm.attach_current_thread_permanently()
        .map_err(|e| e.to_string())?;
    let video = with_activity(|env, activity| {
        let file = text(env, file.to_str())?;
        let width = JValue::Int(width as i32);
        let canvas = env
            .call_method(
                activity,
                "openCanvas",
                "(Ljava/lang/String;I)Lapp/spotidownloader/Canvas;",
                &[JValue::Object(&file), width],
            )?
            .l()?;
        let width = env.call_method(&canvas, "width", "()I", &[])?.i()?;
        let height = env.call_method(&canvas, "height", "()I", &[])?.i()?;
        let pixels = env.call_method(&canvas, "pixels", "()[B", &[])?.l()?;
        Ok(Video {
            canvas: env.new_global_ref(canvas)?,
            pixels: env.new_global_ref(pixels)?,
            width: width as u32,
            height: height as u32,
        })
    })?;
    Ok(Box::new(video))
}

impl crate::canvas::Pictures for Video {
    fn next(&mut self) -> Option<(SharedPixelBuffer<Rgb8Pixel>, Duration)> {
        let decoded = with_activity(|env, _| {
            let time = env.call_method(&self.canvas, "next", "()J", &[])?.j()?;
            let Ok(time) = u64::try_from(time) else {
                return Ok(None);
            };
            let mut bytes = vec![0i8; (self.width * self.height * 3) as usize];
            let pixels: &JByteArray = self.pixels.as_obj().into();
            env.get_byte_array_region(pixels, 0, &mut bytes)?;
            let bytes: Vec<u8> = bytes.into_iter().map(|byte| byte as u8).collect();
            let pixels = SharedPixelBuffer::clone_from_slice(&bytes, self.width, self.height);
            Ok(Some((pixels, Duration::from_micros(time))))
        });
        decoded.unwrap_or_else(|e| {
            log::warn!("cannot decode a video: {e}");
            None
        })
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let closed = with_activity(|env, _| {
            env.call_method(&self.canvas, "close", "()V", &[])?;
            Ok(())
        });
        if let Err(e) = closed {
            log::warn!("cannot close a video: {e}");
        }
    }
}

/// Puts a JPEG among the pictures of the user and returns where it is.
pub fn save_picture(jpeg: &[u8], name: &str) -> std::result::Result<String, String> {
    with_activity(|env, activity| {
        let bytes: JObject = env.byte_array_from_slice(jpeg)?.into();
        let name = text(env, Some(name))?;
        let place = env
            .call_method(
                activity,
                "savePicture",
                "([BLjava/lang/String;)Ljava/lang/String;",
                &[JValue::Object(&bytes), JValue::Object(&name)],
            )?
            .l()?;
        Ok(env.get_string(&JString::from(place))?.into())
    })
}

/// Closed windows are a matter of computers.
pub fn set_stays(_on: bool) {}
