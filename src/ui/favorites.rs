//! The starred channels and those visited before, under the button at the start
//! of the header bar.

use glib::clone;
use gtk::glib;
use gtk::prelude::*;

use crate::core::AppCore;

/// The star of a button that stars `channel`: filled while it is starred.
pub fn set_star_icon(button: &gtk::ToggleButton, channel: &str, starred: bool) {
    button.set_icon_name(if starred {
        "starred-symbolic"
    } else {
        "non-starred-symbolic"
    });
    button.set_active(starred);
    let text = if starred {
        format!("Unstar #{channel}")
    } else {
        format!("Star #{channel}")
    };
    button.set_tooltip_text(Some(&text));
}

/// The list of the channels, starred ones first; `open` is called with the
/// channel of a row that was clicked.
pub fn popover(core: &AppCore, open: impl Fn(&str) + 'static) -> gtk::Popover {
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_activate_on_single_click(true);
    let placeholder = gtk::Label::new(Some("No channels yet.\nOpen a channel to add it here."));
    placeholder.set_justify(gtk::Justification::Center);
    list.set_placeholder(Some(&placeholder));
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_width_request(280);
    scrolled.set_max_content_height(400);
    scrolled.set_propagate_natural_height(true);
    scrolled.set_child(Some(&list));

    list.connect_row_activated(move |_, row| {
        let channel = row.widget_name().to_string();
        if !channel.is_empty() {
            open(&channel);
        }
    });

    let popover = gtk::Popover::new();
    popover.set_child(Some(&scrolled));
    // Filled whenever it opens, and when a star was clicked meanwhile.
    popover.connect_map(clone!(
        #[weak]
        core,
        #[weak]
        list,
        #[upgrade_or]
        return,
        move |popover| {
            fill(&core, &list);
            let _ = popover;
        }
    ));
    core.connect_favorites_changed(clone!(
        #[weak]
        core,
        #[weak]
        list,
        #[upgrade_or]
        return,
        move |_| {
            fill(&core, &list);
        }
    ));
    popover
}

/// The channels of `core` as rows with a star each.
fn fill(core: &AppCore, list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let favorites = core.favorites();
    for channel in favorites.completions("") {
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(channel);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let label = gtk::Label::new(Some(channel));
        label.set_hexpand(true);
        label.set_xalign(0.0);
        let star = gtk::ToggleButton::new();
        star.set_has_frame(false);
        star.set_valign(gtk::Align::Center);
        set_star_icon(&star, channel, favorites.is_starred(channel));
        let login = channel.to_owned();
        let core = core.clone();
        star.connect_toggled(move |button| {
            core.set_starred(&login, button.is_active());
        });
        line.append(&label);
        line.append(&star);
        row.set_child(Some(&line));
        list.append(&row);
    }
}
