//! The look of the chat. Every colour comes from the theme, so a light and a dark
//! theme both work, and the text takes the size the system asks for.

use std::cell::RefCell;
use std::thread::LocalKey;

use gtk::gdk;

thread_local! {
    static BASE: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static SCALE: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
}

/// The parts of the chat list that never change. A row is a `chat-row` widget with
/// `message`, `announcement` (+ its colour) or `note` (+ its kind) as classes.
const BASE_CSS: &str = "
/* The list keeps the last card off the window's edge: together with the
   card's own 4px margin below it, the bottom matches the 10px of the sides. */
.chat-list {
  padding-bottom: 6px;
}

/* Every message its own container, so the flow reads like chat. A row lives
   inside the list's item wrappers, so these match by the row's css name. */
chat-row {
  padding: 7px 12px;
  margin: 4px 10px;
  border-radius: 10px;
  background: alpha(@view_fg_color, 0.06);
}

chat-row .time,
chat-row .reply {
  font-size: 85%;
  color: alpha(@view_fg_color, 0.62);
}

/* The time stays out of the feed's way: quieter, at the line's end. */
chat-row .time {
  color: alpha(@view_fg_color, 0.55);
}

chat-row .name,
chat-row .note-text {
  font-weight: 700;
}

/* Badges and markers. */
label.chip {
  font-size: 80%;
  font-weight: 700;
  padding: 2px 5px;
  border-radius: 4px;
  background: alpha(@view_fg_color, 0.10);
}

label.chip.broadcaster,
label.chip.staff,
label.chip.deleted {
  color: @error_color;
  background: alpha(@error_color, 0.15);
}

label.chip.moderator {
  color: @success_color;
  background: alpha(@success_color, 0.15);
}

label.chip.vip,
label.chip.subscriber,
label.chip.squad,
label.chip.first {
  color: @accent_color;
  background: alpha(@accent_color, 0.15);
}

label.chip.giver,
label.chip.bits {
  background: alpha(@warning_color, 0.25);
}

/* What no chatter wrote: the container of the others, a tighter line. */
chat-row.note {
  padding: 5px 12px;
}

chat-row.note.raid {
  background: alpha(@accent_color, 0.12);
}

chat-row.note.sub {
  background: alpha(@success_color, 0.12);
}

chat-row.note.notice {
  background: alpha(@warning_color, 0.12);
}

chat-row.note.timeout,
chat-row.note.ban,
chat-row.note.cleared {
  background: alpha(@view_fg_color, 0.05);
}

chat-row.note.timeout label,
chat-row.note.ban label,
chat-row.note.cleared label {
  color: color-mix(in srgb, @view_fg_color, @view_bg_color 45%);
}

/* Announcements keep the colour the sender paid for. */
chat-row.announcement {
  background: alpha(@accent_color, 0.10);
  border-left: 3px solid @accent_color;
}

chat-row.announcement.blue {
  background: alpha(#1e90ff, 0.14);
  border-left-color: #1e90ff;
}

chat-row.announcement.green {
  background: alpha(#00cf7e, 0.14);
  border-left-color: #00cf7e;
}

chat-row.announcement.orange {
  background: alpha(#ff7f50, 0.16);
  border-left-color: #ff7f50;
}

chat-row.announcement.purple {
  background: alpha(#9146ff, 0.12);
  border-left-color: #9146ff;
}

/* A message a moderator deleted stays, struck through. */
chat-row.deleted .text {
  text-decoration: line-through;
}

.date-header {
  padding: 8px 12px 2px;
  font-size: 85%;
  font-weight: 700;
  color: alpha(@view_fg_color, 0.65);
}

.channel-bar {
  padding: 6px 12px 4px;
}

.modes {
  font-size: 85%;
  color: alpha(@view_fg_color, 0.65);
}
";

/// The provider of `slot`: made from `css` and given to `display` the first time.
fn provider(
    slot: &'static LocalKey<RefCell<Option<gtk::CssProvider>>>,
    display: &gdk::Display,
    css: &str,
) -> gtk::CssProvider {
    if let Some(provider) = slot.with(|slot| slot.borrow().clone()) {
        return provider;
    }
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_string(css);
    gtk::style_context_add_provider_for_display(
        display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    slot.with(|slot| *slot.borrow_mut() = Some(provider.clone()));
    provider
}

/// Gives `display` the chat's styles. Calling it again changes nothing.
pub fn init(display: &gdk::Display) {
    provider(&BASE, display, BASE_CSS);
}

/// The chat list's text at `scale` times the system font size.
pub fn set_text_scale(scale: f64) {
    let percent = (scale.clamp(0.1, 10.0) * 100.0).round() as u32;
    let css = format!(".chat-list {{ font-size: {percent}%; }}");
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let fresh = SCALE.with(|slot| slot.borrow().is_none());
    let provider = provider(&SCALE, &display, &css);
    if !fresh {
        let _ = provider.load_from_string(&css);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::ui::on_desktop;

    /// The style sheet parses. GTK drops a rule it cannot read, and only says
    /// so through this signal.
    #[test]
    fn the_style_sheet_parses() {
        on_desktop(|| {
            let errors = RefCell::new(Vec::new());
            let found = errors.clone();
            let provider = gtk::CssProvider::new();
            provider.connect_parsing_error(move |_, section, error| {
                found.borrow_mut().push(format!(
                    "line {}: {error}",
                    section.start_location().lines()
                ));
            });
            let _ = provider.load_from_string(BASE_CSS);
            let _ = provider.load_from_string(".chat-list { font-size: 115%; }");
            let found = errors.borrow();
            assert!(found.is_empty(), "{found:?}");
        });
    }
}
