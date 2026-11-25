//! The details of an emote: its name, who provides it, and whether it stacks.

use glib::clone;
use gtk::glib;
use gtk::prelude::*;

use crate::emotes::Emote;

pub struct EmotePopover;

impl EmotePopover {
    /// A popover over an emote that was clicked, listing it and what is stacked
    /// over it. It lets go of its parent as soon as it closes.
    pub fn new(emotes: &[Emote]) -> gtk::Popover {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
        list.set_margin_top(6);
        list.set_margin_bottom(6);
        list.set_margin_start(6);
        list.set_margin_end(6);
        for emote in emotes {
            let one = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let name = gtk::Label::new(Some(&emote.name));
            name.add_css_class("heading");
            let mut details = emote.provider.label().to_owned();
            if emote.zero_width {
                details.push_str(" \u{2022} zero-width");
            }
            let details = gtk::Label::new(Some(&details));
            details.add_css_class("caption");
            details.add_css_class("dim-label");
            one.append(&name);
            one.append(&details);
            list.append(&one);
        }
        let popover = gtk::Popover::new();
        popover.set_child(Some(&list));
        popover.connect_closed(clone!(
            #[weak]
            popover,
            #[upgrade_or]
            return,
            move |_| {
                popover.unparent();
            }
        ));
        popover
    }
}
