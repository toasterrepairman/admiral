//! Emotes: provider response parsing, per-channel emote sets and text resolution.
//! The network side is [`fetch`]; the images are kept by `crate::ui::images`.
//! Nothing in this module touches GTK.

pub mod decode;
pub mod fetch;
pub mod text;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;

/// Where an emote comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Twitch,
    SevenTv,
    Bttv,
    Ffz,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Provider::Twitch => "Twitch",
            Provider::SevenTv => "7TV",
            Provider::Bttv => "BetterTTV",
            Provider::Ffz => "FrankerFaceZ",
        }
    }
}

/// The identity of an emote image: enough to build a URL for a theme, a scale
/// and an animation setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Twitch: the CDN path carries the theme, the scale and `default` (animated
    /// GIF where the emote animates) or `static` (a still PNG).
    Twitch { id: String },
    /// 7TV: `host` is `https://cdn.7tv.app/emote/<id>`; the files are `1x.webp` to `4x.webp`.
    SevenTv { host: String },
    /// BetterTTV: `https://cdn.betterttv.net/emote/<id>/<1x|2x|3x>`.
    Bttv { id: String },
    /// FrankerFaceZ names one URL per scale (1, 2 and 4).
    Ffz { urls: [Option<String>; 3] },
}

impl Source {
    /// The image URL for a window `scale` of 1, 2, 3, ... and a theme. Only Twitch
    /// has a still variant of an animated emote; the others return their one file.
    pub fn url(&self, scale: i32, dark: bool, animated: bool) -> Option<String> {
        let scale = scale.clamp(1, 4);
        match self {
            Source::Twitch { id } => Some(format!(
                "https://static-cdn.jtvnw.net/emoticons/v2/{id}/{}/{}/{}.0",
                if animated { "default" } else { "static" },
                if dark { "dark" } else { "light" },
                scale.min(3)
            )),
            Source::SevenTv { host } => Some(format!("{host}/{scale}x.webp")),
            Source::Bttv { id } => Some(format!(
                "https://cdn.betterttv.net/emote/{id}/{}x",
                scale.min(3)
            )),
            Source::Ffz { urls } => urls[match scale {
                1 => 0,
                2 => 1,
                _ => 2,
            }]
            .clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emote {
    pub name: String,
    pub provider: Provider,
    /// Stacked over the emote in front of it instead of taking a place of its own.
    pub zero_width: bool,
    pub source: Source,
    /// Pixels of the 1x file, when the provider's list says so. `None` means a
    /// square is assumed until the image arrives.
    pub size: Option<(u32, u32)>,
}

impl Emote {
    /// A Twitch emote named in the `emotes` tag of a message. The tag gives no name,
    /// so the emote is named after the characters of `text` that its range covers.
    pub fn twitch(id: &str, text: &str, range: &Range<usize>) -> Emote {
        let mut emote = Emote {
            name: String::new(),
            provider: Provider::Twitch,
            zero_width: false,
            source: Source::Twitch { id: id.to_owned() },
            size: None,
        };
        emote.name = text
            .chars()
            .skip(range.start)
            .take(range.end.saturating_sub(range.start))
            .collect();
        emote
    }
}

/// The emotes of one set, by name.
#[derive(Debug, Default)]
pub struct EmoteSet {
    emotes: HashMap<String, Emote>,
}

impl EmoteSet {
    pub fn new(emotes: Vec<Emote>) -> Self {
        EmoteSet {
            emotes: emotes
                .into_iter()
                .map(|emote| (emote.name.clone(), emote))
                .collect(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&Emote> {
        self.emotes.get(name)
    }

    pub fn len(&self) -> usize {
        self.emotes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.emotes.is_empty()
    }
}

/// Everything that can be matched in one channel: the channel's own sets first (in the
/// order of TODO 5), then the global ones.
#[derive(Debug)]
pub struct ChannelEmotes {
    pub channel_id: String,
    pub channel_login: String,
    pub fetched_at: Instant,
    layers: Vec<Arc<EmoteSet>>,
}

impl ChannelEmotes {
    /// `own` holds the channel sets in the order they should win.
    pub fn new(
        channel_id: impl Into<String>,
        channel_login: impl Into<String>,
        own: Vec<Arc<EmoteSet>>,
        globals: &[Arc<EmoteSet>],
    ) -> Self {
        let mut layers = own;
        layers.extend(globals.iter().cloned());
        ChannelEmotes {
            channel_id: channel_id.into(),
            channel_login: channel_login.into(),
            fetched_at: Instant::now(),
            layers,
        }
    }

    pub fn get(&self, name: &str) -> Option<&Emote> {
        self.layers.iter().find_map(|layer| layer.get(name))
    }
}

// ---- 7TV -------------------------------------------------------------------------------

/// Emotes of a `GET https://7tv.io/v3/users/twitch/<id>` or `GET /v3/emote-sets/<id>` body.
pub fn parse_seventv(value: &Value) -> Vec<Emote> {
    let emotes = value
        .pointer("/emote_set/emotes")
        .or_else(|| value.get("emotes"))
        .and_then(Value::as_array);
    emotes
        .map(|list| list.iter().filter_map(seventv_emote).collect())
        .unwrap_or_default()
}

fn seventv_emote(value: &Value) -> Option<Emote> {
    let data = value.get("data")?;
    let name = data.get("name")?.as_str()?;
    let host = data.pointer("/host/url")?.as_str()?;
    let flags = data.get("flags").and_then(Value::as_u64).unwrap_or(0);
    let size = data
        .pointer("/host/files")
        .and_then(Value::as_array)
        .and_then(|files| seventv_size(files));
    Some(Emote {
        name: name.to_owned(),
        provider: Provider::SevenTv,
        zero_width: flags & 256 != 0,
        source: Source::SevenTv {
            host: absolute(host),
        },
        size,
    })
}

/// Pixels of the 1x file, or of the smallest file listed, counted down from its scale.
fn seventv_size(files: &[Value]) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32, u32)> = None;
    for file in files {
        let name = file.get("name")?.as_str()?;
        let (scale, _) = name.split_once('x')?;
        let scale = u32::try_from(scale.parse::<u64>().ok()?).ok()?.max(1);
        let width = u32::try_from(file.get("width")?.as_u64()?).ok()? / scale;
        let height = u32::try_from(file.get("height")?.as_u64()?).ok()? / scale;
        if width > 0 && height > 0 && best.is_none_or(|(s, _, _)| scale < s) {
            best = Some((scale, width, height));
        }
    }
    best.map(|(_, width, height)| (width, height))
}

/// A protocol-relative URL made absolute; anything else is left alone.
fn absolute(url: &str) -> String {
    match url.strip_prefix("//") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    }
}

// ---- BetterTTV -------------------------------------------------------------------------

/// BetterTTV marks its overlay emotes in the API; these are the ones known before that.
const BTTV_OVERLAYS: &[&str] = &[
    "cvHazmat",
    "cvMask",
    "SoSnowy",
    "IceCold",
    "SantaHat",
    "ReinDeer",
    "CandyCane",
    "cvKayak",
    "GunKnife",
];

/// Emotes of a `GET https://api.betterttv.net/3/cached/users/twitch/<id>` body: the
/// channel's own ones and the ones shared from other channels.
pub fn parse_bttv_channel(value: &Value) -> (Vec<Emote>, Vec<Emote>) {
    let list = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(bttv_emote).collect())
            .unwrap_or_default()
    };
    (list("channelEmotes"), list("sharedEmotes"))
}

/// Emotes of a `GET https://api.betterttv.net/3/cached/emotes/global` body.
pub fn parse_bttv_global(value: &Value) -> Vec<Emote> {
    value
        .as_array()
        .map(|list| list.iter().filter_map(bttv_emote).collect())
        .unwrap_or_default()
}

fn bttv_emote(value: &Value) -> Option<Emote> {
    let id = value.get("id")?.as_str()?;
    let name = value.get("code")?.as_str()?;
    let zero_width = value
        .get("modifier")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || BTTV_OVERLAYS.contains(&name);
    Some(Emote {
        name: name.to_owned(),
        provider: Provider::Bttv,
        zero_width,
        source: Source::Bttv { id: id.to_owned() },
        size: None,
    })
}

// ---- FrankerFaceZ ----------------------------------------------------------------------

/// Emotes of a `GET https://api.frankerfacez.com/v1/room/id/<id>` body.
pub fn parse_ffz_channel(value: &Value) -> Vec<Emote> {
    ffz_sets(value.get("sets"), None)
}

/// Emotes of a `GET https://api.frankerfacez.com/v1/set/global` body: the default sets only.
pub fn parse_ffz_global(value: &Value) -> Vec<Emote> {
    let wanted: Vec<String> = value
        .get("default_sets")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().map(|id| id.to_string()).collect())
        .unwrap_or_default();
    ffz_sets(value.get("sets"), Some(wanted.as_slice()))
}

fn ffz_sets(value: Option<&Value>, wanted: Option<&[String]>) -> Vec<Emote> {
    let Some(sets) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    sets.iter()
        .filter(|(id, _)| wanted.is_none_or(|names| names.contains(id)))
        .filter_map(|(_, set)| set.get("emoticons"))
        .filter_map(Value::as_array)
        .flat_map(|list| list.iter().filter_map(ffz_emote))
        .collect()
}

fn ffz_emote(value: &Value) -> Option<Emote> {
    let name = value.get("name")?.as_str()?;
    let urls = value.get("urls")?;
    let url = |key: &str| {
        urls.get(key)
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .map(absolute)
    };
    let urls = [url("1"), url("2"), url("4")];
    let size = match (
        value.get("width").and_then(Value::as_u64),
        value.get("height").and_then(Value::as_u64),
    ) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
        _ => None,
    };
    Some(Emote {
        name: name.to_owned(),
        provider: Provider::Ffz,
        zero_width: value
            .get("modifier")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        source: Source::Ffz { urls },
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Provider responses saved on 2026-11-24. The 7TV ones are trimmed: owner
    // objects and non-WebP files are dropped, and the channel set keeps its
    // first 40 emotes and 20 more zero-width ones from further down the list.
    const SEVENTV_GLOBAL: &str = include_str!("fixtures/seventv-global.json");
    const SEVENTV_CHANNEL: &str = include_str!("fixtures/seventv-channel-xqc.json");
    const SEVENTV_404: &str = include_str!("fixtures/seventv-channel-404.json");
    const BTTV_GLOBAL: &str = include_str!("fixtures/bttv-global.json");
    const FFZ_GLOBAL: &str = include_str!("fixtures/ffz-global.json");
    const FFZ_ROOM: &str = include_str!("fixtures/ffz-room.json");

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).expect("a saved response parses")
    }

    fn zero_width(emotes: &[Emote]) -> Vec<&str> {
        emotes
            .iter()
            .filter(|e| e.zero_width)
            .map(|e| e.name.as_str())
            .collect()
    }

    #[test]
    fn seventv_global() {
        let emotes = parse_seventv(&parse(SEVENTV_GLOBAL));
        assert_eq!(emotes.len(), 45);
        assert_eq!(zero_width(&emotes), ["RainTime", "PETPET", "SteerR"]);
        let petpet = emotes.iter().find(|e| e.name == "PETPET").unwrap();
        assert_eq!(petpet.size, Some((32, 32)));
        assert_eq!(
            petpet.source.url(2, true, true).as_deref(),
            Some("https://cdn.7tv.app/emote/01FE3XY508000AA32JP519W2EW/2x.webp")
        );
        let cinema = emotes.iter().find(|e| e.name == "Cinema").unwrap();
        assert_eq!(cinema.size, Some((85, 32)));
        assert!(emotes.iter().all(|e| e.provider == Provider::SevenTv));
    }

    #[test]
    fn seventv_channel() {
        let emotes = parse_seventv(&parse(SEVENTV_CHANNEL));
        assert_eq!(emotes.len(), 60);
        assert_eq!(zero_width(&emotes).len(), 21);
        assert!(zero_width(&emotes).contains(&"IceCold"));
        assert!(emotes.iter().any(|e| e.name == "GAMBA"));
        // No set in the body of a 404: a channel without 7TV.
        assert!(parse_seventv(&parse(SEVENTV_404)).is_empty());
    }

    #[test]
    fn bttv_lists() {
        let emotes = parse_bttv_global(&parse(BTTV_GLOBAL));
        assert_eq!(emotes.len(), 65);
        // The first two are overlays only by the static list; the order is the list's.
        assert_eq!(
            zero_width(&emotes),
            [
                "cvHazmat", "cvMask", "c!", "h!", "l!", "r!", "v!", "z!", "w!", "p!", "s!"
            ]
        );
        assert_eq!(
            emotes[0].source.url(1, false, true).as_deref(),
            Some(
                String::from(format!(
                    "https://cdn.betterttv.net/emote/{}/1x",
                    emotes[0].id()
                ))
                .as_str()
            )
        );
        let channel = serde_json::json!({
            "channelEmotes": [{"id": "5e26b1c0c0796f6cb6006f0f", "code": "KEKW", "imageType": "png", "animated": false, "modifier": false}],
            "sharedEmotes": [{"id": "5559e0bae2996e243ff5f334", "code": "SoSnowy", "imageType": "png", "animated": false, "modifier": true, "originId": "x"}]
        });
        let (own, shared) = parse_bttv_channel(&channel);
        assert_eq!((own.len(), shared.len()), (1, 1));
        assert!(!own[0].zero_width);
        assert!(shared[0].zero_width);
        assert_eq!(
            own[0].source.url(1, false, true).as_deref(),
            Some("https://cdn.betterttv.net/emote/5e26b1c0c0796f6cb6006f0f/1x")
        );
    }

    trait Id {
        fn id(&self) -> &str;
    }

    impl Id for Emote {
        fn id(&self) -> &str {
            match &self.source {
                Source::Bttv { id } => id,
                _ => "",
            }
        }
    }

    #[test]
    fn ffz_room_and_global() {
        let room = parse_ffz_channel(&parse(FFZ_ROOM));
        assert_eq!(room.len(), 80);
        assert!(room.iter().all(
            |e| matches!(&e.source, Source::Ffz { urls } if urls.iter().all(Option::is_some))
        ));
        let ghetti = room.iter().find(|e| e.name == "pajaGhetti").unwrap();
        assert_eq!(ghetti.size, Some((41, 20)));
        assert_eq!(
            ghetti.source.url(2, false, true).as_deref(),
            Some("https://cdn.frankerfacez.com/emote/155074/2")
        );
        assert_eq!(
            ghetti.source.url(3, false, true).as_deref(),
            Some("https://cdn.frankerfacez.com/emote/155074/4")
        );
        // Only the default sets count, and set 1532818 is not one of them.
        let global = parse_ffz_global(&parse(FFZ_GLOBAL));
        assert_eq!(global.len(), 15);
        assert_eq!(zero_width(&global), ["ffzW", "ffzX", "ffzY", "ffzCursed"]);
        assert!(
            global
                .iter()
                .all(|e| e.name != "ZrehplaR" || e.source.url(1, false, true).is_some())
        );
    }

    #[test]
    fn tolerates_junk() {
        for junk in [
            serde_json::json!({}),
            serde_json::json!(null),
            serde_json::json!([]),
            serde_json::json!("x"),
            serde_json::json!({"emotes": [{"data": {"name": "x"}}]}),
            serde_json::json!({"sets": {"1": {"emoticons": [{"name": "x"}]}}, "default_sets": [1]}),
        ] {
            assert!(parse_seventv(&junk).is_empty());
            let (own, shared) = parse_bttv_channel(&junk);
            assert!(own.is_empty() && shared.is_empty());
            assert!(parse_bttv_global(&junk).is_empty());
            assert!(parse_ffz_channel(&junk).is_empty());
        }
        let global = parse_ffz_global(&serde_json::json!({
            "sets": {"1": {"emoticons": [{"name": "x", "urls": {"1": "//cdn.frankerfacez.com/emote/1/1"}}]}},
            "default_sets": [1]
        }));
        assert_eq!(global.len(), 1);
        assert_eq!(
            global[0].source.url(1, false, true).as_deref(),
            Some("https://cdn.frankerfacez.com/emote/1/1")
        );
        assert!(global[0].source.url(2, false, true).is_none());
    }

    #[test]
    fn twitch_urls() {
        let kappa = Emote::twitch("25", "hi Kappa", &(3..8)).source;
        assert_eq!(Emote::twitch("25", "hi Kappa", &(3..8)).name, "Kappa");
        assert_eq!(
            kappa.url(3, true, true).as_deref(),
            Some("https://static-cdn.jtvnw.net/emoticons/v2/25/default/dark/3.0")
        );
        assert_eq!(
            kappa.url(1, false, true).as_deref(),
            Some("https://static-cdn.jtvnw.net/emoticons/v2/25/default/light/1.0")
        );
        // Still variant, and a scale above 3 asks for 3.
        assert_eq!(
            kappa.url(4, false, false).as_deref(),
            Some("https://static-cdn.jtvnw.net/emoticons/v2/25/static/light/3.0")
        );
        let dino = Emote::twitch(
            "emotesv2_dcd06b30a5c24f6eb871e8f5edbd44f7",
            "DinoDance",
            &(0..9),
        );
        assert_eq!(dino.name, "DinoDance");
        assert!(
            dino.source
                .url(2, true, true)
                .unwrap()
                .contains("/emotesv2_dcd06b30a5c24f6eb871e8f5edbd44f7/default/dark/2.0")
        );
    }

    #[test]
    fn channel_order_is_kept() {
        let own = EmoteSet::new(vec![emote("KEKW", Provider::Bttv)]);
        let global = EmoteSet::new(vec![
            emote("KEKW", Provider::SevenTv),
            emote("catJAM", Provider::SevenTv),
        ]);
        let channel = ChannelEmotes::new("1", "x", vec![Arc::new(own)], &[Arc::new(global)]);
        assert_eq!(channel.get("KEKW").unwrap().provider, Provider::Bttv);
        assert_eq!(channel.get("catJAM").unwrap().provider, Provider::SevenTv);
        assert!(channel.get("nope").is_none());
    }

    fn emote(name: &str, provider: Provider) -> Emote {
        Emote {
            name: name.to_owned(),
            provider,
            zero_width: false,
            source: Source::Bttv {
                id: name.to_owned(),
            },
            size: None,
        }
    }
}
