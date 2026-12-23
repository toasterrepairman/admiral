//! The dialogs of the menu: the settings, the keyboard shortcuts and the about
//! box. A setting applies as soon as it changes.

use adw::prelude::*;
use glib::clone;

use crate::config::{MessageStyle, Settings};
use crate::core::AppCore;

/// The settings dialog.
pub fn dialog(core: &AppCore) -> adw::PreferencesDialog {
    let dialog = adw::PreferencesDialog::builder().title("Settings").build();
    let page = adw::PreferencesPage::new();
    let settings = core.settings();

    let text = adw::PreferencesGroup::new();
    text.set_title("Text");
    text.add(&spin(
        core,
        0.5,
        3.0,
        0.05,
        2,
        settings.font_scale,
        "Text size",
        "As a share of the system font size. Emotes follow it.",
        |settings, value| settings.font_scale = value,
    ));
    text.add(&spin(
        core,
        8.0,
        128.0,
        1.0,
        0,
        f64::from(settings.emote_size),
        "Emote size",
        "The height of an emote, before the display's scale",
        |settings, value| settings.emote_size = value as i32,
    ));
    let timestamps = toggle(
        core,
        settings.show_timestamps,
        "Show timestamps",
        "The time before each message",
        |settings, value| settings.show_timestamps = value,
    );
    text.add(&timestamps.clone());
    text.add(&toggle(
        core,
        settings.clock_24h,
        "24-hour clock",
        "",
        |settings, value| settings.clock_24h = value,
    ));
    text.add(&toggle(
        core,
        settings.animations,
        "Animated emotes",
        "Animated emotes move; otherwise they stand still",
        |settings, value| settings.animations = value,
    ));
    page.add(&text);

    // How a message is laid out, and how dark the rows are that alternate.
    let formatting = adw::PreferencesGroup::new();
    formatting.set_title("Formatting");
    let style = adw::ComboRow::builder().title("Message style").build();
    style.set_model(Some(&gtk::StringList::new(
        &MessageStyle::ALL.map(MessageStyle::label),
    )));
    let darkening = spin(
        core,
        0.0,
        50.0,
        1.0,
        0,
        f64::from(settings.row_darkening),
        "Row darkening",
        "In percent: how dark every second row is in Classic and Compact",
        |settings, value| settings.row_darkening = value as u32,
    );
    // A row that makes no sense in the style on show is dimmed, not hidden:
    // the darkening has no rows to tint in Modern, the time has no place in
    // Compact.
    fn fits(style: MessageStyle, timestamps: &adw::SwitchRow, darkening: &adw::SpinRow) {
        timestamps.set_sensitive(!style.inline());
        darkening.set_sensitive(style.alternates());
    }
    style.connect_selected_notify(clone!(
        #[weak]
        core,
        #[weak]
        style,
        #[weak]
        timestamps,
        #[weak]
        darkening,
        #[upgrade_or]
        return,
        move |_| {
            let picked = MessageStyle::ALL[style.selected() as usize];
            style.set_subtitle(picked.description());
            fits(picked, &timestamps, &darkening);
            core.update_settings(|settings| settings.message_style = picked);
        }
    ));
    style.set_selected(
        MessageStyle::ALL
            .iter()
            .position(|known| *known == settings.message_style)
            .unwrap_or(0) as u32,
    );
    style.set_subtitle(settings.message_style.description());
    fits(settings.message_style, &timestamps, &darkening);
    formatting.add(&style);
    formatting.add(&darkening);
    page.add(&formatting);

    let messages = adw::PreferencesGroup::new();
    messages.set_title("Messages");
    messages.add(&spin(
        core,
        50.0,
        50_000.0,
        50.0,
        0,
        settings.message_cap as f64,
        "Messages kept",
        "Per channel; the oldest go first",
        |settings, value| settings.message_cap = value as usize,
    ));
    messages.add(&toggle(
        core,
        settings.show_badges,
        "Show badges",
        "Broadcaster, moderator, subscriber and the rest",
        |settings, value| settings.show_badges = value,
    ));
    messages.add(&toggle(
        core,
        settings.show_sub_notices,
        "Subscriptions and gifts",
        "",
        |settings, value| settings.show_sub_notices = value,
    ));
    messages.add(&toggle(
        core,
        settings.show_raids,
        "Raids",
        "",
        |settings, value| settings.show_raids = value,
    ));
    messages.add(&toggle(
        core,
        settings.show_timeouts,
        "Timeouts and bans",
        "",
        |settings, value| settings.show_timeouts = value,
    ));
    messages.add(&toggle(
        core,
        settings.show_deleted,
        "Keep deleted messages",
        "A message a moderator deleted stays, struck through",
        |settings, value| settings.show_deleted = value,
    ));
    messages.add(&toggle(
        core,
        settings.show_notices,
        "Server notices",
        "Slower mode, followers-only mode, errors",
        |settings, value| settings.show_notices = value,
    ));
    page.add(&messages);

    dialog.add(&page);
    dialog
}

/// A row with a number, which is saved as soon as it changes.
fn spin(
    core: &AppCore,
    minimum: f64,
    maximum: f64,
    step: f64,
    digits: u32,
    value: f64,
    title: &str,
    subtitle: &str,
    set: fn(&mut Settings, f64),
) -> adw::SpinRow {
    let adjustment = gtk::Adjustment::new(value, minimum, maximum, step, step * 10.0, 0.0);
    let row = adw::SpinRow::new(Some(&adjustment), step, digits);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.connect_value_notify(clone!(
        #[weak]
        core,
        #[weak]
        row,
        #[upgrade_or]
        return,
        move |_| {
            let value = row.value();
            core.update_settings(|settings| set(settings, value));
        }
    ));
    row
}

/// A row with a switch, which is saved as soon as it changes.
fn toggle(
    core: &AppCore,
    active: bool,
    title: &str,
    subtitle: &str,
    set: fn(&mut Settings, bool),
) -> adw::SwitchRow {
    let row = adw::SwitchRow::new();
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_active(active);
    row.connect_active_notify(clone!(
        #[weak]
        core,
        #[weak]
        row,
        #[upgrade_or]
        return,
        move |_| {
            let active = row.is_active();
            core.update_settings(|settings| set(settings, active));
        }
    ));
    row
}

/// The keys the window answers. libadwaita 1.8 has no shortcuts dialog yet, so
/// this is a preferences page with a key next to each action.
pub fn shortcuts() -> adw::PreferencesDialog {
    let dialog = adw::PreferencesDialog::builder()
        .title("Keyboard Shortcuts")
        .build();
    let page = adw::PreferencesPage::new();
    let groups = [
        (
            "General",
            vec![
                ("New tab", "<Control>t"),
                ("Close tab", "<Control>w"),
                ("Star or unstar the channel", "<Control>d"),
                ("Next tab", "<Control>Tab"),
                ("Previous tab", "<Control><Shift>Tab"),
                ("Settings", "<Control>comma"),
                ("Keyboard Shortcuts", "<Control>question"),
                ("Quit", "<Control>q"),
            ],
        ),
        (
            "Channel Field",
            vec![
                ("Open the channel", "Return"),
                ("Complete the channel name", "Tab"),
                ("Scroll the chat up", "Page_Up"),
                ("Scroll the chat down", "Page_Down"),
            ],
        ),
    ];
    for (title, rows) in groups {
        let group = adw::PreferencesGroup::new();
        group.set_title(title);
        for (action, accelerator) in rows {
            let row = adw::ActionRow::new();
            row.set_title(action);
            row.add_suffix(&gtk::ShortcutLabel::new(accelerator));
            group.add(&row);
        }
        page.add(&group);
    }
    dialog.add(&page);
    dialog
}

/// Who wrote the app and under which terms.
pub fn about() -> adw::AboutDialog {
    let dialog = adw::AboutDialog::new();
    dialog.set_application_name("Admiral");
    dialog.set_developer_name("toasterrepairman");
    dialog.set_version(env!("CARGO_PKG_VERSION"));
    dialog.set_comments("A read-only Twitch chat viewer for GNOME");
    dialog.set_license_type(gtk::License::Gpl30);
    dialog.set_issue_url("https://github.com/toasterrepairman/admiral/issues");
    dialog.set_website("https://github.com/toasterrepairman");
    dialog
}
