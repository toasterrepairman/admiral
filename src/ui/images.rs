//! The image store: one paintable per emote image URL, shared by every row that
//! shows it, empty until the bytes arrive and are decoded. Main loop only.
//!
//! Memory is bounded twice over. Decoded frames are dropped, least recently
//! shown first, when they pass `budget`; the fetched files are kept after that
//! (within `encoded_budget`), so scrolling back to them costs a decode and no
//! network.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gdk::subclass::prelude::PaintableImpl;
use glib::subclass::prelude::*;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;

use super::animated::{AnimatedPaintable, AnimationClock};
use super::overlay::OverlayPaintable;
use crate::emotes::Emote;
use crate::emotes::decode::Decoded;

/// How the rows want their images right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageOptions {
    /// Window scale factor: picks the file.
    pub scale: i32,
    /// Dark theme: picks the Twitch variant.
    pub dark: bool,
    /// The animated file where the provider has a still variant (Twitch).
    pub animated: bool,
    /// Height of an emote on screen, in logical px.
    pub emote_size: i32,
}

/// An emote, or a stack of emotes, ready for the message body.
#[derive(Clone)]
pub struct PlacedImage {
    pub paintable: gdk::Paintable,
    /// Room the placeholder reserves, in logical px.
    pub width: i32,
    pub height: i32,
}

// A paintable that is empty until its image is loaded.
glib::wrapper! {
    struct SlotPaintable(ObjectSubclass<SlotImp>) @implements gdk::Paintable;
}

#[derive(Default)]
struct SlotImp {
    inner: RefCell<Option<gdk::Paintable>>,
    /// The invalidation handlers on the paintable inside, so that the slot says
    /// what it says: the picture holds the slot, not the paintable itself.
    watched: RefCell<Vec<(gdk::Paintable, glib::SignalHandlerId)>>,
}

#[glib::object_subclass]
impl ObjectSubclass for SlotImp {
    const NAME: &'static str = "AdmiralSlotPaintable";
    type Type = SlotPaintable;
    type Interfaces = (gdk::Paintable,);
}

impl ObjectImpl for SlotImp {
    fn dispose(&self) {
        self.unwatch();
    }
}

impl PaintableImpl for SlotImp {
    /// Never static, whatever the image inside says. The slot is empty until the
    /// image arrives and changes again when it is swapped, and two things only
    /// work for a paintable that is not static at the moment they look at it:
    /// `gtk::Picture` connects to a paintable's changes when it is given the
    /// paintable, and `invalidate_contents` / `invalidate_size` refuse a paintable
    /// that reports the matching static flag.
    fn flags(&self) -> gdk::PaintableFlags {
        gdk::PaintableFlags::empty()
    }

    fn intrinsic_width(&self) -> i32 {
        self.inner
            .borrow()
            .as_ref()
            .map_or(1, |p| p.intrinsic_width())
    }

    fn intrinsic_height(&self) -> i32 {
        self.inner
            .borrow()
            .as_ref()
            .map_or(1, |p| p.intrinsic_height())
    }

    fn intrinsic_aspect_ratio(&self) -> f64 {
        self.inner
            .borrow()
            .as_ref()
            .map_or(1.0, |p| p.intrinsic_aspect_ratio())
    }

    fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
        if let Some(inner) = self.inner.borrow().as_ref() {
            inner.snapshot(snapshot, width, height);
        }
    }
}

impl SlotPaintable {
    fn set(&self, inner: gdk::Paintable) {
        let imp = self.imp();
        imp.unwatch();
        // Whatever the paintable inside says about itself, the slot says too:
        // an animated paintable says so for every frame, and a picture that
        // only ever holds the slot would never hear of it otherwise.
        let weak = self.downgrade();
        let contents = inner.connect_invalidate_contents(move |_| {
            if let Some(slot) = weak.upgrade() {
                slot.invalidate_contents();
            }
        });
        let weak = self.downgrade();
        let size = inner.connect_invalidate_size(move |_| {
            if let Some(slot) = weak.upgrade() {
                slot.invalidate_size();
            }
        });
        *imp.watched.borrow_mut() = vec![(inner.clone(), contents), (inner.clone(), size)];
        imp.inner.replace(Some(inner));
        self.invalidate_contents();
        self.invalidate_size();
    }

    /// Drops the decoded frames; the slot is empty again, as before the first load.
    fn clear(&self) {
        let imp = self.imp();
        imp.unwatch();
        imp.inner.replace(None);
        self.invalidate_contents();
        self.invalidate_size();
    }
}

impl SlotImp {
    /// Lets go of the paintable inside, together with this slot's say in it.
    fn unwatch(&self) {
        for (inner, handler) in self.watched.borrow_mut().drain(..) {
            glib::signal_handler_disconnect(&inner, handler);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// Never fetched.
    Missing,
    /// Bytes or frames are on their way.
    Loading,
    /// Decoded frames are in the slot.
    Ready,
    /// The frames were dropped for memory; the file is still there.
    Stowed,
    /// The file could not be fetched or decoded; tried again after a while.
    Failed,
}

struct Entry {
    slot: SlotPaintable,
    state: Cell<State>,
    /// Pixels of the decoded image; (0, 0) until then.
    intrinsic: Cell<(i32, i32)>,
    /// The size the placeholder was first given: the provider's number, or
    /// `None` for a square guess.
    guess: Cell<Option<(u32, u32)>>,
    /// Decoded bytes held by the paintable.
    bytes: Cell<usize>,
    /// The file as fetched.
    encoded: RefCell<Option<Arc<[u8]>>>,
    used: Cell<u64>,
    failed_at: Cell<Option<Instant>>,
}

impl Entry {
    fn new(guess: Option<(u32, u32)>, tick: u64) -> Self {
        Entry {
            slot: glib::Object::new(),
            state: Cell::new(State::Missing),
            intrinsic: Cell::new((0, 0)),
            guess: Cell::new(guess),
            bytes: Cell::new(0),
            encoded: RefCell::new(None),
            used: Cell::new(tick),
            failed_at: Cell::new(None),
        }
    }

    /// Least recently used first; only what nobody shows can go.
    fn droppable(&self) -> bool {
        self.bytes.get() > 0 && self.slot.ref_count() == 1
    }
}

/// How long a failed image waits before it may be requested again.
const RETRY_AFTER: Duration = Duration::from_secs(60);

pub struct ImageStore {
    entries: RefCell<HashMap<String, Arc<Entry>>>,
    clock: AnimationClock,
    /// Decoded bytes to keep at most.
    budget: usize,
    /// Fetched files to keep at most, frames dropped or not.
    encoded_budget: usize,
    used: Cell<usize>,
    encoded_used: Cell<usize>,
    tick: Cell<u64>,
    /// Asks for the bytes of a URL on the tokio runtime; answered by [`Self::fetched`].
    load: Box<dyn Fn(String)>,
    /// Asks for a fetched file to be decoded off the main loop; answered by [`Self::decoded`].
    decode: Box<dyn Fn(String, Arc<[u8]>)>,
    /// An image arrived with other proportions than its placeholder was given, so
    /// rows need to be laid out again.
    changed: Box<dyn Fn()>,
}

impl ImageStore {
    pub fn new(
        clock: AnimationClock,
        budget: usize,
        encoded_budget: usize,
        load: Box<dyn Fn(String)>,
        decode: Box<dyn Fn(String, Arc<[u8]>)>,
        changed: Box<dyn Fn()>,
    ) -> Self {
        ImageStore {
            entries: RefCell::new(HashMap::new()),
            clock,
            budget,
            encoded_budget,
            used: Cell::new(0),
            encoded_used: Cell::new(0),
            tick: Cell::new(0),
            load,
            decode,
            changed,
        }
    }

    /// The paintable for an emote or a stack of emotes, asking for the images when
    /// needed, and the room its placeholder reserves.
    pub fn place(&self, emotes: &[Emote], options: ImageOptions) -> Option<PlacedImage> {
        let (base, modifiers) = emotes.split_first()?;
        let url = |emote: &Emote| {
            emote
                .source
                .url(options.scale, options.dark, options.animated)
        };
        let base = self.entry(&url(base)?, base.size);
        let modifiers: Vec<gdk::Paintable> = modifiers
            .iter()
            .filter_map(|emote| url(emote).map(|url| (url, emote.size)))
            .map(|(url, size)| self.entry(&url, size).slot.clone().upcast())
            .collect();

        let intrinsic = base.intrinsic.get();
        let (width, height) = if intrinsic.0 > 0 {
            fit(intrinsic.0, intrinsic.1, options.emote_size)
        } else {
            base.guess.get().map_or(
                (options.emote_size.max(1), options.emote_size.max(1)),
                |(w, h)| fit(w as i32, h as i32, options.emote_size),
            )
        };
        let paintable = if modifiers.is_empty() {
            base.slot.clone().upcast()
        } else {
            OverlayPaintable::new(base.slot.clone().upcast(), &modifiers).upcast()
        };
        Some(PlacedImage {
            paintable,
            width,
            height,
        })
    }

    fn entry(&self, url: &str, guess: Option<(u32, u32)>) -> Arc<Entry> {
        let tick = self.tick.get().wrapping_add(1);
        self.tick.set(tick);
        let entry = self
            .entries
            .borrow_mut()
            .entry(url.to_owned())
            .or_insert_with(|| Arc::new(Entry::new(guess, tick)))
            .clone();
        entry.used.set(tick);
        let ask = match entry.state.get() {
            State::Missing => Some(None),
            State::Failed
                if entry
                    .failed_at
                    .get()
                    .is_none_or(|at| at.elapsed() >= RETRY_AFTER) =>
            {
                Some(None)
            }
            // The frames are gone but the file is kept: decode it again, no network.
            State::Stowed => Some(entry.encoded.borrow().clone()),
            State::Loading | State::Ready | State::Failed => None,
        };
        if let Some(bytes) = ask {
            entry.state.set(State::Loading);
            match bytes {
                Some(bytes) => (self.decode)(url.to_owned(), bytes),
                None => (self.load)(url.to_owned()),
            }
        }
        entry
    }

    /// The bytes of `url` arrived; `None` when the request failed.
    pub fn fetched(&self, url: &str, bytes: Option<Arc<[u8]>>) {
        let Some(entry) = self.entries.borrow().get(url).cloned() else {
            return;
        };
        let Some(bytes) = bytes else {
            entry.state.set(State::Failed);
            entry.failed_at.set(Some(Instant::now()));
            return;
        };
        self.encoded_used.set(self.encoded_used.get() + bytes.len());
        *entry.encoded.borrow_mut() = Some(Arc::clone(&bytes));
        (self.decode)(url.to_owned(), bytes);
        self.trim_encoded();
    }

    /// The file of `url` was decoded; `None` when it is not an image the decoder takes.
    pub fn decoded(&self, url: &str, decoded: Option<Arc<Decoded>>) {
        let Some(entry) = self.entries.borrow().get(url).cloned() else {
            return;
        };
        let Some(decoded) = decoded else {
            entry.state.set(State::Failed);
            entry.failed_at.set(Some(Instant::now()));
            self.forget_file(&entry);
            return;
        };
        // A placeholder sized from a guess (square, or the provider's number)
        // changes when the image says otherwise.
        let guessed = entry
            .guess
            .get()
            .map_or((decoded.height, decoded.height), |size| size);
        if guessed != (decoded.width, decoded.height) {
            (self.changed)();
        }
        entry
            .intrinsic
            .set((decoded.width as i32, decoded.height as i32));
        let bytes = decoded.rgba_bytes();
        entry
            .slot
            .set(AnimatedPaintable::from_decoded(&decoded, &self.clock).upcast());
        entry.state.set(State::Ready);
        entry.bytes.set(bytes);
        self.used.set(self.used.get() + bytes);
        self.trim();
        self.trim_encoded();
    }

    fn forget_file(&self, entry: &Entry) {
        if let Some(bytes) = entry.encoded.borrow_mut().take() {
            self.encoded_used
                .set(self.encoded_used.get().saturating_sub(bytes.len()));
        }
    }

    /// Decoded bytes held right now.
    #[cfg(test)]
    pub fn bytes_in_use(&self) -> usize {
        self.used.get()
    }

    /// How many images are held outside the store: by a row on show, and by
    /// nothing else if the rows keep their side. For the tests.
    #[cfg(test)]
    pub(crate) fn lent(&self) -> usize {
        self.entries
            .borrow()
            .values()
            .filter(|entry| entry.slot.ref_count() > 1)
            .count()
    }

    /// The URLs of the images held outside the store; for the tests.
    #[cfg(test)]
    pub(crate) fn lent_urls(&self) -> Vec<String> {
        self.entries
            .borrow()
            .iter()
            .filter(|(_, entry)| entry.slot.ref_count() > 1)
            .map(|(url, _)| url.clone())
            .collect()
    }

    /// Drops the frames of the emotes nobody shows, least recently shown first,
    /// until the decoded images fit their budget again.
    fn trim(&self) {
        while self.used.get() > self.budget {
            let victim = self
                .entries
                .borrow()
                .values()
                .filter(|entry| entry.droppable())
                .min_by_key(|entry| entry.used.get())
                .cloned();
            let Some(entry) = victim else {
                break;
            };
            entry.slot.clear();
            entry.state.set(State::Stowed);
            self.used
                .set(self.used.get().saturating_sub(entry.bytes.replace(0)));
        }
    }

    /// Forgets the files whose frames are gone, least recently shown first, until
    /// they fit their budget again.
    fn trim_encoded(&self) {
        while self.encoded_used.get() > self.encoded_budget {
            let victim = self
                .entries
                .borrow()
                .iter()
                .filter(|(_, entry)| {
                    entry.state.get() == State::Stowed && entry.encoded.borrow().is_some()
                })
                .min_by_key(|(_, entry)| entry.used.get())
                .map(|(url, _)| url.clone());
            let Some(url) = victim else {
                break;
            };
            if let Some((_, entry)) = self.entries.borrow_mut().remove_entry(&url) {
                self.forget_file(&entry);
            }
        }
    }
}

/// The size of an image of `w` x `h` pixels drawn `height` logical px tall.
fn fit(w: i32, h: i32, height: i32) -> (i32, i32) {
    let height = height.max(1);
    let width = (f64::from(height) * f64::from(w.max(1)) / f64::from(h.max(1))).round();
    (width.clamp(1.0, f64::from(i32::MAX)) as i32, height)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::emotes::Provider;
    use crate::emotes::decode::{DecodedFrame, FOREVER, Format};

    const OPTIONS: ImageOptions = ImageOptions {
        scale: 1,
        dark: false,
        animated: true,
        emote_size: 28,
    };

    fn emote(id: &str, size: Option<(u32, u32)>) -> Emote {
        Emote {
            name: id.to_owned(),
            provider: Provider::Bttv,
            zero_width: false,
            source: crate::emotes::Source::Bttv { id: id.to_owned() },
            size,
        }
    }

    fn url(id: &str) -> String {
        format!("https://cdn.betterttv.net/emote/{id}/1x")
    }

    /// A fetched file: four bytes, contents irrelevant.
    fn file() -> Arc<[u8]> {
        Arc::from([0u8; 4])
    }

    /// Counts how often a paintable emits the signal `signal`.
    fn count_invalidations(paintable: &gdk::Paintable, signal: &str) -> Rc<Cell<u32>> {
        let count = Rc::new(Cell::new(0));
        let counter = Rc::clone(&count);
        paintable.connect_local(signal, false, move |_: &[glib::Value]| {
            counter.set(counter.get() + 1);
            None
        });
        count
    }

    fn frames(width: u32, height: u32) -> Arc<Decoded> {
        Arc::new(Decoded {
            format: Format::Png,
            width,
            height,
            frames: vec![DecodedFrame {
                delay: FOREVER,
                rgba: vec![0; 4 * width as usize * height as usize],
            }],
        })
    }

    /// A store with recording callbacks.
    struct Harness {
        store: ImageStore,
        fetched: Rc<RefCell<Vec<String>>>,
        decoded: Rc<RefCell<Vec<String>>>,
        changed: Rc<Cell<u32>>,
    }

    impl Harness {
        fn new(budget: usize, encoded_budget: usize) -> Self {
            let fetched = Rc::new(RefCell::new(Vec::new()));
            let decoded = Rc::new(RefCell::new(Vec::new()));
            let changed = Rc::new(Cell::new(0));
            let store = ImageStore::new(
                AnimationClock::default(),
                budget,
                encoded_budget,
                {
                    let log = fetched.clone();
                    Box::new(move |url: String| log.borrow_mut().push(url))
                },
                {
                    let log = decoded.clone();
                    Box::new(move |url: String, _| log.borrow_mut().push(url))
                },
                {
                    let counter = changed.clone();
                    Box::new(move || counter.set(counter.get() + 1))
                },
            );
            Harness {
                store,
                fetched,
                decoded,
                changed,
            }
        }

        fn fetches(&self) -> usize {
            self.fetched.borrow().len()
        }

        fn last_decoded(&self) -> String {
            self.decoded.borrow().last().unwrap().clone()
        }

        /// Asks for `name`, answers with a 1x1 frame, and returns what was placed.
        fn round_trip(&self, name: &str) -> PlacedImage {
            let placed = self.store.place(&[emote(name, None)], OPTIONS).unwrap();
            self.store.fetched(&url(name), Some(file()));
            self.store.decoded(&url(name), Some(frames(1, 1)));
            placed
        }
    }

    #[test]
    fn slot_tells_its_users_when_the_image_comes_and_goes() {
        let slot: SlotPaintable = glib::Object::new();
        let paintable = slot.clone().upcast::<gdk::Paintable>();
        // Empty: 1x1 and transparent, and not static although nothing changes yet.
        assert!(paintable.flags().is_empty());
        assert_eq!(
            (paintable.intrinsic_width(), paintable.intrinsic_height()),
            (1, 1)
        );
        let contents = count_invalidations(&paintable, "invalidate-contents");
        let sizes = count_invalidations(&paintable, "invalidate-size");
        let image = AnimatedPaintable::from_decoded(&frames(2, 1), &AnimationClock::default());
        // A still image claims static contents; the slot over it does not.
        assert!(image.flags().contains(gdk::PaintableFlags::STATIC_CONTENTS));
        slot.set(image.clone().upcast());
        assert_eq!((contents.get(), sizes.get()), (1, 1));
        assert_eq!(
            (paintable.intrinsic_width(), paintable.intrinsic_height()),
            (2, 1)
        );
        assert!(paintable.flags().is_empty());
        // The frames leave again: another round, and the size is back to 1x1.
        slot.clear();
        assert_eq!((contents.get(), sizes.get()), (2, 2));
        assert_eq!(
            (paintable.intrinsic_width(), paintable.intrinsic_height()),
            (1, 1)
        );
    }

    #[test]
    fn the_slot_passes_the_animation_along() {
        let slot: SlotPaintable = glib::Object::new();
        let paintable = slot.clone().upcast::<gdk::Paintable>();
        let contents = count_invalidations(&paintable, "invalidate-contents");
        // Two frames: the paintable inside is an animation that says itself
        // again for every frame, and the slot has to repeat that.
        let animated = Arc::new(Decoded {
            format: Format::Png,
            width: 2,
            height: 1,
            frames: vec![
                DecodedFrame {
                    delay: Duration::from_millis(80),
                    rgba: vec![0; 8],
                },
                DecodedFrame {
                    delay: Duration::from_millis(80),
                    rgba: vec![0; 8],
                },
            ],
        });
        let image = AnimatedPaintable::from_decoded(&animated, &AnimationClock::default());
        assert!(!image.flags().contains(gdk::PaintableFlags::STATIC_CONTENTS));
        slot.set(image.clone().upcast());
        contents.set(0);
        // What the clock does when a frame is due.
        image.invalidate_contents();
        assert_eq!(
            contents.get(),
            1,
            "the slot forwards what is inside its say"
        );
        // Out again: clearing says so on its own, and the paintable inside may
        // keep saying so, but the slot does not repeat it any more.
        slot.clear();
        assert_eq!(contents.get(), 2);
        image.invalidate_contents();
        assert_eq!(contents.get(), 2);
    }

    #[test]
    fn shares_slots_and_sizes_placeholders() {
        let h = Harness::new(1 << 20, 1 << 20);
        let a = h.store.place(&[emote("a", None)], OPTIONS).unwrap();
        let a_again = h.store.place(&[emote("a", None)], OPTIONS).unwrap();
        // One paintable behind both: it is invalidated once, and both holders see it.
        let a_fired = count_invalidations(&a.paintable, "invalidate-contents");
        let a_again_fired = count_invalidations(&a_again.paintable, "invalidate-contents");
        // Square until the image says otherwise; the provider's number when it has one.
        assert_eq!((a.width, a.height), (28, 28));
        let wide = h
            .store
            .place(&[emote("w", Some((85, 32)))], OPTIONS)
            .unwrap();
        assert_eq!((wide.width, wide.height), (74, 28));
        assert_eq!(*h.fetched.borrow(), vec![url("a"), url("w")]);
        assert!(h.decoded.borrow().is_empty());

        h.store.fetched(&url("a"), Some(file()));
        assert_eq!(*h.decoded.borrow(), vec![url("a")]);
        h.store.decoded(&url("a"), Some(frames(1, 1)));
        assert_eq!((a_fired.get(), a_again_fired.get()), (1, 1));
        assert_eq!(h.changed.get(), 0);
        h.store.fetched(&url("w"), Some(file()));
        h.store.decoded(&url("w"), Some(frames(85, 32)));
        // The image agrees with the provider's proportions: nothing moves.
        assert_eq!(h.changed.get(), 0);
        let wide_again = h.store.place(&[emote("w", None)], OPTIONS).unwrap();
        assert_eq!((wide_again.width, wide_again.height), (74, 28));
        // Something the provider did not tell: a 2x1 emote behind a square.
        h.store.decoded(&url("a"), Some(frames(2, 1)));
        assert_eq!(h.changed.get(), 1);

        // A stack: one overlay paintable over the base and its modifiers.
        let mut snow = emote("snow", None);
        snow.zero_width = true;
        let stack = h.store.place(&[emote("a", None), snow], OPTIONS).unwrap();
        assert!(stack.paintable.is::<OverlayPaintable>());
        assert!(h.store.place(&[], OPTIONS).is_none());
    }

    #[test]
    fn drops_frames_nobody_shows_and_keeps_the_files() {
        // Four 1x1 frames of 4 bytes each.
        let h = Harness::new(16, 1 << 20);
        let a = h.round_trip("a");
        let b = h.round_trip("b");
        assert_eq!(h.store.bytes_in_use(), 8);
        // Shown by nobody after this.
        drop(b);
        let c = h.round_trip("c");
        let d = h.round_trip("d");
        assert_eq!(h.store.bytes_in_use(), 16);
        // A fifth frame drops the least recently shown emote that nobody
        // holds, which is `b`.
        let e = h.round_trip("e");
        assert_eq!(h.store.bytes_in_use(), 16);
        assert_eq!(h.fetches(), 5);
        // `a` is on screen, and so is everything else: nothing more can go.
        let f = h.round_trip("f");
        assert_eq!(h.store.bytes_in_use(), 20);

        // Asking for `b` again decodes its kept file; nothing is fetched.
        let b_again = h.store.place(&[emote("b", None)], OPTIONS).unwrap();
        assert_eq!(h.fetches(), 6);
        assert_eq!(h.last_decoded(), url("b"));
        // The row that shows `b` again sees the decoded frames arrive.
        let arrived = count_invalidations(&b_again.paintable, "invalidate-contents");
        h.store.decoded(&url("b"), Some(frames(1, 1)));
        assert_eq!(arrived.get(), 1);
        assert_eq!(h.store.bytes_in_use(), 24);

        // With everything let go, the least recently shown frames go first.
        drop((a, c, d, e, f, b_again));
        let g = h.round_trip("g");
        assert_eq!(h.store.bytes_in_use(), 16);
        drop(g);
        let _a = h.store.place(&[emote("a", None)], OPTIONS).unwrap();
        assert_eq!(h.fetches(), 7);
        assert_eq!(h.last_decoded(), url("a"));
    }

    #[test]
    fn forgets_files_over_their_budget_and_retries_failures_later() {
        // Eight bytes of files, sixteen of frames.
        let h = Harness::new(16, 8);
        h.round_trip("a");
        h.round_trip("b");
        h.round_trip("c");
        assert_eq!(h.store.bytes_in_use(), 12);
        h.round_trip("d");
        // Over both budgets: `a` loses its frames, and then its file, so
        // asking for it again is a fetch.
        h.round_trip("e");
        assert_eq!(h.store.bytes_in_use(), 16);
        h.store.place(&[emote("a", None)], OPTIONS).unwrap();
        assert_eq!(h.fetches(), 6);
        assert_eq!(h.decoded.borrow().len(), 5);
        assert_eq!(h.changed.get(), 0);

        // A file that is not fetched, or not decoded, is a failure that waits
        // before it is asked for again.
        h.store.place(&[emote("x", None)], OPTIONS).unwrap();
        h.store.fetched(&url("x"), None);
        h.store.place(&[emote("y", None)], OPTIONS).unwrap();
        h.store.fetched(&url("y"), Some(file()));
        h.store.decoded(&url("y"), None);
        assert_eq!(h.fetches(), 8);
        h.store.place(&[emote("x", None)], OPTIONS);
        h.store.place(&[emote("y", None)], OPTIONS);
        assert_eq!(h.fetches(), 8);
        assert_eq!(h.decoded.borrow().len(), 6);
    }

    #[test]
    fn fit_keeps_the_height() {
        assert_eq!(fit(112, 112, 28), (28, 28));
        assert_eq!(fit(85, 32, 28), (74, 28));
        assert_eq!(fit(170, 64, 28), (74, 28));
        assert_eq!(fit(1, 300, 28), (1, 28));
        assert_eq!(fit(0, 0, 0), (1, 1));
    }
}
