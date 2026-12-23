//! The look of the chat. Every colour comes from the theme, so a light and a dark
//! theme both work, and the text takes the size the system asks for. The message
//! styles are the classes of the rows and of the list (`MessageStyle::class`);
//! the tint of their alternating rows is set apart, as it follows a setting.

use std::cell::RefCell;
use std::thread::LocalKey;

use gtk::gdk;

thread_local! {
    static BASE: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static SCALE: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static DARKEN: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
}

/// The parts of the chat list that never change. A row is a `chat-row` widget with
/// `message`, `announcement` (+ its colour) or `note` (+ its kind) as classes,
/// and the message style as one more.
const BASE_CSS: &str = "
/* The list keeps the last card off the window's edge: together with the
   card's own 4px margin below it, the bottom matches the 10px of the sides.
   The two tints of the alternating rows (Classic, Compact) are the defaults;
   `set_row_darkening` sets them anew. */
.chat-list {
  padding-bottom: 6px;
  --admiral-light: alpha(@view_fg_color, 0.05);
  --admiral-dark: alpha(@view_fg_color, 0.10);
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

/* Classic and Compact: no bubble. A row lies edge to edge, and every second
   message takes the darker of the two tints. The list gives up the room it
   kept for the cards, and so does the item the list wraps each row in, which
   the theme otherwise keeps 2px clear on every side. A date header is wrapped
   the same way: it keeps its margins above and below only, so that its date
   lines up with the names under it. */
.chat-list.classic,
.chat-list.compact {
  padding-bottom: 0;
}

listview.chat-list.classic > row,
listview.chat-list.compact > row {
  padding: 0;
}

listview.chat-list.classic > header,
listview.chat-list.compact > header {
  padding-left: 0;
  padding-right: 0;
}

chat-row.classic,
chat-row.compact {
  --admiral-stripe: var(--admiral-light);
  padding: 2px 12px;
  margin: 0;
  border-radius: 0;
}

/* Which tint a message takes is the message's own (its model says so, and
   the row shows it as `shaded`), not a matter of its row's place among the
   widgets the list has made: the list makes only the rows in view, so that
   would change with every scroll, and the whole chat would flicker. */
chat-row.shaded.classic,
chat-row.shaded.compact {
  --admiral-stripe: var(--admiral-dark);
}

/* Only what a chatter wrote alternates. A notice and an announcement keep
   the colour that says what they are; their rules follow this one. */
chat-row.message.classic,
chat-row.message.compact {
  background: var(--admiral-stripe);
}

/* Announcements keep the colour the sender paid for. */
chat-row.message.announcement {
  background: alpha(@accent_color, 0.10);
  border-left: 3px solid @accent_color;
}

chat-row.message.announcement.blue {
  background: alpha(#1e90ff, 0.14);
  border-left-color: #1e90ff;
}

chat-row.message.announcement.green {
  background: alpha(#00cf7e, 0.14);
  border-left-color: #00cf7e;
}

chat-row.message.announcement.orange {
  background: alpha(#ff7f50, 0.16);
  border-left-color: #ff7f50;
}

chat-row.message.announcement.purple {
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

/* The channel list under the star button: a sidebar's rows, but tighter than
   the room a preferences row keeps, which is more than a popover wants. The
   height lives in the row's header box, set by the sheet; clearing it lets the
   row's own minimum stand. */
.channels.navigation-sidebar > row {
  min-height: 30px;
  padding-top: 0;
  padding-bottom: 0;
}

.channels row > box.header {
  min-height: 0;
}
";

/// Above the base sheet, so that a setting is read after it whatever order the
/// two arrive in: the darkening says what the base sheet has defaults for.
const SETTING_PRIORITY: u32 = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1;

/// The provider of `slot`: made from `css` and given to `display` the first
/// time, with `priority`.
fn provider(
    slot: &'static LocalKey<RefCell<Option<gtk::CssProvider>>>,
    display: &gdk::Display,
    css: &str,
    priority: u32,
) -> gtk::CssProvider {
    if let Some(provider) = slot.with(|slot| slot.borrow().clone()) {
        return provider;
    }
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_string(css);
    gtk::style_context_add_provider_for_display(display, &provider, priority);
    slot.with(|slot| *slot.borrow_mut() = Some(provider.clone()));
    provider
}

/// Gives `display` the chat's styles. Calling it again changes nothing.
pub fn init(display: &gdk::Display) {
    provider(
        &BASE,
        display,
        BASE_CSS,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

/// The chat list's text at `scale` times the system font size.
pub fn set_text_scale(scale: f64) {
    let percent = (scale.clamp(0.1, 10.0) * 100.0).round() as u32;
    set(&SCALE, format!(".chat-list {{ font-size: {percent}%; }}"));
}

/// How dark the alternating rows of the Classic and Compact styles are, as a
/// percentage of the theme's text colour: every second message in that, the
/// others in half of it. Nothing (0) leaves the rows as the window is.
pub fn set_row_darkening(percent: u32) {
    let dark = f64::from(percent.min(100)) / 100.0;
    let light = dark / 2.0;
    set(
        &DARKEN,
        format!(
            ".chat-list {{ --admiral-light: alpha(@view_fg_color, {light:.3}); --admiral-dark: alpha(@view_fg_color, {dark:.3}); }}"
        ),
    );
}

/// The provider of `slot` shows `css` from now on: made the first time, and
/// reloaded after that, since a provider can be given to a display only once.
fn set(slot: &'static LocalKey<RefCell<Option<gtk::CssProvider>>>, css: String) {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let fresh = slot.with(|slot| slot.borrow().is_none());
    let provider = provider(slot, &display, &css, SETTING_PRIORITY);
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
            set_row_darkening(30);
            DARKEN.with(|slot| {
                let _ = provider.load_from_string(
                    slot.borrow()
                        .as_ref()
                        .expect("the provider was made")
                        .to_str()
                        .as_ref(),
                );
            });
            let found = errors.borrow();
            assert!(found.is_empty(), "{found:?}");
        });
    }

    /// The two tints of the alternating rows, for a setting each.
    #[test]
    fn the_row_darkening_is_a_tint_and_its_half() {
        on_desktop(|| {
            set_row_darkening(10);
            let css = darkening();
            assert!(
                css.contains("--admiral-light: alpha(@view_fg_color, 0.050);"),
                "{css}"
            );
            assert!(
                css.contains("--admiral-dark: alpha(@view_fg_color, 0.100);"),
                "{css}"
            );
            set_row_darkening(0);
            let css = darkening();
            assert!(css.contains("0.000)"), "{css}");
            // More than the whole is no darker than the whole.
            set_row_darkening(500);
            let css = darkening();
            assert!(
                css.contains("--admiral-dark: alpha(@view_fg_color, 1.000);"),
                "{css}"
            );
        });
    }

    /// What the provider of the row darkening says now.
    fn darkening() -> String {
        DARKEN.with(|slot| {
            slot.borrow()
                .as_ref()
                .expect("set once")
                .to_str()
                .to_string()
        })
    }
}
