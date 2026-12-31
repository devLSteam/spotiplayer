//! spotiplayer — saves Spotify audio to disk as files.
//!
//! Command line front end; the actual work happens in `spotiplayer-core`.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};

use spotiplayer_core::auth::{self, Auth, Prompt};
use spotiplayer_core::{
    connect, naming, pace_delay, playlist, vault, CancellationToken, Client, Error, Event,
    EventSink, FormatPreference, Lookup, Options, Quality,
};

fn main() {
    match real_main() {
        Ok(()) => {}
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

fn real_main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse()?;
    init_logger(args.verbose);

    if args.uris.is_empty() {
        print_usage();
        return Ok(());
    }

    vault::protect_with_system();
    let access_token = Auth::new(auth::default_token_path()).access_token(
        args.force_login,
        &CancellationToken::new(),
        &|prompt| match prompt {
            Prompt::OpenUrl(url) => {
                println!("Opening your browser to sign in to Spotify…");
                open_url(url);
            }
            Prompt::Waiting(address) => {
                println!("Waiting for the sign-in redirect on {address} …");
            }
            Prompt::Warning(message) => eprintln!("{message}"),
        },
    )?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(&args, &access_token))
}

fn init_logger(verbose: bool) {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(if verbose {
            "debug"
        } else {
            "warn,librespot=warn"
        }));
    builder.format_timestamp(None).format_target(false);
    if verbose {
        builder.filter_module("librespot", log::LevelFilter::Debug);
    }
    builder.init();
}

async fn run(args: &Args, access_token: &str) -> Result<(), Box<dyn std::error::Error>> {
    let client = connect(access_token, None, None).await?;

    let mut downloaded = 0usize;
    let mut failed_uris = 0usize;

    for uri_str in &args.uris {
        match download_uri(&client, uri_str, args).await {
            Ok(count) => downloaded += count,
            Err(e @ Error::PremiumRequired(_)) => return Err(e.into()),
            Err(e) => {
                failed_uris += 1;
                eprintln!("{uri_str}: {e}");
            }
        }
    }

    println!();
    println!(
        "{downloaded} file(s) downloaded to {dir}",
        dir = args.output_dir.display()
    );
    if failed_uris > 0 {
        eprintln!("{failed_uris} URI(s) failed.");
        std::process::exit(2);
    }
    Ok(())
}

/// Finds earlier downloads in the output directory.
fn lookup(output_dir: PathBuf) -> Lookup {
    Arc::new(move |folder, base, ext, duration_ms| {
        let dir = folder.map_or_else(|| output_dir.clone(), |folder| output_dir.join(folder));
        naming::find_existing(&dir, base, ext, duration_ms)
    })
}

async fn download_uri(client: &Client, uri_str: &str, args: &Args) -> Result<usize, Error> {
    let options = Options {
        format: args.format,
        quality: args.quality,
        write_tags: true,
        pace: args.delay.then_some((3, 5)),
        existing: (!args.again).then(|| lookup(args.output_dir.clone())),
        lyrics: args.lyrics,
        pattern: args.pattern.clone(),
    };
    let cancel = CancellationToken::new();
    // The progress line is stateful, so every front end can overwrite it in
    // place; the state is shared through the event sink and the error paths.
    let state = Arc::new(Mutex::new(ProgressState::default()));
    let events: EventSink = {
        // The error paths below still need the state, so the closure gets a
        // second handle to the same mutex.
        let state = Arc::clone(&state);
        Arc::new(move |event| print_event(&event, &state))
    };

    let collection = client.resolve(uri_str, false).await?;
    let is_single = matches!(collection.kind, "Track" | "Episode");
    match collection.jobs.first().and_then(|job| job.subdir.as_ref()) {
        Some(subdir) if options.pattern.is_empty() => println!(
            "{}: {} ({})",
            collection.kind,
            collection.title,
            args.output_dir.join(subdir).display()
        ),
        Some(_) => println!("{}: {}", collection.kind, collection.title),
        None => {}
    }

    // What was downloaded or already there, for the playlist file.
    let entries = Arc::new(Mutex::new(Vec::new()));
    let sink = entries.clone();
    let events: EventSink = Arc::new(move |event| {
        if let Event::Started {
            title,
            artist,
            duration_ms,
            ..
        } = &event
        {
            let entry = playlist::Entry {
                artist: artist.clone(),
                title: title.clone(),
                seconds: duration_ms / 1000,
                file: String::new(),
            };
            sink.lock().unwrap().push(entry);
        }
        events(event);
    });

    let mut count = 0;
    let mut pause = false;
    for (index, job) in collection.jobs.iter().take(args.limit).enumerate() {
        if pause {
            // A pause between tracks keeps Spotify from rate-limiting us.
            if let Some(pace) = options.pace {
                tokio::time::sleep(pace_delay(pace)).await;
            }
        }
        pause = true;
        match client
            .download(job, &args.output_dir, &options, &cancel, &events)
            .await
        {
            Ok(saved) => {
                if saved.existing {
                    pause = false;
                } else {
                    count += 1;
                }
                let name = saved.path.file_name().unwrap_or_default().to_string_lossy();
                if let Some(entry) = entries.lock().unwrap().last_mut() {
                    entry.file = match &saved.folder {
                        Some(folder) => format!("{folder}/{name}"),
                        None => name.into_owned(),
                    };
                }
            }
            Err(e) => {
                end_live(&state);
                // Going on after a rate limit would only make it worse.
                if is_single || e.is_rate_limit() {
                    return Err(e);
                }
                eprintln!("[{index}] {}: {e}", job.uri.to_uri());
            }
        }
        // Failed ones are not in the playlist file.
        entries.lock().unwrap().retain(|e| !e.file.is_empty());
    }

    let entries = entries.lock().unwrap();
    if collection.kind == "Playlist" && args.playlist_file && !entries.is_empty() {
        let (folder, name) = playlist::location(&collection.title, &options.pattern);
        let text = playlist::m3u(&collection.title, folder.as_deref(), &entries);
        let path = args.output_dir.join(folder.unwrap_or_default()).join(name);
        match std::fs::write(&path, text) {
            Ok(()) => println!("Playlist file: {}", path.display()),
            Err(e) => eprintln!("could not save the playlist file: {e}"),
        }
    }
    Ok(count)
}

/// Whether a live progress line is on screen and needs closing.
#[derive(Default)]
struct ProgressState {
    live: bool,
}

fn print_event(event: &Event, state: &Mutex<ProgressState>) {
    match event {
        Event::Started {
            file_name,
            existing: true,
            ..
        } => println!("Already there: {file_name}"),
        Event::Started { file_name, .. } => println!("Downloading: {file_name}"),
        Event::CoverSaved { .. } => {}
        Event::Progress {
            written,
            total,
            resumed,
            elapsed_ms,
        } => {
            let elapsed = (*elapsed_ms as f64).max(1.0) / 1000.0;
            let speed = (*written - *resumed) as f64 / elapsed;
            let eta = eta_text((*total as f64 - *written as f64) / speed.max(1.0));
            let line = format!(
                "  {:>3}%  {:.1} / {:.1} MiB  {:.2} MiB/s  eta {eta}",
                *written * 100 / (*total).max(1),
                *written as f64 / (1024.0 * 1024.0),
                *total as f64 / (1024.0 * 1024.0),
                speed / (1024.0 * 1024.0),
            );
            if std::io::stdout().is_terminal() {
                // Overwrite the line in place, keeping it tidy when the
                // terminal is narrow.
                let _ = write!(std::io::stdout(), "\r\x1b[K{line:<60}");
            } else {
                println!("{line}");
            }
            state.lock().unwrap_or_else(PoisonError::into_inner).live = true;
        }
        Event::Warning(message) => {
            end_live(state);
            eprintln!("  warning: {message}");
        }
        Event::Retrying { error, attempt } => {
            end_live(state);
            eprintln!("  {error} — retrying ({attempt} failed attempt(s) so far)…");
        }
        Event::Finished { path, written } => {
            end_live(state);
            println!(
                "  saved {} ({:.1} MiB)",
                path.display(),
                *written as f64 / (1024.0 * 1024.0)
            );
        }
    }
}

/// Closes a live progress line, if one is open.
fn end_live(state: &Mutex<ProgressState>) {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    if state.live {
        if std::io::stdout().is_terminal() {
            let _ = write!(std::io::stdout(), "\r\x1b[K");
        } else {
            println!();
        }
        state.live = false;
    }
}

/// "m:ss", or "h:mm:ss" for an hour or more, or "?" while unknown.
fn eta_text(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "?".into();
    }
    let secs = secs.round() as u64;
    let (hours, minutes, seconds) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn open_url(url: &str) {
    #[cfg(windows)]
    {
        // The URL contains `&` separators, which cmd would otherwise parse
        // as command separators; quoting keeps the whole URL a single
        // argument. `raw_arg` hands the command line to cmd verbatim —
        // ordinary argument escaping would turn the quotes into `\"`,
        // which cmd does not understand.
        use std::os::windows::process::CommandExt;
        let cmdline = format!("/C start \"\" \"{url}\"");
        let _ = Command::new("cmd").raw_arg(cmdline).spawn();
    }
    #[cfg(not(windows))]
    let _ = Command::new("xdg-open").arg(url).spawn();
}

struct Args {
    uris: Vec<String>,
    output_dir: PathBuf,
    format: FormatPreference,
    quality: Quality,
    force_login: bool,
    verbose: bool,
    /// Maximum number of tracks to take from each playlist/album; all when 0.
    limit: usize,
    /// Pause a random 3-5 seconds between tracks.
    delay: bool,
    /// Download tracks whose file is already there once more.
    again: bool,
    lyrics: bool,
    playlist_file: bool,
    /// Pattern for folders and file names; empty for the usual ones.
    pattern: String,
}

fn print_usage() {
    println!("spotiplayer — save Spotify audio as files");
    println!();
    println!("Usage: spotiplayer [options] <spotify-uri>...");
    println!();
    println!("Options:");
    println!("  -o, --output <dir>   where to save files (default: ./downloads)");
    println!("  -f, --format <fmt>   best | ogg | mp3 | flac (default: best)");
    println!("  -q, --quality <q>    best | 320 | 160 | 96: highest kbit/s, not for flac (default: best)");
    println!("  -l, --login          force a fresh browser sign-in");
    println!("  -n, --limit <n>      stop after n tracks per playlist/album (default: all)");
    println!(
        "  -d, --delay          pause a random 3-5 seconds between tracks (be nice to Spotify)"
    );
    println!("  -p, --pattern <p>    folders and file names, e.g. \"{{artist}}/{{album}}/{{number}} {{title}}\"");
    println!("                       also: {{album_artist}} {{collection}} {{disc}}");
    println!("  -a, --again          download tracks again that are already there");
    println!("      --no-lyrics      do not save lyrics");
    println!("      --no-m3u         do not write a playlist file for playlists");
    println!("  -v, --verbose        verbose logging");
    println!("  -h, --help           show this help");
    println!();
    println!("Examples:");
    println!("  spotiplayer spotify:track:4cOdK2wGLETKBW3PvgPWqT");
    println!("  spotiplayer -f flac -o music spotify:playlist:37i9dQZF1DXcBWIGoYBM5M");
    println!("  spotiplayer spotify:album:2noRn2Aes5aoNVsU6iWThc");
    println!("  spotiplayer https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M");
    println!();
    println!("Native spotify: URIs and open.spotify.com links are both accepted.");
}

fn parse_flag_value(argv: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    argv.get(*i)
        .cloned()
        .ok_or_else(|| format!("{flag} expects a value"))
}

impl Args {
    fn parse() -> Result<Self, Box<dyn std::error::Error>> {
        let mut args = Args {
            uris: Vec::new(),
            output_dir: PathBuf::from("downloads"),
            format: FormatPreference::Best,
            quality: Quality::Best,
            force_login: false,
            verbose: false,
            limit: usize::MAX,
            delay: false,
            again: false,
            lyrics: true,
            playlist_file: true,
            pattern: String::new(),
        };

        let argv: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < argv.len() {
            match argv[i].as_str() {
                "-o" | "--output" => {
                    let value = parse_flag_value(&argv, &mut i, "--output")?;
                    args.output_dir = PathBuf::from(value);
                }
                "-f" | "--format" => {
                    let value = parse_flag_value(&argv, &mut i, "--format")?;
                    args.format = FormatPreference::parse(&value).ok_or_else(|| {
                        format!("unknown format '{value}' (expected best, ogg, mp3 or flac)")
                    })?;
                }
                "-q" | "--quality" => {
                    let value = parse_flag_value(&argv, &mut i, "--quality")?;
                    args.quality = Quality::parse(&value).ok_or_else(|| {
                        format!("unknown quality '{value}' (expected best, 320, 160 or 96)")
                    })?;
                }
                "-n" | "--limit" => {
                    let value = parse_flag_value(&argv, &mut i, "--limit")?;
                    args.limit = value
                        .parse::<usize>()
                        .map_err(|_| format!("'--limit' expects a number, got '{value}'"))?
                        .max(1);
                }
                "-p" | "--pattern" => {
                    let value = parse_flag_value(&argv, &mut i, "--pattern")?;
                    naming::check_pattern(&value)?;
                    args.pattern = value.trim().to_string();
                }
                "-a" | "--again" => args.again = true,
                "--no-lyrics" => args.lyrics = false,
                "--no-m3u" => args.playlist_file = false,
                "-l" | "--login" => args.force_login = true,
                "-d" | "--delay" => args.delay = true,
                "-v" | "--verbose" => args.verbose = true,
                "-h" | "--help" => {
                    print_usage();
                    std::process::exit(0);
                }
                other if other.starts_with('-') => {
                    return Err(format!("unknown option '{other}' (try --help)").into());
                }
                _ => args.uris.push(argv[i].clone()),
            }
            i += 1;
        }

        Ok(args)
    }
}
