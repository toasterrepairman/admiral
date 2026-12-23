//! One row of a chat: the data a message arrives as, carried by a `glib::Object` so
//! the list models can hold it. Pure data: no network here, no images.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

use chrono::{DateTime, Local, NaiveDate};
use glib::subclass::prelude::*;
use gtk::prelude::*;

use crate::ui::content::Bodies;

/// A colour as Twitch sends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

/// What a row says about a badge: a short label, and the sentence behind it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    /// A CSS class for the label, when the badge has a colour of its own.
    pub style: &'static str,
    pub label: String,
    pub tooltip: String,
}

impl Chip {
    fn new(style: &'static str, label: impl Into<String>, tooltip: impl Into<String>) -> Self {
        Chip {
            style,
            label: label.into(),
            tooltip: tooltip.into(),
        }
    }
}

/// The chips for the `badges` and `badge_info` tags of a message. Names Twitch has
/// not told us about are left out: a row shows nothing rather than a guess.
pub fn chips(badges: &[(String, String)], badge_info: &[(String, String)]) -> Vec<Chip> {
    let info = |name: &str| {
        badge_info
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    let months = |name: &str| {
        info(name)
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|months| *months > 0)
    };
    let duration = |months: u32| {
        let years = months / 12;
        let rest = months % 12;
        match (years, rest) {
            (0, months) => format!("{months} month{}", if months == 1 { "" } else { "s" }),
            (years, 0) => format!("{years} year{}", if years == 1 { "" } else { "s" }),
            (years, rest) => format!("{years} years and {rest} months"),
        }
    };
    let founder = badges.iter().any(|(name, _)| name == "founder");

    badges
        .iter()
        .filter_map(|(name, version)| {
            Some(match name.as_str() {
                "broadcaster" => Chip::new("broadcaster", "STREAMER", "Broadcaster"),
                "moderator" => Chip::new("moderator", "MOD", "Moderator"),
                "vip" => Chip::new("vip", "VIP", "VIP"),
                // A founder carries the subscriber badge as well; one chip is enough.
                "subscribed" | "subscriber" if !founder => {
                    let months = months("subscriber-months");
                    let tier = match (name.as_str(), version.as_str()) {
                        ("subscribed", "0") => Some(("PRIME", "Prime")),
                        ("subscribed", "1") => Some(("T1", "Tier 1")),
                        ("subscribed", "2") => Some(("T2", "Tier 2")),
                        ("subscribed", "3") => Some(("T3", "Tier 3")),
                        _ => None,
                    };
                    let (label, name_) = tier.unwrap_or(("SUB", ""));
                    let tooltip = match (tier.is_none(), months) {
                        (false, None) => format!("{name_} subscriber"),
                        (false, Some(months)) => {
                            format!("{name_} subscriber for {}", duration(months))
                        }
                        (true, None) => "Subscriber".to_owned(),
                        (true, Some(months)) => format!("Subscriber for {}", duration(months)),
                    };
                    let label = if tier.is_none() {
                        months.map_or(label.to_owned(), |months| format!("SUB {months}"))
                    } else {
                        months.map_or(label.to_owned(), |months| format!("{label} {months}"))
                    };
                    Chip::new("subscriber", label, tooltip)
                }
                "founder" => {
                    let months = months("subscriber-months");
                    let tooltip = months.map_or_else(
                        || "Founder".to_owned(),
                        |months| format!("Founder, subscribed for {}", duration(months)),
                    );
                    Chip::new("subscriber", "FOUNDER", tooltip)
                }
                "sub-gifter" => Chip::new("giver", "GIFTER", "Sub Gifter"),
                "sub-gift-leader" => Chip::new("giver", "GIFT LEADER", "Gift Leader"),
                "bits-leader" => Chip::new(
                    "bits",
                    format!("BITS #{version}"),
                    "Bits Leader, in the channel's leaderboard",
                ),
                "bits" => {
                    let bits: u64 = version.parse().ok()?;
                    let short = if bits >= 1_000_000 {
                        format!("{}m", bits / 1_000_000)
                    } else if bits >= 1_000 {
                        format!("{}k", bits / 1_000)
                    } else {
                        bits.to_string()
                    };
                    Chip::new(
                        "bits",
                        format!("BITS {short}"),
                        format!("Cheered {bits} bits in this channel"),
                    )
                }
                "hypesquad" => {
                    let house = match version.as_str() {
                        "1" => "House of Brilliance",
                        "2" => "House of Bravery",
                        "3" => "House of Balance",
                        _ => "a Hype Squad house",
                    };
                    Chip::new("squad", "HYPESQUAD", format!("Member of {house}"))
                }
                "no_video" => Chip::new("mode", "NO VIDEO", "Watching without video"),
                "no_audio" => Chip::new("mode", "NO AUDIO", "Audio muted"),
                "clip-champ" => Chip::new("mode", "CLIP CHAMP", "Clip Champ"),
                "artist" => Chip::new("mode", "ARTIST", "Artist Badge"),
                "ambassador" => Chip::new("mode", "AMBASSADOR", "Ambassador"),
                "partner" => Chip::new("mode", "VERIFIED", "Verified partner"),
                "premium" if version == "1" => Chip::new("mode", "PRIME", "Prime"),
                "premium" => Chip::new("mode", "TURBO", "Turbo"),
                "staff" => Chip::new("staff", "STAFF", "Twitch Staff"),
                "admin" => Chip::new("staff", "ADMIN", "Twitch Admin"),
                "global_mod" => Chip::new("staff", "GLOBAL MOD", "Global Moderator"),
                "anonymous-sub" | "anon-sub-gifter" => {
                    Chip::new("giver", "ANON", "Anonymous gifter")
                }
                _ => return None,
            })
        })
        .collect()
}

/// The text of a user and what is known about them. A message, the text that comes
/// with a notice, and an announcement are all one of these.
#[derive(Clone, Debug, PartialEq)]
pub struct Chat {
    /// Message id, for `CLEARMSG`.
    pub id: String,
    pub login: String,
    pub name: String,
    pub chips: Vec<Chip>,
    /// Who is replied to, and their message.
    pub reply_to: Option<(String, String)>,
    /// Bits cheered by this message.
    pub bits: Option<u64>,
    /// The first time this user writes in the channel.
    pub first_message: bool,
    /// A `/me` action.
    pub action: bool,
    pub color: Option<Color>,
    pub text: String,
    /// Twitch emotes of `text`: the characters each one replaces, and the emote id.
    pub emotes: Vec<(Range<usize>, String)>,
}

impl Chat {
    /// The message with everything the row does not need for the text taken out.
    pub fn text_only(self) -> Chat {
        Chat {
            chips: Vec::new(),
            reply_to: None,
            bits: None,
            first_message: false,
            action: false,
            ..self
        }
    }
}

/// The colour an announcement was sent with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Announcement {
    Primary,
    Blue,
    Green,
    Orange,
    Purple,
}

/// A row of text that no chatter wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// Subscriptions, gifts and paid upgrades.
    Sub,
    Raid,
    /// What the server announces: slower mode, followers-only, errors.
    Notice,
    Timeout,
    Ban,
    /// A moderator cleared the chat.
    Cleared,
}

impl Note {
    /// The class the row gets, for the style sheet.
    pub fn style(self) -> &'static str {
        match self {
            Note::Sub => "sub",
            Note::Raid => "raid",
            Note::Notice => "notice",
            Note::Timeout => "timeout",
            Note::Ban => "ban",
            Note::Cleared => "cleared",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Chat(Chat),
    /// A message the sender paid to have stand out.
    Announcement {
        chat: Chat,
        color: Announcement,
    },
    /// A row of text from the server or a user's action. `user` is the text a user
    /// sent with it, shown under the first line without a name.
    Note {
        note: Note,
        text: String,
        user: Option<Chat>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Data {
    /// When the message reached the server.
    pub at: DateTime<Local>,
    pub kind: Kind,
}

impl Data {
    pub fn note(note: Note, text: impl Into<String>) -> Self {
        Data {
            at: Local::now(),
            kind: Kind::Note {
                note,
                text: text.into(),
                user: None,
            },
        }
    }

    /// The CSS classes of a row that shows this data.
    pub fn styles(&self) -> Vec<&'static str> {
        match &self.kind {
            Kind::Chat(_) => vec!["message"],
            Kind::Announcement { color, .. } => {
                vec!["message", "announcement", Announcement::style(*color)]
            }
            Kind::Note { note, .. } => vec!["note", note.style()],
        }
    }
}

impl Announcement {
    pub fn style(self) -> &'static str {
        match self {
            Announcement::Primary => "primary",
            Announcement::Blue => "blue",
            Announcement::Green => "green",
            Announcement::Orange => "orange",
            Announcement::Purple => "purple",
        }
    }
}

glib::wrapper! {
    /// One row of a chat. The data never changes; only a moderator can mark a
    /// message deleted.
    pub struct Line(ObjectSubclass<Imp>);
}

pub struct Imp {
    data: RefCell<Data>,
    deleted: Cell<bool>,
    /// Whether the message takes the darker of the two tints the Classic and
    /// Compact styles alternate. The model says so; only a moderator taking a
    /// message out of the middle makes it say so again.
    shaded: Cell<bool>,
    /// What the row shows, built by the core the first time a row asks for it and
    /// again whenever what it depends on changes (`generation`).
    cached: RefCell<Option<(u64, Rc<Bodies>)>>,
}

impl Default for Imp {
    fn default() -> Self {
        Imp {
            data: RefCell::new(Data::note(Note::Notice, String::new())),
            deleted: Cell::new(false),
            shaded: Cell::new(false),
            cached: RefCell::new(None),
        }
    }
}

#[glib::object_subclass]
impl ObjectSubclass for Imp {
    const NAME: &'static str = "AdmiralLine";
    type Type = Line;
}

impl ObjectImpl for Imp {
    fn properties() -> &'static [glib::ParamSpec] {
        static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
        PROPERTIES.get_or_init(|| {
            vec![
                glib::ParamSpecBoolean::builder("deleted")
                    .nick("Deleted")
                    .blurb("A moderator deleted the message; it stays, marked as deleted.")
                    .read_only()
                    .build(),
                glib::ParamSpecBoolean::builder("shaded")
                    .nick("Shaded")
                    .blurb("The message takes the darker of the two tints the Classic and Compact styles alternate.")
                    .read_only()
                    .build(),
            ]
        })
    }

    fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
        match pspec.name() {
            "deleted" => self.deleted.get().to_value(),
            "shaded" => self.shaded.get().to_value(),
            _ => unimplemented!("property {}", pspec.name()),
        }
    }
}

impl Line {
    pub fn new(data: Data) -> Self {
        let line: Line = glib::Object::new();
        *line.imp().data.borrow_mut() = data;
        line
    }

    pub fn data(&self) -> std::cell::Ref<'_, Data> {
        self.imp().data.borrow()
    }

    /// The day of the message; rows of one day form a section of the list.
    pub fn date(&self) -> NaiveDate {
        self.imp().data.borrow().at.date_naive()
    }

    /// The id Twitch gave the message, which is what `CLEARMSG` names.
    pub fn message_id(&self) -> Option<String> {
        match &self.imp().data.borrow().kind {
            Kind::Chat(chat) | Kind::Announcement { chat, .. } => Some(chat.id.clone()),
            Kind::Note { .. } => None,
        }
    }

    pub fn is_deleted(&self) -> bool {
        self.imp().deleted.get()
    }

    /// Marks the message deleted (or not); a row that shows it is told.
    pub(crate) fn set_deleted(&self, deleted: bool) {
        if self.imp().deleted.replace(deleted) != deleted {
            self.notify("deleted");
        }
    }

    /// Whether the message takes the darker of the two tints the Classic and
    /// Compact styles alternate. It is the message's, not its row's: given as
    /// the message arrives, so it stays put while messages leave at the front
    /// and rows are reused for others.
    pub fn is_shaded(&self) -> bool {
        self.imp().shaded.get()
    }

    /// Gives the message the other tint (or the same one again); a row that
    /// shows it is told.
    pub(crate) fn set_shaded(&self, shaded: bool) {
        if self.imp().shaded.replace(shaded) != shaded {
            self.notify("shaded");
        }
    }

    /// The rendered text, when it was built for `generation`.
    pub(crate) fn cached(&self, generation: u64) -> Option<Rc<Bodies>> {
        self.imp()
            .cached
            .borrow()
            .as_ref()
            .filter(|(at, _)| *at == generation)
            .map(|(_, content)| Rc::clone(content))
    }

    pub(crate) fn cache(&self, generation: u64, bodies: Rc<Bodies>) {
        *self.imp().cached.borrow_mut() = Some((generation, bodies));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(name, version)| (name.to_string(), version.to_string()))
            .collect()
    }

    #[test]
    fn known_badges_become_chips() {
        let found = chips(
            &tags(&[
                ("broadcaster", "1"),
                ("sub-gifter", "1"),
                ("bits", "5000"),
                ("hypesquad", "2"),
            ]),
            &[],
        );
        let labels: Vec<&str> = found.iter().map(|chip| chip.label.as_str()).collect();
        assert_eq!(labels, ["STREAMER", "GIFTER", "BITS 5k", "HYPESQUAD"]);
        assert!(found[3].tooltip.contains("Bravery"));
    }

    #[test]
    fn subscriber_months_come_from_badge_info() {
        let found = chips(
            &tags(&[("moderator", "1"), ("subscriber", "12")]),
            &tags(&[("subscriber-months", "26")]),
        );
        assert_eq!(found[1].label, "SUB 26");
        assert_eq!(found[1].tooltip, "Subscriber for 2 years and 2 months");

        let prime = chips(
            &tags(&[("subscribed", "0")]),
            &[("subscriber-months".into(), "3".into())],
        );
        assert_eq!(prime[0].label, "PRIME 3");
        assert_eq!(prime[0].tooltip, "Prime subscriber for 3 months");
    }

    #[test]
    fn a_founder_shows_one_chip_and_unknown_names_show_none() {
        let found = chips(
            &tags(&[
                ("founder", "0"),
                ("subscriber", "6"),
                ("something-new", "1"),
                ("bits", "lots"),
            ]),
            &[],
        );
        let labels: Vec<&str> = found.iter().map(|chip| chip.label.as_str()).collect();
        assert_eq!(labels, ["FOUNDER"]);
    }
}
