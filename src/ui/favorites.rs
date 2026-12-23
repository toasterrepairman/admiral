//! The starred channels and those visited before, under the button at the
//! start of the header bar: a searchable list whose rows open their channel
//! and close the popover.

use std::rc::Rc;

use adw::prelude::*;
use glib::clone;
use gtk::glib;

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

/// The list of the channels, starred ones first, with a field to narrow it by;
/// `open` is called with the channel of a row that was picked, and the popover
/// closes.
pub fn popover(core: &AppCore, open: impl Fn(&str) + 'static) -> gtk::Popover {
    let open: Rc<dyn Fn(&str)> = Rc::new(open);

    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Find a channel…"));
    search.set_margin_top(6);
    search.set_margin_bottom(6);
    search.set_margin_start(6);
    search.set_margin_end(6);

    // The sidebar class is what gives the rows their native hover and their
    // rounded corners; `channels` is the sheet's hook for tightening them.
    let list = gtk::ListBox::new();
    list.add_css_class("navigation-sidebar");
    list.add_css_class("channels");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_activate_on_single_click(true);

    let placeholder = gtk::Label::new(None);
    placeholder.add_css_class("dimmed");
    placeholder.set_justify(gtk::Justification::Center);
    placeholder.set_margin_top(12);
    placeholder.set_margin_bottom(12);
    placeholder.set_margin_start(12);
    placeholder.set_margin_end(12);
    list.set_placeholder(Some(&placeholder));

    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_width_request(280);
    scrolled.set_max_content_height(400);
    scrolled.set_propagate_natural_height(true);
    scrolled.set_child(Some(&list));

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&search);
    content.append(&scrolled);

    let popover = gtk::Popover::new();
    popover.set_child(Some(&content));

    // A row picked with a click or with Enter opens its channel; its name is
    // the row's title. The placeholder is a label, so it never activates.
    list.connect_row_activated(clone!(
        #[weak]
        popover,
        #[strong]
        open,
        #[upgrade_or]
        return,
        move |_, row| {
            if let Some(row) = row.downcast_ref::<adw::ActionRow>() {
                let channel = row.title();
                if !channel.is_empty() {
                    open(&channel);
                    popover.popdown();
                }
            }
        }
    ));
    search.connect_activate(clone!(
        #[weak]
        list,
        #[weak]
        popover,
        #[strong]
        open,
        #[upgrade_or]
        return,
        move |_| {
            let Some(row) = list.first_child().and_downcast::<adw::ActionRow>() else {
                return;
            };
            let channel = row.title();
            if !channel.is_empty() {
                open(&channel);
                popover.popdown();
            }
        }
    ));
    // Escape clears the field first, and closes the popover from an empty one.
    search.connect_stop_search(clone!(
        #[weak]
        popover,
        #[weak]
        search,
        #[upgrade_or]
        return,
        move |_| {
            if search.text().is_empty() {
                popover.popdown();
            } else {
                search.set_text("");
            }
        }
    ));

    // Filled whenever it opens, when the field narrows it, and when a star was
    // clicked meanwhile.
    popover.connect_map(clone!(
        #[weak]
        core,
        #[weak]
        list,
        #[weak]
        placeholder,
        #[weak]
        search,
        #[upgrade_or]
        return,
        move |_| {
            search.set_text("");
            fill(&core, &list, &placeholder, "");
            search.grab_focus();
        }
    ));
    search.connect_changed(clone!(
        #[weak]
        core,
        #[weak]
        list,
        #[weak]
        placeholder,
        #[weak]
        search,
        #[upgrade_or]
        return,
        move |_| fill(&core, &list, &placeholder, &search.text(),)
    ));
    core.connect_favorites_changed(clone!(
        #[weak]
        core,
        #[weak]
        list,
        #[weak]
        placeholder,
        #[weak]
        search,
        #[upgrade_or]
        return,
        move |_| fill(&core, &list, &placeholder, &search.text(),)
    ));
    popover
}

/// The channels of `core` whose names match `query`, as rows with a star each.
fn fill(core: &AppCore, list: &gtk::ListBox, placeholder: &gtk::Label, query: &str) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let favorites = core.favorites();
    placeholder.set_text(if query.is_empty() {
        "No channels yet.\nOpen a channel to add it here."
    } else {
        "No channel found."
    });
    for channel in favorites.completions(query) {
        let row = adw::ActionRow::builder().title(channel).build();
        row.set_activatable(true);
        let star = gtk::ToggleButton::new();
        star.set_has_frame(false);
        star.set_valign(gtk::Align::Center);
        set_star_icon(&star, channel, favorites.is_starred(channel));
        let login = channel.to_owned();
        let core = core.clone();
        star.connect_toggled(move |button| {
            core.set_starred(&login, button.is_active());
        });
        row.add_suffix(&star);
        list.append(&row);
    }
}
