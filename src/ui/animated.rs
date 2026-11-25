//! Animated emote paintable. Every instance derives its frame from a shared
//! clock, so the same emote shows the same frame wherever it appears.
//!
//! The clock runs on a timer rather than on the frame clock: a paintable
//! reports itself each time it is drawn, and one timeout is armed for the
//! moment the next on-screen paintable changes frame. With nothing animated
//! on screen there is no timer and no wake-up at all.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gdk::subclass::prelude::PaintableImpl;
use glib::subclass::prelude::*;
use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::prelude::*;

use crate::emotes::decode::Decoded;

/// A paintable drawn this recently counts as on screen.
const LIVE_FOR: Duration = Duration::from_millis(300);
/// Timer delays are clamped to this range: rounding never spins the loop, and
/// a long frame never hides the moment a short frame appears.
const MIN_TICK: Duration = Duration::from_millis(5);
const MAX_TICK: Duration = Duration::from_millis(1000);

glib::wrapper! {
    pub struct AnimatedPaintable(ObjectSubclass<Imp>) @implements gdk::Paintable;
}

pub struct Imp {
    /// Textures with a per-frame duration in milliseconds.
    frames: RefCell<Vec<(gdk::Texture, u64)>>,
    /// Cumulative start time of each frame, in milliseconds.
    starts: RefCell<Vec<u64>>,
    total: Cell<u64>,
    current: Cell<usize>,
    /// The clock tick `current` was last computed for, and whether the frame
    /// changed on that tick.
    tick: Cell<u64>,
    changed: Cell<bool>,
    clock: RefCell<AnimationClock>,
}

impl Default for Imp {
    fn default() -> Self {
        Self {
            frames: RefCell::new(Vec::new()),
            starts: RefCell::new(Vec::new()),
            total: Cell::new(1),
            current: Cell::new(0),
            tick: Cell::new(u64::MAX),
            changed: Cell::new(false),
            clock: RefCell::new(AnimationClock::default()),
        }
    }
}

#[glib::object_subclass]
impl ObjectSubclass for Imp {
    const NAME: &'static str = "AdmiralAnimatedEmote";
    type Type = AnimatedPaintable;
    type ParentType = glib::Object;
    type Interfaces = (gdk::Paintable,);
}

impl ObjectImpl for Imp {}

impl PaintableImpl for Imp {
    fn flags(&self) -> gdk::PaintableFlags {
        // The size never changes; only a multi-frame emote changes its pixels.
        let mut flags = gdk::PaintableFlags::STATIC_SIZE;
        if !self.is_animated() {
            flags |= gdk::PaintableFlags::STATIC_CONTENTS;
        }
        flags
    }

    fn intrinsic_width(&self) -> i32 {
        self.frames
            .borrow()
            .first()
            .map(|(texture, _)| texture.width())
            .unwrap_or(1)
    }

    fn intrinsic_height(&self) -> i32 {
        self.frames
            .borrow()
            .first()
            .map(|(texture, _)| texture.height())
            .unwrap_or(1)
    }

    fn intrinsic_aspect_ratio(&self) -> f64 {
        f64::from(self.intrinsic_width()) / f64::from(self.intrinsic_height())
    }

    fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
        let obj = self.obj();
        let clock = self.clock.borrow().clone();
        let animated = self.is_animated();
        if animated {
            // A paintable that came back on screen between two ticks would
            // otherwise show the frame from when it left.
            obj.set_frame(obj.frame_at(clock.now_ms()));
        }
        let texture = {
            let frames = self.frames.borrow();
            match frames.get(self.current.get()) {
                Some((texture, _)) => texture.clone(),
                None => return,
            }
        };
        // GTK hands out a GdkSnapshot; GtkSnapshot (a subclass) has the
        // drawing API.
        let snapshot: gtk::Snapshot = snapshot.clone().into();
        snapshot.append_scaled_texture(
            &texture,
            gsk::ScalingFilter::Linear,
            &graphene::Rect::new(0.0, 0.0, width as f32, height as f32),
        );
        if animated {
            clock.note_drawn(&obj);
        }
    }
}

impl Imp {
    fn is_animated(&self) -> bool {
        self.frames.borrow().len() > 1
    }
}

impl AnimatedPaintable {
    /// `frames` are textures with a per-frame duration in milliseconds.
    pub fn new(frames: Vec<(gdk::Texture, u64)>, clock: &AnimationClock) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        let mut starts = Vec::with_capacity(frames.len());
        let mut textures = Vec::with_capacity(frames.len());
        let mut delays = Vec::with_capacity(frames.len());
        let mut total = 0;
        for (texture, delay) in frames {
            starts.push(total);
            total += delay.max(1);
            delays.push(delay.max(1));
            textures.push(texture);
        }
        *imp.frames.borrow_mut() = textures.into_iter().zip(delays).collect();
        *imp.starts.borrow_mut() = starts;
        imp.total.set(total.max(1));
        *imp.clock.borrow_mut() = clock.clone();
        obj
    }

    /// One texture per decoded frame.
    pub fn from_decoded(decoded: &Decoded, clock: &AnimationClock) -> Self {
        let (width, height) = (decoded.width as i32, decoded.height as i32);
        let frames = decoded
            .frames
            .iter()
            .map(|frame| {
                let bytes = glib::Bytes::from_owned(frame.rgba.clone());
                let texture = gdk::MemoryTexture::new(
                    width,
                    height,
                    gdk::MemoryFormat::R8g8b8a8,
                    &bytes,
                    4 * decoded.width as usize,
                );
                (
                    texture.upcast(),
                    frame.delay.as_millis().min(u128::from(u32::MAX)) as u64,
                )
            })
            .collect();
        Self::new(frames, clock)
    }

    pub fn is_animated(&self) -> bool {
        self.imp().is_animated()
    }

    /// The frame that belongs at `now_ms` into the loop.
    fn frame_at(&self, now_ms: u64) -> usize {
        let imp = self.imp();
        let t = now_ms % imp.total.get();
        imp.starts
            .borrow()
            .partition_point(|&start| start <= t)
            .saturating_sub(1)
    }

    fn set_frame(&self, frame: usize) -> bool {
        let imp = self.imp();
        if frame == imp.current.get() {
            return false;
        }
        imp.current.set(frame);
        true
    }

    /// Advance to the frame for `now_ms`; true when the frame changed. The
    /// answer is remembered for the tick, so asking again costs nothing.
    pub fn advance_to(&self, now_ms: u64, tick: u64) -> bool {
        let imp = self.imp();
        if !self.is_animated() {
            return false;
        }
        if imp.tick.get() == tick {
            return imp.changed.get();
        }
        let changed = self.set_frame(self.frame_at(now_ms));
        imp.tick.set(tick);
        imp.changed.set(changed);
        changed
    }

    /// Time until the frame changes, counted from `now_ms`. `None` when the
    /// emote has a single frame.
    fn ms_until_change(&self, now_ms: u64) -> Option<u64> {
        let imp = self.imp();
        if !self.is_animated() {
            return None;
        }
        let total = imp.total.get();
        let t = now_ms % total;
        let starts = imp.starts.borrow();
        // Signed, because `current` may belong to an earlier `now_ms`.
        let ms = match starts.get(imp.current.get() + 1) {
            Some(next) => i128::from(*next) - i128::from(t),
            None => i128::from(total) - i128::from(t),
        };
        Some(ms.max(1) as u64)
    }
}

/// Drives every animated emote on screen from one timer.
///
/// The timer exists only while an animated paintable was drawn in the last
/// `LIVE_FOR`, so a chat of still emotes costs no wake-ups at all.
#[derive(Clone, Default)]
pub struct AnimationClock(Rc<RefCell<State>>);

struct State {
    live: Vec<Live>,
    /// When the current pass through the frames started.
    origin: Option<Instant>,
    tick: u64,
    ticks: u64,
    /// The armed timer and when it is due.
    timer: Option<(glib::SourceId, Instant)>,
    /// Whether emotes may animate (the user's setting).
    enabled: bool,
}

impl Default for State {
    fn default() -> Self {
        State {
            live: Vec::new(),
            origin: None,
            tick: 0,
            ticks: 0,
            timer: None,
            enabled: true,
        }
    }
}

struct Live {
    paintable: AnimatedPaintable,
    drawn: Instant,
}

impl AnimationClock {
    fn now_ms(&self) -> u64 {
        self.0
            .borrow()
            .origin
            .map_or(0, |origin| origin.elapsed().as_millis() as u64)
    }

    /// Called by a paintable whenever it is drawn.
    fn note_drawn(&self, paintable: &AnimatedPaintable) {
        let now_ms = self.now_ms();
        let mut state = self.0.borrow_mut();
        let now = Instant::now();
        if !state.enabled {
            // No timer runs to do this: what stopped being drawn goes now.
            state
                .live
                .retain(|live| now.duration_since(live.drawn) <= LIVE_FOR);
        }
        if let Some(live) = state
            .live
            .iter_mut()
            .find(|live| live.paintable == *paintable)
        {
            live.drawn = now;
            return;
        }
        if !state.enabled {
            return;
        }
        state.origin.get_or_insert(now);
        let wait = Duration::from_millis(paintable.ms_until_change(now_ms).unwrap_or(u64::MAX))
            .clamp(MIN_TICK, MAX_TICK);
        state.live.push(Live {
            paintable: paintable.clone(),
            drawn: now,
        });
        let due = match state.timer {
            // A timer is always armed while something is live; move it up
            // when this emote changes frame sooner than it is due.
            Some((_, due)) if due <= now + wait => return,
            Some(_) => now + wait,
            None => now,
        };
        schedule(&mut state, self, due);
    }

    fn on_tick(&self) -> glib::ControlFlow {
        let now_ms = self.now_ms();
        let (invalidate, due) = {
            let mut state = self.0.borrow_mut();
            state.timer = None;
            let now = Instant::now();
            state
                .live
                .retain(|live| now.duration_since(live.drawn) <= LIVE_FOR);
            if state.live.is_empty() {
                return glib::ControlFlow::Break;
            }
            state.tick += 1;
            let tick = state.tick;
            let mut wait = MAX_TICK;
            let mut invalidate = Vec::new();
            for live in &state.live {
                if live.paintable.advance_to(now_ms, tick) {
                    invalidate.push(live.paintable.clone());
                }
                if let Some(ms) = live.paintable.ms_until_change(now_ms) {
                    wait = wait.min(Duration::from_millis(ms));
                }
            }
            state.ticks += 1;
            (invalidate, now + wait.clamp(MIN_TICK, MAX_TICK))
        };
        // Outside the borrow: handlers of the invalidate signal may run
        // anything.
        for paintable in invalidate {
            paintable.invalidate_contents();
        }
        schedule(&mut self.0.borrow_mut(), self, due);
        glib::ControlFlow::Break
    }

    /// Whether animated emotes may animate. While it is off there is no timer; what
    /// is on screen is still followed, so that switching it on starts the emotes
    /// that are already visible.
    pub fn set_enabled(&self, enabled: bool) {
        let mut state = self.0.borrow_mut();
        if state.enabled == enabled {
            return;
        }
        state.enabled = enabled;
        if enabled {
            if !state.live.is_empty() {
                schedule(&mut state, self, Instant::now());
            }
        } else if let Some((id, _)) = state.timer.take() {
            id.remove();
        }
    }

    /// Animated paintables drawn in the last `LIVE_FOR`.
    pub fn drawn(&self) -> usize {
        self.0.borrow().live.len()
    }

    /// Whether the timer is armed.
    pub fn ticking(&self) -> bool {
        self.0.borrow().timer.is_some()
    }

    /// Timer callbacks so far.
    pub fn ticks(&self) -> u64 {
        self.0.borrow().ticks
    }
}

fn schedule(state: &mut State, clock: &AnimationClock, due: Instant) {
    if let Some((id, _)) = state.timer.take() {
        id.remove();
    }
    let this = clock.clone();
    let id = glib::timeout_add_local(due.saturating_duration_since(Instant::now()), move || {
        this.on_tick()
    });
    state.timer = Some((id, due));
}
