//! The connection layer (TODO 8): one runtime for the application, one shared IRC
//! client split by channel on the way in, and a state machine per channel.
//!
//! Nothing here blocks the main loop. The runtime hands plain values to it through
//! [`Post`]; what a message means for a channel is decided by [`Channels`], which is
//! pure and is tested on raw IRC lines. `ADMIRAL_REPLAY=<file>` plays a file of such
//! lines in place of a connection.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Local, Utc};
use futures_util::{Stream, stream::FusedStream};
use glib::MainContext;
use tokio::sync::mpsc;
use twitch_irc::login::StaticLoginCredentials;
use twitch_irc::message::{
    ClearChatAction, FollowersOnlyMode, IRCMessage, JoinMessage, ServerMessage, UserNoticeEvent,
};
use twitch_irc::transport::Transport;
use twitch_irc::validate::validate_login;
use twitch_irc::{ClientConfig, SecureWSTransport, TwitchIRCClient};

use crate::emotes::decode::Decoded;
use crate::emotes::fetch::{Fetched, Fetcher};
use crate::line::{Announcement, Chat, Color, Data, Kind, Line, Note, chips};

/// The anonymous login Twitch accepts from anyone: `justinfan` and some digits.
pub const LOGIN: &str = "justinfan51831";

/// How long Twitch may take to confirm a join with a `JOIN` echo or a `ROOMSTATE`.
/// A misspelled channel gets neither, and the server says nothing else about it.
pub const JOIN_TIMEOUT: Duration = Duration::from_secs(15);

// ---- Runtime to main loop ----------------------------------------------------------------

/// What the runtime hands to the main loop.
pub enum ToMain {
    Message(ServerMessage),
    /// The client is making a connection.
    Link(Link),
    /// The bytes of an image; `None` when the request failed.
    Fetched {
        url: String,
        bytes: Option<Arc<[u8]>>,
    },
    /// A fetched image, decoded; `None` when the decoder refuses it.
    Decoded {
        url: String,
        decoded: Option<Arc<Decoded>>,
    },
    /// Emote lists; `channel` is the numeric id of a channel, or `None` for the globals.
    Emotes {
        channel: Option<String>,
        fetched: Arc<Fetched>,
    },
}

/// Where the client's connection stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    /// A connection attempt has begun; the last connection, if any, is gone.
    Attempt,
    /// The WebSocket handshake is done and the login is being negotiated.
    Up,
    /// The connection ended, or could not be made.
    Down,
}

thread_local! {
    static SINK: RefCell<Option<Box<dyn FnMut(Vec<ToMain>)>>> = const { RefCell::new(None) };
    /// The sink is running on this thread. A `send` from inside it only queues the
    /// message: the loop in `flush` picks it up before it returns.
    static FLUSHING: Cell<bool> = const { Cell::new(false) };
}

/// Hands values from the runtime threads to the main loop: one main-loop callback
/// per batch, however many threads send and however much they send. [`Post::send`]
/// never waits.
#[derive(Clone)]
pub struct Post {
    context: MainContext,
    shared: Arc<Queue>,
}

struct Queue {
    messages: Mutex<VecDeque<ToMain>>,
    /// A flush is on its way to the main loop.
    pending: AtomicBool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, VecDeque<ToMain>> {
        self.messages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// On the main loop: hand over what has arrived, and keep doing so while more
    /// keeps arriving, because a sender that found `pending` set relies on this call.
    fn flush(&self) {
        if FLUSHING.with(|running| running.replace(true)) {
            return;
        }
        loop {
            let batch: Vec<ToMain> = self.lock().drain(..).collect();
            self.pending.store(false, Ordering::Release);
            if !batch.is_empty() {
                SINK.with(|sink| {
                    if let Some(sink) = sink.borrow_mut().as_mut() {
                        sink(batch);
                    }
                });
            }
            if self.lock().is_empty() {
                break;
            }
        }
        FLUSHING.with(|running| running.set(false));
    }
}

impl Post {
    pub fn new(context: &MainContext) -> Self {
        Post {
            context: context.clone(),
            shared: Arc::new(Queue {
                messages: Mutex::new(VecDeque::new()),
                pending: AtomicBool::new(false),
            }),
        }
    }

    /// Where the batches go from now on; the main loop's thread only.
    pub fn set_sink(sink: impl FnMut(Vec<ToMain>) + 'static) {
        SINK.with(|slot| *slot.borrow_mut() = Some(Box::new(sink)));
    }

    pub fn send(&self, message: ToMain) {
        self.shared.lock().push_back(message);
        if !self.shared.pending.swap(true, Ordering::AcqRel) {
            let shared = Arc::clone(&self.shared);
            // From the main loop this calls `flush` at once (unless a flush is
            // running, which will find the message); from any other thread it
            // wakes the main loop and runs there before the next frame.
            self.context.invoke(move || shared.flush());
        }
    }
}

/// The transport is built by `twitch-irc` inside its own task, where nothing of ours
/// can reach it; this is the one way in.
static NOTIFIER: Mutex<Option<Post>> = Mutex::new(None);

fn notify(message: ToMain) {
    if let Some(post) = NOTIFIER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        post.send(message);
    }
}

// ---- Transport ----------------------------------------------------------------------------

/// The Twitch WebSocket that also tells the main loop when a connection is being
/// made and when one has ended. `twitch-irc` reconnects by itself; this is only so
/// the interface can say so.
#[derive(Debug)]
pub struct NotifyingTransport(SecureWSTransport);

type Wire = <SecureWSTransport as Transport>::Incoming;
type WireItem = <Wire as Stream>::Item;

/// The incoming half, watched for its end.
pub struct Watched(Wire);

impl Stream for Watched {
    type Item = WireItem;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<WireItem>> {
        let poll = Pin::new(&mut self.get_mut().0).poll_next(cx);
        match &poll {
            Poll::Ready(None) => notify(ToMain::Link(Link::Down)),
            // Left is a connection error; right is a line that would not parse.
            Poll::Ready(Some(Err(error))) if error.is_left() => notify(ToMain::Link(Link::Down)),
            _ => {}
        }
        poll
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl FusedStream for Watched {
    fn is_terminated(&self) -> bool {
        self.0.is_terminated()
    }
}

#[async_trait]
impl Transport for NotifyingTransport {
    type ConnectError = <SecureWSTransport as Transport>::ConnectError;
    type IncomingError = <SecureWSTransport as Transport>::IncomingError;
    type OutgoingError = <SecureWSTransport as Transport>::OutgoingError;
    type Incoming = Watched;
    type Outgoing = <SecureWSTransport as Transport>::Outgoing;

    async fn new() -> Result<Self, Self::ConnectError> {
        notify(ToMain::Link(Link::Attempt));
        let transport = SecureWSTransport::new().await?;
        notify(ToMain::Link(Link::Up));
        Ok(NotifyingTransport(transport))
    }

    fn split(self) -> (Watched, Self::Outgoing) {
        let (incoming, outgoing) = self.0.split();
        (Watched(incoming), outgoing)
    }
}

// ---- Connection ---------------------------------------------------------------------------

/// The client on the runtime, and the way to reach the main loop from tasks. The
/// runtime itself lives on the `admiral-io` thread that [`Connection::start`]
/// spawns.
pub struct Connection {
    handle: tokio::runtime::Handle,
    post: Post,
    client: Option<TwitchIRCClient<NotifyingTransport, StaticLoginCredentials>>,
    replay: Option<mpsc::UnboundedSender<Replay>>,
    fetcher: Arc<Fetcher>,
    /// No network at all: requests are answered as failed at once.
    offline: bool,
    /// Lets the runtime's worker thread out of `block_on` when the connection
    /// stops; see [`Connection::start`].
    gate: Option<tokio::sync::oneshot::Sender<()>>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("live", &self.client.is_some())
            .field("offline", &self.offline)
            .finish()
    }
}

impl Connection {
    /// One runtime with a single worker thread, for every channel. The client starts
    /// connecting at once and is not waited for.
    pub fn live(post: Post, offline: bool) -> Result<Self, std::io::Error> {
        let mut connection = Self::start(post, offline)?;
        let config = ClientConfig::new_simple(StaticLoginCredentials::new(LOGIN.to_owned(), None));
        // `TwitchIRCClient::new` spawns its tasks on the runtime of the thread that
        // calls it, so it runs here, entered for the moment.
        let (incoming, client) = {
            let _guard = connection.handle.enter();
            *NOTIFIER.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(connection.post.clone());
            TwitchIRCClient::<NotifyingTransport, StaticLoginCredentials>::new(config)
        };
        connection
            .handle
            .spawn(pump(incoming, connection.post.clone()));
        connection.client = Some(client);
        Ok(connection)
    }

    /// Plays `path` in place of connecting; see [`replay`].
    pub fn replay(post: Post, offline: bool, path: PathBuf) -> Result<Self, std::io::Error> {
        let mut connection = Self::start(post, offline)?;
        let (commands, receiver) = mpsc::unbounded_channel();
        let post = connection.post.clone();
        connection.handle.spawn(replay(path, receiver, post));
        connection.replay = Some(commands);
        Ok(connection)
    }

    fn start(post: Post, offline: bool) -> Result<Self, std::io::Error> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .thread_name("admiral-io")
            .enable_all()
            .build()?;
        // The runtime moves to its own thread, and stays there: only
        // `Runtime::block_on` drives a current-thread runtime's IO and timer
        // drivers, so this thread sits inside it for the connection's life, and
        // the gate lets it out when the connection stops.
        let handle = runtime.handle().clone();
        let (gate, over) = tokio::sync::oneshot::channel::<()>();
        std::thread::Builder::new()
            .name("admiral-io".to_owned())
            .spawn(move || {
                runtime.block_on(async {
                    let _ = over.await;
                })
            })?;
        Ok(Connection {
            handle,
            post,
            client: None,
            replay: None,
            fetcher: Arc::new(Fetcher::new()),
            offline,
            gate: Some(gate),
        })
    }

    fn post(&self) -> Post {
        self.post.clone()
    }

    /// Joins a channel. Never waits: whether Twitch agrees shows in the channel's
    /// state.
    pub fn join(&self, login: &str) {
        if let Some(client) = &self.client {
            // The session asks only for names the client takes, so this cannot be
            // refused; it does not wait for Twitch either.
            let _ = client.join(login.to_owned());
        } else if let Some(replay) = &self.replay {
            let _ = replay.send(Replay::Join(login.to_owned()));
        }
    }

    /// Leaves a channel; the connection to Twitch stays for the others.
    pub fn part(&self, login: &str) {
        if let Some(client) = &self.client {
            client.part(login.to_owned());
        } else if let Some(replay) = &self.replay {
            let _ = replay.send(Replay::Part(login.to_owned()));
        }
    }

    /// Asks for the bytes of an image; answered by `ToMain::Fetched`.
    pub fn fetch_image(&self, url: String) {
        if self.offline {
            return self.post().send(ToMain::Fetched { url, bytes: None });
        }
        let (fetcher, post) = (Arc::clone(&self.fetcher), self.post());
        self.handle.spawn(async move {
            let bytes = fetcher.image(&url).await.map(Arc::<[u8]>::from);
            post.send(ToMain::Fetched { url, bytes });
        });
    }

    /// Asks for a fetched image to be decoded off the main loop; answered by
    /// `ToMain::Decoded`.
    pub fn decode(&self, url: String, bytes: Arc<[u8]>) {
        let post = self.post();
        self.handle.spawn(async move {
            let decoded =
                tokio::task::spawn_blocking(move || crate::emotes::decode::decode(&bytes))
                    .await
                    .ok()
                    .and_then(|decoded| decoded.ok())
                    .map(Arc::new);
            post.send(ToMain::Decoded { url, decoded });
        });
    }

    /// Asks for the emote lists of a channel (by numeric id) or of the globals;
    /// answered by `ToMain::Emotes`.
    pub fn fetch_emotes(&self, channel: Option<String>) {
        if self.offline {
            return self.post().send(ToMain::Emotes {
                channel,
                fetched: Arc::new(Fetched::default()),
            });
        }
        let (fetcher, post) = (Arc::clone(&self.fetcher), self.post());
        self.handle.spawn(async move {
            let fetched = match &channel {
                Some(id) => fetcher.channel(id).await,
                None => Fetcher::globals().await,
            };
            post.send(ToMain::Emotes {
                channel,
                fetched: Arc::new(fetched),
            });
        });
    }

    /// Stops everything without waiting for it. The socket closes when the runtime's
    /// tasks are dropped; nothing is sent, and nothing blocks the caller.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        // Dropping the gate ends the worker's `block_on`: the thread leaves, and
        // the runtime and every task on it are dropped there. The client and the
        // replay commands go first, so the tasks find nothing left to serve.
        self.client = None;
        self.replay = None;
        self.gate = None;
        *NOTIFIER.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn pump(mut incoming: mpsc::UnboundedReceiver<ServerMessage>, post: Post) {
    while let Some(message) = incoming.recv().await {
        post.send(ToMain::Message(message));
    }
}

// ---- Replay -------------------------------------------------------------------------------

enum Replay {
    Join(String),
    Part(String),
}

/// One IRC message parses into a `ServerMessage`, or is not one Twitch defined.
pub fn parse(line: &str) -> Option<ServerMessage> {
    let irc = IRCMessage::parse(line)
        .inspect_err(|error| tracing::debug!(%line, %error, "not IRC"))
        .ok()?;
    ServerMessage::try_from(irc)
        .inspect_err(|error| tracing::debug!(%line, ?error, "not a message Twitch defined"))
        .ok()
}

/// The channel a raw line is about, for replay: the first parameter when it is `#name`.
fn channel_of(line: &str) -> Option<String> {
    let irc = IRCMessage::parse(line).ok()?;
    irc.params
        .first()
        .filter(|param| param.starts_with('#'))
        .map(|param| param[1..].to_owned())
}

/// `ADMIRAL_REPLAY=<file>` plays the file in place of a connection. Each line is
/// raw IRC as Twitch sends it; a line that starts with `#` is a comment. Only the
/// lines of channels that are joined are played, in file order, one every
/// `ADMIRAL_REPLAY_DELAY_MS` (150 by default), and the file starts over at its end.
async fn replay(path: PathBuf, mut commands: mpsc::UnboundedReceiver<Replay>, post: Post) {
    let lines = match std::fs::read_to_string(&path) {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| (line.to_owned(), channel_of(line)))
            .collect::<Vec<_>>(),
        Err(error) => {
            tracing::error!(path = %path.display(), %error, "replay file could not be read");
            return;
        }
    };
    let delay = std::env::var("ADMIRAL_REPLAY_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(Duration::from_millis(150), Duration::from_millis);
    let mut joined: Vec<String> = Vec::new();
    let mut up = false;
    let mut next = 0;
    loop {
        if joined.is_empty() || lines.is_empty() {
            if !apply(commands.recv().await, &mut joined, &mut up, &post) {
                return;
            }
            continue;
        }
        tokio::select! {
            command = commands.recv() => {
                if !apply(command, &mut joined, &mut up, &post) {
                    return;
                }
            }
            _ = tokio::time::sleep(delay) => {
                for _ in 0..lines.len() {
                    let (line, channel) = &lines[next];
                    next = (next + 1) % lines.len();
                    if channel.as_ref().is_some_and(|channel| !joined.contains(channel)) {
                        continue;
                    }
                    if let Some(message) = parse(line) {
                        post.send(ToMain::Message(message));
                    }
                    break;
                }
            }
        }
    }
}

/// One command of the main loop. Says whether the replay goes on.
fn apply(command: Option<Replay>, joined: &mut Vec<String>, up: &mut bool, post: &Post) -> bool {
    match command {
        Some(Replay::Join(login)) => {
            if !*up {
                *up = true;
                post.send(ToMain::Link(Link::Attempt));
                post.send(ToMain::Link(Link::Up));
            }
            let login = login.to_lowercase();
            joined.retain(|other| other != &login);
            joined.push(login);
        }
        Some(Replay::Part(login)) => joined.retain(|other| other != &login),
        None => return false,
    }
    true
}

// ---- State machine ------------------------------------------------------------------------

/// What the page of a channel says when its name is not one Twitch has logins
/// made of: 1 to 25 lowercase letters, digits or underscores, as the client checks.
pub const NOT_A_CHANNEL_NAME: &str =
    "Twitch channel names are 1 to 25 letters, digits or underscores.";

/// How the connection of one channel stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Not joined: the user disconnected it, or never connected it.
    Disconnected,
    /// Asked to join; waiting for Twitch to confirm.
    Connecting,
    Connected,
    /// Twitch did not confirm the join, or refused it. The text says why.
    Failed(String),
    /// The connection to Twitch was lost and is being made again.
    Reconnecting,
}

impl State {
    /// True while a join is waiting for its confirmation.
    fn pending(&self) -> bool {
        matches!(self, State::Connecting | State::Reconnecting)
    }
}

/// What the server asks of chatters; from `ROOMSTATE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub slow: Option<Duration>,
    pub followers_only: Option<Duration>,
    pub subscribers_only: bool,
    pub emote_only: bool,
    pub r9k: bool,
}

impl Modes {
    /// The modes that are on, for the status line; empty when chat is free.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(slow) = self.slow {
            parts.push(format!("slow {}s", slow.as_secs()));
        }
        if let Some(minimum) = self.followers_only {
            if minimum.is_zero() {
                parts.push("followers only".to_owned());
            } else {
                parts.push(format!("followers only {}m+", minimum.as_secs() / 60));
            }
        }
        if self.subscribers_only {
            parts.push("subscribers only".to_owned());
        }
        if self.emote_only {
            parts.push("emotes only".to_owned());
        }
        if self.r9k {
            parts.push("r9k".to_owned());
        }
        parts.join(" · ")
    }
}

/// Which rows a channel shows; the settings dialog decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filters {
    pub sub_notices: bool,
    pub raids: bool,
    pub timeouts: bool,
    pub notices: bool,
}

impl Default for Filters {
    fn default() -> Self {
        Filters {
            sub_notices: true,
            raids: true,
            timeouts: true,
            notices: true,
        }
    }
}

/// What the session decided; the core applies it to the models.
#[derive(Debug)]
pub enum Update {
    State {
        login: String,
        generation: u64,
        state: State,
    },
    /// The numeric id of a channel became known.
    Id {
        login: String,
        id: String,
    },
    Modes {
        login: String,
        modes: Modes,
    },
    Lines {
        login: String,
        lines: Vec<Line>,
    },
    /// `CLEARMSG`: a message was deleted, by id.
    Deleted {
        login: String,
        id: String,
    },
    /// A notice that names no channel: the login failed, or the server is down.
    Error {
        text: String,
    },
}

/// What the session is told.
pub enum Event {
    Message(ServerMessage),
    Link(Link, Instant),
    /// The main loop's timer: a join that got no confirmation fails.
    Tick(Instant),
}

struct Channel {
    state: State,
    /// Counts every join and part, so a confirmation asked for by an earlier join
    /// can be told from the one waited for now.
    generation: u64,
    /// When the wait for a confirmation began.
    since: Instant,
    id: Option<String>,
}

impl Channel {
    fn new(now: Instant) -> Self {
        Channel {
            state: State::Disconnected,
            generation: 0,
            since: now,
            id: None,
        }
    }

    fn set(&mut self, login: &str, state: State, updates: &mut Vec<Update>) {
        if self.state != state {
            self.state = state.clone();
            updates.push(Update::State {
                login: login.to_owned(),
                generation: self.generation,
                state,
            });
        }
    }

    /// Twitch is in the channel, whatever was believed before.
    fn confirm(&mut self, login: &str, updates: &mut Vec<Update>) {
        self.set(login, State::Connected, updates);
    }

    fn identify(&mut self, login: &str, id: &str, updates: &mut Vec<Update>) {
        if self.id.as_deref() != Some(id) {
            self.id = Some(id.to_owned());
            updates.push(Update::Id {
                login: login.to_owned(),
                id: id.to_owned(),
            });
        }
    }
}

/// Every channel the app has a tab for, and what the client's messages mean for
/// them. Pure: nothing here talks to the network or to widgets, and all of it runs
/// on the main loop, so no locking is needed.
pub struct Channels {
    /// Our login; the `JOIN` echo of a channel carries it.
    me: String,
    /// True from the handshake until the connection ends. Joins time out only while
    /// it is true: with the network down, the client keeps trying and so do we.
    transport_up: bool,
    channels: HashMap<String, Channel>,
    filters: Filters,
}

impl Channels {
    pub fn new() -> Self {
        Channels::with_login(LOGIN)
    }

    fn with_login(me: &str) -> Self {
        Channels {
            me: me.to_owned(),
            transport_up: false,
            channels: HashMap::new(),
            filters: Filters::default(),
        }
    }

    pub fn set_filters(&mut self, filters: Filters) {
        self.filters = filters;
    }

    /// The state of a channel, if the session knows it.
    pub fn state(&self, login: &str) -> Option<&State> {
        self.channels.get(login).map(|channel| &channel.state)
    }

    /// Asks to join a channel; Twitch's confirmation turns it connected. A channel
    /// that is already joined, or being joined, is left alone. Logins are not
    /// case-sensitive. A name Twitch does not have logins made of fails at once:
    /// the client would refuse it, so there is nothing to wait for.
    pub fn join(&mut self, login: &str, now: Instant) -> Vec<Update> {
        let login = login.to_lowercase();
        let channel = self
            .channels
            .entry(login.clone())
            .or_insert_with(|| Channel::new(now));
        if channel.state != State::Disconnected && !matches!(channel.state, State::Failed(_)) {
            return Vec::new();
        }
        channel.generation += 1;
        channel.since = now;
        let mut updates = Vec::new();
        let state = match validate_login(&login) {
            Ok(()) => State::Connecting,
            Err(_) => State::Failed(NOT_A_CHANNEL_NAME.to_owned()),
        };
        channel.set(&login, state, &mut updates);
        updates
    }

    /// The numeric id of a channel, once Twitch has told us.
    #[cfg(test)]
    pub fn id(&self, login: &str) -> Option<String> {
        self.channels.get(login)?.id.clone()
    }

    /// Leaves a channel. Whatever Twitch still sends for it is dropped.
    pub fn part(&mut self, login: &str) -> Vec<Update> {
        let login = login.to_lowercase();
        let mut updates = Vec::new();
        if let Some(channel) = self.channels.get_mut(&login) {
            channel.generation += 1;
            channel.set(&login, State::Disconnected, &mut updates);
        }
        updates
    }

    /// Forgets a channel that has no tab any more.
    pub fn forget(&mut self, login: &str) {
        self.channels.remove(&login.to_lowercase());
    }

    pub fn handle(&mut self, event: Event) -> Vec<Update> {
        match event {
            Event::Message(message) => self.message(message),
            Event::Link(link, now) => self.link(link, now),
            Event::Tick(now) => self.expire(now),
        }
    }

    fn link(&mut self, event: Link, now: Instant) -> Vec<Update> {
        let mut updates = Vec::new();
        match event {
            // The wait starts when Twitch can be talked to, and starts again for
            // every reconnect.
            Link::Up => {
                self.transport_up = true;
                for channel in self.channels.values_mut() {
                    channel.since = now;
                }
            }
            Link::Attempt | Link::Down => {
                if event == Link::Down {
                    self.transport_up = false;
                }
                for (login, channel) in &mut self.channels {
                    match (&channel.state, event) {
                        (State::Connected, _) | (State::Connecting, Link::Down) => {
                            channel.set(login, State::Reconnecting, &mut updates)
                        }
                        _ => {}
                    }
                }
            }
        }
        updates
    }

    /// Fails every join that has waited long enough for a confirmation.
    fn expire(&mut self, now: Instant) -> Vec<Update> {
        if !self.transport_up {
            return Vec::new();
        }
        let mut updates = Vec::new();
        for (login, channel) in &mut self.channels {
            if channel.state.pending()
                && now.saturating_duration_since(channel.since) >= JOIN_TIMEOUT
            {
                channel.set(
                    login,
                    State::Failed(format!(
                        "Twitch did not confirm joining #{login}. Check the channel name."
                    )),
                    &mut updates,
                );
            }
        }
        updates
    }

    /// When the first join that is still waiting runs out of time, if the
    /// transport is up and anything is waiting. The main loop arms one timer
    /// for that moment, and again after whatever changes it.
    pub fn next_deadline(&self) -> Option<Instant> {
        if !self.transport_up {
            return None;
        }
        self.channels
            .values()
            .filter(|channel| channel.state.pending())
            .map(|channel| channel.since + JOIN_TIMEOUT)
            .min()
    }

    fn message(&mut self, message: ServerMessage) -> Vec<Update> {
        use ServerMessage::*;
        let filters = self.filters;
        let mut updates = Vec::new();
        match message {
            Join(m) => {
                let JoinMessage {
                    channel_login,
                    user_login,
                    ..
                } = m;
                if user_login == self.me {
                    if let Some(channel) = self.channels.get_mut(&channel_login) {
                        if channel.state != State::Disconnected {
                            channel.confirm(&channel_login, &mut updates);
                        }
                    }
                }
            }
            RoomState(m) => {
                if let Some(channel) = self.channels.get_mut(&m.channel_login) {
                    if channel.state != State::Disconnected {
                        channel.confirm(&m.channel_login, &mut updates);
                        channel.identify(&m.channel_login, &m.channel_id, &mut updates);
                        updates.push(Update::Modes {
                            login: m.channel_login,
                            modes: modes(
                                &m.emote_only,
                                &m.followers_only,
                                &m.r9k,
                                &m.slow_mode,
                                &m.subscribers_only,
                            ),
                        });
                    }
                }
            }
            Privmsg(m) => {
                if let Some(channel) = self.channels.get_mut(&m.channel_login) {
                    if channel.state != State::Disconnected {
                        // A message is proof of being in the channel.
                        channel.confirm(&m.channel_login, &mut updates);
                        channel.identify(&m.channel_login, &m.channel_id, &mut updates);
                        let data = Data {
                            at: local(m.server_timestamp),
                            kind: Kind::Chat(chat(
                                &m.message_id,
                                &m.sender.login,
                                &m.sender.name,
                                &m.badges,
                                &m.badge_info,
                                m.reply_parent.as_ref().map(|parent| {
                                    (
                                        parent.reply_parent_user.name.clone(),
                                        parent.message_text.clone(),
                                    )
                                }),
                                m.bits,
                                m.source
                                    .tags
                                    .0
                                    .get("first-msg")
                                    .is_some_and(|value| value != "0"),
                                m.is_action,
                                m.name_color,
                                m.message_text,
                                &m.emotes,
                            )),
                        };
                        updates.push(Update::Lines {
                            login: m.channel_login,
                            lines: vec![Line::new(data)],
                        });
                    }
                }
            }
            UserNotice(m) => {
                if let Some(channel) = self.channels.get_mut(&m.channel_login) {
                    if channel.state != State::Disconnected {
                        channel.confirm(&m.channel_login, &mut updates);
                        channel.identify(&m.channel_login, &m.channel_id, &mut updates);
                        let lines: Vec<Line> = user_notice(&m, filters)
                            .into_iter()
                            .map(Line::new)
                            .collect();
                        if !lines.is_empty() {
                            updates.push(Update::Lines {
                                login: m.channel_login,
                                lines,
                            });
                        }
                    }
                }
            }
            Notice(m) => match m.channel_login {
                // Only a notice names a channel that does not exist; the server is
                // otherwise silent about a misspelled name.
                Some(login) => {
                    if let Some(channel) = self.channels.get_mut(&login) {
                        if channel.state.pending() {
                            channel.set(
                                &login,
                                State::Failed(m.message_text.clone()),
                                &mut updates,
                            );
                        }
                        if filters.notices && channel.state != State::Disconnected {
                            updates.push(Update::Lines {
                                login: login.clone(),
                                lines: vec![Line::new(Data::note(Note::Notice, m.message_text))],
                            });
                        }
                    }
                }
                None => updates.push(Update::Error {
                    text: m.message_text,
                }),
            },
            ClearMsg(m) => {
                if let Some(channel) = self.channels.get_mut(&m.channel_login) {
                    if channel.state != State::Disconnected {
                        updates.push(Update::Deleted {
                            login: m.channel_login,
                            id: m.message_id,
                        });
                    }
                }
            }
            ClearChat(m) => {
                if let Some(channel) = self.channels.get_mut(&m.channel_login) {
                    if channel.state != State::Disconnected {
                        channel.identify(&m.channel_login, &m.channel_id, &mut updates);
                        if filters.timeouts {
                            let note = match &m.action {
                                ClearChatAction::ChatCleared => Some((
                                    Note::Cleared,
                                    "Chat was cleared by a moderator".to_owned(),
                                )),
                                ClearChatAction::UserBanned { user_login, .. } => {
                                    Some((Note::Ban, format!("{user_login} has been banned")))
                                }
                                ClearChatAction::UserTimedOut {
                                    user_login,
                                    timeout_length,
                                    ..
                                } => Some((
                                    Note::Timeout,
                                    format!(
                                        "{user_login} has been timed out for {}",
                                        length(*timeout_length)
                                    ),
                                )),
                            };
                            if let Some((note, text)) = note {
                                let at = local(m.server_timestamp);
                                updates.push(Update::Lines {
                                    login: m.channel_login,
                                    lines: vec![Line::new(Data {
                                        at,
                                        kind: Kind::Note {
                                            note,
                                            text,
                                            user: None,
                                        },
                                    })],
                                });
                            }
                        }
                    }
                }
            }
            // The client reconnects by itself; the transport says when.
            Reconnect(_) => {}
            // Nothing to show: the login worked, which the transport already said;
            // a request and its reply; someone else coming or going; our own state
            // (an anonymous login sends nothing); whispers, which it never gets.
            GlobalUserState(_) | Ping(_) | Pong(_) | Part(_) | UserState(_) | Whisper(_) => {}
            Generic(message) => tracing::debug!(?message, "no row for this message"),
            // A message a later version of `twitch-irc` knows and this one does not.
            _ => {}
        }
        updates
    }
}

fn local(at: DateTime<Utc>) -> DateTime<Local> {
    at.with_timezone(&Local)
}

/// The durations of a timeout, as a sentence.
fn length(length: Duration) -> String {
    let seconds = length.as_secs();
    let (amount, unit) = if seconds % 60 != 0 || seconds < 60 {
        (seconds, "second")
    } else if seconds % 3600 != 0 || seconds < 3600 {
        (seconds / 60, "minute")
    } else if seconds % 86400 != 0 || seconds < 86400 {
        (seconds / 3600, "hour")
    } else if seconds % 604800 != 0 || seconds < 604800 {
        (seconds / 86400, "day")
    } else {
        (seconds / 604800, "week")
    };
    format!("{amount} {unit}{}", if amount == 1 { "" } else { "s" })
}

fn modes(
    emote_only: &Option<bool>,
    followers_only: &Option<FollowersOnlyMode>,
    r9k: &Option<bool>,
    slow: &Option<Duration>,
    subscribers_only: &Option<bool>,
) -> Modes {
    Modes {
        slow: *slow,
        followers_only: match followers_only {
            Some(FollowersOnlyMode::Enabled(minimum)) => Some(*minimum),
            _ => None,
        },
        subscribers_only: subscribers_only.unwrap_or(false),
        emote_only: emote_only.unwrap_or(false),
        r9k: r9k.unwrap_or(false),
    }
}

fn tag_pairs(badges: &[twitch_irc::message::Badge]) -> Vec<(String, String)> {
    badges
        .iter()
        .map(|badge| (badge.name.clone(), badge.version.clone()))
        .collect()
}

fn emote_ranges(emotes: &[twitch_irc::message::Emote]) -> Vec<(std::ops::Range<usize>, String)> {
    emotes
        .iter()
        .map(|emote| (emote.char_range.clone(), emote.id.clone()))
        .collect()
}

/// The user behind a message, without the message: name, badges, colour.
fn user(
    id: &str,
    login: &str,
    name: &str,
    badges: &[twitch_irc::message::Badge],
    badge_info: &[twitch_irc::message::Badge],
    color: Option<twitch_irc::message::RGBColor>,
) -> Chat {
    Chat {
        id: id.to_owned(),
        login: login.to_owned(),
        name: name.to_owned(),
        chips: chips(&tag_pairs(badges), &tag_pairs(badge_info)),
        reply_to: None,
        bits: None,
        first_message: false,
        action: false,
        color: color.map(|color| Color(color.r, color.g, color.b)),
        text: String::new(),
        emotes: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn chat(
    id: &str,
    login: &str,
    name: &str,
    badges: &[twitch_irc::message::Badge],
    badge_info: &[twitch_irc::message::Badge],
    reply_to: Option<(String, String)>,
    bits: Option<u64>,
    first_message: bool,
    action: bool,
    color: Option<twitch_irc::message::RGBColor>,
    text: String,
    emotes: &[twitch_irc::message::Emote],
) -> Chat {
    Chat {
        reply_to,
        bits,
        first_message,
        action,
        text,
        emotes: emote_ranges(emotes),
        ..user(id, login, name, badges, badge_info, color)
    }
}

/// The rows of a `USERNOTICE`: one per event. The text Twitch writes comes first,
/// and what the user sent with it, if anything, under that.
fn user_notice(m: &twitch_irc::message::UserNoticeMessage, filters: Filters) -> Vec<Data> {
    let at = local(m.server_timestamp);
    match &m.event {
        UserNoticeEvent::Raid { .. } => filters
            .raids
            .then(|| Data {
                at,
                kind: Kind::Note {
                    note: Note::Raid,
                    text: m.system_message.clone(),
                    user: None,
                },
            })
            .into_iter()
            .collect(),
        UserNoticeEvent::Announcement { color } => {
            let color = match color
                .as_deref()
                .unwrap_or_default()
                .to_ascii_uppercase()
                .as_str()
            {
                "BLUE" => Announcement::Blue,
                "GREEN" => Announcement::Green,
                "ORANGE" => Announcement::Orange,
                "PURPLE" => Announcement::Purple,
                _ => Announcement::Primary,
            };
            let text = m.message_text.clone().unwrap_or_default();
            vec![Data {
                at,
                kind: Kind::Announcement {
                    chat: chat(
                        &m.message_id,
                        &m.sender.login,
                        &m.sender.name,
                        &m.badges,
                        &m.badge_info,
                        None,
                        None,
                        false,
                        false,
                        m.name_color,
                        text,
                        &m.emotes,
                    ),
                    color,
                },
            }]
        }
        // Subscriptions, gifts, paid upgrades, rituals, bits tiers, and whatever
        // Twitch adds next.
        _ => {
            if !filters.sub_notices {
                return Vec::new();
            }
            let text = m
                .message_text
                .clone()
                .filter(|text| !text.trim().is_empty())
                .map(|text| {
                    chat(
                        &m.message_id,
                        &m.sender.login,
                        &m.sender.name,
                        &m.badges,
                        &m.badge_info,
                        None,
                        None,
                        false,
                        false,
                        m.name_color,
                        text,
                        &m.emotes,
                    )
                    // Shown without a name, so without badges either.
                    .text_only()
                });
            vec![Data {
                at,
                kind: Kind::Note {
                    note: Note::Sub,
                    text: m.system_message.clone(),
                    user: text,
                },
            }]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLAY: &str = include_str!("connection/replay.txt");

    struct Session {
        channels: Channels,
        now: Instant,
    }

    impl Session {
        fn new() -> Self {
            Session {
                channels: Channels::with_login(LOGIN),
                now: Instant::now(),
            }
        }

        fn join(&mut self, login: &str) -> Vec<Update> {
            self.channels.join(login, self.now)
        }

        /// Joins, and has Twitch confirm it with the echo of our `JOIN`.
        fn connected(&mut self, login: &str) {
            self.join(login);
            self.up();
            self.raw(&join_echo(login));
        }

        /// Twitch is ready to take joins.
        fn up(&mut self) {
            self.channels.handle(Event::Link(Link::Up, self.now));
        }

        fn raw(&mut self, line: &str) -> Vec<Update> {
            let message = parsed(line);
            self.channels.handle(Event::Message(message))
        }

        fn later(&mut self, time: Duration) -> Vec<Update> {
            self.now += time;
            self.channels.handle(Event::Tick(self.now))
        }

        fn state(&self, login: &str) -> State {
            self.channels
                .state(login)
                .cloned()
                .unwrap_or(State::Disconnected)
        }
    }

    /// The line as a message; says why Twitch's parser would not take it.
    fn parsed(line: &str) -> ServerMessage {
        let irc =
            IRCMessage::parse(line).unwrap_or_else(|error| panic!("{line} is not IRC: {error:?}"));
        ServerMessage::try_from(irc)
            .unwrap_or_else(|error| panic!("{line} is not a message: {error:?}"))
    }

    fn join_echo(login: &str) -> String {
        format!(":{LOGIN}!{LOGIN}@{LOGIN}.tmi.twitch.tv JOIN #{login}")
    }

    /// A raw IRC line: the tags, then `prefix command params`. A tag that comes
    /// after another of the same name wins, as on Twitch.
    fn irc(mut tags: Vec<(&str, &str)>, rest: &str) -> String {
        let mut unique: Vec<(&str, &str)> = Vec::new();
        for tag in tags.drain(..) {
            unique.retain(|(name, _)| *name != tag.0);
            unique.push(tag);
        }
        if unique.is_empty() {
            return rest.to_owned();
        }
        let tags = unique
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join(";");
        format!("@{tags} {rest}")
    }

    /// A `PRIVMSG` with the tags every one carries; `extra` comes last, so it wins.
    fn privmsg(id: &str, login: &str, text: &str, extra: &[(&str, &str)]) -> String {
        let mut tags = vec![
            ("badge-info", ""),
            ("badges", ""),
            ("color", ""),
            ("display-name", login),
            ("emotes", ""),
            ("first-msg", "0"),
            ("id", id),
            ("room-id", "1"),
            ("tmi-sent-ts", "1700000000000"),
            ("user-id", "9"),
        ];
        tags.extend(extra.iter().copied());
        irc(
            tags,
            &format!(":{login}!{login}@{login}.tmi.twitch.tv PRIVMSG #forsen :{text}"),
        )
    }

    /// A `USERNOTICE` with the tags every one carries; `extra` has those of the event.
    fn user_notice(id: &str, extra: &[(&str, &str)], text: &str) -> String {
        let mut tags = vec![
            ("badge-info", ""),
            ("badges", ""),
            ("color", ""),
            ("display-name", "Fan"),
            ("emotes", ""),
            ("id", id),
            ("login", "fan"),
            ("room-id", "1"),
            ("system-msg", ""),
            ("tmi-sent-ts", "1700000000000"),
            ("user-id", "7"),
        ];
        tags.extend(extra.iter().copied());
        let text = if text.is_empty() {
            String::new()
        } else {
            format!(" :{text}")
        };
        irc(tags, &format!(":tmi.twitch.tv USERNOTICE #forsen{text}"))
    }

    fn sub(text: &str) -> String {
        user_notice(
            "n-1",
            &[
                ("msg-id", "sub"),
                ("msg-param-cumulative-months", "3"),
                ("msg-param-should-share-streak", "0"),
                ("msg-param-sub-plan", "Prime"),
                ("msg-param-sub-plan-name", "Channel\\sSub"),
                ("system-msg", "fan\\ssubscribed\\swith\\sPrime."),
            ],
            text,
        )
    }

    fn raid() -> String {
        user_notice(
            "n-2",
            &[
                ("msg-id", "raid"),
                ("msg-param-viewerCount", "12"),
                ("msg-param-profileImageURL", "https://example.com/x.png"),
                ("system-msg", "12\\sraiders\\sfrom\\sxqc\\shave\\sjoined!"),
            ],
            "",
        )
    }

    fn announcement(color: &str, text: &str) -> String {
        user_notice(
            "n-3",
            &[("msg-id", "announcement"), ("msg-param-color", color)],
            text,
        )
    }

    /// A `CLEARMSG` of `#forsen`.
    fn clear_msg(id: &str) -> String {
        irc(
            vec![
                ("login", "someone"),
                ("target-msg-id", id),
                ("tmi-sent-ts", "1700000000000"),
            ],
            ":tmi.twitch.tv CLEARMSG #forsen :the message, as it was",
        )
    }

    /// A `CLEARCHAT` of `#forsen`; `target` is empty for the whole chat.
    fn clear_chat(target: &str, extra: &[(&str, &str)]) -> String {
        let mut tags = vec![("room-id", "1"), ("tmi-sent-ts", "1700000000000")];
        if !target.is_empty() {
            tags.push(("target-user-id", "9"));
        }
        tags.extend(extra.iter().copied());
        let target = if target.is_empty() {
            String::new()
        } else {
            format!(" :{target}")
        };
        irc(tags, &format!(":tmi.twitch.tv CLEARCHAT #forsen{target}"))
    }

    fn states(updates: &[Update]) -> Vec<(String, State)> {
        updates
            .iter()
            .filter_map(|update| match update {
                Update::State { login, state, .. } => Some((login.clone(), state.clone())),
                _ => None,
            })
            .collect()
    }

    fn rows_of(updates: &[Update]) -> Vec<Data> {
        updates
            .iter()
            .filter_map(|update| match update {
                Update::Lines { lines, .. } => Some(lines),
                _ => None,
            })
            .flatten()
            .map(|line| Data::clone(&line.data()))
            .collect()
    }

    fn chat_of(data: &Data) -> &Chat {
        match &data.kind {
            Kind::Chat(chat) | Kind::Announcement { chat, .. } => chat,
            Kind::Note { .. } => panic!("not a message: {data:?}"),
        }
    }

    fn text(data: &Data) -> &str {
        match &data.kind {
            Kind::Chat(chat) | Kind::Announcement { chat, .. } => &chat.text,
            Kind::Note { text, .. } => text,
        }
    }

    #[test]
    fn a_join_is_connected_only_once_twitch_confirms_it() {
        let mut session = Session::new();
        assert_eq!(
            states(&session.join("forsen")),
            [("forsen".to_owned(), State::Connecting)]
        );
        session.up();
        // Someone else joining is not the confirmation.
        session.raw(":someone!someone@someone.tmi.twitch.tv JOIN #forsen");
        assert_eq!(session.state("forsen"), State::Connecting);
        assert!(
            session
                .later(JOIN_TIMEOUT - Duration::from_secs(1))
                .is_empty()
        );
        assert_eq!(session.state("forsen"), State::Connecting);
        // Joining again changes nothing.
        assert!(session.join("forsen").is_empty());
        assert_eq!(session.state("forsen"), State::Connecting);

        let updates = session.later(Duration::from_secs(2));
        assert_eq!(states(&updates).len(), 1);
        let State::Failed(reason) = session.state("forsen") else {
            panic!("the join should have failed");
        };
        assert!(reason.contains("#forsen"), "{reason}");
        // A failed join stays failed until the user asks again.
        assert!(session.later(Duration::from_secs(60)).is_empty());
        // Asking again works, and the wait is a new one.
        assert!(matches!(
            &session.join("forsen")[..],
            [Update::State { login, generation: 2, state: State::Connecting }] if login == "forsen"
        ));
        assert_eq!(session.state("forsen"), State::Connecting);
    }

    #[test]
    fn a_name_that_is_not_a_login_fails_at_once() {
        let mut session = Session::new();
        session.up();
        let too_long = "a".repeat(26);
        for name in ["not a name", "", "has-dash", "\u{4e2d}\u{6587}", &too_long] {
            let updates = session.join(name);
            let State::Failed(reason) = &session.state(name) else {
                panic!("{name:?} should have failed: {updates:?}");
            };
            assert_eq!(reason, NOT_A_CHANNEL_NAME);
        }
        // Nothing waits for Twitch, so nothing runs out of time.
        assert_eq!(session.channels.next_deadline(), None);
        assert!(session.later(Duration::from_secs(60)).is_empty());
        // Underscores and digits are fine.
        assert_eq!(
            states(&session.join("x_qc_2")),
            [("x_qc_2".to_owned(), State::Connecting)]
        );
    }

    #[test]
    fn the_echo_of_our_join_and_a_roomstate_confirm() {
        let mut session = Session::new();
        session.join("forsen");
        session.join("xqc");
        session.up();
        let updates = session.raw(":someone!someone@someone.tmi.twitch.tv JOIN #forsen");
        assert!(updates.is_empty());
        let updates = session.raw(&join_echo("forsen"));
        assert_eq!(states(&updates), [("forsen".to_owned(), State::Connected)]);
        let updates = session.raw(
            "@emote-only=0;room-id=51883159;slow=10;subs-only=0 :tmi.twitch.tv ROOMSTATE #xqc",
        );
        assert_eq!(states(&updates), [("xqc".to_owned(), State::Connected)]);
        assert!(matches!(&updates[1], Update::Id { id, .. } if id == "51883159"));
        match &updates[2] {
            Update::Modes { modes, .. } => assert_eq!(modes.summary(), "slow 10s"),
            other => panic!("{other:?}"),
        }
        assert!(session.later(JOIN_TIMEOUT).is_empty());
    }

    #[test]
    fn nothing_twitch_still_says_about_a_left_channel_counts() {
        let mut session = Session::new();
        session.connected("forsen");
        let updates = session.channels.part("FORSEN");
        assert_eq!(
            states(&updates),
            [("forsen".to_owned(), State::Disconnected)]
        );
        assert!(session.raw(&join_echo("forsen")).is_empty());
        let updates = session.raw("@room-id=1 :tmi.twitch.tv ROOMSTATE #forsen");
        assert!(updates.is_empty(), "{updates:?}");
        let updates = session.raw(&privmsg("abc", "someone", "still here?", &[]));
        assert!(updates.is_empty());
        assert_eq!(session.state("forsen"), State::Disconnected);
        // A channel without a tab is not a channel.
        session.channels.forget("FORSEN");
        assert!(
            session
                .raw(&privmsg("abc", "someone", "hello?", &[]))
                .is_empty()
        );
        assert_eq!(session.channels.id("forsen"), None);
    }

    #[test]
    fn a_lost_connection_reconnects_and_the_new_echo_restores_the_channels() {
        let mut session = Session::new();
        session.connected("forsen");
        session.join("typo");
        let updates = session
            .channels
            .handle(Event::Link(Link::Down, session.now));
        let mut lost = states(&updates);
        lost.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            lost,
            [
                ("forsen".to_owned(), State::Reconnecting),
                ("typo".to_owned(), State::Reconnecting)
            ]
        );
        // Nothing can arrive while the network is down, so nothing times out.
        assert!(session.later(Duration::from_secs(120)).is_empty());
        assert_eq!(session.state("forsen"), State::Reconnecting);

        session.up();
        session.raw(&join_echo("forsen"));
        assert_eq!(session.state("forsen"), State::Connected);
        // A channel that is not confirmed again fails, but only after the wait.
        assert_eq!(session.state("typo"), State::Reconnecting);
        assert!(
            session
                .later(JOIN_TIMEOUT - Duration::from_secs(1))
                .is_empty()
        );
        session.later(Duration::from_secs(2));
        assert!(matches!(session.state("typo"), State::Failed(_)));
    }

    #[test]
    fn a_message_is_a_chat_row_with_emotes_and_badges() {
        let mut session = Session::new();
        session.connected("forsen");
        let updates = session.raw(&privmsg(
            "abc",
            "forsen",
            "KEKW LUL hello",
            &[
                ("badge-info", "subscriber/8"),
                ("badges", "broadcaster/1,subscriber/6"),
                ("color", "#FF0000"),
                ("display-name", "Forsen"),
                ("emotes", "25:0-3/1902:5-7"),
                ("user-id", "1"),
            ],
        ));
        assert!(matches!(&updates[..], [Update::Id { id, .. }, Update::Lines { .. }] if id == "1"));
        let rows = rows_of(&updates);
        assert_eq!(rows.len(), 1);
        let chat = chat_of(&rows[0]);
        assert_eq!(chat.name, "Forsen");
        assert_eq!(chat.login, "forsen");
        assert_eq!(chat.id, "abc");
        assert_eq!(chat.text, "KEKW LUL hello");
        assert_eq!(
            chat.emotes,
            vec![(0..4, "25".to_owned()), (5..8, "1902".to_owned())]
        );
        assert_eq!(chat.color, Some(Color(255, 0, 0)));
        let labels: Vec<&str> = chat.chips.iter().map(|chip| chip.label.as_str()).collect();
        // The months of a badge come from `badge-info`, not from the badge's version.
        assert_eq!(labels, ["STREAMER", "SUB"]);
        assert_eq!(rows[0].at.timestamp(), 1700000000);
        assert_eq!(rows[0].styles(), ["message"]);

        // A reply, cheers and a first message.
        let updates = session.raw(&privmsg(
            "def",
            "newbie",
            "cheer100 hi",
            &[
                ("bits", "100"),
                ("display-name", "Newbie"),
                ("first-msg", "1"),
                ("reply-parent-display-name", "Forsen"),
                ("reply-parent-msg-body", "hello\\sthere"),
                ("reply-parent-msg-id", "abc"),
                ("reply-parent-user-id", "1"),
                ("reply-parent-user-login", "forsen"),
            ],
        ));
        let rows = rows_of(&updates);
        let chat = chat_of(&rows[0]);
        assert!(chat.first_message);
        assert_eq!(chat.bits, Some(100));
        assert_eq!(
            chat.reply_to,
            Some(("Forsen".to_owned(), "hello there".to_owned()))
        );
        assert_eq!(chat.color, None);

        // `/me`.
        let updates = session.raw(&privmsg(
            "ghi",
            "someone",
            "\u{1}ACTION waves\u{1}",
            &[("color", "#1E90FF")],
        ));
        let rows = rows_of(&updates);
        let chat = chat_of(&rows[0]);
        assert!(chat.action);
        assert_eq!(chat.text, "waves");
    }

    #[test]
    fn notices_follow_the_toggles_and_announcements_always_show() {
        let mut session = Session::new();
        session.connected("forsen");
        let rows = rows_of(&session.raw(&sub("")));
        assert!(matches!(
            &rows[0].kind,
            Kind::Note {
                note: Note::Sub,
                user: None,
                ..
            }
        ));
        assert_eq!(text(&rows[0]), "fan subscribed with Prime.");
        assert_eq!(rows[0].styles(), ["note", "sub"]);

        // What the user sent with it is kept as a message of its own.
        let rows = rows_of(&session.raw(&sub("thanks")));
        let Kind::Note {
            user: Some(chat), ..
        } = &rows[0].kind
        else {
            panic!("the user's text is missing: {:?}", rows[0]);
        };
        assert_eq!(chat.text, "thanks");
        assert!(chat.chips.is_empty());

        let rows = rows_of(&session.raw(&raid()));
        assert!(matches!(
            &rows[0].kind,
            Kind::Note {
                note: Note::Raid,
                ..
            }
        ));
        assert_eq!(text(&rows[0]), "12 raiders from xqc have joined!");

        session.channels.set_filters(Filters {
            sub_notices: false,
            raids: false,
            ..Filters::default()
        });
        assert!(session.raw(&sub("")).is_empty());
        assert!(session.raw(&raid()).is_empty());
        let rows = rows_of(&session.raw(&announcement("BLUE", "Big news tonight")));
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0]), "Big news tonight");
        assert_eq!(chat_of(&rows[0]).login, "fan");
        assert_eq!(rows[0].styles(), ["message", "announcement", "blue"]);
        let rows = rows_of(&session.raw(&announcement("", "No colour given")));
        assert_eq!(rows[0].styles(), ["message", "announcement", "primary"]);
    }

    #[test]
    fn a_notice_that_names_no_channel_is_an_error() {
        let mut session = Session::new();
        session.join("forsen");
        let updates = session.raw(":tmi.twitch.tv NOTICE * :Login authentication failed");
        assert!(
            matches!(&updates[..], [Update::Error { text }] if text == "Login authentication failed")
        );
        assert_eq!(session.state("forsen"), State::Connecting);
        // A notice for a channel that is still being joined refuses it, and is shown.
        let updates = session.raw(":tmi.twitch.tv NOTICE #forsen :Invalid channel");
        assert!(
            matches!(session.state("forsen"), State::Failed(reason) if reason == "Invalid channel")
        );
        assert_eq!(updates.len(), 2);
        assert_eq!(text(&rows_of(&updates)[0]), "Invalid channel");
        // A notice of a connected channel is only a row.
        session.connected("xqc");
        let updates = session
            .raw("@msg-id=slow_on :tmi.twitch.tv NOTICE #xqc :This room is now in slow mode.");
        assert_eq!(rows_of(&updates).len(), 1);
        assert_eq!(updates.len(), 1);
        assert_eq!(session.state("xqc"), State::Connected);
        // And nothing at all when the user turned notices off.
        session.channels.set_filters(Filters {
            notices: false,
            ..Filters::default()
        });
        assert!(session.raw("@msg-id=slow_off :tmi.twitch.tv NOTICE #xqc :This room is no longer in slow mode.").is_empty());
    }

    #[test]
    fn deleted_and_cleared_messages() {
        let mut session = Session::new();
        session.connected("forsen");
        let updates = session.raw(&clear_msg("abc"));
        assert!(matches!(&updates[..], [Update::Deleted { id, .. }] if id == "abc"));
        let rows = rows_of(&session.raw(&clear_chat("banneduser", &[])));
        assert!(
            matches!(&rows[0].kind, Kind::Note { note: Note::Ban, text, .. } if text == "banneduser has been banned")
        );
        assert_eq!(rows[0].styles(), ["note", "ban"]);
        let rows = rows_of(&session.raw(&clear_chat("someone", &[("ban-duration", "600")])));
        assert!(
            matches!(&rows[0].kind, Kind::Note { note: Note::Timeout, text, .. } if text == "someone has been timed out for 10 minutes")
        );
        let rows = rows_of(&session.raw(&clear_chat("", &[])));
        assert!(
            matches!(&rows[0].kind, Kind::Note { note: Note::Cleared, text, .. } if text == "Chat was cleared by a moderator")
        );
    }

    #[test]
    fn timeouts_can_be_hidden() {
        let mut session = Session::new();
        session.connected("forsen");
        session.channels.set_filters(Filters {
            timeouts: false,
            ..Filters::default()
        });
        let lines = |updates: &[Update]| {
            updates
                .iter()
                .filter(|update| matches!(update, Update::Lines { .. }))
                .count()
        };
        assert_eq!(lines(&session.raw(&clear_chat("someone", &[]))), 0);
        assert_eq!(lines(&session.raw(&clear_chat("", &[]))), 0);
        // Deleting a single message is not a timeout: it still shows.
        assert!(matches!(
            &session.raw(&clear_msg("abc"))[..],
            [Update::Deleted { id, .. }] if id == "abc"
        ));
    }

    #[test]
    fn lengths_and_modes_read_well() {
        assert_eq!(length(Duration::from_secs(1)), "1 second");
        assert_eq!(length(Duration::from_secs(600)), "10 minutes");
        assert_eq!(length(Duration::from_secs(3600)), "1 hour");
        assert_eq!(length(Duration::from_secs(2 * 86400)), "2 days");
        assert_eq!(length(Duration::from_secs(2 * 604800)), "2 weeks");
        assert_eq!(length(Duration::from_secs(90)), "90 seconds");
        assert_eq!(Modes::default().summary(), "");
        assert_eq!(
            Modes {
                slow: Some(Duration::from_secs(30)),
                followers_only: Some(Duration::from_secs(600)),
                subscribers_only: true,
                emote_only: true,
                r9k: true,
            }
            .summary(),
            "slow 30s · followers only 10m+ · subscribers only · emotes only · r9k"
        );
    }

    #[test]
    fn the_replay_file_is_what_twitch_sends() {
        let mut session = Session::new();
        session.up();
        session.join("forsen");
        session.join("xqcow");
        let mut played = 0;
        let mut without_a_row = Vec::new();
        for line in REPLAY
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            let message = parsed(line);
            // The welcome and the reply to our capability request have no type of their own.
            if matches!(message, ServerMessage::Generic(_)) {
                without_a_row.push(line.to_owned());
            } else {
                played += 1;
            }
            // What an emote replaces is a whole word of the text.
            if let ServerMessage::Privmsg(m) = &message {
                let text: Vec<char> = m.message_text.chars().collect();
                for emote in &m.emotes {
                    assert_eq!(
                        text[emote.char_range.clone()].iter().collect::<String>(),
                        emote.code,
                        "{line}"
                    );
                    assert!(!emote.code.contains(' '), "{line}");
                }
            }
            session.channels.handle(Event::Message(message));
        }
        assert_eq!(without_a_row.len(), 2, "{without_a_row:#?}");
        assert!(played >= 30, "{played} lines played");
        assert_eq!(session.state("forsen"), State::Connected);
        assert_eq!(session.state("xqcow"), State::Connected);
        let channels = session.channels;
        assert_eq!(channels.id("forsen").as_deref(), Some("22464610"));
        assert_eq!(channels.id("xqcow").as_deref(), Some("71092938"));
    }
}
