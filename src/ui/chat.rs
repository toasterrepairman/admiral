//! The chat of one channel: where the channel is named, the state of its
//! connection, and its messages in a list that follows the newest one while the
//! reader is at the bottom and stays put otherwise.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use chrono::{Local, NaiveDate};
use glib::clone;
use gtk::gdk;
use gtk::glib;
use gtk::subclass::prelude::*;
use gtk::gio;

use super::Built;
use super::completion::Completion;
use super::favorites::set_star_icon;
use super::model::{LineModel, Sectioned};
use super::row::Row;
use crate::signal::connect;
use crate::config::login;
use crate::connection::State;
use crate::core::AppCore;
use crate::line::Line;

/// How long after the last scroll event scrolling counts as the user's. A scroll
/// the app makes itself never does.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// How many follow attempts in a row must agree that the end is in view before
/// the following rests.
const CONFIRMED: u32 = 2;

/// How many follow attempts that do not reach the end are tried before the
/// following gives up, so one that never gets there does not spin for ever.
const TRIES: u32 = 8;

glib::wrapper! {
    /// The chat of one channel.
    pub struct ChatView(ObjectSubclass<ChatImp>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Orientable, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

#[derive(Default)]
pub struct ChatImp {
    core: RefCell<Option<AppCore>>,
    /// The channel shown, as a login; `None` while the page is empty.
    channel: RefCell<Option<String>>,
    completion: RefCell<Option<Rc<Completion>>>,
    /// The tab page the view is on, for its attention mark.
    page: RefCell<glib::WeakRef<adw::TabPage>>,

    // ---- Where the list is scrolled --------------------------------------------------------
    /// The reader is at the bottom, so the list follows the newest message.
    following: Cell<bool>,
    /// Messages that came while the reader was away from the bottom.
    unread: Cell<u32>,
    /// A scroll to the end is waiting for the next frame.
    pending: Cell<bool>,
    /// Follow attempts in a row that saw the end, and follow attempts that did
    /// not reach it; see `follow`.
    tries: Cell<u32>,
    strikes: Cell<u32>,
    /// Another model is being shown: what it says meanwhile is not new.
    binding: Cell<bool>,
    /// The user is scrolling: the list must not follow.
    scrolling: Cell<bool>,
    /// Scrollbar buttons held down.
    holds: Cell<u32>,
    settle: RefCell<Option<glib::SourceId>>,
    /// The day the date headers were named for.
    day: Cell<Option<NaiveDate>>,

    entry: OnceCell<gtk::Entry>,
    star: OnceCell<gtk::ToggleButton>,
    modes: OnceCell<gtk::Label>,
    button: OnceCell<gtk::Button>,
    spinner: OnceCell<gtk::Spinner>,
    button_label: OnceCell<gtk::Label>,
    banner: OnceCell<adw::Banner>,
    stack: OnceCell<gtk::Stack>,
    selection: OnceCell<gtk::SingleSelection>,
    /// The model of the selection: the messages, in day sections.
    shown: RefCell<Option<Sectioned>>,
    list: OnceCell<gtk::ListView>,
    scrolled: OnceCell<gtk::ScrolledWindow>,
    idle: OnceCell<adw::StatusPage>,
    connecting: OnceCell<adw::StatusPage>,
    failed: OnceCell<adw::StatusPage>,
    retry: OnceCell<gtk::Button>,
    pill: OnceCell<gtk::Revealer>,
    pill_button: OnceCell<gtk::Button>,
    pill_label: OnceCell<gtk::Label>,
    /// The handlers on the model, undone when another takes its place.
    watched: RefCell<Vec<(glib::Object, glib::SignalHandlerId)>>,
}

#[glib::object_subclass]
impl ObjectSubclass for ChatImp {
    const NAME: &'static str = "AdmiralChatView";
    type Type = ChatView;
    type ParentType = gtk::Box;

    fn class_init(klass: &mut Self::Class) {
        klass.set_css_name("channel");
    }
}

impl ObjectImpl for ChatImp {
    fn constructed(&self) {
        self.parent_constructed();
        let obj = self.obj();
        obj.set_orientation(gtk::Orientation::Vertical);
        obj.build();
    }

    fn signals() -> &'static [glib::subclass::Signal] {
        static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> = std::sync::OnceLock::new();
        SIGNALS.get_or_init(|| {
            vec![glib::subclass::Signal::builder("open-channel")
                .param_types([String::static_type()])
                .build()]
        })
    }

    fn properties() -> &'static [glib::ParamSpec] {
        static PROPERTIES: std::sync::OnceLock<Vec<glib::ParamSpec>> = std::sync::OnceLock::new();
        PROPERTIES.get_or_init(|| {
            vec![glib::ParamSpecString::builder("channel")
                .nick("Channel")
                .blurb("The channel shown, as a login; empty while the page is empty")
                .read_only()
                .build()]
        })
    }

    fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
        match pspec.name() {
            "channel" => self.channel.borrow().as_deref().unwrap_or("").to_value(),
            _ => unimplemented!("property {}", pspec.name()),
        }
    }
    fn dispose(&self) {
        if let Some(source) = self.settle.borrow_mut().take() {
            source.remove();
        }
        for (object, handler) in self.watched.borrow_mut().drain(..) {
            glib::signal_handler_disconnect(&object, handler);
        }
    }

}

impl gtk::subclass::box_::BoxImpl for ChatImp {}

impl WidgetImpl for ChatImp {}

impl ChatView {
    pub fn new(core: &AppCore) -> Self {
        let view: ChatView = glib::Object::new();
        view.imp().core.replace(Some(core.clone()));
        view.wire(core);
        view.refresh();
        view
    }

    /// The channel shown, as a login; `None` while the page is empty.
    pub fn login(&self) -> Option<String> {
        self.imp().channel.borrow().clone()
    }

    /// Shows `channel`, from its newest message. The view does not join it: the
    /// window does, once the view says so through `open-channel`.
    pub fn set_channel(&self, channel: &str) {
        let imp = self.imp();
        let login = login(channel);
        let Some(core) = imp.core.borrow().clone() else {
            return;
        };
        imp.binding.set(true);
        imp.entry.built().set_text(&login);
        let model = core.model(&login);
        let shown = Sectioned::new(&model);
        imp.selection.built().set_model(Some(&shown));
        *imp.shown.borrow_mut() = Some(shown);
        self.watch(&model);
        *imp.channel.borrow_mut() = Some(login);
        imp.following.set(true);
        imp.unread.set(0);
        imp.binding.set(false);
        self.refresh_pill();
        self.refresh_star();
        self.refresh();
        self.follow_later();
        self.notify("channel");
    }

    /// The reader named another channel for this page; the window opens it.
    pub fn connect_open_channel<F: Fn(&Self, &str) + 'static>(&self, handle: F) -> glib::SignalHandlerId {
        connect(self, "open-channel", move |view: &Self, channel: String| {
            handle(view, &channel)
        })
    }

    /// Puts the keyboard focus on the channel field.
    pub fn focus_entry(&self) {
        self.imp().entry.built().grab_focus();
    }

    /// The tab page the view is on; it asks for attention when messages arrive
    /// while another tab is in front.
    pub fn set_page(&self, page: Option<&adw::TabPage>) {
        let imp = self.imp();
        // The page owns the view, so the view only knows the page weakly.
        imp.page.borrow_mut().set(page);
        let Some(page) = page.cloned() else {
            return;
        };
        let view = self.clone();
        page.connect_selected_notify(clone!(#[weak] view, #[upgrade_or] return, move |page| {
            if page.is_selected() {
                page.set_needs_attention(false);
                if view.imp().following.get() {
                    view.follow_later();
                }
            }
        }));
    }

    /// Stars the channel, or stops starring it.
    pub fn toggle_star(&self) {
        let star = self.imp().star.built();
        if star.is_sensitive() {
            star.emit_clicked();
        }
    }

    // ---- Building ---------------------------------------------------------------------------

    /// The widgets. What needs the core is connected in `wire`.
    fn build(&self) {
        let imp = self.imp();

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bar.add_css_class("channel-bar");

        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("Channel"));
        entry.set_tooltip_text(Some("Type a channel and press Enter"));
        entry.set_input_hints(gtk::InputHints::LOWERCASE | gtk::InputHints::NO_EMOJI);

        let star = gtk::ToggleButton::new();
        star.set_has_frame(false);
        star.set_valign(gtk::Align::Center);

        let modes = gtk::Label::new(None);
        modes.add_css_class("modes");
        modes.set_valign(gtk::Align::Center);
        modes.set_tooltip_text(Some("What Twitch asks of chatters here"));

        let spinner = gtk::Spinner::builder().spinning(true).visible(false).build();
        let label = gtk::Label::new(Some("Connect"));
        // Wide enough for "Disconnect": the button keeps its size when it changes.
        label.set_width_chars(10);
        let inside = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        inside.append(&spinner);
        inside.append(&label);
        let button = gtk::Button::builder().child(&inside).valign(gtk::Align::Center).build();

        bar.append(&entry);
        bar.append(&star);
        bar.append(&modes);
        bar.append(&button);

        let banner = adw::Banner::builder().revealed(false).build();
        banner.set_button_label(None::<&str>);

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::None)
            .hexpand(true)
            .vexpand(true)
            .build();

        // The messages.
        let selection = gtk::SingleSelection::new(Some(gio::ListStore::new::<Line>()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        selection.set_selected(gtk::INVALID_LIST_POSITION);

        let factory = gtk::SignalListItemFactory::new();
        let view = self.clone();
        factory.connect_setup(clone!(#[weak] view, #[upgrade_or] return, move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a list item");
            let Some(core) = view.imp().core.borrow().clone() else {
                return;
            };
            let row = Row::new(&core);
            item.set_child(Some(&row));
            item.set_selectable(false);
            item.set_activatable(false);
        }));
        let view = self.clone();
        factory.connect_bind(clone!(#[weak] view, #[upgrade_or] return, move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(row), Some(line)) = (
                item.child().and_downcast::<Row>(),
                item.item().and_downcast::<Line>(),
            ) else {
                return;
            };
            let channel = view.imp().channel.borrow().clone().unwrap_or_default();
            row.bind(&channel, &line);
        }));
        factory.connect_unbind(|_, item| {
            if let Some(row) = item
                .downcast_ref::<gtk::ListItem>()
                .and_then(|item| item.child())
                .and_downcast::<Row>()
            {
                row.unbind();
            }
        });

        // The day a message belongs to, before the first message of the day.
        let headers = gtk::SignalListItemFactory::new();
        headers.connect_setup(|_, item| {
            let header = item.downcast_ref::<gtk::ListHeader>().expect("a list header");
            let label = gtk::Label::new(None);
            label.add_css_class("date-header");
            label.set_xalign(0.0);
            header.set_child(Some(&label));
        });
        headers.connect_bind(|_, item| {
            let Some(header) = item.downcast_ref::<gtk::ListHeader>() else {
                return;
            };
            let text = header
                .item()
                .and_downcast::<Line>()
                .map(|line| day(line.date(), Local::now().date_naive()));
            if let Some(label) = header.child().and_downcast::<gtk::Label>() {
                label.set_text(text.as_deref().unwrap_or_default());
            }
        });

        let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
        list.add_css_class("chat-list");
        list.set_header_factory(Some(&headers));
        // The channel field keeps the keyboard; the list is read and scrolled.
        list.set_focusable(false);
        list.set_single_click_activate(false);

        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_child(Some(&list));
        scrolled.set_vexpand(true);

        // What stands in for the list.
        let idle = adw::StatusPage::builder()
            .icon_name("network-wired-symbolic")
            .build();
        let connecting = adw::StatusPage::builder()
            .icon_name("content-loading-symbolic")
            .build();
        connecting.set_child(Some(&gtk::Spinner::builder().spinning(true).build()));
        let failed = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .build();
        let retry = gtk::Button::with_label("Retry");
        retry.add_css_class("suggested-action");
        retry.set_halign(gtk::Align::Center);
        failed.set_child(Some(&retry));
        stack.add_named(&scrolled, Some("chat"));
        stack.add_named(&idle, Some("idle"));
        stack.add_named(&connecting, Some("connecting"));
        stack.add_named(&failed, Some("failed"));

        // The way back to the newest messages.
        let pill_label = gtk::Label::new(Some("New messages"));
        let pill = gtk::Button::builder().child(&pill_label).build();
        pill.add_css_class("osd");
        pill.add_css_class("pill");
        let revealer = gtk::Revealer::builder()
            .valign(gtk::Align::End)
            .halign(gtk::Align::Center)
            .margin_bottom(12)
            .transition_type(gtk::RevealerTransitionType::Crossfade)
            .visible(false)
            .build();
        revealer.set_child(Some(&pill));
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&stack));
        overlay.add_overlay(&revealer);
        overlay.set_clip_overlay(&revealer, false);

        self.append(&bar);
        self.append(&banner);
        self.append(&overlay);

        imp.entry.set(entry).expect("set once");
        imp.star.set(star).expect("set once");
        imp.modes.set(modes).expect("set once");
        imp.button.set(button).expect("set once");
        imp.spinner.set(spinner).expect("set once");
        imp.button_label.set(label).expect("set once");
        imp.banner.set(banner).expect("set once");
        imp.stack.set(stack).expect("set once");
        imp.selection.set(selection).expect("set once");
        imp.list.set(list).expect("set once");
        imp.scrolled.set(scrolled).expect("set once");
        imp.idle.set(idle).expect("set once");
        imp.connecting.set(connecting).expect("set once");
        imp.failed.set(failed).expect("set once");
        imp.retry.set(retry).expect("set once");
        imp.pill.set(revealer).expect("set once");
        imp.pill_button.set(pill).expect("set once");
        imp.pill_label.set(pill_label).expect("set once");
    }

    /// Connects what needs the core.
    fn wire(&self, core: &AppCore) {
        let imp = self.imp();
        let entry = imp.entry.built();

        let view = self.clone();
        let completion = Completion::new(
            core,
            entry,
            clone!(#[weak] view, #[upgrade_or] return, move |channel: &str| {
                view.open(channel);
            }),
        );
        *imp.completion.borrow_mut() = Some(completion);
        entry.connect_activate(clone!(#[weak] view, #[upgrade_or] return, move |_| view.activate()));

        // Page up and page down scroll the chat from the channel field.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(clone!(
            #[weak]
            view,
            #[upgrade_or] return glib::Propagation::Proceed,
            move |_, key, _, _| {
                let scroll = match key {
                    gdk::Key::Page_Up => gtk::ScrollType::PageUp,
                    gdk::Key::Page_Down => gtk::ScrollType::PageDown,
                    _ => return glib::Propagation::Proceed,
                };
                view.user_scrolled();
                view.imp().scrolled.built().emit_scroll_child(scroll, false);
                glib::Propagation::Stop
            }
        ));
        entry.add_controller(keys);

        imp.star.built().connect_toggled(clone!(#[weak] view, #[upgrade_or] return, move |button| {
            view.starred(button.is_active());
        }));
        imp.button.built().connect_clicked(clone!(#[weak] view, #[upgrade_or] return, move |_| view.button()));
        imp.banner.built().connect_button_clicked(clone!(#[weak] view, #[upgrade_or] return, move |_| view.retry()));
        imp.retry.built().connect_clicked(clone!(#[weak] view, #[upgrade_or] return, move |_| view.retry()));
        imp.pill_button.built().connect_clicked(clone!(#[weak] view, #[upgrade_or] return, move |_| {
            view.imp().following.set(true);
            view.follow_later();
        }));

        core.connect_channel_changed(clone!(#[weak] view, #[upgrade_or] return, move |_, login: &str| {
            if view.imp().channel.borrow().as_deref() == Some(login) {
                view.refresh();
            }
        }));
        core.connect_favorites_changed(clone!(#[weak] view, #[upgrade_or] return, move |_| view.refresh_star()));

        // Where the list is scrolled. The adjustment says when it moved; whether
        // that was the reader is known from what the reader does to it.
        let scrolled = imp.scrolled.built();
        let adjustment = scrolled.vadjustment();
        adjustment.connect_value_changed(clone!(#[weak] view, #[upgrade_or] return, move |_| view.scrolled()));
        adjustment.connect_upper_notify(clone!(#[weak] view, #[upgrade_or] return, move |_| view.resized()));
        adjustment.connect_page_size_notify(clone!(#[weak] view, #[upgrade_or] return, move |_| view.resized()));

        // A wheel or a touchpad anywhere over the chat. Seen first, as the view
        // is above the scrolled window.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        wheel.connect_scroll(clone!(#[weak] view, #[upgrade_or] return glib::Propagation::Proceed, move |_, _, _| {
            view.user_scrolled();
            glib::Propagation::Proceed
        }));
        self.add_controller(wheel);

        // The scrollbar's trough and buttons.
        let drag = gtk::EventControllerLegacy::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        drag.connect_event(clone!(#[weak] view, #[upgrade_or] return glib::Propagation::Proceed, move |_, event| {
            view.scrollbar(event);
            glib::Propagation::Proceed
        }));
        scrolled.vscrollbar().add_controller(drag);
    }

    // ---- The channel field and the buttons ------------------------------------------------

    fn open(&self, channel: &str) {
        self.emit_by_name::<()>("open-channel", &[&channel.to_owned()]);
    }

    /// Enter in the field: a channel is opened.
    fn activate(&self) {
        let imp = self.imp();
        let text = imp.completion.borrow().as_ref().map_or_else(
            || login(&imp.entry.built().text()),
            |completion| completion.take(),
        );
        if text.is_empty() {
            return;
        }
        imp.entry.built().set_text(&text);
        imp.entry.built().set_position(-1);
        self.open(&text);
        // The field names the channel of its own page, whatever was opened.
        let channel = self.login();
        imp.entry.built().set_text(channel.as_deref().unwrap_or_default());
    }

    /// The Connect or Disconnect button.
    fn button(&self) {
        let imp = self.imp();
        let typed = login(&imp.entry.built().text());
        let channel = self.login();
        if !typed.is_empty() && channel.as_deref() != Some(typed.as_str()) {
            // Another channel is in the field: that one is opened.
            self.activate();
            return;
        }
        let Some(login) = channel else {
            return;
        };
        let joined = matches!(
            imp.core.borrow().as_ref().map(|core| core.state(&login)),
            Some(State::Connected)
        );
        if joined {
            if let Some(core) = imp.core.borrow().as_ref() {
                core.part(&login);
            }
        } else {
            self.open(&login);
        }
    }

    /// A retry: the channel is asked for again.
    fn retry(&self) {
        if let Some(login) = self.login() {
            self.open(&login);
        }
    }

    fn starred(&self, starred: bool) {
        let imp = self.imp();
        let channel = self
            .login()
            .unwrap_or_else(|| login(&imp.entry.built().text()));
        if !channel.is_empty() {
            if let Some(core) = imp.core.borrow().clone() {
                core.set_starred(&channel, starred);
            }
        }
    }

    fn refresh_star(&self) {
        let imp = self.imp();
        let star = imp.star.built();
        let channel = self.login();
        star.set_sensitive(channel.is_some());
        let Some(login) = channel else {
            return;
        };
        let starred = imp
            .core
            .borrow()
            .as_ref()
            .is_some_and(|core| core.is_starred(&login));
        set_star_icon(star, &login, starred);
    }

    // ---- What the page shows ---------------------------------------------------------------

    /// The state of the channel: which page is in front, the banner, the buttons.
    fn refresh(&self) {
        let imp = self.imp();
        let core = imp.core.borrow().clone();
        let channel = self.login();
        let (state, modes) = match (&core, &channel) {
            (Some(core), Some(login)) => (core.state(login), core.modes(login).summary()),
            _ => (State::Disconnected, String::new()),
        };
        let lines = imp.selection.built().n_items() > 0;
        let name = channel
            .as_deref()
            .map_or("Twitch".to_owned(), |login| format!("#{login}"));
        let busy = matches!(state, State::Connecting | State::Reconnecting);

        let page = match (&state, lines) {
            (State::Connecting | State::Reconnecting, false) => "connecting",
            (State::Failed(_), false) => "failed",
            (_, false) => "idle",
            (_, true) => "chat",
        };
        match page {
            "connecting" => {
                let status = imp.connecting.built();
                status.set_title(&format!("Connecting to {name}"));
                status.set_description(Some("The chat appears as soon as Twitch answers."));
            }
            "failed" => {
                let State::Failed(reason) = &state else {
                    unreachable!("the failed page needs a reason");
                };
                let status = imp.failed.built();
                status.set_title(&format!("Could not join {name}"));
                status.set_description(Some(reason));
            }
            "idle" => {
                let status = imp.idle.built();
                let (title, description) = match (&channel, &state) {
                    (None, _) => ("Open a channel".to_owned(), "Type a channel name above and press Enter."),
                    (Some(_), State::Disconnected) => (format!("Disconnected from {name}"), "Connect to see the chat."),
                    _ => (format!("Connected to {name}"), "Nothing was said yet."),
                };
                status.set_title(&title);
                status.set_description(Some(description));
            }
            _ => {}
        }
        imp.stack.built().set_visible_child_name(page);

        let banner = imp.banner.built();
        match (&state, lines) {
            (State::Reconnecting, true) => {
                banner.set_title("Reconnecting to Twitch\u{2026}");
                banner.set_button_label(None::<&str>);
                banner.set_revealed(true);
            }
            (State::Failed(reason), true) => {
                banner.set_title(reason);
                banner.set_button_label(Some("Retry"));
                banner.set_revealed(true);
            }
            _ => banner.set_revealed(false),
        }

        imp.spinner.built().set_visible(busy);
        let button = imp.button.built();
        button.set_sensitive(channel.is_some() && !busy);
        let joined = matches!(state, State::Connected);
        imp.button_label.built().set_label(if joined { "Disconnect" } else { "Connect" });
        button.set_css_classes(if joined { &[] } else { &["suggested-action"] });
        button.set_tooltip_text(Some(if joined {
            "Leave the channel; its messages stay"
        } else {
            "Join the channel"
        }));

        imp.modes.built().set_text(&modes);
        imp.modes.built().set_visible(!modes.is_empty());
    }

    // ---- Where the list is scrolled ---------------------------------------------------------

    /// Follows the model, instead of whichever it followed.
    fn watch(&self, model: &LineModel) {
        let imp = self.imp();
        for (object, handler) in imp.watched.borrow_mut().drain(..) {
            glib::signal_handler_disconnect(&object, handler);
        }
        let view = self.clone();
        let handler = model.connect_items_changed(clone!(
            #[weak]
            view,
            #[upgrade_or] return,
            move |model, position, removed, added| {
                view.lines_changed(model, position, removed, added);
            }
        ));
        imp.watched
            .borrow_mut()
            .push((model.upcast_ref::<glib::Object>().clone(), handler));
    }

    /// Messages came or went.
    fn lines_changed(&self, model: &LineModel, position: u32, removed: u32, added: u32) {
        let imp = self.imp();
        if imp.binding.get() {
            return;
        }
        let appended = removed == 0 && added > 0 && position + added == model.n_items();
        if appended {
            if imp.following.get() {
                self.follow_later();
            } else {
                imp.unread.set(imp.unread.get().saturating_add(added));
                self.refresh_pill();
            }
            self.attention();
            self.new_day();
        } else if imp.following.get() {
            self.follow_later();
        }
        // The page depends on whether there are messages.
        self.refresh();
    }

    /// A message of a new day: the headers that say "Today" and "Yesterday" are
    /// out of date, and are built again once this change is through.
    fn new_day(&self) {
        let imp = self.imp();
        let today = Local::now().date_naive();
        if imp.day.replace(Some(today)) == Some(today) {
            return;
        }
        let Some(shown) = imp.shown.borrow().clone() else {
            return;
        };
        glib::idle_add_local_once(move || shown.resection(0));
    }

    /// Scrolls to the newest message on the next frame, once, whatever asked.
    fn follow_later(&self) {
        let imp = self.imp();
        if imp.pending.replace(true) {
            return;
        }
        self.add_tick_callback(|view, _| {
            view.imp().pending.set(false);
            view.follow();
            glib::ControlFlow::Break
        });
    }

    fn follow(&self) {
        let imp = self.imp();
        let Some(last) = imp.selection.built().n_items().checked_sub(1) else {
            return;
        };
        // `scroll_to` lands on the next allocation, and the list may still be
        // settling under it: an append, a trim from the cap, an emote of another
        // height. No attempt is believed on its own; the following rests once
        // attempts in a row agree that the end is in view, and gives up after a
        // few that never get there.
        if self.at_end() {
            let seen = imp.tries.replace(0) + 1;
            imp.strikes.set(0);
            if seen >= CONFIRMED {
                imp.unread.set(0);
                self.refresh_pill();
            } else {
                imp.tries.set(seen);
                self.follow_later();
            }
        } else {
            imp.tries.set(0);
            if imp.strikes.replace(imp.strikes.get() + 1) + 1 <= TRIES {
                imp.list.built().scroll_to(last, gtk::ListScrollFlags::NONE, None);
                self.follow_later();
            } else {
                imp.strikes.set(0);
            }
        }
    }

    /// The list moved.
    fn scrolled(&self) {
        let imp = self.imp();
        if imp.binding.get() {
            return;
        }
        if self.at_end() {
            imp.following.set(true);
            imp.unread.set(0);
            self.refresh_pill();
        } else if imp.scrolling.get() {
            imp.following.set(false);
        }
    }

    /// The list grew or the window changed size: the bottom is elsewhere.
    fn resized(&self) {
        if self.imp().following.get() {
            self.follow_later();
        }
    }

    /// The reader scrolled the list.
    pub(crate) fn user_scrolled(&self) {
        let imp = self.imp();
        imp.scrolling.set(true);
        if let Some(old) = imp.settle.borrow_mut().take() {
            old.remove();
        }
        let view = self.clone();
        let source = glib::timeout_add_local_once(SETTLE, clone!(#[weak] view, #[upgrade_or] return, move || {
            view.scroll_settled();
        }));
        *imp.settle.borrow_mut() = Some(source);
    }

    fn scroll_settled(&self) {
        let imp = self.imp();
        *imp.settle.borrow_mut() = None;
        if imp.holds.get() == 0 {
            imp.scrolling.set(false);
        }
    }

    /// A press or a release on the scrollbar.
    fn scrollbar(&self, event: &gdk::Event) {
        let imp = self.imp();
        match event.event_type() {
            gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => {
                imp.holds.set(imp.holds.get() + 1);
                self.user_scrolled();
            }
            gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd | gdk::EventType::TouchCancel => {
                imp.holds.set(imp.holds.get().saturating_sub(1));
                self.user_scrolled();
            }
            _ => {}
        }
    }

    /// Whether the newest message is in view.
    pub(crate) fn at_end(&self) -> bool {
        let adjustment = self.imp().scrolled.built().vadjustment();
        adjustment.upper() - adjustment.page_size() - adjustment.value() <= 1.0
    }

    fn refresh_pill(&self) {
        let imp = self.imp();
        let unread = imp.unread.get();
        let pill = imp.pill.built();
        pill.set_reveal_child(unread > 0);
        pill.set_visible(unread > 0);
        imp.pill_label.built().set_text(&if unread == 1 {
            "1 new message".to_owned()
        } else {
            format!("{unread} new messages")
        });
    }

    /// A message came to a tab that is not in front.
    fn attention(&self) {
        let imp = self.imp();
        let page = imp.page.borrow().upgrade();
        if let Some(page) = page.filter(|page| !page.is_selected()) {
            page.set_needs_attention(true);
        }
    }
}

/// What the tests look at.
#[cfg(test)]
impl ChatView {
    pub(crate) fn is_following(&self) -> bool {
        self.imp().following.get()
    }

    pub(crate) fn unread_count(&self) -> u32 {
        self.imp().unread.get()
    }

    pub(crate) fn list(&self) -> gtk::ListView {
        self.imp().list.built().clone()
    }

    pub(crate) fn scrolled_window(&self) -> gtk::ScrolledWindow {
        self.imp().scrolled.built().clone()
    }

    pub(crate) fn entry(&self) -> gtk::Entry {
        self.imp().entry.built().clone()
    }

    /// What the way back to the newest messages says; `None` while it is away.
    pub(crate) fn pill_text(&self) -> Option<String> {
        let imp = self.imp();
        imp.pill.built().is_visible().then(|| imp.pill_label.built().text().to_string())
    }

    /// As if the reader pressed the way back.
    pub(crate) fn press_pill(&self) {
        self.imp().pill_button.built().emit_clicked();
    }

    /// Lets the next message look like the first after a day went by, as after
    /// a night the system slept through.
    pub(crate) fn headers_named_for(&self, day: NaiveDate) {
        self.imp().day.set(Some(day));
    }
}

/// What the header of a day says.
pub(super) fn day(date: NaiveDate, today: NaiveDate) -> String {
    if date == today {
        "Today".to_owned()
    } else if Some(date) == today.pred_opt() {
        "Yesterday".to_owned()
    } else {
        date.format("%A %-d %B %Y").to_string()
    }
}
