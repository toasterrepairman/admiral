//! Message body: one `gtk::Label` carries the whole text with U+FFFC
//! placeholders; inline images are `gtk::Picture` children placed over the
//! placeholder rects by the layout manager.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use glib::subclass::Signal;
use glib::subclass::prelude::*;
use gtk::gdk;
use gtk::glib;
use gtk::pango;
use gtk::prelude::*;
use gtk::subclass::widget::{WidgetClassExt, WidgetImpl};

use crate::emotes::Emote;

pub const OBJECT: char = '\u{FFFC}';

/// How far an inline image extends below the text baseline, in logical px.
const BELOW_BASELINE: i32 = 5;

/// What the body asks for in sizes it does not decide. A row of a `ListView`
/// gets the width of the list and the height it asks for at that width, so
/// every other question is answered with "as much as there is".
/// Times `allocate` found the label wrapped at a width other than the one it
/// was being allocated. Expected to stay at zero.
pub static STALE_LAYOUTS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct InlineImage {
    /// Byte offset of the placeholder in the label text.
    pub byte: usize,
    pub width: i32,
    pub height: i32,
    /// The emote under the picture and the ones stacked over it; what the
    /// details popover talks about, and what finds the image to draw. The image
    /// itself belongs to the store: a body holds it only while its row is on
    /// show, so the emotes of a message nobody looks at take no room.
    pub emotes: Vec<Emote>,
}

/// Height of a text at one width, as GTK last measured it:
/// `(width, minimum, natural, minimum baseline, natural baseline)`.
pub type Height = Cell<Option<(i32, i32, i32, i32, i32)>>;

/// Everything a `MessageBody` shows, built once when the message arrives.
/// `text` holds `OBJECT` at each `images[i].byte`.
#[derive(Clone)]
pub struct Content {
    pub text: String,
    /// The same text as Pango markup with the links marked (`<a href="…">`), for
    /// a label that has links; `None` otherwise. The markup parses back to exactly
    /// `text`, so the attributes and the image places apply to either.
    pub markup: Option<String>,
    pub attributes: pango::AttrList,
    pub images: Vec<InlineImage>,
    /// Shared by every list item that shows this text, so one rebound at a
    /// width the text was laid out at before costs no layout work.
    pub height: Rc<Height>,
}

impl Content {
    /// A body with nothing in it.
    pub fn empty() -> Self {
        Content {
            text: String::new(),
            markup: None,
            attributes: pango::AttrList::new(),
            images: Vec::new(),
            height: Rc::new(Cell::new(None)),
        }
    }
}

/// Whether `ADMIRAL_TRACE_ROW` names a row, in which case `allocate` records what it
/// did so the first snapshot can print it.
pub fn dumping() -> bool {
    static WANTED: OnceLock<Option<String>> = OnceLock::new();
    WANTED
        .get_or_init(|| std::env::var("ADMIRAL_TRACE_ROW").ok())
        .is_some()
}

fn wanted() -> Option<&'static str> {
    static WANTED: OnceLock<Option<String>> = OnceLock::new();
    WANTED
        .get_or_init(|| std::env::var("ADMIRAL_TRACE_ROW").ok())
        .as_deref()
}

glib::wrapper! {
    pub struct InlineLayout(ObjectSubclass<LayoutImp>) @extends gtk::LayoutManager;
}

#[derive(Default)]
pub struct LayoutImp;

#[glib::object_subclass]
impl ObjectSubclass for LayoutImp {
    const NAME: &'static str = "AdmiralInlineLayout";
    type Type = InlineLayout;
    type ParentType = gtk::LayoutManager;
}

impl ObjectImpl for LayoutImp {}

fn body(widget: &gtk::Widget) -> &BodyImp {
    widget
        .downcast_ref::<MessageBody>()
        .expect("InlineLayout belongs to a MessageBody")
        .imp()
}

impl gtk::subclass::prelude::LayoutManagerImpl for LayoutImp {
    fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
        gtk::SizeRequestMode::HeightForWidth
    }

    fn measure(
        &self,
        widget: &gtk::Widget,
        orientation: gtk::Orientation,
        for_size: i32,
    ) -> (i32, i32, i32, i32) {
        // The label is the only thing that takes space; images ride on the
        // space their placeholders already reserve inside the text. GTK still
        // requires every child that gets allocated to be measured first, so
        // measure the pictures too and drop the result.
        //
        // The list asks each row four times per resize: for its width, for
        // its height at the list's width, and once more for each while
        // allocating. Only "height at this width" needs the text laid out;
        // that one is remembered per text, so a row that is bound again at a
        // width its text was laid out at before costs no layout work. The
        // other answers follow from the question:
        //
        // * Width: no minimum, so a long unbreakable word never widens the
        //   list, and "natural" is the width the row already has. The row
        //   must keep GTK's default alignments: with any other alignment GTK
        //   never allocates a widget more than its natural size.
        // * Height at an unknown width: the height the row already has, or
        //   one line of its font. Nothing lays the list out by this number;
        //   it only keeps the natural sizes above the list small and sane.
        let body = body(widget);
        if orientation == gtk::Orientation::Vertical && for_size > 0 {
            for picture in body.pictures.borrow().iter() {
                let _ = picture.measure(orientation, for_size);
            }
            if let Some((_, minimum, natural, minimum_baseline, natural_baseline)) =
                body.height.get(for_size)
            {
                return (minimum, natural, minimum_baseline, natural_baseline);
            }
            let (minimum, natural, minimum_baseline, natural_baseline) =
                body.label.measure(orientation, for_size);
            // Tall glyphs draw above the logical line; the row asks for that
            // room so the glyphs keep their tops (see `ink_headroom`).
            let headroom = body.ink_headroom();
            let size = (
                minimum + headroom,
                natural + headroom,
                if minimum_baseline > 0 {
                    minimum_baseline + headroom
                } else {
                    minimum_baseline
                },
                if natural_baseline > 0 {
                    natural_baseline + headroom
                } else {
                    natural_baseline
                },
            );
            body.height.set(for_size, size);
            return size;
        }
        for picture in body.pictures.borrow().iter() {
            let _ = picture.measure(orientation, for_size);
        }
        let width = widget.width();
        if orientation == gtk::Orientation::Horizontal {
            return (0, width.max(1), -1, -1);
        }
        let natural = body
            .height
            .get(width)
            .map_or_else(|| body.line_height(), |height| height.2);
        (0, natural, -1, -1)
    }

    fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
        body(widget).allocate(width, height, baseline);
    }
}

glib::wrapper! {
    pub struct MessageBody(ObjectSubclass<BodyImp>)
    @extends gtk::Widget,
    @implements gtk::Buildable, gtk::ConstraintTarget, gtk::Accessible;
}

#[derive(Default)]
pub struct BodyImp {
    pub label: gtk::Label,
    images: RefCell<Vec<InlineImage>>,
    pictures: RefCell<Vec<gtk::Picture>>,
    /// The remembered height of the text on show.
    height: SharedHeight,
    /// Height of one line of the label's font, with the font it was measured
    /// for, so a new font is measured again.
    line: RefCell<(String, i32)>,
    /// Name of the row on show, for `ADMIRAL_TRACE_ROW`.
    debug: RefCell<Option<String>>,
    dumped: Cell<bool>,
    /// What the last `allocate` did, one line each, while dumping.
    trace: RefCell<Vec<String>>,
}

#[glib::object_subclass]
impl ObjectSubclass for BodyImp {
    const NAME: &'static str = "AdmiralMessageBody";
    type Type = MessageBody;
    type ParentType = gtk::Widget;

    fn class_init(klass: &mut Self::Class) {
        klass.set_layout_manager_type::<InlineLayout>();
    }
}

impl ObjectImpl for BodyImp {
    fn signals() -> &'static [Signal] {
        static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
        SIGNALS.get_or_init(|| {
            // An emote was clicked: the index of the image and its picture.
            vec![
                Signal::builder("emote-clicked")
                    .param_types([u32::static_type(), gtk::Picture::static_type()])
                    .build(),
            ]
        })
    }

    fn constructed(&self) {
        self.parent_constructed();
        let obj = self.obj();
        self.label.set_parent(&*obj);
        self.label.add_css_class("text");
        self.label.set_wrap(true);
        self.label.set_wrap_mode(pango::WrapMode::WordChar);
        self.label.set_xalign(0.0);
        // Bottom-aligned: the headroom a tall glyph asks for (`ink_headroom`)
        // then sits above the text, inside the widget's own bounds, instead of
        // the text's top line sitting flush at the widget's top edge, where
        // GTK clips what draws over it.
        self.label.set_yalign(1.0);
    }

    fn dispose(&self) {
        for picture in self.pictures.borrow().iter() {
            picture.unparent();
        }
        self.label.unparent();
    }
}

impl WidgetImpl for BodyImp {
    fn snapshot(&self, snapshot: &gtk::Snapshot) {
        let obj = self.obj();
        obj.snapshot_child(&self.label, snapshot);
        for picture in self.pictures.borrow().iter() {
            obj.snapshot_child(picture, snapshot);
        }
        self.dump();
    }
}

const SCALE: f64 = pango::SCALE as f64;

/// Where a `BodyImp` keeps the height its content remembers.
#[derive(Default)]
struct SharedHeight(RefCell<Option<Rc<Height>>>);

impl SharedHeight {
    fn get(&self, width: i32) -> Option<(i32, i32, i32, i32, i32)> {
        self.0
            .borrow()
            .as_ref()
            .and_then(|height| height.get())
            .filter(|height| height.0 == width)
    }

    fn set(&self, width: i32, size: (i32, i32, i32, i32)) {
        if let Some(height) = self.0.borrow().as_ref() {
            height.set(Some((width, size.0, size.1, size.2, size.3)));
        }
    }
}

impl BodyImp {
    /// Height of one line of the label's font, for questions that need no layout.
    fn line_height(&self) -> i32 {
        let font = self
            .label
            .pango_context()
            .font_description()
            .map(|font| font.to_string())
            .unwrap_or_default();
        let mut line = self.line.borrow_mut();
        if line.0 != font || line.1 <= 0 {
            let metrics = self.label.pango_context().metrics(None, None);
            *line = (font, metrics.height() / pango::SCALE);
        }
        line.1
    }

    /// How much room the row keeps above the text's logical line top, in
    /// logical px. Two things reach over that line: tall glyphs (an `@` in
    /// fonts like Inter) draw above the font's ascent, and a rasterizer
    /// rounds glyph bitmaps and the font's ascent independently — a hinting
    /// mode that rounds the ascent down puts the drawn ink a pixel or two
    /// above the measured line top, which varies with the machine's font
    /// setup, so a constant reserve is kept even where the measurement
    /// answers none. GTK clips a widget at its own bounds, so the row must
    /// ask for this room or the tops of such glyphs are cut off. The maximum
    /// over the lines is taken per line from the label's layout, and does not
    /// depend on the width the layout was last wrapped at: which glyphs sit
    /// on which line changes with the width, which of them reach highest
    /// does not.
    fn ink_headroom(&self) -> i32 {
        let mut iter = self.label.layout().iter();
        let mut headroom = 2 * pango::SCALE;
        loop {
            let Some(_) = iter.line_readonly() else {
                break;
            };
            let (ink, logical) = iter.line_extents();
            headroom = headroom.max(logical.y() - ink.y());
            if iter.at_last_line() {
                break;
            }
            iter.next_line();
        }
        (headroom + pango::SCALE - 1) / pango::SCALE
    }

    fn allocate(&self, width: i32, height: i32, baseline: i32) {
        // Allocating the label first makes it wrap at the width it got.
        self.label
            .size_allocate(&gdk::Rectangle::new(0, 0, width, height), baseline);

        let layout = self.label.layout();
        if layout.width() != width * pango::SCALE {
            STALE_LAYOUTS.fetch_add(1, Ordering::Relaxed);
        }

        let images = self.images.borrow();
        if images.is_empty() {
            return;
        }
        let pictures = self.pictures.borrow();

        // Where GTK puts the layout inside the label
        // (gtk_label_get_layout_location in GTK 4.20).
        let (_, logical) = layout.pixel_extents();
        let label = &self.label;
        let mut xalign = f64::from(label.xalign());
        if label.direction() != gtk::TextDirection::Ltr {
            xalign = 1.0 - xalign;
        }
        let offset_x =
            (xalign * f64::from(width - logical.width()) - f64::from(logical.x())).floor();
        let offset_y = if baseline != -1 {
            f64::from(baseline) - f64::from(layout.baseline()) / SCALE
        } else {
            (f64::from(label.yalign()) * f64::from(height - logical.height())).floor()
        };

        let dumping = dumping();
        let mut trace = Vec::new();
        if dumping {
            trace.push(format!(
                "label allocation {}x{} baseline {}, layout offset ({offset_x}, {offset_y}), {} lines, layout width {} px, widget direction {:?}",
                width, height, baseline, layout.line_count(), layout.width(), label.direction()
            ));
        }

        let mut iter = layout.iter();
        loop {
            let Some(line) = iter.line_readonly() else {
                break;
            };
            let start = line.start_index();
            let end = start + line.length();
            let (_, line_rect) = iter.line_extents();
            let line_baseline = f64::from(iter.baseline()) / SCALE;
            let rtl = line.resolved_direction() == pango::Direction::Rtl;
            if dumping {
                let text = self.label.text();
                let shown: String = text
                    .get(start as usize..end as usize)
                    .unwrap_or("")
                    .chars()
                    .map(|c| match c {
                        OBJECT => '□',
                        '\u{2060}' => '·',
                        '\n' => '⏎',
                        other => other,
                    })
                    .collect();
                trace.push(format!(
                    "line start {start} len {} rect ({}, {}, {}, {}) baseline {line_baseline} px {} {:?}",
                    line.length(),
                    line_rect.x() / pango::SCALE,
                    line_rect.y() / pango::SCALE,
                    line_rect.width() / pango::SCALE,
                    line_rect.height() / pango::SCALE,
                    if rtl { "rtl" } else { "ltr" },
                    shown
                ));
            }
            for (image, picture) in images.iter().zip(pictures.iter()) {
                let byte = image.byte as i32;
                if byte < start || byte >= end {
                    continue;
                }
                // Both edges of the placeholder itself, counted from the
                // line's left edge. Pango answers with the logical start and
                // logical end of the grapheme, whichever way the run around
                // it reads, so the smaller answer is always the left edge.
                let lead = line.index_to_x(byte, false);
                let trail = line.index_to_x(byte, true);
                let advance = image.width * pango::SCALE;
                let left = if (trail - lead).abs() == advance {
                    lead.min(trail)
                } else if trail < lead {
                    // No run holds the index (Pango then answers with a line
                    // edge); a right-to-left placeholder starts on its right.
                    lead - advance
                } else {
                    lead
                };
                let x = offset_x + f64::from(line_rect.x() + left) / SCALE;
                let y = offset_y + line_baseline - f64::from(image.height - BELOW_BASELINE);
                let allocation = gdk::Rectangle::new(
                    x.round() as i32,
                    y.round() as i32,
                    image.width,
                    image.height,
                );
                picture.size_allocate(&allocation, -1);
                if dumping {
                    let a = layout.index_to_pos(byte);
                    let b = layout.index_to_pos(byte + OBJECT.len_utf8() as i32);
                    trace.push(format!(
                        "image byte {byte} {}x{} start edge {lead} end edge {trail} ({} px apart) -> picture ({}, {}); index_to_pos of the placeholder ({}, {}) {}x{}, of the next character ({}, {}) {}x{}",
                        image.width,
                        image.height,
                        (trail - lead) / pango::SCALE,
                        allocation.x(),
                        allocation.y(),
                        a.x() / pango::SCALE,
                        a.y() / pango::SCALE,
                        a.width() / pango::SCALE,
                        a.height() / pango::SCALE,
                        b.x() / pango::SCALE,
                        b.y() / pango::SCALE,
                        b.width() / pango::SCALE,
                        b.height() / pango::SCALE,
                    ));
                }
            }
            if iter.at_last_line() {
                break;
            }
            iter.next_line();
        }
        drop(pictures);
        drop(images);
        if dumping {
            *self.trace.borrow_mut() = trace;
        }
    }

    /// Print the recorded layout once, for the row `ADMIRAL_TRACE_ROW` names.
    fn dump(&self) {
        let Some(wanted) = wanted() else {
            return;
        };
        if self.dumped.get() || self.debug.borrow().as_deref() != Some(wanted) {
            return;
        }
        self.dumped.set(true);
        println!("--- ADMIRAL_TRACE_ROW {wanted} ---");
        for line in self.trace.borrow().iter() {
            println!("   {line}");
        }
    }
}

impl MessageBody {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_content(&self, content: &Content) {
        let imp = self.imp();
        // A label that shows links needs markup (GTK 4.20 keeps the link attributes
        // apart from the ones set here, so both survive); everything else is plain text.
        match &content.markup {
            Some(markup) => imp.label.set_markup(markup),
            None => imp.label.set_text(&content.text),
        }
        imp.label.set_attributes(Some(&content.attributes));

        let mut pictures = imp.pictures.borrow_mut();
        // `drain(n..)` is out of range on a shorter (or empty) vector, so only
        // trim when this body actually has spares.
        if content.images.len() < pictures.len() {
            for spare in pictures.drain(content.images.len()..) {
                spare.unparent();
            }
        }
        while pictures.len() < content.images.len() {
            let picture = gtk::Picture::new();
            picture.set_can_shrink(true);
            picture.set_content_fit(gtk::ContentFit::Fill);
            picture.set_parent(self);
            picture.add_controller(click(self));
            pictures.push(picture);
        }
        // What the pictures draw is lent by [`Self::set_paintables`], which the
        // row asks for while it is on show.
        for picture in pictures.iter() {
            picture.set_paintable(None::<&gdk::Paintable>);
        }
        drop(pictures);
        *imp.images.borrow_mut() = content.images.clone();
        *imp.height.0.borrow_mut() = Some(content.height.clone());
        self.queue_resize();
    }

    /// Lends the body the images of its content, or takes them back: `place`
    /// answers for the emotes of each image, `None` for none of them. An image
    /// nobody holds is free to go from the store.
    pub fn set_paintables(&self, mut place: impl FnMut(&[Emote]) -> Option<gdk::Paintable>) {
        let imp = self.imp();
        let pictures = imp.pictures.borrow();
        let images = imp.images.borrow();
        for (picture, image) in pictures.iter().zip(images.iter()) {
            picture.set_paintable(place(&image.emotes).as_ref());
        }
    }

    /// The image the content has at `index`, while one is lent to the body; for
    /// the tests.
    #[cfg(test)]
    pub(crate) fn paintable(&self, index: usize) -> Option<gdk::Paintable> {
        self.imp().pictures.borrow().get(index)?.paintable()
    }

    /// A link in the text was activated; return `true` when it was opened.
    pub fn connect_activate_link<F: Fn(&Self, &str) -> bool + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        let body = self.downgrade();
        self.imp().label.connect_activate_link(move |_, uri| {
            if body.upgrade().is_some_and(|body| f(&body, uri)) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        })
    }

    /// An emote of the body was clicked: the image's index (see [`Self::emotes`]) and
    /// the picture it is drawn by.
    pub fn connect_emote_clicked<F: Fn(&Self, u32, gtk::Picture) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("emote-clicked", false, move |args| {
            let body = args[0]
                .get::<Option<glib::Object>>()
                .ok()
                .flatten()
                .and_then(|object| object.downcast::<Self>().ok());
            let (Some(body), Ok(index), Ok(Some(picture))) = (
                body,
                args[1].get::<u32>(),
                args[2].get::<Option<gtk::Picture>>(),
            ) else {
                return None;
            };
            f(&body, index, picture);
            None
        })
    }

    /// The emotes of the image at `index`: the one under the picture and the ones
    /// stacked over it.
    pub fn emotes(&self, index: u32) -> Vec<Emote> {
        self.imp()
            .images
            .borrow()
            .get(index as usize)
            .map(|image| image.emotes.clone())
            .unwrap_or_default()
    }

    /// The label that carries the text, for tests that look at its layout.
    #[cfg(test)]
    pub(crate) fn label(&self) -> &gtk::Label {
        &self.imp().label
    }

    /// The headroom the text on show asks for above the logical line; for
    /// tests that check tall glyphs keep their tops.
    #[cfg(test)]
    pub(crate) fn ink_headroom(&self) -> i32 {
        self.imp().ink_headroom()
    }

    /// Name of the row on show; only worth setting when dumping.
    pub fn set_debug_name(&self, name: &str) {
        let imp = self.imp();
        *imp.debug.borrow_mut() = Some(name.to_string());
        imp.dumped.set(false);
    }
}

/// The gesture on every picture: a click becomes `emote-clicked` of the body.
fn click(body: &MessageBody) -> gtk::GestureClick {
    let gesture = gtk::GestureClick::new();
    gesture.connect_released(glib::clone!(
        #[weak]
        body,
        #[upgrade_or]
        return,
        move |gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            let picture = gesture
                .widget()
                .and_downcast::<gtk::Picture>()
                .expect("the gesture belongs to a picture");
            let index = body
                .imp()
                .pictures
                .borrow()
                .iter()
                .position(|other| other == &picture)
                .unwrap_or(0) as u32;
            body.emit_by_name::<()>("emote-clicked", &[&index, &picture]);
        }
    ));
    gesture
}

/// Shape attribute for an inline image of `width` x `height` logical px.
pub fn shape_attribute(byte: usize, width: i32, height: i32) -> pango::Attribute {
    let scale = pango::SCALE;
    let rect = pango::Rectangle::new(
        0,
        -(height - BELOW_BASELINE) * scale,
        width * scale,
        height * scale,
    );
    let mut attr = pango::AttrShape::new(&rect, &rect);
    attr.set_start_index(byte as u32);
    attr.set_end_index(byte as u32 + OBJECT.len_utf8() as u32);
    attr.into()
}
