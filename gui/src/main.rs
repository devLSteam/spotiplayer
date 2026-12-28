// No console window next to the app on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> Result<(), slint::PlatformError> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    if std::env::args().any(|arg| arg == "--demo") {
        return spotidownloader_app::run_demo();
    }
    spotidownloader_app::run()
}
