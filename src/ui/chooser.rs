//! The channel dialog: it opens from the title in the header bar, names the
//! channel of the tab in front, and stars whatever its field names.

use adw::prelude::*;
use glib::clone;
use gtk::glib;

use super::favorites::set_star_icon;
use crate::config::login;
use crate::core::AppCore;

/// The dialog that names the channel of a tab: a field for the name, and the
/// star beside it that marks the channel as a favourite.
#[derive(Debug)]
pub struct Chooser {
    dialog: adw::Dialog,
    entry: adw::EntryRow,
}

impl Chooser {
    /// The dialog over `core`; `choose` is called with the channel the field
    /// names when it is accepted.
    pub fn new(core: &AppCore, choose: impl Fn(&str) + 'static) -> Self {
        let entry = adw::EntryRow::builder()
            .title("Channel")
            .show_apply_button(true)
            .input_hints(gtk::InputHints::LOWERCASE | gtk::InputHints::NO_EMOJI)
            .build();
        entry.set_tooltip_text(Some("Type a channel and press Enter"));

        // The star follows the name in the field, whichever channel that is.
        let star = gtk::ToggleButton::new();
        star.set_has_frame(false);
        star.set_valign(gtk::Align::Center);
        entry.add_suffix(&star);
        star.connect_toggled(clone!(
            #[weak]
            core,
            #[weak]
            entry,
            #[upgrade_or]
            return,
            move |star| {
                let channel = login(&entry.text());
                if !channel.is_empty() {
                    core.set_starred(&channel, star.is_active());
                }
            }
        ));
        entry.connect_changed(clone!(
            #[weak]
            entry,
            #[weak]
            core,
            #[weak]
            star,
            #[upgrade_or]
            return,
            move |_| {
                let channel = login(&entry.text());
                if channel.is_empty() {
                    star.set_icon_name("non-starred-symbolic");
                    star.set_active(false);
                    star.set_tooltip_text(None);
                    star.set_sensitive(false);
                } else {
                    star.set_sensitive(true);
                    set_star_icon(&star, &channel, core.is_starred(&channel));
                }
            }
        ));

        let group = adw::PreferencesGroup::new();
        group.add(&entry);
        let page = adw::PreferencesPage::new();
        page.add(&group);

        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new("Choose a channel", "")));

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&page));

        let dialog = adw::Dialog::builder()
            .content_width(360)
            .child(&toolbar)
            .build();

        // The field accepted: the channel of the tab in front is chosen.
        entry.connect_apply(clone!(
            #[weak]
            entry,
            #[weak]
            dialog,
            #[upgrade_or]
            return,
            move |_| {
                let channel = login(&entry.text());
                if channel.is_empty() {
                    return;
                }
                entry.set_text(&channel);
                choose(&channel);
                dialog.close();
            }
        ));

        // The field has the keyboard once the dialog is up.
        dialog.connect_map(clone!(
            #[weak]
            entry,
            #[upgrade_or]
            return,
            move |_| {
                glib::idle_add_local_once(clone!(
                    #[weak]
                    entry,
                    #[upgrade_or]
                    return,
                    move || {
                        entry.grab_focus();
                    }
                ));
            }
        ));

        Self { dialog, entry }
    }

    /// Opens over `parent`, naming `channel` when the tab in front has one.
    pub fn present(&self, parent: Option<&gtk::Widget>, channel: Option<&str>) {
        self.entry.set_text(channel.unwrap_or_default());
        self.entry.set_position(-1);
        self.dialog.present(parent);
    }
}
