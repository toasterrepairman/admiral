//! The application's core: the settings and favourites, the connection and what
//! comes over it, the emote lists, the message models and the image store.
//!
//! Everything here runs on one main loop: the one current on the thread that
//! makes the core, which owns it for as long as the core is used. The runtime threads reach it only
//! through [`Post`], which hands over batches in main-loop callbacks. The widgets
//! keep no state of their own that the core does not know: they ask, and the core
//! tells them through its signals.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use glib::clone;
use glib::subclass::Signal;
use glib::subclass::prelude::*;
use glib::{JoinHandle, MainContext};
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;

use crate::config::{ConfigDir, Favorites, Settings, login};
use crate::connection::{Channels, Connection, Event, Filters, Modes, Post, State, ToMain, Update};
use crate::emotes::fetch::Fetched;
use crate::emotes::{ChannelEmotes, Emote, EmoteSet};
use crate::line::Line;
use crate::signal::connect;
use crate::ui::animated::AnimationClock;
use crate::ui::content::{Bodies, Parts, build};
use crate::ui::images::{ImageOptions, ImageStore};
use crate::ui::model::LineModel;

/// Decoded emote images are dropped past this, least recently shown first.
const DECODED_BUDGET: usize = 96 << 20;
/// Fetched files are kept past that up to this, so scrolling back costs a decode
/// and no request.
const ENCODED_BUDGET: usize = 64 << 20;
/// How often the emote lists of the open channels are asked for again.
const REFRESH: Duration = Duration::from_secs(15 * 60);
/// Settings and the session are written this long after the last change.
const SAVE_DELAY: Duration = Duration::from_millis(800);

glib::wrapper! {
    /// What the whole application shares. Main loop only.
    pub struct AppCore(ObjectSubclass<CoreImp>);
}

/// The third-party emotes everyone can use.
#[derive(Default)]
struct Globals {
    sets: Vec<Arc<EmoteSet>>,
    /// A provider could not be reached; worth asking again.
    failed: bool,
}

/// The third-party emote lists of one channel, by its numeric id.
struct ChannelSets {
    id: String,
    own: Vec<Arc<EmoteSet>>,
    failed: bool,
    /// Everything that can be matched here, once the lists have arrived.
    map: Option<Rc<ChannelEmotes>>,
}

impl ChannelSets {
    fn new(id: String) -> Self {
        ChannelSets {
            id,
            own: Vec::new(),
            failed: false,
            map: None,
        }
    }

    /// Puts the channel's sets and the globals together in the order they win.
    fn rebuild(&mut self, login: &str, globals: &[Arc<EmoteSet>]) {
        self.map = Some(Rc::new(ChannelEmotes::new(
            self.id.clone(),
            login.to_owned(),
            self.own.clone(),
            globals,
        )));
    }
}

/// What is waiting while the core is busy with a batch: more batches, or the
/// join timer.
enum Work {
    Batch(Vec<ToMain>),
    Tick,
}

pub struct CoreImp {
    context: MainContext,
    config: RefCell<ConfigDir>,
    settings: RefCell<Settings>,
    favorites: RefCell<Favorites>,
    /// What went wrong reading the files; the window shows it once.
    problems: RefCell<Vec<String>>,
    connection: RefCell<Option<Connection>>,
    channels: RefCell<Channels>,
    clock: AnimationClock,
    images: OnceLock<ImageStore>,
    globals: RefCell<Globals>,
    /// By login.
    sets: RefCell<HashMap<String, ChannelSets>>,
    models: RefCell<HashMap<String, Rc<LineModel>>>,
    /// The state of each channel and the generation it was decided in.
    states: RefCell<HashMap<String, (u64, State)>>,
    modes: RefCell<HashMap<String, Modes>>,
    /// Bumped whenever what a row shows may have changed: settings, theme,
    /// scale, emote lists, images.
    generation: Cell<u64>,
    scale: Cell<i32>,
    dark: Cell<bool>,
    /// The system's text size as a factor of the default (`gtk-xft-dpi` / 96).
    text_scale: Cell<f64>,
    /// True while a batch is being handled: a step may ask for something that is
    /// answered at once, and that answer waits in `queued`.
    busy: Cell<bool>,
    queued: RefCell<VecDeque<Work>>,
    /// Armed for the moment the first waiting join runs out of time.
    deadline: RefCell<Option<JoinHandle<()>>>,
    /// The repeating emote list refresh, and the delayed file save.
    refresh: RefCell<Option<JoinHandle<()>>>,
    save: RefCell<Option<JoinHandle<()>>>,
}

impl Default for CoreImp {
    fn default() -> Self {
        CoreImp {
            context: MainContext::ref_thread_default(),
            config: RefCell::new(ConfigDir::at("")),
            settings: RefCell::new(Settings::default()),
            favorites: RefCell::new(Favorites::default()),
            problems: RefCell::new(Vec::new()),
            connection: RefCell::new(None),
            channels: RefCell::new(Channels::new()),
            clock: AnimationClock::default(),
            images: OnceLock::new(),
            globals: RefCell::new(Globals::default()),
            sets: RefCell::new(HashMap::new()),
            models: RefCell::new(HashMap::new()),
            states: RefCell::new(HashMap::new()),
            modes: RefCell::new(HashMap::new()),
            generation: Cell::new(0),
            scale: Cell::new(1),
            dark: Cell::new(false),
            text_scale: Cell::new(1.0),
            busy: Cell::new(false),
            queued: RefCell::new(VecDeque::new()),
            deadline: RefCell::new(None),
            refresh: RefCell::new(None),
            save: RefCell::new(None),
        }
    }
}

#[glib::object_subclass]
impl ObjectSubclass for CoreImp {
    const NAME: &'static str = "AdmiralAppCore";
    type Type = AppCore;
}

impl ObjectImpl for CoreImp {
    fn signals() -> &'static [Signal] {
        static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
        SIGNALS.get_or_init(|| {
            vec![
                // What a row shows may have changed: bind again.
                Signal::builder("rebind").build(),
                // The state or the chat modes of a channel changed.
                Signal::builder("channel-changed")
                    .param_types([String::static_type()])
                    .build(),
                Signal::builder("favorites-changed").build(),
                // The settings dialog changed something.
                Signal::builder("settings-changed").build(),
                // A short message for the user, shown as a toast.
                Signal::builder("toast")
                    .param_types([String::static_type()])
                    .build(),
            ]
        })
    }
}

/// Runs `then` once on the core's loop, `delay` from now. The `timeout_add_local`
/// family always adds to the default loop and gives up when another thread holds
/// that, so it is no use for a core made on a loop of its own.
fn later(context: &MainContext, delay: Duration, then: impl FnOnce() + 'static) -> JoinHandle<()> {
    context.spawn_local(async move {
        glib::timeout_future(delay).await;
        then();
    })
}

impl AppCore {
    /// The core over files already read. `settings` is as the dialog allows it.
    pub fn new(
        config: ConfigDir,
        settings: Settings,
        favorites: Favorites,
        problems: Vec<String>,
    ) -> Self {
        let core: AppCore = glib::Object::new();
        let imp = core.imp();
        *imp.config.borrow_mut() = config;
        *imp.settings.borrow_mut() = settings;
        *imp.favorites.borrow_mut() = favorites;
        *imp.problems.borrow_mut() = problems;
        imp.clock.set_enabled(imp.settings.borrow().animations);
        core.apply_filters();
        let images = ImageStore::new(
            imp.clock.clone(),
            DECODED_BUDGET,
            ENCODED_BUDGET,
            Box::new(clone!(
                #[weak]
                core,
                move |url: String| core.load(url)
            )),
            Box::new(clone!(
                #[weak]
                core,
                move |url: String, bytes: Arc<[u8]>| core.decode(url, bytes)
            )),
            Box::new(clone!(
                #[weak]
                core,
                move || core.changed()
            )),
        );
        let _ = imp.images.set(images);
        core
    }

    pub fn settings(&self) -> Settings {
        self.imp().settings.borrow().clone()
    }

    /// What went wrong reading the configuration files.
    pub fn problems(&self) -> Vec<String> {
        self.imp().problems.borrow().clone()
    }

    // ---- What the core says ---------------------------------------------------------------

    /// A row shows something else: it binds its message again.
    pub fn connect_rebind<F: Fn(&Self) + 'static>(&self, handle: F) -> glib::SignalHandlerId {
        connect(self, "rebind", move |core: &Self, ()| handle(core))
    }

    /// The state of a channel's connection changed, or what Twitch asks of its chatters there.
    pub fn connect_channel_changed<F: Fn(&Self, &str) + 'static>(
        &self,
        handle: F,
    ) -> glib::SignalHandlerId {
        connect(
            self,
            "channel-changed",
            move |core: &Self, login: String| handle(core, &login),
        )
    }

    /// A channel was starred, or a star was taken away.
    pub fn connect_favorites_changed<F: Fn(&Self) + 'static>(
        &self,
        handle: F,
    ) -> glib::SignalHandlerId {
        connect(self, "favorites-changed", move |core: &Self, ()| {
            handle(core)
        })
    }

    /// The text size, the emote size or what the rows show changed.
    pub fn connect_settings_changed<F: Fn(&Self) + 'static>(
        &self,
        handle: F,
    ) -> glib::SignalHandlerId {
        connect(self, "settings-changed", move |core: &Self, ()| {
            handle(core)
        })
    }

    /// A short message for the user.
    pub fn connect_toast<F: Fn(&Self, &str) + 'static>(&self, handle: F) -> glib::SignalHandlerId {
        connect(self, "toast", move |core: &Self, text: String| {
            handle(core, &text)
        })
    }

    // ---- Connection -----------------------------------------------------------------------

    /// Starts the connection: to Twitch, or to the replay of `replay` instead.
    /// With `offline`, nothing is asked of the network.
    pub fn attach(&self, replay: Option<PathBuf>, offline: bool) -> std::io::Result<()> {
        let imp = self.imp();
        let post = Post::new(&imp.context);
        let core = self.clone();
        Post::set_sink(clone!(
            #[weak]
            core,
            move |batch: Vec<ToMain>| core.ingest(batch)
        ));
        let connection = match replay {
            Some(path) => Connection::replay(post, offline, path)?,
            None => Connection::live(post, offline)?,
        };
        *imp.connection.borrow_mut() = Some(connection);
        self.fetch(None);
        let context = imp.context.clone();
        let core = self.downgrade();
        *imp.refresh.borrow_mut() = Some(context.spawn_local(async move {
            loop {
                glib::timeout_future(REFRESH).await;
                let Some(core) = core.upgrade() else { return };
                core.refresh_lists();
            }
        }));
        Ok(())
    }

    /// Stops everything without waiting for it.
    pub fn shutdown(&self) {
        let imp = self.imp();
        for source in [&imp.deadline, &imp.refresh, &imp.save] {
            if let Some(source) = source.borrow_mut().take() {
                source.abort();
            }
        }
        self.save_now();
        if let Some(connection) = imp.connection.borrow_mut().take() {
            connection.shutdown();
        }
    }

    /// Asks to join a channel. Whether Twitch agrees shows in the channel's state.
    pub fn join(&self, channel: &str) {
        let login = login(channel);
        if login.is_empty() {
            return;
        }
        let (updates, asked) = {
            let mut channels = self.imp().channels.borrow_mut();
            let updates = channels.join(&login, Instant::now());
            // Only a name the session took goes to the connection: a name that is
            // not a login failed before it could be asked. The states the page
            // sees are applied below, so they cannot answer here yet.
            (updates, channels.state(&login) == Some(&State::Connecting))
        };
        if asked {
            if let Some(connection) = self.imp().connection.borrow().as_ref() {
                connection.join(&login);
            }
        }
        // The channel list completes from every channel opened so far.
        let favorites = {
            let mut favorites = self.favorites();
            favorites.visit(&login);
            favorites
        };
        if favorites != *self.imp().favorites.borrow() {
            self.store_favorites(favorites);
        }
        for update in updates {
            self.apply(update);
        }
        self.arm_deadline();
    }

    /// Leaves a channel; its tab and its messages stay.
    pub fn part(&self, login: &str) {
        let updates = self.imp().channels.borrow_mut().part(login);
        if let Some(connection) = self.imp().connection.borrow().as_ref() {
            connection.part(login);
        }
        for update in updates {
            self.apply(update);
        }
        self.arm_deadline();
    }

    /// Forgets a channel whose tab closed: it is left, and everything kept for it
    /// is dropped.
    pub fn close(&self, login: &str) {
        self.part(login);
        let imp = self.imp();
        imp.channels.borrow_mut().forget(login);
        imp.models.borrow_mut().remove(login);
        imp.sets.borrow_mut().remove(login);
        imp.states.borrow_mut().remove(login);
        imp.modes.borrow_mut().remove(login);
        self.arm_deadline();
    }

    pub fn state(&self, login: &str) -> State {
        self.imp()
            .states
            .borrow()
            .get(login)
            .map_or(State::Disconnected, |(_, state)| state.clone())
    }

    /// What the server asks of chatters in a channel; empty when chat is free.
    pub fn modes(&self, login: &str) -> Modes {
        self.imp()
            .modes
            .borrow()
            .get(login)
            .copied()
            .unwrap_or_default()
    }

    /// The messages of a channel, created on first use.
    pub fn model(&self, login: &str) -> Rc<LineModel> {
        let imp = self.imp();
        if let Some(model) = imp.models.borrow().get(login) {
            return Rc::clone(model);
        }
        let cap = imp.settings.borrow().message_cap;
        let model = Rc::new(LineModel::new(cap));
        imp.models
            .borrow_mut()
            .insert(login.to_owned(), Rc::clone(&model));
        model
    }

    // ---- What comes over the connection ---------------------------------------------------

    /// A batch from the runtime. May be called from inside a step: the batch waits then.
    pub fn ingest(&self, batch: Vec<ToMain>) {
        self.pump(Work::Batch(batch));
    }

    /// The join timer ran out: a join that waited long enough has failed.
    fn tick(&self) {
        self.pump(Work::Tick);
    }

    fn pump(&self, work: Work) {
        let imp = self.imp();
        if imp.busy.get() {
            imp.queued.borrow_mut().push_back(work);
            return;
        }
        imp.busy.set(true);
        let mut work = work;
        loop {
            self.step(work);
            let next = imp.queued.borrow_mut().pop_front();
            match next {
                Some(found) => work = found,
                None => break,
            }
        }
        imp.busy.set(false);
        self.arm_deadline();
    }

    /// Handles one batch: the images and emote lists in it directly, the messages
    /// through the state machine, and what that decided.
    fn step(&self, work: Work) {
        let mut events = Vec::new();
        match work {
            Work::Tick => events.push(Event::Tick(Instant::now())),
            Work::Batch(batch) => {
                for message in batch {
                    match message {
                        ToMain::Message(message) => events.push(Event::Message(message)),
                        ToMain::Link(link) => events.push(Event::Link(link, Instant::now())),
                        ToMain::Fetched { url, bytes } => self.images().fetched(&url, bytes),
                        ToMain::Decoded { url, decoded } => self.images().decoded(&url, decoded),
                        ToMain::Emotes { channel, fetched } => {
                            self.lists_arrived(channel, &fetched)
                        }
                    }
                }
            }
        }
        let updates = {
            let mut channels = self.imp().channels.borrow_mut();
            let mut updates = Vec::new();
            for event in events {
                updates.extend(channels.handle(event));
            }
            updates
        };
        for update in updates {
            self.apply(update);
        }
    }

    /// What the state machine decided; applied to the models and told to the widgets.
    fn apply(&self, update: Update) {
        let imp = self.imp();
        match update {
            Update::State {
                login,
                generation,
                state,
            } => {
                imp.states
                    .borrow_mut()
                    .insert(login.clone(), (generation, state));
                self.emit_by_name::<()>("channel-changed", &[&login]);
            }
            Update::Id { login, id } => {
                let known = {
                    let mut sets = imp.sets.borrow_mut();
                    match sets.get(&login) {
                        Some(found) if found.id == id => true,
                        _ => {
                            sets.insert(login.clone(), ChannelSets::new(id.clone()));
                            false
                        }
                    }
                };
                if !known {
                    self.fetch(Some(id));
                }
            }
            Update::Modes { login, modes } => {
                imp.modes.borrow_mut().insert(login.clone(), modes);
                self.emit_by_name::<()>("channel-changed", &[&login]);
            }
            Update::Lines { login, lines } => {
                let model = self.model(&login);
                for line in lines {
                    model.push(line);
                }
            }
            Update::Deleted { login, id } => {
                let keep = imp.settings.borrow().show_deleted;
                if let Some(model) = imp.models.borrow().get(&login).cloned() {
                    model.mark_deleted(&id, keep);
                }
            }
            Update::Error { text } => self.toast(text),
        }
    }

    /// Emote lists arrived: the globals, or the sets of the channel with the id.
    fn lists_arrived(&self, channel: Option<String>, fetched: &Fetched) {
        let imp = self.imp();
        let mut changed = false;
        match channel {
            None => {
                {
                    let mut globals = imp.globals.borrow_mut();
                    globals.sets = fetched.sets.clone();
                    globals.failed = fetched.failed;
                }
                let globals = imp.globals.borrow();
                for (login, set) in imp.sets.borrow_mut().iter_mut() {
                    set.rebuild(login, &globals.sets);
                    changed = true;
                }
            }
            Some(id) => {
                let globals = imp.globals.borrow();
                for (login, set) in imp.sets.borrow_mut().iter_mut() {
                    if set.id == id {
                        set.own = fetched.sets.clone();
                        set.failed = fetched.failed;
                        set.rebuild(login, &globals.sets);
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.changed();
        }
    }

    /// Asks for emote lists: a channel's by numeric id, or the globals.
    fn fetch(&self, channel: Option<String>) {
        if let Some(connection) = self.imp().connection.borrow().as_ref() {
            connection.fetch_emotes(channel);
        }
    }

    /// Every `REFRESH`: the lists of the open channels, and the globals when a
    /// provider was down.
    fn refresh_lists(&self) {
        let imp = self.imp();
        let ids: Vec<String> = imp
            .sets
            .borrow()
            .iter()
            .filter(|(login, _)| imp.models.borrow().contains_key(*login))
            .map(|(_, set)| set.id.clone())
            .collect();
        let globals_failed = imp.globals.borrow().failed;
        if globals_failed {
            self.fetch(None);
        }
        for id in ids {
            self.fetch(Some(id));
        }
    }

    /// Arms one timer for the moment the first waiting join runs out of time.
    fn arm_deadline(&self) {
        let imp = self.imp();
        if let Some(old) = imp.deadline.borrow_mut().take() {
            old.abort();
        }
        let Some(deadline) = imp.channels.borrow().next_deadline() else {
            return;
        };
        let delay = deadline.saturating_duration_since(Instant::now());
        let context = imp.context.clone();
        let core = self.downgrade();
        *imp.deadline.borrow_mut() = Some(later(&context, delay, move || {
            if let Some(core) = core.upgrade() {
                core.tick();
            }
        }));
    }

    // ---- What the rows show ---------------------------------------------------------------

    pub fn generation(&self) -> u64 {
        self.imp().generation.get()
    }

    /// What a row shows of a message of `channel`, built on first use and again
    /// after every `rebind`.
    pub fn bodies(&self, channel: &str, line: &Line) -> Rc<Bodies> {
        let generation = self.generation();
        if let Some(found) = line.cached(generation) {
            return found;
        }
        let imp = self.imp();
        let map = self.emote_map(channel);
        let settings = imp.settings.borrow();
        let parts = Parts {
            emotes: map.as_deref(),
            images: self.images(),
            options: self.image_options(),
            dark: imp.dark.get(),
            // The Compact style starts the message with the name.
            inline_name: settings.message_style.inline(),
        };
        drop(settings);
        let bodies = Rc::new(build(&line.data(), &parts));
        line.cache(generation, Rc::clone(&bodies));
        bodies
    }

    /// The third-party emotes that can appear in a channel, when their lists are in.
    pub fn emote_map(&self, channel: &str) -> Option<Rc<ChannelEmotes>> {
        self.imp()
            .sets
            .borrow()
            .get(channel)
            .and_then(|set| set.map.clone())
    }

    pub fn image_options(&self) -> ImageOptions {
        let imp = self.imp();
        let settings = imp.settings.borrow();
        ImageOptions {
            scale: imp.scale.get(),
            dark: imp.dark.get(),
            animated: settings.animations,
            emote_size: emote_size(settings.emote_size, imp.text_scale.get()),
        }
    }

    /// The image of an emote, or of a stack of emotes, as rows show them now;
    /// `None` for an emote without a file. A row holds what it gets only while
    /// it is on show, so the store can drop what nobody looks at.
    pub fn place(&self, emotes: &[Emote]) -> Option<gdk::Paintable> {
        self.images()
            .place(emotes, self.image_options())
            .map(|placed| placed.paintable)
    }

    /// How many emote images are held outside the store, which is to be only
    /// what the rows on show draw. For the tests.
    #[cfg(test)]
    pub(crate) fn lent_images(&self) -> usize {
        self.images().lent()
    }

    /// The URLs of the images held outside the store; for the tests.
    #[cfg(test)]
    pub(crate) fn lent_urls(&self) -> Vec<String> {
        self.images().lent_urls()
    }

    pub fn scale(&self) -> i32 {
        self.imp().scale.get()
    }

    /// Whether a dark theme is on.
    pub fn is_dark(&self) -> bool {
        self.imp().dark.get()
    }

    /// The window's scale factor, which picks the image files.
    pub fn set_scale(&self, scale: i32) {
        let scale = scale.max(1);
        if self.imp().scale.replace(scale) != scale {
            self.changed();
        }
    }

    /// The theme, which picks the Twitch variant of an emote and the text colours.
    pub fn set_dark(&self, dark: bool) {
        if self.imp().dark.replace(dark) != dark {
            self.changed();
        }
    }

    /// The system's text size as a factor of the default; emotes follow it.
    pub fn set_text_scale(&self, scale: f64) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        if (self.imp().text_scale.replace(scale) - scale).abs() > f64::EPSILON {
            self.changed();
        }
    }

    /// Bumps the generation: every row binds again, and what it shows is rebuilt.
    pub fn changed(&self) {
        self.imp().generation.set(self.generation() + 1);
        self.emit_by_name::<()>("rebind", &[]);
    }

    /// An image is wanted; the bytes come back as `ToMain::Fetched`.
    fn load(&self, url: String) {
        if let Some(connection) = self.imp().connection.borrow().as_ref() {
            connection.fetch_image(url);
        }
    }

    /// An image's bytes arrived; the decoding runs elsewhere and comes back.
    fn decode(&self, url: String, bytes: Arc<[u8]>) {
        if let Some(connection) = self.imp().connection.borrow().as_ref() {
            connection.decode(url, bytes);
        }
    }

    pub(crate) fn images(&self) -> &ImageStore {
        self.imp().images.get().expect("the store is made in `new`")
    }

    fn apply_filters(&self) {
        let settings = self.imp().settings.borrow();
        self.imp().channels.borrow_mut().set_filters(Filters {
            sub_notices: settings.show_sub_notices,
            raids: settings.show_raids,
            timeouts: settings.show_timeouts,
            notices: settings.show_notices,
        });
    }

    // ---- Settings -------------------------------------------------------------------------

    /// Changes the settings with `change`, clamps the result, saves it, and tells
    /// the widgets. What a row shows is rebuilt only when a setting it shows moved.
    pub fn update_settings(&self, change: impl FnOnce(&mut Settings)) {
        let imp = self.imp();
        let before = imp.settings.borrow().clone();
        let mut after = before.clone();
        change(&mut after);
        let after = after.clamped();
        if after == before {
            return;
        }
        // What follows is read before the new settings take the place of the old.
        let animated = before.animations != after.animations;
        let cap = (before.message_cap != after.message_cap).then_some(after.message_cap);
        let rows = row_setting_changed(&before, &after);
        *imp.settings.borrow_mut() = after;
        self.apply_filters();
        if animated {
            imp.clock.set_enabled(imp.settings.borrow().animations);
        }
        if let Some(cap) = cap {
            // Set apart: a model says so while its cap moves, and that may read the models.
            let models: Vec<_> = imp.models.borrow().values().cloned().collect();
            for model in models {
                model.set_cap(cap);
            }
        }
        if rows {
            self.changed();
        }
        self.emit_by_name::<()>("settings-changed", &[]);
        self.save_later();
    }

    /// Remembers the channels of the last run and the one in front.
    pub fn save_session(&self, session: Vec<String>, active: Option<String>) {
        {
            let mut settings = self.imp().settings.borrow_mut();
            settings.session = session;
            settings.active = active;
        }
        self.save_later();
    }

    fn save_later(&self) {
        let imp = self.imp();
        if let Some(old) = imp.save.borrow_mut().take() {
            old.abort();
        }
        let context = imp.context.clone();
        let core = self.downgrade();
        *imp.save.borrow_mut() = Some(later(&context, SAVE_DELAY, move || {
            if let Some(core) = core.upgrade() {
                core.save_now();
            }
        }));
    }

    /// Writes the settings now. Callers hold no borrow of anything the core keeps.
    fn save_now(&self) {
        let imp = self.imp();
        if let Some(old) = imp.save.borrow_mut().take() {
            old.abort();
        }
        let settings = imp.settings.borrow().clone();
        if let Err(error) = imp.config.borrow().save_settings(&settings) {
            self.toast(format!("Could not save the settings: {error}"));
        }
    }

    // ---- Favourites -----------------------------------------------------------------------

    pub fn favorites(&self) -> Favorites {
        self.imp().favorites.borrow().clone()
    }

    pub fn is_starred(&self, channel: &str) -> bool {
        self.imp().favorites.borrow().is_starred(channel)
    }

    /// Stars or unstars a channel.
    pub fn set_starred(&self, channel: &str, starred: bool) {
        let mut favorites = self.favorites();
        if favorites.set_starred(channel, starred) {
            self.store_favorites(favorites);
        }
    }

    fn store_favorites(&self, favorites: Favorites) {
        *self.imp().favorites.borrow_mut() = favorites.clone();
        if let Err(error) = self.imp().config.borrow().save_favorites(&favorites) {
            self.toast(format!("Could not save the channel list: {error}"));
        }
        self.emit_by_name::<()>("favorites-changed", &[]);
    }

    /// A short message for the user.
    pub fn toast(&self, text: impl Into<String>) {
        let text: String = text.into();
        self.emit_by_name::<()>("toast", &[&text]);
    }
}

/// What `gtk-xft-dpi` says for a text of the default size: 1024 per dpi.
const XFT_DPI: f64 = 96.0 * 1024.0;

/// The system's text size as a factor of the default one, from what
/// `gtk-xft-dpi` says. `-1` is what it says when the system says nothing.
pub(crate) fn text_scale(dpi: i32) -> f64 {
    let scale = f64::from(dpi) / XFT_DPI;
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// The height of an emote: the setting, times the system's text size.
fn emote_size(setting: i32, text_scale: f64) -> i32 {
    (f64::from(setting) * text_scale).round().clamp(8.0, 256.0) as i32
}

/// Whether a setting a row shows moved between `before` and `after`.
fn row_setting_changed(before: &Settings, after: &Settings) -> bool {
    before.font_scale != after.font_scale
        || before.emote_size != after.emote_size
        || before.show_timestamps != after.show_timestamps
        || before.clock_24h != after.clock_24h
        || before.show_badges != after.show_badges
        || before.message_style != after.message_style
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;
    use crate::connection::{LOGIN, Link, NOT_A_CHANNEL_NAME, parse};
    use crate::emotes::{Emote, Provider, Source};

    /// Runs `test` on a main context of its own: the tests run on several
    /// threads, and a context belongs to one thread at a time.
    fn alone(test: impl FnOnce()) {
        glib::MainContext::new()
            .with_thread_default(test)
            .expect("a context made here is held by nobody");
    }

    /// A core with `settings` whose saves go nowhere (`/dev/null` is not a
    /// directory), connected to a replay of a file that does not exist: nothing
    /// is asked of the network, and nothing is said until a test says it.
    fn core(settings: Settings) -> AppCore {
        let core = AppCore::new(
            ConfigDir::at("/dev/null/admiral"),
            settings,
            Favorites::default(),
            Vec::new(),
        );
        core.attach(Some(PathBuf::from("/dev/null/admiral-replay")), true)
            .expect("the runtime starts");
        core
    }

    /// Has the core hear `lines` as Twitch sends them.
    fn hears(core: &AppCore, lines: &[&str]) {
        let batch = lines
            .iter()
            .map(|line| {
                ToMain::Message(parse(line).unwrap_or_else(|| panic!("{line} is not a message")))
            })
            .collect();
        core.ingest(batch);
    }

    /// Joins `login`, and has Twitch confirm it with the echo of our `JOIN`.
    fn connected(core: &AppCore, login: &str) {
        core.join(login);
        core.ingest(vec![ToMain::Link(Link::Up)]);
        hears(
            core,
            &[&format!(
                ":{LOGIN}!{LOGIN}@{LOGIN}.tmi.twitch.tv JOIN #{login}"
            )],
        );
        assert_eq!(core.state(login), State::Connected);
    }

    /// A message `id` by `login` in `channel`, with the tags Twitch sends along.
    fn privmsg(channel: &str, id: &str, login: &str, text: &str) -> String {
        format!(
            "@badge-info=;badges=;color=;display-name={login};emotes=;first-msg=0;id={id};\
             room-id=51883159;tmi-sent-ts=1700000000000;user-id=9 :{login}!{login}@{login}.tmi.twitch.tv \
             PRIVMSG #{channel} :{text}"
        )
    }

    /// The ids of the messages in the model of `login`.
    fn ids(core: &AppCore, login: &str) -> Vec<String> {
        let model = core.model(login);
        (0..model.len() as u32)
            .filter_map(|position| model.line(position))
            .filter_map(|line| line.message_id().map(|id| id.to_string()))
            .collect()
    }

    #[test]
    fn emotes_follow_the_text_size_of_the_system() {
        assert_eq!(emote_size(28, 1.0), 28);
        assert_eq!(emote_size(28, 1.25), 35);
        // A system that says nothing about it is not a smaller text.
        assert_eq!(emote_size(28, text_scale(-1)), 28);
        assert_eq!(emote_size(28, text_scale(0)), 28);
        assert_eq!(text_scale(192 * 1024), 2.0);
        assert_eq!(emote_size(1000, 1.0), 256);
    }

    #[test]
    fn the_timers_of_a_core_wait_on_the_loop_it_was_made_on() {
        alone(|| {
            let core = core(Settings::default());
            core.join("forsen");
            // A join waits for Twitch only once there is a line to it.
            assert!(core.imp().deadline.borrow().is_none());
            core.ingest(vec![ToMain::Link(Link::Up)]);
            assert!(core.imp().deadline.borrow().is_some());
            // Nothing is written until a moment has passed on this loop.
            core.update_settings(|settings| settings.clock_24h = true);
            assert!(core.imp().save.borrow().is_some());
            let until = Instant::now() + Duration::from_secs(5);
            while core.imp().save.borrow().is_some() {
                assert!(Instant::now() < until, "the save timer never came due");
                core.imp().context.iteration(true);
            }
            assert!(core.imp().deadline.borrow().is_some());
            core.shutdown();
            assert!(core.imp().deadline.borrow().is_none());
            assert!(core.imp().refresh.borrow().is_none());
        });
    }

    #[test]
    fn a_setting_a_row_shows_rebinds_and_one_it_does_not_leaves_them() {
        alone(|| {
            let core = core(Settings::default());
            let rebinds = Rc::new(Cell::new(0));
            core.connect_rebind(clone!(
                #[strong]
                rebinds,
                move |_| rebinds.set(rebinds.get() + 1)
            ));
            core.update_settings(|settings| settings.animations = false);
            assert_eq!((rebinds.get(), core.settings().animations), (0, false));
            core.update_settings(|settings| settings.font_scale = 1.2);
            assert_eq!((rebinds.get(), core.settings().font_scale), (1, 1.2));
            // Out of range: clamped to what the dialog allows.
            core.update_settings(|settings| settings.font_scale = 99.0);
            assert_eq!((rebinds.get(), core.settings().font_scale), (2, 3.0));
            // The style a row lays out in is one it shows. How dark the
            // alternating rows are is the style sheet's, which hears of it too.
            core.update_settings(|settings| {
                settings.message_style = crate::config::MessageStyle::Compact
            });
            assert_eq!(
                (rebinds.get(), core.settings().message_style),
                (3, crate::config::MessageStyle::Compact)
            );
            core.update_settings(|settings| settings.row_darkening = 30);
            assert_eq!((rebinds.get(), core.settings().row_darkening), (3, 30));
            core.update_settings(|settings| settings.row_darkening = 90);
            assert_eq!(core.settings().row_darkening, 50);

            // What a row shows follows the style: Compact starts the message
            // with the name, Classic does not.
            connected(&core, "forsen");
            hears(&core, &[&privmsg("forsen", "m1", "ann", "hello")]);
            let line = core.model("forsen").line(0).expect("the message");
            assert_eq!(core.bodies("forsen", &line).text.text, "ann: hello");
            core.update_settings(|settings| {
                settings.message_style = crate::config::MessageStyle::Classic
            });
            assert_eq!(core.bodies("forsen", &line).text.text, "hello");
            core.shutdown();
        });
    }

    #[test]
    fn a_channel_comes_and_goes_with_its_state() {
        alone(|| {
            let core = core(Settings::default());
            assert_eq!(core.state("forsen"), State::Disconnected);
            core.join(" Forsen ");
            assert_eq!(core.state("forsen"), State::Connecting);
            assert!(core.favorites().channels.contains(&"forsen".to_owned()));
            // The second join of a channel waiting for its confirmation changes nothing.
            core.join("forsen");
            assert_eq!(core.state("forsen"), State::Connecting);
            // A name that is not a login fails at once, and nothing is kept for it.
            core.join("not a name");
            assert_eq!(
                core.state("not a name"),
                State::Failed(NOT_A_CHANNEL_NAME.to_owned())
            );
            assert!(!core.imp().models.borrow().contains_key("not a name"));
            core.close("forsen");
            assert_eq!(core.state("forsen"), State::Disconnected);
            assert!(core.model("forsen").is_empty());
            core.shutdown();
        });
    }

    #[test]
    fn the_cap_setting_reaches_the_models() {
        alone(|| {
            let core = core(Settings::default());
            let model = core.model("forsen");
            core.update_settings(|settings| settings.message_cap = 50);
            assert_eq!(model.cap(), 50);
            core.shutdown();
        });
    }

    #[test]
    fn what_twitch_says_lands_in_the_model_of_its_channel() {
        alone(|| {
            let core = core(Settings::default());
            connected(&core, "forsen");
            hears(
                &core,
                &[
                    &privmsg("forsen", "a", "ann", "first"),
                    &privmsg("forsen", "b", "bob", "second"),
                ],
            );
            assert_eq!(ids(&core, "forsen"), ["a", "b"]);
            // What is said in a channel that was not joined is not kept.
            hears(&core, &[&privmsg("xqc", "c", "bob", "elsewhere")]);
            assert!(!core.imp().models.borrow().contains_key("xqc"));
            // A timeout is a row of its own, until the settings hide those.
            let timeout = "@room-id=51883159;target-user-id=9;ban-duration=600;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARCHAT #forsen :bob";
            hears(&core, &[timeout]);
            assert_eq!(ids(&core, "forsen"), ["a", "b"]);
            assert_eq!(core.model("forsen").len(), 3);
            core.update_settings(|settings| settings.show_timeouts = false);
            hears(
                &core,
                &[
                    "@room-id=51883159;target-user-id=9;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARCHAT #forsen :ann",
                ],
            );
            assert_eq!(core.model("forsen").len(), 3);
            core.shutdown();
        });
    }

    #[test]
    fn a_deleted_message_stays_marked_or_goes_by_the_setting() {
        alone(|| {
            let core = core(Settings::default());
            connected(&core, "forsen");
            hears(
                &core,
                &[
                    &privmsg("forsen", "a", "ann", "first"),
                    &privmsg("forsen", "b", "bob", "second"),
                ],
            );
            let model = core.model("forsen");
            hears(
                &core,
                &[
                    "@login=ann;target-msg-id=a;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARMSG #forsen :the message, as it was",
                ],
            );
            assert_eq!(
                (model.len(), model.line(0).unwrap().is_deleted()),
                (2, true)
            );
            core.update_settings(|settings| settings.show_deleted = false);
            hears(
                &core,
                &[
                    "@login=bob;target-msg-id=b;tmi-sent-ts=1700000000000 :tmi.twitch.tv CLEARMSG #forsen :the message, as it was",
                ],
            );
            assert_eq!(
                (model.len(), model.line(0).unwrap().is_deleted()),
                (1, true)
            );
            core.shutdown();
        });
    }

    #[test]
    fn emote_lists_arrive_by_the_id_of_their_channel() {
        alone(|| {
            let core = core(Settings::default());
            connected(&core, "forsen");
            assert!(core.emote_map("forsen").is_none());
            // `ROOMSTATE` tells the channel's numeric id, and the lists are asked
            // for by it: they come back under it, not under the name.
            hears(
                &core,
                &["@room-id=51883159;emote-only=0 :tmi.twitch.tv ROOMSTATE #forsen"],
            );
            let set = Arc::new(EmoteSet::new(vec![Emote {
                name: "KEKW".to_owned(),
                provider: Provider::Bttv,
                zero_width: false,
                source: Source::Bttv {
                    id: "kekw".to_owned(),
                },
                size: Some((64, 64)),
            }]));
            core.ingest(vec![ToMain::Emotes {
                channel: Some("51883159".to_owned()),
                fetched: Arc::new(Fetched {
                    sets: vec![set],
                    failed: false,
                }),
            }]);
            let map = core.emote_map("forsen").expect("the lists are in");
            assert_eq!(
                map.get("KEKW").map(|emote| emote.provider),
                Some(Provider::Bttv)
            );
            // Another channel has none of it.
            connected(&core, "xqc");
            assert!(core.emote_map("xqc").is_none());
            core.shutdown();
        });
    }

    #[test]
    fn a_notice_that_names_no_channel_is_a_toast() {
        alone(|| {
            let core = core(Settings::default());
            let toasts = Rc::new(RefCell::new(Vec::new()));
            core.connect_toast(clone!(
                #[strong]
                toasts,
                move |_, text| toasts.borrow_mut().push(text.to_owned())
            ));
            hears(
                &core,
                &[":tmi.twitch.tv NOTICE * :Login authentication failed"],
            );
            assert_eq!(*toasts.borrow(), ["Login authentication failed"]);
            core.shutdown();
        });
    }
}
