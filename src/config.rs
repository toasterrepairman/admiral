//! The two configuration files in the user's configuration directory:
//! `favorites.toml`, the channels visited and starred, and `settings.toml`.
//!
//! Reading never panics. A file that cannot be parsed is moved aside as `.bak`
//! and not overwritten; what went wrong is returned for the window to show.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;

pub const FAVORITES_FILE: &str = "favorites.toml";
pub const SETTINGS_FILE: &str = "settings.toml";

/// Limits for the settings a typed file can set outside the dialog's range.
const FONT_SCALE: (f64, f64) = (0.5, 3.0);
const EMOTE_SIZE: (i32, i32) = (8, 128);
const MESSAGE_CAP: (usize, usize) = (50, 50_000);
/// How dark the alternating rows of the Classic and Compact styles are, in
/// percent of the theme's text colour.
const ROW_DARKENING: (u32, u32) = (0, 50);

// ---- Favourites ------------------------------------------------------------------------

/// The channel list: every channel opened so far, and the ones starred.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Favorites {
    /// Sorted logins: the history the channel entry completes from.
    pub channels: Vec<String>,
    /// The ones pinned to the top of the list; each is also in `channels`.
    pub starred: Vec<String>,
}

impl Favorites {
    /// Remembers a visited channel. Says whether the list changed.
    pub fn visit(&mut self, channel: &str) -> bool {
        let before = self.channels.len();
        self.channels.push(login(channel));
        self.normalize();
        before != self.channels.len()
    }

    /// Forgets a channel and its star. Says whether the list changed.
    pub fn forget(&mut self, channel: &str) -> bool {
        let channel = login(channel);
        let before = (self.channels.len(), self.starred.len());
        self.channels.retain(|c| *c != channel);
        self.starred.retain(|c| *c != channel);
        before != (self.channels.len(), self.starred.len())
    }

    pub fn is_starred(&self, channel: &str) -> bool {
        self.starred.iter().any(|c| *c == login(channel))
    }

    /// Stars or unstars a channel, remembering it if needed. Says whether the
    /// list changed.
    pub fn set_starred(&mut self, channel: &str, starred: bool) -> bool {
        let before = self.starred.len();
        if starred {
            self.starred.push(login(channel));
            self.channels.push(login(channel));
        } else {
            let channel = login(channel);
            self.starred.retain(|c| *c != channel);
        }
        self.normalize();
        before != self.starred.len()
    }

    /// The channels that start with `prefix`, starred ones first.
    pub fn completions<'a>(&'a self, prefix: &str) -> Vec<&'a str> {
        let prefix = prefix.trim().to_lowercase();
        let mut found: Vec<&str> = self
            .channels
            .iter()
            .map(String::as_str)
            .filter(|channel| channel.starts_with(&prefix))
            .collect();
        // A stable sort keeps both groups alphabetical.
        found.sort_by_key(|channel| !self.is_starred(channel));
        found
    }

    /// Logins are lowercase, unique and sorted; a star needs its channel.
    fn normalize(&mut self) {
        for list in [&mut self.channels, &mut self.starred] {
            for channel in list.iter_mut() {
                *channel = login(channel);
            }
            list.retain(|channel| !channel.is_empty());
            list.sort();
            list.dedup();
        }
        self.starred
            .retain(|starred| self.channels.contains(starred));
    }
}

/// A channel login as the app keeps it: without `#`, trimmed and lowercase.
pub(crate) fn login(channel: &str) -> String {
    channel.trim().trim_start_matches('#').trim().to_lowercase()
}

// ---- Settings --------------------------------------------------------------------------

/// How the chat list lays a message out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageStyle {
    /// The same lines, edge to edge, and every second row tinted.
    Classic,
    /// Classic without the time, the name in front of the message on its line.
    Compact,
    /// A bubble per message, under a line with the badges, the name and the time.
    /// A file that names a style this version does not know asks for it, so it
    /// stays last: the one serde falls back on has to be.
    #[default]
    #[serde(other)]
    Modern,
}

impl MessageStyle {
    /// The styles in the order the settings dialog lists them.
    pub const ALL: [MessageStyle; 3] = [
        MessageStyle::Modern,
        MessageStyle::Classic,
        MessageStyle::Compact,
    ];

    /// Its name in the settings dialog.
    pub fn label(self) -> &'static str {
        match self {
            MessageStyle::Modern => "Modern",
            MessageStyle::Classic => "Classic",
            MessageStyle::Compact => "Compact",
        }
    }

    /// What the settings dialog says of it.
    pub fn description(self) -> &'static str {
        match self {
            MessageStyle::Modern => "A bubble per message, under its badges, name and time",
            MessageStyle::Classic => "Edge to edge, every second row tinted, with the time",
            MessageStyle::Compact => "As Classic, without the time: the name starts the message",
        }
    }

    /// The class a row and the chat list carry in this style, for the style sheet.
    pub fn class(self) -> &'static str {
        match self {
            MessageStyle::Modern => "modern",
            MessageStyle::Classic => "classic",
            MessageStyle::Compact => "compact",
        }
    }

    /// Whether every second row is tinted: the row darkening is for these.
    pub fn alternates(self) -> bool {
        !matches!(self, MessageStyle::Modern)
    }

    /// Whether the name stands in front of the message instead of over it, on
    /// a line of its own with the time.
    pub fn inline(self) -> bool {
        matches!(self, MessageStyle::Compact)
    }
}

/// Everything the settings dialog edits, plus the channels of the last run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Text size as a factor of the system font size.
    pub font_scale: f64,
    /// How the chat list lays a message out.
    pub message_style: MessageStyle,
    /// How dark the tinted rows are, in percent: the other rows half of it.
    pub row_darkening: u32,
    /// Height of an emote, in logical px.
    pub emote_size: i32,
    pub show_timestamps: bool,
    /// A 24-hour clock instead of 12-hour.
    pub clock_24h: bool,
    /// Animated emotes move.
    pub animations: bool,
    /// Messages kept per channel.
    pub message_cap: usize,
    pub show_badges: bool,
    /// Subscriptions, gifts and paid upgrades.
    pub show_sub_notices: bool,
    pub show_raids: bool,
    /// Timeouts and bans.
    pub show_timeouts: bool,
    /// A deleted message stays in the chat, marked as deleted.
    pub show_deleted: bool,
    /// What the server announces: slower mode, followers-only, errors.
    pub show_notices: bool,
    /// The channels open when the app last closed, and which one was in front.
    pub session: Vec<String>,
    pub active: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            font_scale: 1.0,
            message_style: MessageStyle::Modern,
            row_darkening: 10,
            emote_size: 28,
            show_timestamps: true,
            clock_24h: false,
            animations: true,
            message_cap: 500,
            show_badges: true,
            show_sub_notices: true,
            show_raids: true,
            show_timeouts: true,
            show_deleted: true,
            show_notices: true,
            session: Vec::new(),
            active: None,
        }
    }
}

impl Settings {
    /// The settings with every number inside the range the dialog allows.
    pub fn clamped(mut self) -> Self {
        self.font_scale = if self.font_scale.is_finite() {
            self.font_scale.clamp(FONT_SCALE.0, FONT_SCALE.1)
        } else {
            1.0
        };
        self.emote_size = self.emote_size.clamp(EMOTE_SIZE.0, EMOTE_SIZE.1);
        self.message_cap = self.message_cap.clamp(MESSAGE_CAP.0, MESSAGE_CAP.1);
        self.row_darkening = self.row_darkening.clamp(ROW_DARKENING.0, ROW_DARKENING.1);
        let mut session = Vec::new();
        for channel in self.session.drain(..) {
            let channel = login(&channel);
            // Logins are 4 to 25 characters; longer ones are not worth keeping.
            if !channel.is_empty() && channel.len() <= 25 && !session.contains(&channel) {
                session.push(channel);
            }
        }
        self.session = session;
        self.active = self
            .active
            .take()
            .map(|channel| login(&channel))
            .filter(|channel| self.session.contains(channel));
        self
    }
}

// ---- Files -----------------------------------------------------------------------------

/// Where the two files are.
#[derive(Debug)]
pub struct ConfigDir {
    directory: PathBuf,
    /// Files that could not be parsed and could not be moved aside. They are
    /// never overwritten.
    kept: RefCell<Vec<PathBuf>>,
}

impl ConfigDir {
    /// `admiral` in the user's configuration directory (`$XDG_CONFIG_HOME`).
    pub fn system() -> Self {
        ConfigDir::at(glib::user_config_dir().join("admiral"))
    }

    pub fn at(directory: impl Into<PathBuf>) -> Self {
        ConfigDir {
            directory: directory.into(),
            kept: RefCell::new(Vec::new()),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn load_favorites(&self) -> (Favorites, Option<String>) {
        let mut favorites = self.load::<Favorites>(FAVORITES_FILE);
        favorites.0.normalize();
        favorites
    }

    pub fn save_favorites(&self, favorites: &Favorites) -> io::Result<()> {
        let mut favorites = favorites.clone();
        favorites.normalize();
        self.save(FAVORITES_FILE, &favorites)
    }

    pub fn load_settings(&self) -> (Settings, Option<String>) {
        let (settings, problem) = self.load::<Settings>(SETTINGS_FILE);
        (settings.clamped(), problem)
    }

    pub fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        self.save(SETTINGS_FILE, &settings.clone().clamped())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    /// Reads a file: its values, and what went wrong when they are not the
    /// file's. A missing file is not a problem; the defaults are returned.
    fn load<T>(&self, name: &str) -> (T, Option<String>)
    where
        T: DeserializeOwned + Default,
    {
        let path = self.path(name);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return (T::default(), None),
            Err(error) => {
                return (
                    T::default(),
                    Some(format!("{name} could not be read: {error}")),
                );
            }
        };
        match toml::from_str(&text) {
            Ok(value) => (value, None),
            Err(error) => {
                let backup = self.backup(&path);
                match fs::rename(&path, &backup) {
                    Ok(()) => (
                        T::default(),
                        Some(format!(
                            "{name} could not be read ({error}). It was moved to {} and this run starts from defaults.",
                            backup.file_name().unwrap_or_default().to_string_lossy()
                        )),
                    ),
                    Err(why) => {
                        self.kept.borrow_mut().push(path);
                        (
                            T::default(),
                            Some(format!(
                                "{name} could not be read ({error}) and not be moved aside ({why}). It is left alone and this run starts from defaults."
                            )),
                        )
                    }
                }
            }
        }
    }

    /// Writes a file as a whole or not at all.
    fn save<T>(&self, name: &str, value: &T) -> io::Result<()>
    where
        T: Serialize,
    {
        let path = self.path(name);
        if self.kept.borrow().contains(&path) {
            return Err(io::Error::other(format!(
                "{name} could not be read earlier and is left alone"
            )));
        }
        let text = toml::to_string(value).map_err(|error| io::Error::other(error.to_string()))?;
        write(&path, &text)
    }

    fn backup(&self, path: &Path) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".bak");
        self.directory.join(name)
    }
}

/// Writes `text` to a temporary file next to `path` and renames it into place,
/// so the file is always either the old or the new content.
fn write(path: &Path, text: &str) -> io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    let temporary = path.with_file_name(name);
    let result = (|| {
        if let Some(directory) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(directory)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// An empty directory for one test; gone when the test is done with it.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let path =
                std::env::temp_dir().join(format!("admiral-config-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("a scratch directory");
            Scratch(path)
        }

        fn get(&self) -> &Path {
            &self.0
        }

        fn text(&self, name: &str) -> String {
            fs::read_to_string(self.0.join(name)).expect("the file exists")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn no_file_means_defaults_and_nothing_is_written() {
        let scratch = Scratch::new("missing");
        let config = ConfigDir::at(scratch.get().join("admiral"));
        let (favorites, problem) = config.load_favorites();
        assert_eq!((favorites, problem), (Favorites::default(), None));
        let (settings, problem) = config.load_settings();
        assert_eq!((settings, problem), (Settings::default(), None));
        assert!(!config.directory().exists());
    }

    #[test]
    fn favorites_change_only_when_they_change() {
        let mut favorites = Favorites::default();
        assert!(favorites.visit("Forsen"));
        assert!(favorites.visit("xqc"));
        // Known, and case is not a difference.
        assert!(!favorites.visit("FORSEN"));
        assert_eq!(favorites.channels, ["forsen", "xqc"]);

        // A star remembers its channel.
        assert!(favorites.set_starred("LIRIK", true));
        assert!(!favorites.set_starred("lirik", true));
        assert_eq!(favorites.starred, ["lirik"]);
        assert!(favorites.is_starred("Lirik"));
        assert!(!favorites.set_starred("nobody", false));

        // Completion: starred first, then the rest, each group alphabetical.
        assert!(favorites.set_starred("xqc", true));
        assert_eq!(favorites.completions(""), ["lirik", "xqc", "forsen"]);
        assert_eq!(favorites.completions(" X"), ["xqc"]);
        assert!(favorites.completions("y").is_empty());

        // Forgetting takes the star with it.
        assert!(favorites.forget("xqc"));
        assert!(!favorites.forget("xqc"));
        assert_eq!(
            (favorites.channels.clone(), favorites.starred.clone()),
            (
                vec!["forsen".to_owned(), "lirik".to_owned()],
                vec!["lirik".to_owned()]
            )
        );

        let scratch = Scratch::new("favorites");
        let config = ConfigDir::at(scratch.get());
        config
            .save_favorites(&favorites)
            .expect("the directory is made");
        assert_eq!(config.load_favorites(), (favorites, None));
    }

    #[test]
    fn the_old_file_still_reads() {
        let scratch = Scratch::new("old");
        let config = ConfigDir::at(scratch.get());
        fs::write(
            scratch.get().join(FAVORITES_FILE),
            "channels = [\"forsen\", \"xqc\", \"Forsen\", \"\"]\nstarred = [\"xqc\", \"gone\"]\nbackground_color = \"#1e1e2e\"\n",
        )
        .expect("a file");
        let (favorites, problem) = config.load_favorites();
        assert_eq!(problem, None);
        assert_eq!(favorites.channels, ["forsen", "xqc"]);
        // A star without its channel is dropped.
        assert_eq!(favorites.starred, ["xqc"]);
        // The background colour went with the WebKit view (D7).
        config.save_favorites(&favorites).unwrap();
        let text = scratch.text(FAVORITES_FILE);
        assert_eq!(
            text,
            "channels = [\"forsen\", \"xqc\"]\nstarred = [\"xqc\"]\n"
        );
    }

    #[test]
    fn a_broken_file_is_kept_aside() {
        let scratch = Scratch::new("broken");
        let config = ConfigDir::at(scratch.get());
        let broken = "channels = [\"xqc\"\nstarred = []\n";
        fs::write(scratch.get().join(FAVORITES_FILE), broken).unwrap();
        let (favorites, problem) = config.load_favorites();
        assert_eq!(favorites, Favorites::default());
        let problem = problem.expect("the user hears about it");
        assert!(
            problem.starts_with("favorites.toml could not be read ("),
            "{problem}"
        );
        assert!(
            problem
                .ends_with("It was moved to favorites.toml.bak and this run starts from defaults."),
            "{problem}"
        );
        assert_eq!(scratch.text("favorites.toml.bak"), broken);
        assert!(!scratch.get().join(FAVORITES_FILE).exists());

        // Saving makes a new file and leaves the backup alone.
        let mut favorites = Favorites::default();
        favorites.visit("pajlada");
        config.save_favorites(&favorites).unwrap();
        assert_eq!(scratch.text("favorites.toml.bak"), broken);
        assert_eq!(config.load_favorites(), (favorites, None));
        assert!(!scratch.get().join("favorites.toml.new").exists());

        // The settings file is treated the same way.
        fs::write(scratch.get().join(SETTINGS_FILE), "show_badges = \"yes\"\n").unwrap();
        let (settings, problem) = config.load_settings();
        assert_eq!(settings, Settings::default());
        assert!(problem.unwrap().contains("settings.toml.bak"));
        assert_eq!(scratch.text("settings.toml.bak"), "show_badges = \"yes\"\n");
    }

    #[test]
    fn a_file_that_stays_is_never_overwritten() {
        let scratch = Scratch::new("kept");
        let config = ConfigDir::at(scratch.get());
        let mut favorites = Favorites::default();
        favorites.visit("xqc");
        config.save_favorites(&favorites).unwrap();
        // Not writable any more, so the broken file below cannot move aside.
        fs::write(scratch.get().join(FAVORITES_FILE), "channels = [\n").unwrap();
        fs::set_permissions(scratch.get(), fs::Permissions::from_mode(0o555)).unwrap();
        let (empty, problem) = config.load_favorites();
        assert_eq!(empty, Favorites::default());
        let problem = problem.unwrap();
        assert!(
            problem.contains("could not be read") && problem.contains("not be moved aside"),
            "{problem}"
        );
        assert_eq!(scratch.text(FAVORITES_FILE), "channels = [\n");
        assert!(config.save_favorites(&favorites).is_err());
        assert_eq!(scratch.text(FAVORITES_FILE), "channels = [\n");
        assert!(!scratch.get().join("favorites.toml.bak").exists());
    }

    #[test]
    fn settings_fill_in_what_is_missing_and_clamp_what_is_not() {
        let scratch = Scratch::new("settings");
        let config = ConfigDir::at(scratch.get());
        fs::write(
            scratch.get().join(SETTINGS_FILE),
            "emote_size = 4\nfont_scale = nan\nmessage_cap = 0\nshow_badges = false\nsession = [\"XQC\", \"\", \"a_channel_name_way_too_long_for_twitch\"]\nactive = \"nobody\"\n",
        )
        .unwrap();
        let (settings, problem) = config.load_settings();
        assert_eq!(problem, None);
        assert_eq!(settings.emote_size, 8);
        assert_eq!(settings.font_scale, 1.0);
        assert_eq!(settings.message_cap, 50);
        assert!(!settings.show_badges);
        assert_eq!(settings.session, ["xqc"]);
        assert_eq!(settings.active, None);
        assert!(settings.show_timestamps && settings.animations && settings.show_raids);

        let mut upper = settings.clone();
        upper.emote_size = 400;
        upper.font_scale = f64::INFINITY;
        upper.message_cap = usize::MAX;
        upper.active = Some(" XQC ".to_owned());
        let upper = upper.clamped();
        assert_eq!(
            (upper.emote_size, upper.font_scale, upper.message_cap),
            (128, 1.0, 50_000)
        );
        assert_eq!(upper.active.as_deref(), Some("xqc"));

        config.save_settings(&upper).unwrap();
        assert_eq!(config.load_settings(), (upper, None));
        // Nothing is left over from the write.
        assert_eq!(fs::read_dir(scratch.get()).unwrap().count(), 1);
    }

    #[test]
    fn the_message_style_is_kept_by_name() {
        let scratch = Scratch::new("style");
        let config = ConfigDir::at(scratch.get());
        fs::write(
            scratch.get().join(SETTINGS_FILE),
            "message_style = \"compact\"\nrow_darkening = 90\n",
        )
        .unwrap();
        let (settings, problem) = config.load_settings();
        assert_eq!(problem, None);
        assert_eq!(settings.message_style, MessageStyle::Compact);
        assert_eq!(settings.row_darkening, 50);
        assert!(
            settings.show_timestamps,
            "the rest is still the default; the style decides alone"
        );

        // Written back in the words the dialog shows, and read the same.
        config.save_settings(&settings).unwrap();
        let text = scratch.text(SETTINGS_FILE);
        assert!(text.contains("message_style = \"compact\"\n"), "{text}");
        assert!(text.contains("row_darkening = 50\n"), "{text}");
        assert_eq!(config.load_settings(), (settings, None));

        // What only a later version knows is not a broken file: it is Modern.
        fs::write(
            scratch.get().join(SETTINGS_FILE),
            "message_style = \"neon\"\nrow_darkening = 3\n",
        )
        .unwrap();
        let (settings, problem) = config.load_settings();
        assert_eq!(problem, None);
        assert_eq!(settings.message_style, MessageStyle::Modern);
        assert_eq!(settings.row_darkening, 3);
        assert_eq!(
            MessageStyle::ALL.map(MessageStyle::label),
            ["Modern", "Classic", "Compact"]
        );
        assert_eq!(
            MessageStyle::ALL.map(MessageStyle::class),
            ["modern", "classic", "compact"]
        );
        assert!(MessageStyle::Classic.alternates() && !MessageStyle::Classic.inline());
        assert!(MessageStyle::Compact.alternates() && MessageStyle::Compact.inline());
        assert!(!MessageStyle::Modern.alternates() && !MessageStyle::Modern.inline());
    }
}
