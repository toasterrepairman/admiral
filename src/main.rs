//! Admiral: a read-only Twitch chat viewer for GNOME.

mod config;
mod connection;
mod core;
mod emotes;
mod line;
mod signal;
mod ui;

use std::path::PathBuf;

use adw::prelude::*;
use glib::clone;
use gtk::gdk;

use config::ConfigDir;
use core::AppCore;
use ui::{style, window::MainWindow};

const APP_ID: &str = "com.toasterrepair.Admiral";

fn main() -> glib::ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    glib::set_application_name("Admiral");
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(activate);
    app.run()
}

fn activate(app: &adw::Application) {
    let dir = ConfigDir::system();
    let (settings, problem) = dir.load_settings();
    let mut problems: Vec<String> = problem.into_iter().collect();
    let (favorites, problem) = dir.load_favorites();
    problems.extend(problem);
    let core = AppCore::new(dir, settings.clamped(), favorites, problems);

    // The theme and the system's text size decide what the chat looks like.
    let display = gdk::Display::default().expect("a display is needed");
    style::init(&display);
    style::set_text_scale(core.settings().font_scale);
    style::set_row_darkening(core.settings().row_darkening);
    let manager = adw::StyleManager::for_display(&display);
    core.set_dark(manager.is_dark());
    manager.connect_dark_notify(clone!(
        #[weak]
        core,
        #[upgrade_or]
        return,
        move |manager| {
            core.set_dark(manager.is_dark());
        }
    ));
    let gtk_settings = gtk::Settings::for_display(&display);
    let text_scale = |settings: &gtk::Settings| core::text_scale(settings.gtk_xft_dpi());
    core.set_text_scale(text_scale(&gtk_settings));
    gtk_settings.connect_gtk_xft_dpi_notify(clone!(
        #[weak]
        core,
        #[upgrade_or]
        return,
        move |settings| {
            core.set_text_scale(text_scale(settings));
        }
    ));

    let window = MainWindow::new(app, &core);
    core.set_scale(window.scale_factor());
    let (replay, offline) = connection_mode();
    if let Err(error) = core.attach(replay, offline) {
        core.toast(format!("Could not connect to Twitch: {error}"));
    }
    for problem in core.problems() {
        core.toast(problem);
    }

    // The channels of the last run, or a tab to name one.
    let (session, active) = {
        let settings = core.settings();
        (settings.session, settings.active)
    };
    if session.is_empty() {
        window.new_tab();
    } else {
        for channel in &session {
            window.open(channel);
        }
        if let Some(active) = active {
            window.select(&active);
        }
    }

    for (action, accelerator) in [
        ("win.new-tab", "<Control>t"),
        ("win.close-tab", "<Control>w"),
        ("win.toggle-starred", "<Control>d"),
        ("win.next-tab", "<Control>Tab"),
        ("win.previous-tab", "<Control><Shift>Tab"),
        ("win.settings", "<Control>comma"),
        ("win.shortcuts", "<Control>question"),
        ("win.quit", "<Control>q"),
    ] {
        app.set_accels_for_action(action, &[accelerator]);
    }

    // GTK 4 does not show a window that joins an application; this is the one
    // moment the window appears.
    window.present();
    app.connect_shutdown(move |_| core.shutdown());
}

/// How to connect. `ADMIRAL_REPLAY` names a file of recorded IRC lines, played
/// instead of Twitch; `ADMIRAL_OFFLINE` alone asks for nothing from the network.
fn connection_mode() -> (Option<PathBuf>, bool) {
    let replay = std::env::var_os("ADMIRAL_REPLAY").map(PathBuf::from);
    let offline = std::env::var_os("ADMIRAL_OFFLINE").is_some();
    match (replay, offline) {
        (Some(path), offline) => (Some(path), offline),
        (None, true) => (Some(PathBuf::from("/dev/null/admiral-no-replay")), true),
        (None, false) => (None, false),
    }
}
