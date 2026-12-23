//! The tests that need a display: the chat list on a real main loop, laid out
//! in a real window. Each runs on the thread that has the display, one at a
//! time, and only when `ADMIRAL_GUI_TESTS` is set (see [`on_desktop`]).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use chrono::{Datelike, Days, Local, NaiveDate, TimeZone};
use gtk::gio;
use gtk::{gdk, glib};

use super::chat::{ChatView, day};
use super::on_desktop;
use super::row::Row;
use super::window::MainWindow;
use crate::config::{ConfigDir, Favorites, MessageStyle, Settings};
use crate::connection::{LOGIN, Link, State, ToMain, parse};
use crate::core::AppCore;
use crate::emotes::fetch::Fetched;
use crate::emotes::{Emote, EmoteSet, Provider, Source};
use crate::line::{Chat, Data, Kind, Line};

/// How long the list has to draw the frames it needs.
const FRAMES: Duration = Duration::from_millis(80);

/// Longer than the moment after the last scroll event in which a scroll counts
/// as the reader's.
const LET_GO: Duration = Duration::from_millis(450);

// ---- The window and its loop --------------------------------------------------------------

/// A window over a core that reaches no network and writes nothing: its
/// configuration is under `/dev/null`, and it replays a file that does not
/// exist.
struct Shown {
    context: glib::MainContext,
    core: AppCore,
    window: MainWindow,
}

impl Shown {
    fn new(settings: Settings) -> Self {
        Self::sized(settings, 600, 400)
    }

    /// A window of another size, for tests that look at more of the list. The
    /// default size of a window that is already shown does not change it.
    fn sized(settings: Settings, width: i32, height: i32) -> Self {
        let core = AppCore::new(
            ConfigDir::at("/dev/null/admiral"),
            settings,
            Favorites::default(),
            Vec::new(),
        );
        core.attach(Some(PathBuf::from("/dev/null/admiral-replay")), true)
            .expect("the runtime starts");
        let window = MainWindow::new(&application(), &core);
        window.set_default_size(width, height);
        window.present();
        let shown = Self {
            context: glib::MainContext::default(),
            core,
            window,
        };
        shown.settle();
        shown
    }

    /// Closes the window and stops the core. Also runs when the test fails
    /// halfway: GTK keeps a window that was shown until it is destroyed, and a
    /// window keeps its application, which would stay on the bus and be in the
    /// way of the next test.
    fn close(self) {}

    /// Lets the loop run until the frames the list needs are drawn.
    fn settle(&self) {
        spin(&self.context, FRAMES);
        spin(&self.context, FRAMES);
    }

    /// The frames the window has drawn.
    fn frames(&self) -> i64 {
        self.window
            .frame_clock()
            .map_or(0, |clock| clock.frame_counter())
    }

    /// Opens `channel` as the reader would, on the tab in front or a new one.
    fn view(&self, channel: &str) -> ChatView {
        self.window.open(channel);
        self.settle();
        self.shown_in(channel).expect("the channel has a tab").1
    }

    /// The tab of `channel` and the view on it.
    fn shown_in(&self, channel: &str) -> Option<(adw::TabPage, ChatView)> {
        self.window
            .chats()
            .into_iter()
            .find(|(_, view)| view.login().as_deref() == Some(channel))
    }

    /// Has Twitch confirm the join of `channel`.
    fn connect(&self, channel: &str) {
        self.core.ingest(vec![ToMain::Link(Link::Up)]);
        self.hears(&[&format!(
            ":{LOGIN}!{LOGIN}@{LOGIN}.tmi.twitch.tv JOIN #{channel}"
        )]);
        assert_eq!(self.core.state(channel), State::Connected);
    }

    fn hears(&self, lines: &[impl AsRef<str>]) {
        let batch = lines
            .iter()
            .map(|line| {
                let line = line.as_ref();
                ToMain::Message(parse(line).unwrap_or_else(|| panic!("{line} is not a message")))
            })
            .collect();
        self.core.ingest(batch);
    }

    /// Adds `count` messages to `channel`, numbered from `first`, each sent at
    /// noon `days_ago`.
    fn add(&self, channel: &str, first: usize, count: usize, days_ago: u32) {
        let model = self.core.model(channel);
        for n in first..first + count {
            model.push(message(days_ago, &format!("m{n}")));
        }
    }
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.window.destroy();
        self.core.shutdown();
    }
}

/// The application the test windows belong to, started once: a started
/// `gtk::Application` stays alive whatever drops its references, and its name
/// may be taken on the bus only once.
fn application() -> adw::Application {
    thread_local! {
        static APP: std::cell::OnceCell<adw::Application> = const { std::cell::OnceCell::new() };
    }
    APP.with(|app| {
        app.get_or_init(|| {
            let app = adw::Application::new(
                Some("com.toasterrepair.Admiral.Tests"),
                gio::ApplicationFlags::NON_UNIQUE,
            );
            app.register(gio::Cancellable::NONE)
                .expect("the application starts");
            // The real app attaches its css in `activate`; the tests build
            // their windows without it, so attach it here.
            crate::ui::style::init(&gtk::gdk::Display::default().expect("a display is needed"));
            app
        })
        .clone()
    })
}

/// Runs the loop for `time`: the frames, the timers and the idle work of the
/// widgets all happen in it. It always ends: what it waits for last is a timer.
fn spin(context: &glib::MainContext, time: Duration) {
    let done = Rc::new(Cell::new(false));
    glib::timeout_add_local(time, {
        let done = done.clone();
        move || {
            done.set(true);
            glib::ControlFlow::Break
        }
    });
    while !done.get() {
        context.iteration(true);
    }
}

/// A message with the id `id`, sent at noon `days_ago`.
fn message(days_ago: u32, id: &str) -> Line {
    let date = Local::now()
        .date_naive()
        .checked_sub_days(Days::new(days_ago.into()))
        .expect("a date")
        .and_hms_opt(12, 0, 0)
        .expect("noon");
    Line::new(Data {
        at: Local.from_local_datetime(&date).unwrap(),
        kind: Kind::Chat(Chat {
            id: id.to_owned(),
            login: "someone".to_owned(),
            name: "SomeName".to_owned(),
            chips: Vec::new(),
            reply_to: None,
            bits: None,
            first_message: false,
            action: false,
            color: None,
            text: "hello".to_owned(),
            emotes: Vec::new(),
        }),
    })
}

/// A message `id` by `ann` in `#forsen`, with the tags twitch-irc needs.
fn said(id: &str, text: &str) -> String {
    format!(
        "@badge-info=;badges=;color=;display-name=ann;emotes=;first-msg=0;id={id};room-id=51883159;\
         tmi-sent-ts=1700000000000;user-id=9 :ann!ann@ann.tmi.twitch.tv PRIVMSG #forsen :{text}"
    )
}

// ---- Looking at the list -------------------------------------------------------------------

/// What the list has laid out, from the top: each message by its id and each
/// date header by its text, with its top edge and its height from the top of
/// the list. The list keeps some two hundred items around beyond what fits,
/// unmapped and with the bounds they had: only what is mapped is on show.
fn laid_out(view: &ChatView) -> Vec<(String, f32, f32)> {
    fn collect(widget: &gtk::Widget, list: &gtk::Widget, found: &mut Vec<(String, f32, f32)>) {
        if !widget.is_mapped() {
            return;
        }
        let name = if let Ok(row) = widget.clone().downcast::<Row>() {
            row.line().and_then(|line| line.message_id())
        } else if widget.has_css_class("date-header") {
            widget
                .downcast_ref::<gtk::Label>()
                .map(|label| label.text().to_string())
        } else {
            None
        };
        if let Some(name) = name {
            // What stacks is the container: the item or header widget, not the
            // row or the label inside it, which sit in it with room to spare.
            let boxed = widget
                .parent()
                .and_downcast::<gtk::Widget>()
                .unwrap_or_else(|| widget.clone());
            let bounds = boxed.compute_bounds(list).expect("laid out under the list");
            found.push((name, bounds.y(), bounds.height()));
            return;
        }
        let children = widget.observe_children();
        for index in 0..children.n_items() {
            if let Some(child) = children.item(index).and_downcast::<gtk::Widget>() {
                collect(&child, list, found);
            }
        }
    }
    let list = view.list();
    let list = list.upcast_ref::<gtk::Widget>();
    let mut found = Vec::new();
    collect(list, list, &mut found);
    found
}

/// What is on show, from the top: the messages and the headers the list's own
/// height holds, and where each stands from its top.
fn on_show(view: &ChatView) -> Vec<(String, f32)> {
    let height = view.list().height() as f32;
    laid_out(view)
        .into_iter()
        .filter(|(_, top, height_of)| *top < height && top + height_of > 0.0)
        .map(|(name, top, _)| (name, top))
        .collect()
}

/// The rows the list has, on show or only kept around for the scroll back.
fn rows_of(view: &ChatView) -> Vec<Row> {
    fn rows(widget: &gtk::Widget, found: &mut Vec<Row>) {
        if let Ok(row) = widget.clone().downcast::<Row>() {
            found.push(row);
            return;
        }
        let children = widget.observe_children();
        for index in 0..children.n_items() {
            if let Some(child) = children.item(index).and_downcast::<gtk::Widget>() {
                rows(&child, found);
            }
        }
    }
    let list = view.list();
    let mut found = Vec::new();
    rows(list.upcast_ref::<gtk::Widget>(), &mut found);
    found
}

/// The children of the widget, from the first.
fn children_of(widget: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut found = Vec::new();
    let mut child = widget.first_child();
    while let Some(widget) = child {
        found.push(widget.clone());
        child = widget.next_sibling();
    }
    found
}

/// The row that has the message `id`.
fn row_of(view: &ChatView, id: &str) -> Row {
    rows_of(view)
        .into_iter()
        .find(|row| {
            row.line()
                .is_some_and(|line| line.message_id().as_deref() == Some(id))
        })
        .unwrap_or_else(|| panic!("no row has {id}"))
}

/// Where the list can be scrolled to, at the most.
fn bottom(view: &ChatView) -> f64 {
    let adjustment = view.scrolled_window().vadjustment();
    adjustment.upper() - adjustment.page_size()
}

/// As if the reader scrolled the list to `value` and then let it be.
fn scroll(shown: &Shown, view: &ChatView, value: f64) {
    view.user_scrolled();
    let adjustment = view.scrolled_window().vadjustment();
    adjustment.set_value(value.clamp(
        adjustment.lower(),
        adjustment.upper() - adjustment.page_size(),
    ));
    spin(&shown.context, LET_GO);
}

/// Whether the same messages and headers stand where they did, to half a pixel.
fn same(before: &[(String, f32)], after: &[(String, f32)]) -> bool {
    before.len() == after.len()
        && before
            .iter()
            .zip(after)
            .all(|((name, was), (other, is))| name == other && (was - is).abs() <= 0.5)
}

fn last_on_show(view: &ChatView) -> String {
    on_show(view).last().map_or_default(|(id, _)| id.clone())
}

// ---- Following -----------------------------------------------------------------------------

#[test]
fn the_list_follows_the_newest_message_while_the_reader_is_at_the_end() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        let view = shown.view("forsen");
        shown.add("forsen", 0, 40, 0);
        shown.settle();
        assert!(
            shown.frames() > 0,
            "the window draws frames on this display"
        );
        assert!(view.is_mapped());
        // More than a window full, so following has something to do.
        assert!(bottom(&view) > 0.0);
        assert!(view.at_end() && view.is_following());
        assert_eq!(last_on_show(&view), "m39");
        for first in [40, 45, 46] {
            shown.add("forsen", first, 5, 0);
            shown.settle();
            assert!(view.at_end(), "the newest message is in view");
            assert!(view.is_following());
            assert_eq!(last_on_show(&view), format!("m{}", first + 4));
            assert_eq!((view.unread_count(), view.pill_text()), (0, None));
        }
        shown.close();
    });
}

#[test]
fn a_reader_who_left_the_end_is_not_followed_until_they_return() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        let view = shown.view("forsen");
        shown.add("forsen", 0, 40, 0);
        shown.settle();
        // The reader scrolls up a little: no longer at the end.
        scroll(&shown, &view, bottom(&view) - 120.0);
        let where_it_was = on_show(&view);
        assert!(!view.is_following() && !view.at_end());

        // Messages keep coming; the view stays where the reader put it.
        shown.add("forsen", 40, 5, 0);
        shown.settle();
        let now = on_show(&view);
        assert!(same(&where_it_was, &now), "{where_it_was:?} then {now:?}");
        assert_eq!(
            (view.unread_count(), view.pill_text()),
            (5, Some("5 new messages".to_owned()))
        );

        // Stillness is no return: the view this replaces followed again three
        // seconds after the reader stopped scrolling.
        spin(&shown.context, Duration::from_secs(3));
        shown.add("forsen", 45, 1, 0);
        shown.settle();
        assert!(same(&where_it_was, &on_show(&view)));
        assert_eq!(view.pill_text().as_deref(), Some("6 new messages"));

        // Back at the end: following resumes, and the way back goes.
        scroll(&shown, &view, bottom(&view));
        assert!(view.at_end() && view.is_following());
        assert_eq!((view.unread_count(), view.pill_text()), (0, None));
        shown.add("forsen", 46, 3, 0);
        shown.settle();
        assert!(view.at_end());
        assert_eq!(last_on_show(&view), "m48");

        // Away again, the reader asks for the way back.
        scroll(&shown, &view, bottom(&view) - 120.0);
        shown.add("forsen", 49, 2, 0);
        shown.settle();
        assert!(!view.is_following());
        assert_eq!(view.pill_text().as_deref(), Some("2 new messages"));
        view.press_pill();
        shown.settle();
        assert!(view.at_end() && view.is_following());
        assert_eq!(view.pill_text(), None);
        shown.close();
    });
}

#[test]
fn trimming_old_messages_never_shifts_what_is_on_show() {
    on_desktop(|| {
        // A cap of 200 takes 50 at once, as soon as 250 are in.
        let mut settings = Settings::default();
        settings.message_cap = 200;
        let shown = Shown::new(settings);
        let view = shown.view("forsen");
        shown.add("forsen", 0, 240, 0);
        shown.settle();
        assert!(view.at_end());
        // The reader is in the middle of the chat.
        scroll(&shown, &view, bottom(&view) / 2.0);
        let where_it_was = on_show(&view);
        assert!(!view.is_following());
        assert!(where_it_was[0].0.starts_with("m"), "{where_it_was:?}");

        shown.add("forsen", 240, 10, 0);
        shown.settle();
        let model = shown.core.model("forsen");
        assert_eq!(
            (
                model.len(),
                model.line(0).and_then(|line| line.message_id())
            ),
            (200, Some("m50".to_owned()))
        );
        let now = on_show(&view);
        assert!(same(&where_it_was, &now), "{where_it_was:?} then {now:?}");
        assert_eq!((view.is_following(), view.unread_count()), (false, 10));

        // At the end, the trimming keeps the end in view.
        scroll(&shown, &view, bottom(&view));
        shown.add("forsen", 250, 50, 0);
        shown.settle();
        assert_eq!(model.len(), 200);
        assert!(view.at_end());
        assert_eq!(last_on_show(&view), "m299");
        shown.close();
    });
}

#[test]
fn switching_tabs_or_hiding_the_window_keeps_where_the_reader_is() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        let first = shown.view("forsen");
        shown.add("forsen", 0, 40, 0);
        let second = shown.view("xqc");
        shown.add("xqc", 0, 40, 0);
        shown.settle();
        // The reader of the first tab is away from the end.
        shown.window.select("forsen");
        shown.settle();
        scroll(&shown, &first, bottom(&first) - 240.0);
        let where_it_was = on_show(&first);
        assert!(!first.is_following());

        // Another tab in front: this one stays where it is, that one follows.
        shown.window.select("xqc");
        shown.settle();
        assert!(second.at_end() && second.is_following());
        // Messages come to both: the one in back asks for attention and stays put.
        shown.add("forsen", 40, 3, 0);
        shown.add("xqc", 40, 3, 0);
        shown.settle();
        assert!(shown.shown_in("forsen").expect("a tab").0.needs_attention());
        assert!(!shown.shown_in("xqc").expect("a tab").0.needs_attention());
        assert!(second.at_end());

        // The window goes away and comes back, as a minimised one does.
        shown.window.set_visible(false);
        shown.settle();
        shown.add("forsen", 43, 2, 0);
        shown.window.present();
        shown.settle();
        shown.window.select("forsen");
        shown.settle();
        let now = on_show(&first);
        assert!(same(&where_it_was, &now), "{where_it_was:?} then {now:?}");
        assert!(!first.is_following());
        assert_eq!(
            (first.unread_count(), first.pill_text().as_deref()),
            (5, Some("5 new messages"))
        );
        assert!(!shown.shown_in("forsen").expect("a tab").0.needs_attention());

        // The tab that follows kept following.
        shown.window.select("xqc");
        shown.settle();
        assert!(second.at_end() && second.is_following());
        assert_eq!(
            (second.unread_count(), last_on_show(&second)),
            (0, "m42".to_owned())
        );
        shown.close();
    });
}

// ---- Days ----------------------------------------------------------------------------------

#[test]
fn headers_name_days_the_way_a_reader_does() {
    let today = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    assert_eq!(day(today, today), "Today");
    assert_eq!(day(today.pred_opt().unwrap(), today), "Yesterday");
    assert_eq!(
        day(NaiveDate::from_ymd_opt(2026, 11, 3).unwrap(), today),
        "Tuesday 3 November 2026"
    );
}

#[test]
fn date_headers_stand_before_the_first_message_of_a_day() {
    on_desktop(|| {
        // Four days of two messages take more than a window of the default
        // height, and the test looks at all of them laid out at once.
        let shown = Shown::sized(Settings::default(), 600, 800);
        let view = shown.view("forsen");
        // Two messages on each of four days.
        shown.add("forsen", 0, 2, 3);
        shown.add("forsen", 2, 2, 2);
        shown.add("forsen", 4, 2, 1);
        shown.add("forsen", 6, 2, 0);
        shown.settle();
        let today = Local::now().date_naive();
        let oldest = today.checked_sub_days(Days::new(3)).unwrap();
        let before_today = today.checked_sub_days(Days::new(2)).unwrap();
        let named = |date: NaiveDate| {
            format!(
                "{} {} {} {}",
                date.format("%A"),
                date.day(),
                date.format("%B"),
                date.year()
            )
        };
        let laid = laid_out(&view);
        let names: Vec<&str> = laid.iter().map(|(name, _, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                named(oldest).as_str(),
                "m0",
                "m1",
                named(before_today).as_str(),
                "m2",
                "m3",
                "Yesterday",
                "m4",
                "m5",
                "Today",
                "m6",
                "m7",
            ]
        );
        // A header and the rows around it make one stack, each on the last.
        for (above, below) in laid.iter().zip(&laid[1..]) {
            assert!(
                (above.1 + above.2 - below.1).abs() <= 0.5,
                "{above:?} then {below:?}"
            );
        }
        // All of it fits: the last message is in view.
        assert_eq!((laid.len(), view.at_end()), (12, true));

        // The list hears where the days start through the selection it reads.
        let selection = view
            .list()
            .model()
            .and_downcast::<gtk::SingleSelection>()
            .expect("one selection");
        let sections: Vec<(u32, u32)> =
            (0..8).map(|position| selection.section(position)).collect();
        assert_eq!(
            sections,
            [
                (0, 2),
                (0, 2),
                (2, 4),
                (2, 4),
                (4, 6),
                (4, 6),
                (6, 8),
                (6, 8)
            ]
        );
        let changes = Rc::new(RefCell::new(Vec::new()));
        let seen = changes.clone();
        selection.connect_sections_changed(move |_, position, n_items| {
            seen.borrow_mut().push((position, n_items))
        });
        shown.add("forsen", 8, 1, 0);
        shown.settle();
        assert!(changes.borrow().contains(&(8, 1)), "{:?}", changes.borrow());

        // A day went by while the app looked away, as through a night the system
        // slept: the headers are made again from the top.
        view.headers_named_for(today.pred_opt().unwrap());
        shown.add("forsen", 9, 1, 0);
        shown.settle();
        assert!(
            changes.borrow().contains(&(0, 10)),
            "{:?}",
            changes.borrow()
        );
        let in_view = on_show(&view);
        let names: Vec<&str> = in_view.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(&names[names.len() - 5..], ["Today", "m6", "m7", "m8", "m9"]);
        shown.close();
    });
}

// ---- Rows ----------------------------------------------------------------------------------

#[test]
fn a_row_shows_an_emote_as_soon_as_its_list_is_in() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        let view = shown.view("forsen");
        shown.connect("forsen");
        // The message comes before the lists of the channel's emotes.
        shown.hears(&[said("a", "KEKW there"), said("b", "nothing to see")]);
        shown.settle();
        assert_eq!(row_of(&view, "a").body().label().text(), "KEKW there");

        // `ROOMSTATE` tells the channel's id; the lists come back under it.
        shown.hears(&["@room-id=51883159 :tmi.twitch.tv ROOMSTATE #forsen"]);
        lists(&shown, vec![emote("KEKW", "kekw")]);
        shown.settle();
        // The row on show binds again, against the map there is now.
        assert_eq!(row_of(&view, "a").body().label().text(), "\u{FFFC} there");
        assert_eq!(row_of(&view, "b").body().label().text(), "nothing to see");
        shown.hears(&[&said("c", "KEKW again")]);
        shown.settle();
        assert_eq!(row_of(&view, "c").body().label().text(), "\u{FFFC} again");
        shown.close();
    });
}

#[test]
fn only_the_emotes_on_show_are_held() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        let view = shown.view("forsen");
        shown.connect("forsen");
        shown.hears(&["@room-id=51883159 :tmi.twitch.tv ROOMSTATE #forsen"]);
        // Each message needs an image of its own, and the list keeps bound some
        // two hundred rows beyond the few that fit.
        const N: usize = 240;
        lists(
            &shown,
            (0..N)
                .map(|n| emote(&format!("E{n}"), &format!("e{n}")))
                .collect(),
        );
        let lines: Vec<String> = (0..N)
            .map(|n| said(&format!("m{n}"), &format!("E{n}")))
            .collect();
        shown.hears(&lines);
        shown.settle();

        // What the store lends, what the rows hold, how many are on show.
        fn state(shown: &Shown, view: &ChatView) -> (usize, usize, usize) {
            let rows = rows_of(view);
            let lent = shown.core.lent_images();
            let holding = rows
                .iter()
                .filter(|row| row.body().paintable(0).is_some())
                .count();
            let mapped = rows.iter().filter(|row| row.is_mapped()).count();
            (lent, holding, mapped)
        }
        /// Each row as `m` when mapped, `h` when it holds an image, and its id.
        fn tell(view: &ChatView) -> String {
            rows_of(view)
                .iter()
                .map(|row| {
                    format!(
                        "{}{}{}",
                        if row.is_mapped() { 'm' } else { '-' },
                        if row.body().paintable(0).is_some() {
                            'h'
                        } else {
                            '-'
                        },
                        row.line()
                            .and_then(|line| line.message_id())
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
        let holds = |view: &ChatView, id: &str| {
            rows_of(view)
                .into_iter()
                .find(|row| {
                    row.line()
                        .is_some_and(|line| line.message_id().as_deref() == Some(id))
                })
                .is_some_and(|row| row.body().paintable(0).is_some())
        };

        // Every row was bound and asked for its emote, and the rows on show alone
        // hold an image: the store lends as many as the rows on show hold.
        let (lent, holding, mapped) = state(&shown, &view);
        assert!(
            mapped > 2 && mapped < 50,
            "mapped {mapped}: {}",
            tell(&view)
        );
        assert_eq!(
            (lent, holding, mapped),
            (holding, mapped, holding),
            "lent {lent} holding {holding} mapped {mapped} urls {:?}: {}",
            shown.core.lent_urls(),
            tell(&view)
        );
        let last = format!("m{}", N - 1);
        // Watched weakly: a strong clone here would count as a holder itself.
        let held: glib::WeakRef<gdk::Paintable> = glib::WeakRef::new();
        held.set(row_of(&view, &last).body().paintable(0).as_ref());
        assert_eq!(
            (holds(&view, "m0"), held.upgrade().is_some()),
            (false, true)
        );

        // Scrolled to the start, the first rows hold theirs and the last row has handed its back.
        scroll(&shown, &view, 0.0);
        let (lent, holding, mapped) = state(&shown, &view);
        assert_eq!(
            (lent, holding, mapped),
            (holding, mapped, holding),
            "lent {lent} holding {holding} mapped {mapped} urls {:?}: {}",
            shown.core.lent_urls(),
            tell(&view)
        );
        assert_eq!((holds(&view, "m0"), holds(&view, &last)), (true, false));

        // Back at the end, the last row holds the same image again.
        scroll(&shown, &view, bottom(&view));
        assert_eq!(row_of(&view, &last).body().paintable(0), held.upgrade());

        // A hidden window shows nothing and holds nothing.
        shown.window.set_visible(false);
        spin(&shown.context, LET_GO);
        assert_eq!(shown.core.lent_images(), 0);
        shown.close();
    });
}

/// A BTTV emote named `name`, with the file `id`, as a channel's list has it.
fn emote(name: &str, id: &str) -> Emote {
    Emote {
        name: name.to_owned(),
        provider: Provider::Bttv,
        zero_width: false,
        source: Source::Bttv { id: id.to_owned() },
        size: Some((64, 64)),
    }
}

/// The lists of the emotes arrive for the channel whose id `ROOMSTATE` told.
fn lists(shown: &Shown, emotes: Vec<Emote>) {
    shown.core.ingest(vec![ToMain::Emotes {
        channel: Some("51883159".to_owned()),
        fetched: Arc::new(Fetched {
            sets: vec![Arc::new(EmoteSet::new(emotes))],
            failed: false,
        }),
    }]);
}

#[test]
fn the_readers_scrolling_is_seen_before_the_list_moves() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        let view = shown.view("forsen");
        shown.add("forsen", 0, 40, 0);
        shown.settle();
        // A wheel over the chat is seen by the view first, so that it knows the
        // list moves because the reader asked; the scrolled window comes after.
        let early = gtk::PropagationPhase::Capture;
        assert!(controllers(&view).contains(&(gtk::EventControllerScroll::static_type(), early)));
        // And so is a hand on the scrollbar, before the scrollbar itself moves.
        let scrollbar = view.scrolled_window().vscrollbar();
        assert!(
            controllers(&scrollbar).contains(&(gtk::EventControllerLegacy::static_type(), early))
        );
        // The window scrolls the chat from the keyboard, whatever holds it.
        assert!(
            controllers(&shown.window)
                .iter()
                .any(|(kind, _)| *kind == gtk::EventControllerKey::static_type())
        );
        shown.close();
    });
}

/// The controllers on a widget, and when each sees an event.
fn controllers(widget: &impl IsA<gtk::Widget>) -> Vec<(glib::Type, gtk::PropagationPhase)> {
    let list = widget.observe_controllers();
    (0..list.n_items())
        .filter_map(|index| list.item(index).and_downcast::<gtk::EventController>())
        .map(|controller| (controller.type_(), controller.propagation_phase()))
        .collect()
}

/// The window's chrome: a channel's tab is reused when it is asked for again,
/// a starred channel reaches the favourites, and the dialogs present over the
/// window and close again.
#[test]
fn the_window_opens_its_dialogs_and_reuses_a_channels_tab() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        shown.view("forsen");
        shown.connect("forsen");

        // The channel again: the tab it has comes to the front, no new one.
        let (page, _) = shown.shown_in("forsen").expect("the tab");
        shown.window.open("forsen");
        shown.settle();
        let (again, _) = shown.shown_in("forsen").expect("still there");
        assert_eq!(again, page);
        assert_eq!(shown.window.chats().len(), 1);
        assert!(again.is_selected());

        // Another channel takes a tab of its own.
        shown.window.open("xqc");
        shown.settle();
        assert_eq!(shown.window.chats().len(), 2);
        shown.shown_in("xqc").expect("the new tab");

        // Starred, the channel is a favourite.
        let _ = gtk::prelude::WidgetExt::activate_action(&shown.window, "win.toggle-starred", None);
        shown.settle();
        assert!(
            shown.core.is_starred("xqc"),
            "the front tab's channel is starred"
        );

        // The header names the channel of the tab in front.
        assert_eq!(shown.window.title_text(), "#xqc");

        // A channel that is open shows on its own tab.
        shown.window.choose("forsen");
        shown.settle();
        let (page, _) = shown.shown_in("forsen").expect("the tab");
        assert!(page.is_selected());
        assert_eq!(shown.window.title_text(), "#forsen");
        assert_eq!(shown.window.chats().len(), 2);

        // Another channel takes the place of the one in front, which is left.
        shown.window.choose("jay");
        shown.settle();
        assert_eq!(shown.window.chats().len(), 2, "no tab was added");
        let (page, _) = shown.shown_in("jay").expect("the tab in front shows it");
        assert!(page.is_selected());
        assert_eq!(shown.window.title_text(), "#jay");
        assert!(
            shown.shown_in("forsen").is_none(),
            "the tab shows it no more"
        );
        assert_eq!(
            shown.core.state("forsen"),
            State::Disconnected,
            "the channel was left"
        );
        // The tab behind keeps its channel.
        assert!(shown.shown_in("xqc").is_some());

        // The dialogs present over the window, one after another, and close.
        // Presentation and closing are animated, so both wait for their moment.
        for name in ["settings", "shortcuts", "about", "chooser"] {
            let _ = gtk::prelude::WidgetExt::activate_action(
                &shown.window,
                &format!("win.{name}"),
                None,
            );
            let dialog = wait_dialog(&shown, true).unwrap_or_else(|| panic!("{name} presents"));
            dialog.force_close();
            let _ = wait_dialog(&shown, false);
            assert!(
                shown.window.visible_dialog().is_none(),
                "{name} closed again"
            );
        }
        shown.close();
    });
}

/// Waits for a dialog of the window to appear or to go, within a beat.
fn wait_dialog(shown: &Shown, appear: bool) -> Option<adw::Dialog> {
    for _ in 0..40 {
        let seen = shown.window.visible_dialog();
        if seen.is_some() == appear {
            return seen;
        }
        spin(&shown.context, Duration::from_millis(80));
    }
    shown.window.visible_dialog()
}

// ---- Message styles -----------------------------------------------------------------------

/// The settings of a chat in `style`, its alternating rows tinted by `darkening`
/// percent.
fn styled(style: MessageStyle, darkening: u32) -> Settings {
    Settings {
        message_style: style,
        row_darkening: darkening,
        ..Settings::default()
    }
}

/// A subscription notice in `#forsen`, with the message `text` the subscriber
/// sent under it.
fn subscribed(id: &str, text: &str) -> String {
    format!(
        "@badge-info=;badges=;color=;display-name=Fan;emotes=;id={id};login=fan;room-id=51883159;\
         system-msg=Fan\\ssubscribed\\swith\\sPrime.;tmi-sent-ts=1700000000000;user-id=7;\
         msg-id=sub;msg-param-cumulative-months=3;msg-param-should-share-streak=0;\
         msg-param-sub-plan=Prime;msg-param-sub-plan-name=Channel\\sSub\
         :tmi.twitch.tv USERNOTICE #forsen :{text}"
    )
}

/// A reply in `#forsen` by `ann` to `name`, who had written `to`. A tag's
/// value has no room for a space: Twitch writes it as `\s`.
fn replying(id: &str, name: &str, to: &str, text: &str) -> String {
    format!(
        "@badge-info=;badges=;color=;display-name=ann;emotes=;first-msg=0;id={id};room-id=51883159;\
         reply-parent-display-name={name};reply-parent-msg-body={};reply-parent-msg-id=p1;\
         reply-parent-user-id=1;reply-parent-user-login=someone;tmi-sent-ts=1700000000001;\
         user-id=9 :ann!ann@ann.tmi.twitch.tv PRIVMSG #forsen :{text}",
        to.replace(' ', "\\s")
    )
}
/// A `/me` by `ann` in `#forsen`: `text`.
fn acted(id: &str, text: &str) -> String {
    format!(
        "@badge-info=;badges=;color=;display-name=ann;emotes=;first-msg=0;id={id};room-id=51883159;\
         tmi-sent-ts=1700000000002;user-id=9 :ann!ann@ann.tmi.twitch.tv PRIVMSG #forsen \
         :\u{1}ACTION {text}\u{1}"
    )
}

/// The rows of the list that are messages, on show or kept around, from the top.
fn messages_of(view: &ChatView) -> Vec<Row> {
    rows_of(view)
        .into_iter()
        .filter(|row| row.has_css_class("message"))
        .collect()
}

#[test]
fn classic_keeps_the_name_and_the_time_over_each_message() {
    on_desktop(|| {
        let mut settings = styled(MessageStyle::Classic, 10);
        settings.show_timestamps = false;
        let shown = Shown::new(settings);
        let view = shown.view("forsen");
        shown.add("forsen", 1, 4, 0);
        shown.settle();

        let rows = messages_of(&view);
        assert_eq!(rows.len(), 4);
        for row in &rows {
            // The style sheet knows the row by its class.
            assert!(
                row.has_css_class("classic") && !row.has_css_class("modern"),
                "{row:?}"
            );
            // As in Modern: the name over the text, the body under the header,
            // and the message as it was sent.
            assert!(row.name().is_visible());
            assert_eq!(row.body().label().text(), "hello");
            assert_eq!(row.body().parent(), Some(row.clone().upcast()));
        }
        // The time stands where the setting puts it, here out of sight.
        assert!(rows.iter().all(|row| !row.time().is_visible()));
        shown
            .core
            .update_settings(|settings| settings.show_timestamps = true);
        shown.settle();
        assert!(messages_of(&view).iter().all(|row| row.time().is_visible()));
        // The list carries the class too, for the room it keeps around its rows.
        assert!(view.list().has_css_class("classic"));
        assert!(view.list().has_css_class("chat-list"));
    });
}

#[test]
fn compact_puts_the_name_in_front_of_the_message() {
    on_desktop(|| {
        // The setting for the time is on: Compact has no time all the same.
        let shown = Shown::new(styled(MessageStyle::Compact, 10));
        let view = shown.view("forsen");
        shown.add("forsen", 1, 3, 0);
        shown.hears(&[&subscribed("n1", "hi there")]);
        shown.settle();

        let rows = rows_of(&view);
        let messages: Vec<_> = rows
            .iter()
            .filter(|row| row.has_css_class("message"))
            .collect();
        assert_eq!(messages.len(), 3, "the message rows on show");
        for row in &messages {
            assert!(row.has_css_class("compact"), "{row:?}");
            // No time and no name of its own: the body is in the header, after
            // the badges, taking the rest of the line, and starts with the name.
            assert!(!row.time().is_visible());
            assert!(!row.name().is_visible());
            assert_eq!(row.body().parent(), Some(row.header().upcast()));
            assert_eq!(row.body().label().text(), "SomeName: hello");
            assert!(row.body().hexpands());
        }
        // A notice keeps its lines: the system text in the header and what the
        // user sent under it, starting with the name as any message does; the
        // time is nowhere.
        let note = rows
            .iter()
            .find(|row| row.has_css_class("note"))
            .expect("the notice");
        assert!(note.has_css_class("compact") && note.has_css_class("sub"));
        assert_eq!(note.body().parent(), Some(note.clone().upcast()));
        assert_eq!(note.body().label().text(), "Fan: hi there");
        assert!(!note.time().is_visible());
        assert!(view.list().has_css_class("compact"));

        // The rows follow a change of the style on the spot: the body moves
        // back under the header, and the name and the time return. The row
        // reads from the top: the header, the line about a reply, the body. A
        // row that showed Compact has that line first, and the body, coming
        // back into the row, must not land over the header.
        shown.core.update_settings(|settings| {
            settings.message_style = MessageStyle::Modern;
            settings.show_timestamps = true;
        });
        shown.settle();
        for row in rows_of(&view) {
            assert!(
                row.has_css_class("modern") && !row.has_css_class("compact"),
                "{row:?}"
            );
            assert_eq!(
                children_of(row.upcast_ref()),
                vec![
                    row.header().upcast::<gtk::Widget>(),
                    row.reply().upcast::<gtk::Widget>(),
                    row.body().upcast::<gtk::Widget>(),
                ],
                "the row's children, from the top"
            );
            assert!(!row.body().hexpands());
        }
        for row in messages_of(&view) {
            assert!(row.name().is_visible() && row.time().is_visible());
            assert_eq!(row.body().label().text(), "hello");
        }
        assert!(messages_of(&view)[0].time().is_visible());
        assert!(view.list().has_css_class("modern"));

        // And back once more.
        shown
            .core
            .update_settings(|settings| settings.message_style = MessageStyle::Compact);
        shown.settle();
        for row in messages_of(&view) {
            assert!(row.has_css_class("compact"));
            assert_eq!(row.body().parent(), Some(row.header().upcast()));
            assert_eq!(row.body().label().text(), "SomeName: hello");
            assert!(!row.time().is_visible() && !row.name().is_visible());
        }
        assert!(view.list().has_css_class("compact"));

        // A `/me` has its name in its text already: it takes the header's line
        // all the same, with no name of its own over it.
        shown.hears(&[&acted("a1", "waves")]);
        shown.settle();
        let action = row_of(&view, "a1");
        assert!(action.has_css_class("action") && action.has_css_class("compact"));
        assert!(!action.name().is_visible() && !action.time().is_visible());
        assert_eq!(action.body().parent(), Some(action.header().upcast()));
        assert_eq!(action.body().label().text(), "ann waves");
    });
}

/// The line about what a message replies to stands over the message in every
/// style: under the line with the name where there is one, and first where the
/// name is in the message itself.
#[test]
fn the_line_about_a_reply_stays_over_the_message() {
    on_desktop(|| {
        for style in [
            MessageStyle::Compact,
            MessageStyle::Classic,
            MessageStyle::Modern,
        ] {
            let shown = Shown::new(styled(style, 10));
            let view = shown.view("forsen");
            shown.add("forsen", 1, 1, 0);
            shown.hears(&[&replying("r1", "Forsen", "hello there", "hi again")]);
            shown.settle();

            let row = row_of(&view, "r1");
            let (reply, header, body) = (row.reply(), row.header(), row.body());
            assert!(reply.is_visible());
            assert_eq!(reply.text(), "replying to Forsen");
            assert_eq!(reply.tooltip_text().as_deref(), Some("hello there"));
            assert_eq!(reply.parent(), Some(row.clone().upcast()), "{style:?}");
            let inline = style.inline();
            assert_eq!(
                reply.prev_sibling().as_ref() == Some(header.upcast_ref::<gtk::Widget>()),
                !inline,
                "{style:?}: under the header with the name, or first"
            );
            if inline {
                assert!(reply.prev_sibling().is_none(), "{style:?}: nothing over it");
            } else {
                // The message comes after it, in the row.
                assert_eq!(body.prev_sibling(), Some(reply.upcast()), "{style:?}");
            }
        }
    });
}

/// What the window last drew, read back: `rgba` per pixel, `stride` bytes to a
/// row of them, and the margin a window's frame keeps around its content. Taken
/// in the moment after a frame is painted (in GTK 4.20 a `WidgetPaintable`
/// holds nothing in between) and at the frame's own size, so nothing is scaled.
struct Frame {
    pixels: Vec<u8>,
    stride: usize,
    margin: i32,
}

impl Frame {
    /// The window's last frame. With `ADMIRAL_SHOTS` naming a directory, the
    /// frame is kept there as `name.png` to look at.
    fn of(shown: &Shown, name: &str) -> Frame {
        let window = shown.window.clone();
        let paintable = gtk::WidgetPaintable::new(Some(&window));
        // The software renderer, as the one GTK paints with where there is no
        // EGL (an Xvfb has none). It is realized once, for all it has to take.
        let surface = window.surface().expect("a shown window has a surface");
        let renderer = gsk::CairoRenderer::new();
        renderer
            .realize(Some(&surface))
            .expect("the renderer is realized");
        let taken = Rc::new(RefCell::new(None));
        let clock = window
            .frame_clock()
            .expect("a shown window has a frame clock");
        let handler = clock.connect_after_paint(glib::clone!(
            #[strong]
            taken,
            #[strong]
            renderer,
            #[weak]
            paintable,
            move |_| {
                let mut taken = taken.borrow_mut();
                if taken.is_some() {
                    return;
                }
                let snapshot = gtk::Snapshot::new();
                let (width, height) = (paintable.intrinsic_width(), paintable.intrinsic_height());
                paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
                *taken = snapshot
                    .to_node()
                    .map(|node| renderer.render_texture(&node, None));
            }
        ));
        window.queue_draw();
        for _ in 0..10 {
            if taken.borrow().is_some() {
                break;
            }
            spin(&shown.context, FRAMES);
        }
        glib::signal_handler_disconnect(&clock, handler);
        renderer.unrealize();
        let texture = taken.borrow_mut().take().expect("a frame was painted");
        if let Some(directory) = std::env::var_os("ADMIRAL_SHOTS") {
            let _ = std::fs::create_dir_all(&directory);
            let path = PathBuf::from(directory).join(format!("{name}.png"));
            texture.save_to_png(path).expect("the frame as a png");
        }
        let mut downloader = gdk::TextureDownloader::new(&texture);
        downloader.set_format(gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = downloader.download_bytes();
        let pixels = bytes.to_vec();
        let margin = (texture.width() - window.width()) / 2;
        Frame {
            pixels,
            stride,
            margin,
        }
    }

    /// The colour at `(x, y)` of the window's content.
    fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        let at = (y + self.margin) as usize * self.stride + (x + self.margin) as usize * 4;
        self.pixels[at..at + 4].try_into().expect("rgba")
    }

    /// The colour behind each message on show, a little in from the row's left
    /// edge, where only the row's own background stands.
    fn tints(&self, window: &MainWindow, view: &ChatView) -> Vec<[u8; 4]> {
        self.stripes(window, view)
            .into_iter()
            .map(|(_, tint)| tint)
            .collect()
    }

    /// Each message on show with the colour behind it, from the top. Only the
    /// rows wholly in view count: the first on show may be cut at the top, and
    /// over the last 60px of the list stands the toast about the channel list,
    /// which the core of a test cannot save.
    fn stripes(&self, window: &MainWindow, view: &ChatView) -> Vec<(String, [u8; 4])> {
        let list = view
            .list()
            .compute_bounds(window)
            .expect("inside the window");
        let top = f64::from(list.y()) + 0.5;
        let clear = f64::from(list.y() + list.height()) - 60.0;
        messages_of(view)
            .into_iter()
            .filter(|row| row.is_mapped())
            .filter_map(|row| {
                let bounds = row.compute_bounds(window).expect("inside the window");
                let (y, bottom) = (
                    f64::from(bounds.y()),
                    f64::from(bounds.y() + bounds.height()),
                );
                (top <= y && bottom <= clear).then(|| {
                    let tint = self.pixel(
                        bounds.x() as i32 + 4,
                        (bounds.y() + bounds.height() / 2.0) as i32,
                    );
                    let id = row
                        .line()
                        .and_then(|line| line.message_id())
                        .unwrap_or_default();
                    (id, tint)
                })
            })
            .collect()
    }
}

#[test]
fn every_second_row_is_tinted_as_the_row_darkening_says() {
    on_desktop(|| {
        // (style, darkening in percent, whether a row differs from the next)
        let cases = [
            (MessageStyle::Classic, 10, true),
            (MessageStyle::Classic, 0, false),
            (MessageStyle::Compact, 10, true),
            (MessageStyle::Modern, 10, false),
        ];
        let mut at_10 = None;
        for (style, darkening, alternates) in cases {
            crate::ui::style::set_row_darkening(darkening);
            // Tall enough for the chat to stay unscrolled to the end: the rows
            // keep their places then, and the toast about the channel list
            // (kept nowhere, in a test) stays clear of them.
            let shown = Shown::sized(styled(style, darkening), 600, 700);
            let view = shown.view("forsen");
            shown.add("forsen", 1, 4, 0);
            shown.settle();
            let frame = Frame::of(
                &shown,
                &format!("{}-{}", style.label().to_lowercase(), darkening),
            );
            let tints = frame.tints(&shown.window, &view);
            let [first, second, third, ..] = tints[..] else {
                panic!("four messages on show: {tints:?}")
            };
            assert_eq!(
                first != second,
                alternates,
                "{style:?} at {darkening}%: {first:?} then {second:?}"
            );
            assert_eq!(first, third, "rows of one parity share a tint: {tints:?}");
            if (style, darkening) == (MessageStyle::Classic, 10) {
                at_10 = Some(first);
            }
            // The tint is the message's, which its row says with a class,
            // whatever its place among the widgets the list has made.
            for row in messages_of(&view) {
                assert_eq!(
                    row.has_css_class("shaded"),
                    row.line().unwrap().is_shaded(),
                    "{row:?}"
                );
            }
        }

        // The tint follows its setting while the chat is on show.
        let shown = Shown::sized(styled(MessageStyle::Classic, 10), 600, 700);
        let view = shown.view("forsen");
        shown.add("forsen", 1, 4, 0);
        shown.settle();
        shown
            .core
            .update_settings(|settings| settings.row_darkening = 40);
        shown.settle();
        let frame = Frame::of(&shown, "classic-40");
        let tints = frame.tints(&shown.window, &view);
        assert_ne!(Some(tints[0]), at_10, "the rows took the new darkening");
    });
}

/// The tint of a row is its message's. It stays the same while messages
/// arrive, the oldest leave and the reader scrolls — however the list makes
/// and reuses its rows — and only a message taken out of the middle makes the
/// ones after it trade places.
#[test]
fn a_message_keeps_its_tint_while_the_chat_moves_on() {
    on_desktop(|| {
        crate::ui::style::set_row_darkening(10);
        let mut settings = styled(MessageStyle::Compact, 10);
        // The oldest 50 go once the chat is 150 long: plenty stays, so that
        // the messages on show are on show still.
        settings.message_cap = 100;
        let shown = Shown::sized(settings, 600, 700);
        let view = shown.view("forsen");
        let alternates =
            |stripes: &[(String, [u8; 4])]| stripes.windows(2).all(|pair| pair[0].1 != pair[1].1);
        let tint_of = |stripes: &[(String, [u8; 4])], id: &str| {
            stripes
                .iter()
                .find(|(found, _)| found == id)
                .map(|(_, tint)| *tint)
        };

        // A window full and more, at its end.
        shown.add("forsen", 0, 145, 0);
        shown.settle();
        let frame = Frame::of(&shown, "compact-long");
        let before = frame.stripes(&shown.window, &view);
        assert!(before.len() > 10, "{before:?}");
        assert!(alternates(&before), "{before:?}");

        // Five more, the last of which takes the oldest 50 away. The window
        // follows the newest, and the rows coming in are its own: the messages
        // that stay on show keep their tints.
        shown.add("forsen", 145, 5, 0);
        shown.settle();
        assert_eq!(
            shown
                .core
                .model("forsen")
                .line(0)
                .and_then(|line| line.message_id())
                .as_deref(),
            Some("m50")
        );
        let frame = Frame::of(&shown, "compact-longer");
        let after = frame.stripes(&shown.window, &view);
        assert!(alternates(&after), "{after:?}");
        let stayed: Vec<_> = after
            .iter()
            .filter(|(id, _)| tint_of(&before, id).is_some())
            .collect();
        assert!(
            stayed.len() >= 10,
            "messages on show before and after: {before:?} then {after:?}"
        );
        for (id, tint) in stayed {
            assert_eq!(
                Some(*tint),
                tint_of(&before, id),
                "{id} keeps its tint: {before:?} then {after:?}"
            );
        }

        // Up five rows, as the reader would: the rows coming into view are
        // made for messages that were out of it.
        // A row's height, taken from one that is on show: a row the list only
        // keeps around is not laid out.
        let step = f64::from(
            messages_of(&view)
                .into_iter()
                .find(|row| row.is_mapped())
                .expect("a message on show")
                .height(),
        );
        assert!(step > 0.0, "the row is laid out: {step}");
        let value = view.scrolled_window().vadjustment().value();
        scroll(&shown, &view, value - 5.0 * step);
        let frame = Frame::of(&shown, "compact-scrolled");
        let scrolled = frame.stripes(&shown.window, &view);
        assert!(alternates(&scrolled), "{scrolled:?}");
        assert!(
            scrolled.iter().any(|(id, _)| tint_of(&after, id).is_none()),
            "rows came into view: {after:?} then {scrolled:?}"
        );
        for (id, tint) in &scrolled {
            if let Some(was) = tint_of(&after, id) {
                assert_eq!(
                    *tint, was,
                    "{id} keeps its tint: {after:?} then {scrolled:?}"
                );
            }
        }

        // A moderator's deletion takes one out of the middle of the view: the
        // messages above it keep their tints, the ones below trade, and it
        // still reads every other one.
        shown
            .core
            .update_settings(|settings| settings.show_deleted = false);
        let gone = "m130";
        assert!(tint_of(&scrolled, gone).is_some(), "{gone} is on show");
        shown.hears(&[&format!(
            "@login=someone;room-id=51883159;target-msg-id={gone};tmi-sent-ts=1700000000003 \
             :tmi.twitch.tv CLEARMSG #forsen :hello"
        )]);
        shown.settle();
        let frame = Frame::of(&shown, "compact-deleted");
        let deleted = frame.stripes(&shown.window, &view);
        assert!(alternates(&deleted), "{deleted:?}");
        for (id, tint) in &deleted {
            if let Some(was) = tint_of(&scrolled, id) {
                let above = id.as_str() < gone;
                assert_eq!(
                    *tint == was,
                    above,
                    "{id} {} its tint: {scrolled:?} then {deleted:?}",
                    if above { "keeps" } else { "trades" }
                );
            }
        }
        assert!(deleted.len() >= scrolled.len() - 2);
    });
}

/// Classic and Compact are boxy: a row lies against the next and against the
/// edges of the list, with nothing of the list's own background in between.
#[test]
fn the_rows_of_a_stripe_style_lie_against_each_other() {
    on_desktop(|| {
        crate::ui::style::set_row_darkening(10);
        for style in [MessageStyle::Classic, MessageStyle::Compact] {
            let shown = Shown::sized(styled(style, 10), 600, 700);
            let view = shown.view("forsen");
            shown.add("forsen", 1, 2, 0);
            shown.settle();
            let frame = Frame::of(&shown, &format!("{}-boxy", style.label().to_lowercase()));
            let rows = messages_of(&view);
            let bounds = |row: &Row| {
                row.compute_bounds(&shown.window)
                    .expect("inside the window")
            };
            let (first, second) = (bounds(&rows[0]), bounds(&rows[1]));
            // The left and the right pixel column of the rows, from the top of
            // the first to the bottom of the second; the one pixel where the
            // two meet is left out of it.
            let (left, right) = (
                first.x().round() as i32,
                (first.x() + first.width()).round() as i32 - 1,
            );
            let (top, meet, bottom) = (
                first.y().round() as i32,
                second.y().round() as i32,
                (second.y() + second.height()).round() as i32 - 1,
            );
            let column = |x: i32| {
                (top..=bottom)
                    .filter(|&y| y != meet)
                    .map(|y| frame.pixel(x, y))
                    .collect::<Vec<_>>()
            };
            // The tint of each row, as read where only the row itself stands.
            let (first_tint, second_tint) = (
                frame.pixel(left + 4, top + 2),
                frame.pixel(left + 4, bottom - 2),
            );
            assert_ne!(first_tint, second_tint, "{style:?}");
            for x in [left, right] {
                let column = column(x);
                assert!(
                    column
                        .iter()
                        .all(|pixel| *pixel == first_tint || *pixel == second_tint),
                    "{style:?} at x = {x}: {column:?}"
                );
            }
        }
    });
}

/// The settings dialog's combobox for the message style, and under it the row
/// for the darkening, which only the styles with alternating rows can use.
#[test]
fn the_settings_dialog_chooses_the_message_style() {
    on_desktop(|| {
        let shown = Shown::new(Settings::default());
        let view = shown.view("forsen");
        shown.add("forsen", 1, 2, 0);
        let _ = gtk::prelude::WidgetExt::activate_action(&shown.window, "win.settings", None);
        let dialog = wait_dialog(&shown, true).expect("the settings present");
        let rows = preference_rows(dialog.upcast_ref::<gtk::Widget>());
        let row = |title: &str| {
            rows.iter()
                .find(|row| row.title() == title)
                .unwrap_or_else(|| panic!("a row titled {title}"))
        };
        let combo = row("Message style")
            .downcast_ref::<adw::ComboRow>()
            .expect("a combobox");
        assert_eq!(combo.selected(), 0);
        let (timestamps, darkening) = (row("Show timestamps"), row("Row darkening"));
        // Modern has no alternating rows: the darkening is dimmed.
        assert!(
            timestamps.is_sensitive() && !darkening.is_sensitive(),
            "in Modern"
        );

        // Classic: the darkening is to be set, and the rows follow at once.
        combo.set_selected(1);
        shown.settle();
        assert_eq!(shown.core.settings().message_style, MessageStyle::Classic);
        assert!(
            darkening.is_sensitive() && timestamps.is_sensitive(),
            "in Classic"
        );
        assert!(
            messages_of(&view)
                .iter()
                .all(|row| row.has_css_class("classic"))
        );

        // Compact: the time has no place, so its row is dimmed.
        combo.set_selected(2);
        shown.settle();
        assert_eq!(shown.core.settings().message_style, MessageStyle::Compact);
        assert!(
            darkening.is_sensitive() && !timestamps.is_sensitive(),
            "in Compact"
        );
        assert!(
            messages_of(&view)
                .iter()
                .all(|row| row.has_css_class("compact"))
        );
        dialog.force_close();
    });
}

/// The preference rows under a widget, whatever nests in between.
fn preference_rows(root: &gtk::Widget) -> Vec<adw::PreferencesRow> {
    fn walk(widget: &gtk::Widget, found: &mut Vec<adw::PreferencesRow>) {
        let children = widget.observe_children();
        for index in 0..children.n_items() {
            if let Some(child) = children.item(index).and_downcast::<gtk::Widget>() {
                if let Ok(row) = child.clone().downcast::<adw::PreferencesRow>() {
                    found.push(row);
                }
                walk(&child, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, &mut found);
    found
}
