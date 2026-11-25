//! Turning message text into text and emote segments: Twitch emotes by their character
//! ranges, everything else by word.

use std::collections::BTreeMap;
use std::ops::Range;

use super::Emote;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    /// A base emote with the zero-width emotes stacked over it.
    Image(Vec<Emote>),
}

/// An emote place in the text: either an emote word or a Twitch range.
#[derive(Debug)]
struct Slot {
    emotes: Vec<Emote>,
    /// Char index just past the last char the slot replaces.
    end: usize,
}

/// Splits `text` into text and images. `twitch` are the `(char range, id)` pairs of the
/// `emotes` tag; `lookup` finds a third-party emote by name.
pub fn resolve(
    text: &str,
    twitch: &[(Range<usize>, String)],
    lookup: &dyn Fn(&str) -> Option<Emote>,
) -> Vec<Segment> {
    let chars: Vec<char> = text.chars().collect();
    let mut slots: BTreeMap<usize, Slot> = BTreeMap::new();
    for (range, id) in twitch {
        let start = range.start.min(chars.len());
        let end = range.end.min(chars.len()).max(start);
        if end > start {
            slots.insert(
                start,
                Slot {
                    emotes: vec![Emote::twitch(id, text, &(start..end))],
                    end,
                },
            );
        }
    }

    let mut i = 0;
    while i < chars.len() {
        if let Some(slot) = slots.get(&i) {
            i = slot.end;
            continue;
        }
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut end = i;
        while end < chars.len() && !chars[end].is_whitespace() {
            end += 1;
        }
        // A Twitch emote is placed by character range, so a word stops where one starts.
        if let Some((&start, _)) = slots.range(i..end).next() {
            end = start;
        }
        if let Some((from, to, emote)) = lookup_word(&chars[i..end], lookup) {
            // Only the name itself, not the punctuation around it.
            let (start, end) = (i + from, i + to);
            if emote.zero_width {
                // Over the image right in front of it, when only whitespace lies between.
                let under = slots.range_mut(..start).next_back().filter(|(_, slot)| {
                    slot.end <= start && chars[slot.end..start].iter().all(|c| c.is_whitespace())
                });
                if let Some((_, slot)) = under {
                    slot.emotes.push(emote);
                    slot.end = end;
                    i = end;
                    continue;
                }
            }
            slots.insert(
                start,
                Slot {
                    emotes: vec![emote],
                    end,
                },
            );
        }
        i = end;
    }

    let mut segments = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    while i < chars.len() {
        match slots.get(&i) {
            Some(slot) => {
                if !text.is_empty() {
                    segments.push(Segment::Text(std::mem::take(&mut text)));
                }
                segments.push(Segment::Image(slot.emotes.clone()));
                i = slot.end;
            }
            None => {
                text.push(chars[i]);
                i += 1;
            }
        }
    }
    if !text.is_empty() {
        segments.push(Segment::Text(text));
    }
    segments
}

/// Matches a word with the punctuation trimmed off it, so `KEKW,` and `"(KEKW)"` count;
/// says which part of the word matched.
fn lookup_word(
    word: &[char],
    lookup: &dyn Fn(&str) -> Option<Emote>,
) -> Option<(usize, usize, Emote)> {
    let first = word.iter().position(|c| c.is_alphanumeric());
    let last = word.iter().rposition(|c| c.is_alphanumeric());
    let mut cuts = vec![(0, word.len())];
    if let (Some(first), Some(last)) = (first, last) {
        cuts.push((0, last + 1));
        cuts.push((first, word.len()));
        cuts.push((first, last + 1));
    }
    cuts.into_iter().find_map(|(from, to)| {
        let candidate: String = word[from..to].iter().collect();
        lookup(&candidate).map(|emote| (from, to, emote))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emotes::{Provider, Source};

    fn emote(name: &str, zero_width: bool) -> Emote {
        Emote {
            name: name.to_owned(),
            provider: Provider::Bttv,
            zero_width,
            source: Source::Bttv {
                id: name.to_owned(),
            },
            size: None,
        }
    }

    fn twitch(name: &str, id: &str) -> Emote {
        let chars = name.chars().count();
        Emote::twitch(id, name, &(0..chars))
    }

    fn run(text: &str, names: &[(&str, bool)]) -> Vec<Segment> {
        resolve(text, &[], &|word| {
            names
                .iter()
                .find(|(name, _)| *name == word)
                .map(|(name, zero_width)| emote(name, *zero_width))
        })
    }

    fn text(value: &str) -> Segment {
        Segment::Text(value.to_owned())
    }

    #[test]
    fn plain_text() {
        assert_eq!(
            run("hello world", &[("KEKW", false)]),
            vec![text("hello world")]
        );
        assert_eq!(run("  ", &[("KEKW", false)]), vec![text("  ")]);
    }

    #[test]
    fn whole_words_with_punctuation_around() {
        let segments = run(
            "hello KEKW, (catJAM) \"KEKW\" KEKW! ™KEKW™",
            &[("KEKW", false), ("catJAM", false)],
        );
        assert_eq!(
            segments,
            vec![
                text("hello "),
                Segment::Image(vec![emote("KEKW", false)]),
                text(", ("),
                Segment::Image(vec![emote("catJAM", false)]),
                text(") \""),
                Segment::Image(vec![emote("KEKW", false)]),
                text("\" "),
                Segment::Image(vec![emote("KEKW", false)]),
                text("! ™"),
                Segment::Image(vec![emote("KEKW", false)]),
                text("™"),
            ]
        );
    }

    #[test]
    fn inside_a_word_is_not_an_emote() {
        assert_eq!(
            run("xKEKWy KEKWW", &[("KEKW", false)]),
            vec![text("xKEKWy KEKWW")]
        );
    }

    #[test]
    fn zero_width_stacks_and_loses_its_space() {
        assert_eq!(
            run(
                "KEKW SoSnowy IceCold",
                &[("KEKW", false), ("SoSnowy", true), ("IceCold", true)]
            ),
            vec![Segment::Image(vec![
                emote("KEKW", false),
                emote("SoSnowy", true),
                emote("IceCold", true)
            ])]
        );
        // Nothing in front to stack on: it stands alone.
        assert_eq!(
            run("SoSnowy hi", &[("SoSnowy", true)]),
            vec![Segment::Image(vec![emote("SoSnowy", true)]), text(" hi")]
        );
        // Punctuation in between counts as text in between.
        assert_eq!(
            run("KEKW (SoSnowy)", &[("KEKW", false), ("SoSnowy", true)]),
            vec![
                Segment::Image(vec![emote("KEKW", false)]),
                text(" ("),
                Segment::Image(vec![emote("SoSnowy", true)]),
                text(")"),
            ]
        );
        // Text in between: the next word is not stacked either.
        assert_eq!(
            run("KEKW a SoSnowy", &[("KEKW", false), ("SoSnowy", true)]),
            vec![
                Segment::Image(vec![emote("KEKW", false)]),
                text(" a "),
                Segment::Image(vec![emote("SoSnowy", true)]),
            ]
        );
    }

    #[test]
    fn adjacent_emotes() {
        assert_eq!(
            run("catJAM catJAM", &[("catJAM", false)]),
            vec![
                Segment::Image(vec![emote("catJAM", false)]),
                text(" "),
                Segment::Image(vec![emote("catJAM", false)]),
            ]
        );
    }

    #[test]
    fn twitch_ranges_win_over_words() {
        let segments = resolve("hi Kappa, KEKW", &[(3..8, "25".to_owned())], &|word| {
            (word == "KEKW").then(|| emote("KEKW", false))
        });
        assert_eq!(
            segments,
            vec![
                text("hi "),
                Segment::Image(vec![twitch("Kappa", "25")]),
                text(", "),
                Segment::Image(vec![emote("KEKW", false)]),
            ]
        );
        // A Twitch emote glued to a word still takes its range.
        let segments = resolve("xxKappayy", &[(2..7, "25".to_owned())], &|_| None);
        assert_eq!(
            segments,
            vec![
                text("xx"),
                Segment::Image(vec![twitch("Kappa", "25")]),
                text("yy")
            ]
        );
        // And the word around a range is not looked up as a whole.
        let segments = resolve("xxKappayy", &[(2..7, "25".to_owned())], &|word| {
            (word == "xxKappayy").then(|| emote("xxKappayy", false))
        });
        assert_eq!(segments.len(), 3);
    }

    #[test]
    fn unicode_counts_characters() {
        let segments = resolve("éé Kappa éé", &[(3..8, "25".to_owned())], &|_| None);
        assert_eq!(
            segments,
            vec![
                text("éé "),
                Segment::Image(vec![twitch("Kappa", "25")]),
                text(" éé")
            ]
        );
    }

    #[test]
    fn ranges_outside_the_text() {
        // A range past the end of the text ends with the text.
        assert_eq!(
            resolve("ab", &[(0..9, "25".to_owned())], &|_| None),
            vec![Segment::Image(vec![twitch("ab", "25")])]
        );
        // Bounds outside the text, or the wrong way round, place nothing.
        assert_eq!(
            resolve(
                "ab",
                &[
                    (9..9, "25".to_owned()),
                    (5..6, "25".to_owned()),
                    (1..1, "25".to_owned()),
                    (2..1, "25".to_owned())
                ],
                &|_| None
            ),
            vec![text("ab")]
        );
        assert_eq!(resolve("", &[(0..1, "25".to_owned())], &|_| None), vec![]);
        // The later range of two at one place wins.
        assert_eq!(
            resolve(
                "ab",
                &[(0..1, "25".to_owned()), (0..2, "26".to_owned())],
                &|_| None
            ),
            vec![Segment::Image(vec![twitch("ab", "26")])]
        );
    }
}
