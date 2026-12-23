//! What a row shows of its text: the message with emotes placed, links marked
//! and cheers stressed, in colours that work on the theme. The core builds it the
//! first time a row shows the message, and again whenever what it depends on
//! changes. Main loop only: placing an emote may ask for its image.

use std::ops::Range;
use std::rc::Rc;

use gtk::pango;

use super::body::{Content, InlineImage, OBJECT, shape_attribute};
use super::images::{ImageOptions, ImageStore};
use crate::emotes::ChannelEmotes;
use crate::emotes::text::{Segment, resolve};
use crate::line::{Chat, Color, Data, Kind};

/// Everything a row shows of one `Line`.
pub struct Bodies {
    /// The message. For a note, the text the user sent with it.
    pub text: Rc<Content>,
}

/// What building a body depends on besides the message.
pub struct Parts<'a> {
    /// The emotes that can appear in the channel, once their lists have arrived.
    pub emotes: Option<&'a ChannelEmotes>,
    pub images: &'a ImageStore,
    pub options: ImageOptions,
    /// The theme, for the colours that have no version that suits both.
    pub dark: bool,
    /// The message starts with its name and a colon, as the Compact style lays
    /// it out; otherwise the name stands over the message.
    pub inline_name: bool,
}

/// Twitch's own palette for chatters who picked no colour.
const PALETTE: [Color; 15] = [
    Color(0xFF, 0x00, 0x00),
    Color(0x00, 0x00, 0xFF),
    Color(0x00, 0xFF, 0x00),
    Color(0xB2, 0x22, 0x22),
    Color(0xFF, 0x7F, 0x50),
    Color(0x9A, 0xCD, 0x32),
    Color(0xFF, 0x45, 0x00),
    Color(0x2E, 0x8B, 0x57),
    Color(0xDA, 0xA5, 0x20),
    Color(0xD2, 0x69, 0x1E),
    Color(0x5F, 0x9E, 0xA0),
    Color(0x1E, 0x90, 0xFF),
    Color(0xFF, 0x69, 0xB4),
    Color(0x8A, 0x2B, 0xE2),
    Color(0x00, 0xFF, 0x7F),
];

/// The colour of a cheer, whichever theme is on.
const CHEER: (Color, Color) = (Color(0xE5, 0xB0, 0x00), Color(0x9C, 0x6B, 0x00));

/// What a row shows of `data`.
pub fn build(data: &Data, parts: &Parts) -> Bodies {
    let chat = match &data.kind {
        Kind::Chat(chat) => Some(chat),
        Kind::Announcement { chat, .. } => Some(chat),
        Kind::Note {
            user: Some(chat), ..
        } => Some(chat),
        Kind::Note { user: None, .. } => None,
    };
    Bodies {
        text: chat.map_or_else(
            || Rc::new(Content::empty()),
            |chat| Rc::new(message(chat, parts)),
        ),
    }
}

fn message(chat: &Chat, parts: &Parts) -> Content {
    let lookup = |word: &str| parts.emotes.and_then(|set| set.get(word).cloned());
    let mut text = String::new();
    let mut markup = String::new();
    let mut links = 0usize;
    let mut cheers = Vec::new();
    let mut images = Vec::new();
    let attributes = pango::AttrList::new();

    // A `/me` has no name in its header: the name starts the body instead. So
    // it does where the style puts it in front of the message, after a colon.
    let inline = parts.inline_name && !chat.action;
    if chat.action || inline {
        text.push_str(&chat.name);
        escape(&chat.name, &mut markup);
    }
    if inline {
        text.push_str(": ");
        markup.push_str(": ");
    }
    if chat.action && !chat.text.is_empty() {
        text.push(' ');
        markup.push(' ');
    }
    for segment in resolve(&chat.text, &chat.emotes, &lookup) {
        match segment {
            Segment::Text(part) => {
                let base = text.len();
                let mut cursor = 0;
                for (start, end, word) in words(&part) {
                    let gap = &part[cursor..start];
                    text.push_str(gap);
                    escape(gap, &mut markup);
                    cursor = end;

                    text.push_str(word);
                    if let Some(range) = link(word) {
                        links += 1;
                        escape(&word[..range.start], &mut markup);
                        markup.push_str("<a href=\"");
                        escape_attribute(&word[range.clone()], &mut markup);
                        markup.push_str("\">");
                        escape(&word[range.clone()], &mut markup);
                        markup.push_str("</a>");
                        escape(&word[range.end..], &mut markup);
                    } else {
                        escape(word, &mut markup);
                    }
                    if let Some(amount) = cheer(word).filter(|_| chat.bits.is_some()) {
                        cheers.push((base + start..base + end, amount));
                    }
                }
                let rest = &part[cursor..];
                text.push_str(rest);
                escape(rest, &mut markup);
            }
            Segment::Image(emotes) => {
                // An emote without a file is shown by its name rather than by an empty box.
                let Some(image) = parts.images.place(&emotes, parts.options) else {
                    let name = emotes[0].name.as_str();
                    text.push_str(name);
                    escape(name, &mut markup);
                    continue;
                };
                let byte = text.len();
                text.push(OBJECT);
                markup.push(OBJECT);
                attributes.insert(shape_attribute(byte, image.width, image.height));
                images.push(InlineImage {
                    byte,
                    width: image.width,
                    height: image.height,
                    emotes,
                });
            }
        }
    }

    if chat.action || inline {
        let color = foreground(name_color(&chat.name, &chat.login, chat.color, parts.dark));
        if chat.action {
            // A `/me` is all in the chatter's colour, and in italics.
            add(
                &attributes,
                0..text.len(),
                pango::AttrInt::new_style(pango::Style::Italic),
            );
            add(&attributes, 0..text.len(), color);
        } else {
            // The name is in the chatter's colour; the colon is the theme's
            // own, like the message.
            add(&attributes, 0..chat.name.len(), color);
        }
        add(
            &attributes,
            0..chat.name.len(),
            pango::AttrInt::new_weight(pango::Weight::Bold),
        );
    }
    let cheer_color = if parts.dark { CHEER.0 } else { CHEER.1 };
    for (range, _) in &cheers {
        add(
            &attributes,
            range.clone(),
            pango::AttrInt::new_weight(pango::Weight::Bold),
        );
        add(&attributes, range.clone(), foreground(cheer_color));
    }

    Content {
        text,
        // Markup only where there is a link: the label keeps its plain-text path otherwise.
        markup: (links > 0).then_some(markup),
        attributes,
        images,
        height: Rc::new(std::cell::Cell::new(None)),
    }
}

/// The words of `text`, in order: where each one starts and ends, and the word.
/// Whitespace is left out.
fn words(text: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut rest = text;
    let mut base = 0;
    std::iter::from_fn(move || {
        let start = rest.len() - rest.trim_start().len();
        if start == rest.len() {
            return None;
        }
        let word = &rest[start..];
        let end = word.find(char::is_whitespace).unwrap_or(word.len());
        let (found, after) = word.split_at(end);
        base += start + end;
        rest = after;
        Some((base - end, base, found))
    })
}

/// The part of `word` that is a link, if it holds an `http` or `https` URL. The
/// punctuation around a URL is not part of it.
fn link(word: &str) -> Option<Range<usize>> {
    let lead = ['(', '[', '{', '"', '\'', '<'];
    let start = word.len() - word.trim_start_matches(lead).len();
    let rest = &word[start..];
    let secure = rest
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"));
    let plain = rest
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"));
    if !(secure || plain) {
        return None;
    }
    let mut end = word.len();
    while let Some(last) = word[start..end].chars().next_back() {
        if ".,!?;:\"'".contains(last) {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    let body = &word[start..end];
    let (opens, closes) = match body.chars().next_back() {
        Some(')') => (body.matches('(').count(), body.matches(')').count()),
        Some(']') => (body.matches('[').count(), body.matches(']').count()),
        Some('}') => (body.matches('{').count(), body.matches('}').count()),
        Some('>') => (body.matches('<').count(), body.matches('>').count()),
        _ => (0, 0),
    };
    if closes > opens {
        end -= 1;
    }
    Some(start..end)
}

/// The bits of a cheer word (`Cheer100`, `Kappa500`) in it.
fn cheer(word: &str) -> Option<u64> {
    let letters = word.chars().take_while(char::is_ascii_alphabetic).count();
    let digits = word[letters..]
        .chars()
        .take_while(char::is_ascii_digit)
        .count();
    if letters < 2 || digits == 0 || letters + digits != word.len() {
        return None;
    }
    word[letters..].parse().ok()
}

/// The colour of a chatter's name: the one Twitch sends, or else one of Twitch's
/// own, picked from the name so it is the same everywhere; then made readable.
pub fn name_color(name: &str, login: &str, color: Option<Color>, dark: bool) -> Color {
    let color = color.unwrap_or_else(|| {
        let text = if name.is_empty() { login } else { name };
        let first = text.chars().next().map_or(0, u32::from);
        let last = text.chars().next_back().map_or(0, u32::from);
        PALETTE[((first + last) % PALETTE.len() as u32) as usize]
    });
    if dark { brighten(color) } else { deepen(color) }
}

/// A colour for a dark theme: what is too dark to read is lightened, as the old
/// viewer did, and mixed a little towards its own average so it keeps its hue.
pub fn brighten(color: Color) -> Color {
    let (r, g, b) = (
        f32::from(color.0) / 255.0,
        f32::from(color.1) / 255.0,
        f32::from(color.2) / 255.0,
    );
    let luminance = 0.299 * r + 0.587 * g + 0.114 * b;
    if luminance >= 0.3 {
        return color;
    }
    let factor = 0.3 / (luminance + 0.001);
    let (r, g, b) = (r * factor, g * factor, b * factor);
    let average = (r + g + b) / 3.0;
    let mix = |channel: f32| (0.7 * channel + 0.3 * average).clamp(0.0, 1.0);
    Color(scale(mix(r)), scale(mix(g)), scale(mix(b)))
}

/// A colour for a light theme: darkened until its luminance is at most 0.3, the
/// WCAG limit from which a text reads on white.
pub fn deepen(color: Color) -> Color {
    let linear = |channel: u8| {
        let channel = f64::from(channel) / 255.0;
        if channel <= 0.03928 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    let y = 0.2126 * linear(color.0) + 0.7152 * linear(color.1) + 0.0722 * linear(color.2);
    if y <= 0.3 {
        return color;
    }
    let factor = (0.3 / y).sqrt();
    Color(
        (f64::from(color.0) * factor).round() as u8,
        (f64::from(color.1) * factor).round() as u8,
        (f64::from(color.2) * factor).round() as u8,
    )
}

fn scale(channel: f32) -> u8 {
    (channel * 255.0).round() as u8
}

/// `text` as it goes between markup tags.
fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

/// `text` as it goes inside a markup attribute.
fn escape_attribute(text: &str, out: &mut String) {
    escape(text, out);
    // Only the piece just added: the markup before it holds quotes of its own.
    let tail = out.split_off(out.len() - text.len());
    out.push_str(&tail.replace('"', "&quot;"));
}

/// Puts `attribute` over `range` of the text, a range of bytes.
fn add(attributes: &pango::AttrList, range: Range<usize>, attribute: impl Into<pango::Attribute>) {
    let mut attribute = attribute.into();
    attribute.set_start_index(range.start as u32);
    attribute.set_end_index(range.end as u32);
    attributes.insert(attribute);
}

/// Text in `color`.
pub(crate) fn foreground(color: Color) -> pango::Attribute {
    pango::AttrColor::new_foreground(
        u16::from(color.0) * 257,
        u16::from(color.1) * 257,
        u16::from(color.2) * 257,
    )
    .into()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use super::*;
    use crate::emotes::{Emote, EmoteSet, Provider, Source};

    fn chat(text: &str) -> Chat {
        Chat {
            id: "id".to_owned(),
            login: "someone".to_owned(),
            name: "SomeName".to_owned(),
            chips: Vec::new(),
            reply_to: None,
            bits: None,
            first_message: false,
            action: false,
            color: None,
            text: text.to_owned(),
            emotes: Vec::new(),
        }
    }

    /// The parts of a body, with a store that only notes what it is asked to load.
    fn parts(loads: Rc<RefCell<Vec<String>>>) -> Parts<'static> {
        Parts {
            emotes: None,
            images: store(loads, 64 << 20),
            options: ImageOptions {
                scale: 1,
                dark: true,
                animated: false,
                emote_size: 28,
            },
            dark: true,
            inline_name: false,
        }
    }

    /// A store that asks `loads` for files and may hold `budget` decoded bytes.
    /// It lives as long as the test: leaked on purpose, it is a few KiB.
    fn store(loads: Rc<RefCell<Vec<String>>>, budget: usize) -> &'static ImageStore {
        let clock = super::super::animated::AnimationClock::default();
        Box::leak(Box::new(ImageStore::new(
            clock,
            budget,
            64 << 20,
            Box::new(move |url| loads.borrow_mut().push(url)),
            Box::new(|_, _| {}),
            Box::new(|| {}),
        )))
    }

    /// A BTTV emote of the given id, as a channel's list describes it.
    fn bttv(name: &str, id: &str) -> Emote {
        Emote {
            name: name.to_owned(),
            provider: Provider::Bttv,
            zero_width: false,
            source: Source::Bttv { id: id.to_owned() },
            size: Some((64, 64)),
        }
    }

    /// The file of `id` arrives and decodes to one frame of four bytes.
    fn arrive(store: &ImageStore, id: &str) {
        use crate::emotes::decode::{Decoded, DecodedFrame, FOREVER, Format};
        let url = format!("https://cdn.betterttv.net/emote/{id}/1x");
        store.fetched(&url, Some(Arc::from([0u8; 4])));
        store.decoded(
            &url,
            Some(Arc::new(Decoded {
                format: Format::Png,
                width: 1,
                height: 1,
                frames: vec![DecodedFrame {
                    delay: FOREVER,
                    rgba: vec![0; 4],
                }],
            })),
        );
    }

    #[test]
    fn links_take_the_url_and_leave_the_punctuation() {
        let cases: [(&str, &str); 8] = [
            (
                "https://example.com/a?b=1&c=2).",
                "https://example.com/a?b=1&c=2",
            ),
            ("(http://x.y)", "http://x.y"),
            ("[https://x.y/a_(b)]", "https://x.y/a_(b)"),
            ("\"HTTPS://X.Y\",", "HTTPS://X.Y"),
            ("<https://x.y/?q=hi>", "https://x.y/?q=hi"),
            ("https://x.y/a)", "https://x.y/a"),
            ("ftp://x.y", ""),
            ("xhttps://x.y", ""),
        ];
        for (word, expected) in cases {
            let found = link(word).map(|range| &word[range]).unwrap_or("");
            assert_eq!(found, expected, "{word}");
        }
    }

    #[test]
    fn markup_parses_back_to_the_text() {
        let loads = Rc::default();
        let text = "a & b <c> \"q\" (https://example.com/a?b=1&c=2). <script> ok";
        let content = message(&chat(text), &parts(loads));
        assert_eq!(content.text, text);
        let markup = content.markup.expect("there is a link");
        assert_eq!(
            markup,
            "a &amp; b &lt;c&gt; \"q\" (<a href=\"https://example.com/a?b=1&amp;c=2\">https://example.com/a?b=1&amp;c=2</a>). &lt;script&gt; ok"
        );
        let plain = message(&chat("no links here <&>"), &parts(Rc::default()));
        assert_eq!(plain.text, "no links here <&>");
        assert!(plain.markup.is_none());
    }

    #[test]
    fn cheers_are_found_by_word() {
        assert_eq!(cheer("Cheer100"), Some(100));
        assert_eq!(cheer("Kappa500"), Some(500));
        assert_eq!(cheer("k"), None);
        assert_eq!(cheer("Cheer"), None);
        assert_eq!(cheer("Cheer100x"), None);
        assert_eq!(cheer("100"), None);
        assert_eq!(cheer("C hers1"), None);
    }

    #[test]
    fn a_cheer_is_bold_and_coloured_only_when_bits_were_sent() {
        let text = "Cheer100 yay";
        let with_bits = message(&chat(text), &parts(Rc::default()));
        assert!(spans(&with_bits.attributes).is_empty());
        let mut sent = chat(text);
        sent.bits = Some(100);
        let sent = message(&sent, &parts(Rc::default()));
        let found = spans(&sent.attributes);
        assert_eq!(
            found,
            [("Foreground".to_owned(), 0, 8), ("Weight".to_owned(), 0, 8)]
        );
    }

    /// Every attribute with the range it covers, as `(type, start, end)`, sorted.
    /// Pango's iterator names an attribute once for every stretch of the text it
    /// covers, so each is taken down once.
    fn spans(attributes: &pango::AttrList) -> Vec<(String, u32, u32)> {
        let mut found = Vec::new();
        let mut it = attributes.iterator();
        loop {
            found.extend(it.attrs().iter().map(|attribute| {
                (
                    format!("{:?}", attribute.type_()),
                    attribute.start_index(),
                    attribute.end_index(),
                )
            }));
            if !it.next_style_change() {
                break;
            }
        }
        found.sort();
        found.dedup();
        found
    }

    #[test]
    fn the_default_name_colour_comes_from_the_name() {
        // 'f' + 'n' = 212; 212 % 15 = 2: the third colour.
        assert_eq!(name_color("forsen", "", None, true), PALETTE[2]);
        // The same name gets the same colour twice, and a colour Twitch sent wins.
        assert_eq!(
            name_color("forsen", "x", None, false),
            name_color("forsen", "y", None, false)
        );
        assert_eq!(
            name_color("forsen", "", Some(Color(1, 2, 3)), false),
            Color(1, 2, 3)
        );
    }

    #[test]
    fn colours_are_made_readable_on_both_themes() {
        // Pure blue is too dark to read: the old viewer's adjustment lightens it to this.
        assert_eq!(brighten(Color(0, 0, 0xFF)), Color(0x43, 0x43, 0xFF));
        // Already readable: left alone.
        assert_eq!(brighten(Color(0x9A, 0xCD, 0x32)), Color(0x9A, 0xCD, 0x32));
        // On white, the light colours are darkened until they read.
        assert_eq!(deepen(Color(0, 0, 0xFF)), Color(0, 0, 0xFF));
        assert_ne!(deepen(Color(0, 0xFF, 0)), Color(0, 0xFF, 0));
        assert_ne!(deepen(Color(0xFF, 0xFF, 0)), Color(0xFF, 0xFF, 0));
    }

    #[test]
    fn emotes_take_the_place_of_their_word() {
        let loads = Rc::default();
        let set = EmoteSet::new(vec![bttv("KEKW", "kekw")]);
        let store = parts(Rc::clone(&loads));
        let sets = ChannelEmotes::new("1", "x", vec![], &[Arc::new(set)]);
        let parts = Parts {
            emotes: Some(&sets),
            ..store
        };
        let content = message(&chat("lol KEKW, no"), &parts);
        assert_eq!(content.text, "lol \u{FFFC}, no");
        assert_eq!(content.images.len(), 1);
        assert_eq!(content.images[0].byte, 4);
        assert_eq!(content.images[0].width, 28);
        assert_eq!(
            loads.borrow().as_slice(),
            ["https://cdn.betterttv.net/emote/kekw/1x"]
        );
    }

    #[test]
    fn a_message_that_is_not_on_show_keeps_no_frames() {
        // Room for one emote.
        let store = store(Rc::default(), 4);
        let sets = ChannelEmotes::new(
            "1",
            "x",
            vec![],
            &[Arc::new(EmoteSet::new(vec![bttv("KEKW", "kekw")]))],
        );
        let parts = Parts {
            emotes: Some(&sets),
            images: store,
            options: ImageOptions {
                scale: 1,
                dark: true,
                animated: false,
                emote_size: 28,
            },
            dark: true,
            inline_name: false,
        };
        // Building the message asks for its emote, and the frames arrive.
        let content = message(&chat("lol KEKW"), &parts);
        arrive(store, "kekw");
        assert_eq!((content.images.len(), store.bytes_in_use()), (1, 4));

        // The frames of an emote that is on show arrive. The message is built and
        // kept, but nothing shows it: its frames are the ones to go.
        let shown = store
            .place(&[bttv("AYAYA", "ayaya")], parts.options)
            .unwrap();
        arrive(store, "ayaya");
        assert_eq!(store.bytes_in_use(), 4);
        drop(content);
        drop(shown);
    }

    #[test]
    fn an_action_starts_with_its_name() {
        let mut action = chat("is here");
        action.action = true;
        let content = message(&action, &parts(Rc::default()));
        assert_eq!(content.text, "SomeName is here");
        // Italic and coloured over all, bold over the name.
        let end = content.text.len() as u32;
        assert_eq!(
            spans(&content.attributes),
            [
                ("Foreground".to_owned(), 0, end),
                ("Style".to_owned(), 0, end),
                ("Weight".to_owned(), 0, "SomeName".len() as u32),
            ]
        );
    }

    #[test]
    fn an_inline_name_starts_the_message_after_a_colon() {
        let mut inline = parts(Rc::default());
        inline.inline_name = true;
        let content = message(&chat("<hello> & https://x.y"), &inline);
        assert_eq!(content.text, "SomeName: <hello> & https://x.y");
        // Bold and coloured over the name alone: the colon is the theme's.
        let name = "SomeName".len() as u32;
        assert_eq!(
            spans(&content.attributes),
            [
                ("Foreground".to_owned(), 0, name),
                ("Weight".to_owned(), 0, name),
            ]
        );
        // Escaped where the markup goes.
        assert_eq!(
            content.markup.as_deref(),
            Some("SomeName: &lt;hello&gt; &amp; <a href=\"https://x.y\">https://x.y</a>")
        );

        // An emote is still placed by its offset in the text, colon included.
        let sets = ChannelEmotes::new(
            "1",
            "x",
            vec![],
            &[Arc::new(EmoteSet::new(vec![bttv("KEKW", "kekw")]))],
        );
        inline.emotes = Some(&sets);
        let content = message(&chat("lol KEKW"), &inline);
        assert_eq!(content.text, "SomeName: lol \u{FFFC}");
        assert_eq!(
            content.images[0].byte,
            content.text.len() - OBJECT.len_utf8()
        );

        // A `/me` has its name first without a colon, as in any style.
        let mut action = chat("is here");
        action.action = true;
        assert_eq!(message(&action, &inline).text, "SomeName is here");

        // Any other style leaves the message as it was.
        assert_eq!(message(&chat("hi"), &parts(Rc::default())).text, "hi");
    }
}
