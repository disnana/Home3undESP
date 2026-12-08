#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(any(windows, test))]
mod buffering;
#[cfg(any(windows, test))]
mod capture_timeline;
#[cfg(any(windows, test))]
mod feedback;
#[cfg(any(windows, test))]
mod levels;
#[cfg(windows)]
mod notifications;
#[cfg(windows)]
mod platform;
#[cfg(windows)]
mod render_output;
#[cfg(any(windows, test))]
mod render_rate;
#[cfg(any(windows, test))]
mod settings;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod wasapi;

#[cfg(windows)]
fn main() {
    if let Err(e) = ui::run() {
        if std::env::args().any(|a| a == "--self-test") {
            eprintln!("{e}");
            std::process::exit(1);
        }
        native_windows_gui::error_message("Home3undESP", &e.to_string());
        std::process::exit(1);
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("WASAPI requires Windows. Run h3-lab for virtual audio and network experiments.");
}
