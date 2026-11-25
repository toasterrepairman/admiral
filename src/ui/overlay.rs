//! A base emote with zero-width modifiers stacked over it, exposed as one
//! paintable so it takes one placeholder in the text.
use super::animated::AnimatedPaintable;
use std::cell::RefCell;

use gdk::subclass::prelude::PaintableImpl;
use glib::subclass::prelude::*;
use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::prelude::*;

glib::wrapper! {
    pub struct OverlayPaintable(ObjectSubclass<Imp>) @implements gdk::Paintable;
}

#[derive(Default)]
pub struct Imp {
    /// The base emote, then its modifiers.
    layers: RefCell<Vec<gdk::Paintable>>,
    handlers: RefCell<Vec<(gdk::Paintable, glib::SignalHandlerId)>>,
}

#[glib::object_subclass]
impl ObjectSubclass for Imp {
    const NAME: &'static str = "AdmiralOverlayEmote";
    type Type = OverlayPaintable;
    type ParentType = glib::Object;
    type Interfaces = (gdk::Paintable,);
}

impl ObjectImpl for Imp {
    fn dispose(&self) {
        for (layer, handler) in self.handlers.borrow_mut().drain(..) {
            glib::signal_handler_disconnect(&layer, handler);
        }
        self.layers.borrow_mut().clear();
    }
}

impl PaintableImpl for Imp {
    fn flags(&self) -> gdk::PaintableFlags {
        // The size is the base's; the pixels are still only when every layer's are.
        // Both must hold for every layer: one animated layer, base or
        // modifier, animates the whole stack. (OR-ing them made an animated
        // stack claim static contents, and every tick then tripped
        // gdk_paintable_invalidate_contents.)
        let mut size_static = true;
        let mut contents_static = true;
        for (index, layer) in self.layers.borrow().iter().enumerate() {
            let layer_flags = layer.flags();
            if index == 0 {
                size_static = layer_flags.contains(gdk::PaintableFlags::STATIC_SIZE);
            }
            contents_static &= layer_flags.contains(gdk::PaintableFlags::STATIC_CONTENTS);
        }
        let mut flags = gdk::PaintableFlags::empty();
        if size_static {
            flags |= gdk::PaintableFlags::STATIC_SIZE;
        }
        if contents_static {
            flags |= gdk::PaintableFlags::STATIC_CONTENTS;
        }
        flags
    }

    fn intrinsic_width(&self) -> i32 {
        self.base().map_or(1, |base| base.intrinsic_width())
    }

    fn intrinsic_height(&self) -> i32 {
        self.base().map_or(1, |base| base.intrinsic_height())
    }

    fn intrinsic_aspect_ratio(&self) -> f64 {
        self.base()
            .map_or(1.0, |base| base.intrinsic_aspect_ratio())
    }

    fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
        let layers = self.layers.borrow();
        let Some((base, modifiers)) = layers.split_first() else {
            return;
        };
        base.snapshot(snapshot, width, height);
        if modifiers.is_empty() {
            return;
        }
        let snapshot: gtk::Snapshot = snapshot.clone().into();
        for modifier in modifiers {
            // Fitted over the base without distortion, centred.
            let aspect = modifier.intrinsic_aspect_ratio();
            let (w, h) = if aspect > 0.0 && aspect >= width / height {
                (width, width / aspect)
            } else if aspect > 0.0 {
                (height * aspect, height)
            } else {
                (width, height)
            };
            snapshot.save();
            snapshot.translate(&graphene::Point::new(
                ((width - w) / 2.0) as f32,
                ((height - h) / 2.0) as f32,
            ));
            modifier.snapshot(&snapshot, w, h);
            snapshot.restore();
        }
    }
}

impl Imp {
    fn base(&self) -> Option<gdk::Paintable> {
        self.layers.borrow().first().cloned()
    }
}

impl OverlayPaintable {
    pub fn new(base: gdk::Paintable, modifiers: &[gdk::Paintable]) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        {
            let mut handlers = imp.handlers.borrow_mut();
            let mut forward = |layer: &gdk::Paintable, contents: bool| {
                let weak = obj.downgrade();
                let handler = if contents {
                    layer.connect_invalidate_contents(move |_| {
                        if let Some(obj) = weak.upgrade() {
                            obj.invalidate_contents();
                        }
                    })
                } else {
                    layer.connect_invalidate_size(move |_| {
                        if let Some(obj) = weak.upgrade() {
                            obj.invalidate_size();
                        }
                    })
                };
                handlers.push((layer.clone(), handler));
            };
            forward(&base, true);
            // Only the base decides the size.
            forward(&base, false);
            for modifier in modifiers {
                forward(modifier, true);
            }
        }
        {
            let mut layers = imp.layers.borrow_mut();
            layers.push(base);
            layers.extend(modifiers.iter().cloned());
        }
        obj
    }

    pub fn is_animated(&self) -> bool {
        self.imp().layers.borrow().iter().any(|layer| {
            layer
                .downcast_ref::<AnimatedPaintable>()
                .is_some_and(AnimatedPaintable::is_animated)
        })
    }
}
