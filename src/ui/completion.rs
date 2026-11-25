//! Channel names under the entry: the starred ones and those visited before,
//! starting with what was typed. Tab and the arrow keys move through them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;

use crate::config::login;
use crate::core::AppCore;

pub struct Completion {
    core: AppCore,
    entry: gtk::Entry,
    popover: gtk::Popover,
    list: gtk::ListBox,
    /// The channels offered, in the order the list shows them.
    matches: RefCell<Vec<String>>,
    selected: Cell<usize>,
    /// Whether the list is up.
    shown: Cell<bool>,
    /// The entry shows a match the user moved to, not something typed: it is
    /// not to be completed again.
    cycling: Cell<bool>,
}

/// The list is a child of the entry for as long as the completion lives, so it
/// goes before the entry does: an entry freed with a child left on it leaves
/// that child pointing at nothing.
impl Drop for Completion {
    fn drop(&mut self) {
        self.popover.unparent();
    }
}

impl Completion {
    /// Completion for `entry`; `open` is called with the channel of a row that
    /// was clicked.
    pub fn new(core: &AppCore, entry: &gtk::Entry, open: impl Fn(&str) + 'static) -> Rc<Self> {
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_max_content_height(320);
        scrolled.set_propagate_natural_height(true);
        scrolled.set_child(Some(&list));
        let popover = gtk::Popover::new();
        popover.set_child(Some(&scrolled));
        popover.set_has_arrow(false);
        popover.set_position(gtk::PositionType::Bottom);
        // Not focusable: a popover that can take the key focus takes the
        // keyboard when it comes up, and then the entry takes no letters and
        // Enter lands on the chosen row instead of finishing the word.
        popover.set_focusable(false);
        popover.set_parent(entry);
        popover.set_parent(entry);

        let this = Rc::new(Completion {
            core: core.clone(),
            entry: entry.clone(),
            popover: popover.clone(),
            list: list.clone(),
            matches: RefCell::new(Vec::new()),
            selected: Cell::new(0),
            shown: Cell::new(false),
            cycling: Cell::new(false),
        });

        let weak = Rc::downgrade(&this);
        entry.connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update();
            }
        });

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&this);
        keys.connect_key_pressed(move |_, key, _, modifier| {
            let Some(this) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let backwards = modifier.contains(gdk::ModifierType::SHIFT_MASK);
            let (moves, backwards) = match key {
                gdk::Key::Tab | gdk::Key::ISO_Left_Tab => (true, backwards),
                gdk::Key::Up => (this.shown.get(), true),
                gdk::Key::Down => (this.shown.get(), false),
                gdk::Key::Escape => {
                    // The keyboard reaches the entry with the popover not
                    // grabbing it: closing the list is on the entry.
                    if this.shown.get() {
                        this.hide();
                        return glib::Propagation::Stop;
                    }
                    (false, false)
                }
                _ => (false, false),
            };
            if moves && this.cycle(backwards) {
                glib::Propagation::Stop
            } else {
                this.cycling.set(false);
                glib::Propagation::Proceed
            }
        });
        entry.add_controller(keys);

        let weak = Rc::downgrade(&this);
        list.connect_row_activated(move |_, row| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let found = this.matches.borrow().get(row.index() as usize).cloned();
            let Some(found) = found else {
                return;
            };
            this.hide();
            open(&found);
        });

        let weak = Rc::downgrade(&this);
        popover.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.shown.set(false);
                this.cycling.set(false);
            }
        });

        this
    }

    /// The text to open: what was typed, or the match that is selected when the
    /// typed text only begins one.
    pub fn take(&self) -> String {
        let typed = login(&self.entry.text());
        if self.shown.get() {
            let selected = self.matches.borrow().get(self.selected.get()).cloned();
            if let Some(selected) = selected.filter(|selected| *selected != typed) {
                self.entry.set_text(&selected);
                self.entry.set_position(-1);
            }
        }
        self.hide();
        login(&self.entry.text())
    }

    pub fn hide(&self) {
        self.cycling.set(false);
        self.shown.set(false);
        self.popover.popdown();
        self.matches.borrow_mut().clear();
    }

    /// Offers the channels that start with what was typed, unless the user is
    /// moving through the list.
    fn update(&self) {
        if self.cycling.get() {
            return;
        }
        let typed = login(&self.entry.text());
        let matches = if typed.is_empty() {
            Vec::new()
        } else {
            self.core.completions(&typed)
        };
        if matches.is_empty() || matches.len() == 1 && matches[0] == typed {
            self.hide();
            return;
        }
        self.selected.set(0);
        self.fill(&matches);
        if !self.shown.get() {
            let width = self.entry.width();
            self.list.set_size_request(width, -1);
            self.shown.set(true);
            self.popover.popup();
        }
    }

    fn fill(&self, matches: &[String]) {
        let list = &self.list;
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        for channel in matches {
            let row = gtk::ListBoxRow::new();
            let label = gtk::Label::new(Some(channel));
            label.set_halign(gtk::Align::Start);
            row.set_child(Some(&label));
            // Nothing in the popover takes the key focus; see `new`.
            row.set_focusable(false);
            list.append(&row);
        }
        *self.matches.borrow_mut() = matches.to_vec();
        self.select();
    }

    /// Moves to the next match, or the previous one with `backwards`, and puts it
    /// in the entry. Says whether there was one.
    fn cycle(&self, backwards: bool) -> bool {
        if self.matches.borrow().is_empty() {
            self.cycling.set(false);
            self.update();
            if self.matches.borrow().is_empty() {
                return false;
            }
        }
        let len = self.matches.borrow().len();
        let step = if backwards { len - 1 } else { 1 };
        self.selected.set((self.selected.get() + step) % len);
        self.cycling.set(true);
        self.select();
        let text = self.matches.borrow()[self.selected.get()].clone();
        self.entry.set_text(&text);
        self.entry.set_position(-1);
        true
    }

    fn select(&self) {
        let row = self.list.row_at_index(self.selected.get() as i32);
        self.list.select_row(row.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigDir, Favorites};
    use crate::ui::on_desktop;

    /// A completion over an entry that is in a window, as it needs an allocation.
    fn completion() -> (gtk::Window, Rc<Completion>, Rc<RefCell<Vec<String>>>) {
        let core = AppCore::new(
            ConfigDir::at("/dev/null/admiral"),
            Default::default(),
            Favorites {
                channels: vec!["forsen".to_owned(), "forsen2".to_owned(), "xqc".to_owned()],
                starred: vec!["xqc".to_owned()],
            },
            Vec::new(),
        );
        let window = gtk::Window::new();
        let entry = gtk::Entry::new();
        window.set_child(Some(&entry));
        let opened = Rc::new(RefCell::new(Vec::new()));
        let sink = opened.clone();
        let completion = Completion::new(&core, &entry, move |channel| {
            sink.borrow_mut().push(channel.to_owned());
        });
        (window, completion, opened)
    }

    #[test]
    fn typing_offers_and_enter_completes() {
        on_desktop(|| {
            let (_window, completion, opened) = completion();
            let entry = &completion.entry;
            entry.set_text("for");
            assert_eq!(*completion.matches.borrow(), ["forsen", "forsen2"]);
            assert!(completion.shown.get());

            // Enter completes to the match that is selected, and does not open.
            assert_eq!(completion.take(), "forsen");
            assert!(!completion.shown.get());
            assert!(opened.borrow().is_empty());
            // The entry now holds a channel of its own: Enter opens it.
            assert!(!completion.shown.get());
            assert_eq!(completion.take(), "forsen");

            // Tab moves through the list and leaves its match in the entry.
            entry.set_text("for");
            assert!(completion.cycle(false));
            assert_eq!(entry.text(), "forsen2");
            assert!(completion.cycle(false));
            assert_eq!(entry.text(), "forsen");
            assert!(completion.cycle(true));
            assert_eq!(entry.text(), "forsen2");
            assert_eq!(completion.take(), "forsen2");
        });
    }

    #[test]
    fn the_list_leaves_the_keyboard_with_the_entry() {
        on_desktop(|| {
            let (_window, completion, _opened) = completion();
            completion.entry.set_text("for");
            assert!(completion.shown.get());
            // Nothing in the popover can take the key focus: a popover that
            // could would take the keyboard when it comes up, and then the
            // entry takes no letters and Enter lands on the chosen row.
            // (Xvfb has no window manager, so where the keys go cannot be
            // watched here; the user's keyboard is the judge of that.)
            assert!(!completion.popover.is_focusable());
            let row = completion.list.row_at_index(0).expect("a row was offered");
            assert!(!row.is_focusable());
        });
    }

    #[test]
    fn a_whole_channel_is_not_offered_again() {
        on_desktop(|| {
            let (_window, completion, _opened) = completion();
            let entry = &completion.entry;
            entry.set_text("xqc");
            assert!(!completion.shown.get(), "the only match is the typed text");
            entry.set_text("x");
            assert!(completion.shown.get());
            assert_eq!(*completion.matches.borrow(), ["xqc"]);
            entry.set_text("nothing");
            assert!(!completion.shown.get());
            entry.set_text("");
            assert!(!completion.shown.get());
        });
    }
}
