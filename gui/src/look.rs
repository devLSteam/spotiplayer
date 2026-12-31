//! How the app looks and feels: its font, color and haptics. Also fonts for names in any writing.

use std::cell::{Cell, RefCell};
#[cfg(target_os = "android")]
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};
use spotiplayer_core::settings::Settings;

#[cfg(target_os = "android")]
use slint::fontique_012::fontique::{FallbackKey, FamilyId, GenericFamily, Script, ScriptExt};

use crate::{platform, App, Controller, Feel, Haptics, Look};

const USUAL: &str = "Figtree";
/// Fonts that some systems bring along.
const KNOWN: [&str; 12] = [
    "Roboto",
    "Segoe UI",
    "Ubuntu",
    "Noto Serif",
    "Georgia",
    "DejaVu Serif",
    "Dancing Script",
    "Coming Soon",
    "Comic Sans MS",
    "Carrois Gothic SC",
    "Cutive Mono",
    "JetBrains Mono",
];
/// Bigger ones are most likely something else.
const MAX_BYTES: u64 = 40 * 1024 * 1024;

/// A font the user added.
struct Own {
    family: String,
    file: PathBuf,
}

thread_local! {
    static OWN: RefCell<Vec<Own>> = const { RefCell::new(Vec::new()) };
}

fn folder() -> PathBuf {
    platform::settings_path().with_file_name("fonts")
}

/// Makes all fonts known. Before anything is drawn.
pub fn prepare() {
    // A new window does not know what an earlier one was told.
    RATE.store(0, Ordering::Relaxed);
    #[cfg(target_os = "android")]
    use_all();
    let files = std::fs::read_dir(folder()).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = files.map(|file| file.path()).collect();
    files.sort();
    for file in files {
        if let Err(e) = register(&file) {
            log::warn!("cannot use {}: {e}", file.display());
        }
    }
}

/// Returns the name of the family.
fn register(file: &Path) -> Result<String, String> {
    let size = std::fs::metadata(file).map_err(|e| e.to_string())?.len();
    if size > MAX_BYTES {
        return Err("the file is too big".into());
    }
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let mut fonts = slint::fontique_012::shared_collection();
    let added = fonts.register_fonts(bytes.into(), None);
    let family = added.first().and_then(|(id, _)| fonts.family_name(*id));
    let family = family.ok_or("this is not a font")?.to_string();
    OWN.with_borrow_mut(|own| {
        own.push(Own {
            family: family.clone(),
            file: file.into(),
        })
    });
    Ok(family)
}

/// Copies a font to the settings, as the original may go away.
fn add(file: &Path) -> Result<String, String> {
    let folder = folder();
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let free = (0..).map(|number| folder.join(format!("{number:04}.font")));
    let copy = free.into_iter().find(|copy| !copy.exists());
    let copy = copy.ok_or("no room")?;
    let added = std::fs::copy(file, &copy)
        .map_err(|e| e.to_string())
        .and_then(|_| register(&copy));
    if added.is_err() {
        let _ = std::fs::remove_file(&copy);
    }
    added
}

/// The families to choose from, and where those of the user begin.
fn choices() -> (Vec<String>, usize) {
    let mut fonts = slint::fontique_012::shared_collection();
    let known = KNOWN.iter().filter(|name| fonts.family_id(name).is_some());
    let mut names = vec![USUAL.to_string()];
    names.extend(known.map(ToString::to_string));
    OWN.with_borrow(|own| {
        // Added by the user, too, so it can be removed.
        names.retain(|name| !own.iter().any(|own| own.family == *name));
        let own_from = names.len();
        for own in own {
            // Such as the bold letters of another file.
            if !names.contains(&own.family) {
                names.push(own.family.clone());
            }
        }
        (names, own_from)
    })
}

/// The designs as the settings have them, in the order they are offered.
const THEMES: [&str; 3] = ["system", "light", ""];
const DARK: usize = 2;

pub fn show(app: &App, settings: &Settings) {
    let look = app.global::<Look>();
    let (names, own_from) = choices();
    let font = names.iter().position(|name| *name == settings.font);
    let font = font.unwrap_or(0);
    look.set_own_from(own_from as i32);
    // Settings are shown again and again.
    let names: Vec<SharedString> = names.iter().map(Into::into).collect();
    if !look.get_fonts().iter().eq(names.iter().cloned()) {
        look.set_fonts(ModelRc::new(VecModel::from(names)));
    }
    look.set_font(font as i32);
    let accents = look.get_accents();
    let accent = accents
        .iter()
        .position(|accent| name_of(accent) == settings.accent);
    let accent = accent.unwrap_or(0);
    look.set_accent(accent as i32);
    let theme = THEMES.iter().position(|name| *name == settings.theme);
    look.set_theme(theme.unwrap_or(DARK) as i32);
    let icon = look
        .get_icon_names()
        .iter()
        .position(|name| name == settings.icon);
    look.set_icon(icon.unwrap_or(0) as i32);
    platform::set_icon(&settings.icon);
    look.set_lively(settings.lively_lyrics);
    look.set_canvas(settings.canvas);
    if !settings.canvas {
        crate::canvas::hide(app);
    }
    crate::debug::pass(app, settings.debug);
    crate::visualizer::pass(app, settings.visualizer, settings.visual_style);
    if RATE.swap(settings.frame_rate, Ordering::Relaxed) != settings.frame_rate {
        platform::set_frame_rate(settings.frame_rate);
    }
    look.set_rate(settings.frame_rate as i32);
    app.global::<Haptics>().set_on(settings.haptics);
    HAPTICS.store(settings.haptics, Ordering::Relaxed);
    let haptics = app.global::<Haptics>();
    haptics.set_strength(settings.haptic_strength.min(2) as i32);
    haptics.set_scrolling(settings.haptic_scrolling);
    STRENGTH.store(settings.haptic_strength.min(2), Ordering::Relaxed);
    SCROLLING.store(settings.haptic_scrolling, Ordering::Relaxed);
}

/// What the display was told last; it starts with the choice of the system.
static RATE: AtomicU32 = AtomicU32::new(0);

/// Whether the user wants it.
static HAPTICS: AtomicBool = AtomicBool::new(true);

static STRENGTH: AtomicU32 = AtomicU32::new(1);
static SCROLLING: AtomicBool = AtomicBool::new(true);

thread_local! {
    /// When a finger moved a list, and when that was felt.
    static MOVED: Cell<Option<Instant>> = const { Cell::new(None) };
    static FELT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Whether to feel a row or an end now. Lists also move by themselves, as when
/// a page opens, and motors cannot follow more than some rows each second.
fn may_feel(moved: Option<Instant>, felt: Option<Instant>, now: Instant, edge: bool) -> bool {
    const ROLLING: Duration = Duration::from_millis(1500);
    const APART: Duration = Duration::from_millis(45);
    let since = |then: Instant| now.saturating_duration_since(then);
    moved.is_some_and(|moved| since(moved) < ROLLING)
        && (edge || felt.is_none_or(|felt| since(felt) >= APART))
}

pub fn play(feel: Feel) {
    if !HAPTICS.load(Ordering::Relaxed) {
        return;
    }
    if matches!(feel, Feel::Row | Feel::Edge) {
        let now = Instant::now();
        let edge = feel == Feel::Edge;
        let wanted = SCROLLING.load(Ordering::Relaxed);
        if !wanted || !may_feel(MOVED.get(), FELT.get(), now, edge) {
            return;
        }
        FELT.set(Some(now));
    }
    platform::haptic(feel, STRENGTH.load(Ordering::Relaxed));
}

fn name_of(color: Color) -> String {
    let (r, g, b) = (color.red(), color.green(), color.blue());
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let look = app.global::<Look>();
    on!(look.on_set_accent, controller, |c, app, i| {
        let accent = app.global::<Look>().get_accents().row_data(i as usize);
        c.change_settings(|s| s.accent = accent.map(name_of).unwrap_or_default())
    });
    on!(look.on_set_theme, controller, |c, app, i| {
        let theme = THEMES.get(i as usize).copied().unwrap_or_default();
        c.change_settings(|s| s.theme = theme.into())
    });
    on!(look.on_set_icon, controller, |c, app, i| {
        let icon = app.global::<Look>().get_icon_names().row_data(i as usize);
        c.change_settings(|s| s.icon = icon.unwrap_or_default().into())
    });
    on!(look.on_set_font, controller, |c, app, i| {
        let font = app.global::<Look>().get_fonts().row_data(i as usize);
        c.change_settings(|s| s.font = font.unwrap_or_default().into())
    });
    on!(look.on_toggle_canvas, controller, |c, app| c
        .change_settings(|s| s.canvas = !s.canvas));
    on!(look.on_toggle_lively, controller, |c, app| c
        .change_settings(|s| s.lively_lyrics = !s.lively_lyrics));
    on!(look.on_set_rate, controller, |c, app, rate| c
        .change_settings(|s| s.frame_rate = rate.max(0) as u32));
    let rates = platform::frame_rates();
    if !rates.is_empty() {
        let rates = std::iter::once(0).chain(rates.into_iter().map(|rate| rate as i32));
        look.set_rates(ModelRc::new(rates.collect::<VecModel<i32>>()));
    }
    let haptics = app.global::<Haptics>();
    haptics.on_play(play);
    haptics.on_moved(|| MOVED.set(Some(Instant::now())));
    let c = controller.clone();
    haptics.on_set_strength(move |strength| {
        c.change_settings(|s| s.haptic_strength = strength.clamp(0, 2) as u32)
    });
    let c = controller.clone();
    haptics.on_toggle_scrolling(move || {
        c.change_settings(|s| s.haptic_scrolling = !s.haptic_scrolling)
    });
    let c = controller.clone();
    haptics.on_toggle(move || c.change_settings(|s| s.haptics = !s.haptics));
    on!(look.on_remove_font, controller, |c, app, i| {
        let font = app.global::<Look>().get_fonts().row_data(i as usize);
        let Some(font) = font else { return };
        OWN.with_borrow_mut(|own| {
            own.retain(|own| {
                let keep = own.family != font.as_str();
                if !keep {
                    let _ = std::fs::remove_file(&own.file);
                }
                keep
            })
        });
        c.change_settings(|s| {
            if s.font == font.as_str() {
                s.font.clear();
            }
        })
    });
    on!(look.on_add_font, controller, |c, app| {
        let c = c.clone();
        platform::choose_font(move |file| match add(&file) {
            Ok(family) => c.change_settings(|s| s.font = family),
            Err(e) => {
                if let Some(app) = c.app.upgrade() {
                    app.set_notice(format!("Could not add the font: {e}").into());
                }
            }
        })
    });
}

/// On Android, Slint only finds the fonts for some scripts, and none for
/// symbols or decorated letters like 𝓪. Lets every font of the phone step in for characters that are missing in
/// the font of the app. The files are only opened when that happens.
#[cfg(target_os = "android")]
fn use_all() {
    let mut fonts = slint::fontique_012::shared_collection();
    let mut names: Vec<String> = fonts.family_names().map(Into::into).collect();
    names.sort_by_cached_key(|name| (rank(name), name.clone()));
    let emoji: Vec<FamilyId> = names
        .iter()
        .filter(|name| name.contains("Emoji"))
        .filter_map(|name| fonts.family_id(name))
        .collect();
    fonts.set_generic_families(GenericFamily::Emoji, emoji.into_iter());
    let mut seen = HashSet::new();
    let families: Vec<FamilyId> = names
        .iter()
        .filter_map(|name| fonts.family_id(name))
        .filter(|id| seen.insert(*id))
        .collect();
    // For what belongs to no script.
    let common = [*b"Zyyy", *b"Zinh", *b"Zzzz"].map(Script::from_bytes);
    let scripts = Script::all_samples().iter().map(|(script, _)| *script);
    for script in scripts.chain(common) {
        let key = FallbackKey::new(script, None);
        // What Android prefers for the script goes first.
        let mut order: Vec<FamilyId> = fonts.fallback_families(key).collect();
        order.extend(
            families
                .iter()
                .filter(|id| !order.contains(id))
                .collect::<Vec<_>>(),
        );
        fonts.set_fallbacks(key, order.into_iter());
    }
}

/// Fonts that fit the look of the app go first.
#[cfg(target_os = "android")]
fn rank(name: &str) -> u8 {
    let has = |part: &str| name.contains(part);
    match () {
        () if has("Emoji") => 5,
        () if has("Serif") || has("Mono") => 4,
        () if has("Symbols") || has("Math") => 1,
        () if has("CJK") => 2,
        () if has("Roboto") || name == "Noto Sans" => 0,
        () => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(hex: &str) -> f32 {
        let channel = |at: usize| {
            let value = f32::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap()) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
    }

    #[test]
    fn colors_of_the_light_design_can_be_read() {
        let theme = include_str!("../ui/theme.slint");
        let of_light = |name: &str| {
            let start = format!("out property <color> {name}: root.light ? #");
            let at = theme.find(&start).expect(name) + start.len() - 1;
            &theme[at..at + 7]
        };
        let look = include_str!("../ui/look.slint");
        let (_, accents) = look.split_once("deep-accents: [").unwrap();
        let accents = accents.split_once(']').unwrap().0.split(", ");
        let mut inks: Vec<&str> = accents.collect();
        assert_eq!(inks.len(), 9);
        inks.extend(["text", "muted", "error", "danger"].map(of_light));
        // The darkest grounds: cards, what a mouse is over and raised chips.
        for ground in ["#ffffff", "#f2f2f2", "#e8e8e8", "#e0e0e0"] {
            for ink in &inks {
                let contrast = (luminance(ground) + 0.05) / (luminance(ink) + 0.05);
                assert!(contrast >= 4.5, "{ink} on {ground}: {contrast:.2}");
            }
        }
    }

    #[test]
    fn writes_colors_like_the_settings() {
        assert_eq!(name_of(Color::from_rgb_u8(0x1e, 0xd7, 0x60)), "#1ed760");
    }

    #[test]
    fn feels_only_what_a_finger_moves() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(!may_feel(None, None, at(0), true));
        assert!(may_feel(Some(at(0)), None, at(10), false));
        assert!(!may_feel(Some(at(0)), Some(at(10)), at(30), false));
        assert!(may_feel(Some(at(0)), Some(at(10)), at(30), true));
        assert!(may_feel(Some(at(0)), Some(at(10)), at(60), false));
        assert!(!may_feel(Some(at(0)), Some(at(10)), at(2000), false));
    }
}
