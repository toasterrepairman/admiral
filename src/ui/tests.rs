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
use crate::config::{ConfigDir, Favorites, Settings};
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
        let shown = Shown::sized(Settings::default(), 600, 700);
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
        // The channel field has its keys.
        assert!(
            controllers(&view.entry())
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
/// completion offers the favourites while typing, and the dialogs present over
/// the window and close again.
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
        let (_, xqc) = shown.shown_in("xqc").expect("the new tab");

        // Starred, the channel is a favourite, and is offered while typing.
        let _ = gtk::prelude::WidgetExt::activate_action(&shown.window, "win.toggle-starred", None);
        shown.settle();
        assert!(
            shown.core.is_starred("xqc"),
            "the front tab's channel is starred"
        );
        let _ = xqc.entry().set_text("xq");
        shown.settle();
        assert!(popover_shown(&xqc), "the completion offers the favourite");
        let _ = xqc.entry().set_text("");
        shown.settle();

        // The dialogs present over the window, one after another, and close.
        // Presentation and closing are animated, so both wait for their moment.
        for name in ["settings", "shortcuts", "about"] {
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

/// Whether a popover on the view is up.
fn popover_shown(view: &ChatView) -> bool {
    fn walk(widget: &gtk::Widget, up: &mut bool) {
        if let Some(popover) = widget.downcast_ref::<gtk::Popover>() {
            *up |= popover.is_visible();
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            walk(&next, up);
            child = next.next_sibling();
        }
    }
    let mut up = false;
    walk(view.upcast_ref(), &mut up);
    up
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
