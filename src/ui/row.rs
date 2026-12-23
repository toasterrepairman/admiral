//! One message of the chat list: a header with the time, the badges and the
//! name, then the text. A notice shows the system text in the header instead and
//! whatever the user sent under it. A list item shows one `Line` through a row
//! and binds it again whenever the core says what a row shows may have changed.
//!
//! The message style (`Settings::message_style`) is a class of the row, for the
//! style sheet, and decides what stands where: in Compact a message has no time
//! and no name of its own, and its body stands in the header, after the badges,
//! starting with the name.

use std::cell::{OnceCell, RefCell};

use glib::clone;
use gtk::gdk;
use gtk::glib;
use gtk::pango;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::subclass::widget::WidgetClassExt;

use super::Built;
use super::body::MessageBody;
use super::content;
use super::emote::EmotePopover;
use crate::core::AppCore;
use crate::line::{Data, Kind, Line};

glib::wrapper! {
    pub struct Row(ObjectSubclass<RowImp>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Orientable, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

#[derive(Default)]
pub struct RowImp {
    core: RefCell<Option<AppCore>>,
    /// The channel the row's list shows, and the message bound to it.
    channel: RefCell<Option<String>>,
    line: RefCell<Option<Line>>,
    /// The handlers of the bound line; undone on unbind.
    handlers: RefCell<Vec<(glib::Object, glib::SignalHandlerId)>>,
    header: OnceCell<gtk::Box>,
    time: OnceCell<gtk::Label>,
    chips: OnceCell<gtk::Box>,
    name: OnceCell<gtk::Label>,
    note: OnceCell<gtk::Label>,
    reply: OnceCell<gtk::Label>,
    body: OnceCell<MessageBody>,
}

#[glib::object_subclass]
impl ObjectSubclass for RowImp {
    const NAME: &'static str = "AdmiralRow";
    type Type = Row;
    type ParentType = gtk::Box;

    fn class_init(klass: &mut Self::Class) {
        klass.set_css_name("chat-row");
    }
}

impl ObjectImpl for RowImp {
    fn constructed(&self) {
        self.parent_constructed();
        let obj = self.obj();
        obj.set_orientation(gtk::Orientation::Vertical);
        obj.set_spacing(2);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("header");

        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        chips.set_valign(gtk::Align::Center);

        let name = gtk::Label::new(None);
        name.add_css_class("name");
        name.set_valign(gtk::Align::Baseline);
        name.set_ellipsize(pango::EllipsizeMode::End);
        name.set_hexpand(true);
        // The label stretches to the end of the line so a long name can be cut;
        // left-aligned, the name starts where the badges end.
        name.set_xalign(0.0);

        let note = gtk::Label::new(None);
        note.add_css_class("note-text");
        note.set_valign(gtk::Align::Start);
        note.set_wrap(true);
        note.set_wrap_mode(pango::WrapMode::WordChar);
        note.set_xalign(0.0);
        note.set_hexpand(true);
        note.set_visible(false);

        let reply = gtk::Label::new(None);
        reply.add_css_class("reply");
        reply.set_ellipsize(pango::EllipsizeMode::End);
        reply.set_xalign(0.0);
        reply.set_visible(false);

        let body = MessageBody::new();

        header.append(&chips);
        header.append(&name);
        header.append(&note);
        // The time goes last, at the right edge of the line, where it does not
        // break the feed: the name or the note stretches and pushes it there.
        let time = gtk::Label::new(None);
        time.add_css_class("time");
        time.set_valign(gtk::Align::Baseline);
        header.append(&time);
        obj.append(&header);
        obj.append(&reply);
        obj.append(&body);

        self.header.set(header).expect("set once");
        self.time.set(time).expect("set once");
        self.chips.set(chips).expect("set once");
        self.name.set(name).expect("set once");
        self.note.set(note).expect("set once");
        self.reply.set(reply).expect("set once");
        self.body.set(body).expect("set once");
    }
    fn dispose(&self) {
        self.obj().unbind();
    }
}

impl gtk::subclass::box_::BoxImpl for RowImp {}

impl WidgetImpl for RowImp {
    fn map(&self) {
        self.obj().show_images(true);
        self.parent_map();
    }

    fn unmap(&self) {
        self.obj().show_images(false);
        self.parent_unmap();
    }
}

/// A badge or a marker in the header: its text, its colour class and the sentence
/// behind it.
struct Mark<'a> {
    label: &'a str,
    style: &'static str,
    tooltip: String,
}

impl Row {
    pub fn new(core: &AppCore) -> Self {
        let row: Row = glib::Object::new();
        row.imp().core.replace(Some(core.clone()));
        // Whatever changes what a row shows, a bound row binds again.
        core.connect_rebind(clone!(
            #[weak]
            row,
            #[upgrade_or]
            return,
            move |_| row.rebind()
        ));
        let this = row.clone();
        row.imp().body.built().connect_activate_link(move |_, uri| {
            this.open(uri);
            true
        });
        let this = row.clone();
        row.imp()
            .body
            .built()
            .connect_emote_clicked(move |body, index, picture| {
                this.show_emotes(body, index, &picture);
            });
        row
    }

    /// Shows `line`, a message of `channel`.
    pub fn bind(&self, channel: &str, line: &Line) {
        self.unbind();
        let imp = self.imp();
        let Some(core) = imp.core.borrow().clone() else {
            return;
        };
        let settings = core.settings();
        let style = settings.message_style;
        let data = Data::clone(&line.data());
        *imp.channel.borrow_mut() = Some(channel.to_owned());
        *imp.line.borrow_mut() = Some(line.clone());
        let bodies = core.bodies(channel, line);

        let mut classes = data.styles();
        classes.push(style.class());
        // Classic and Compact tint every second message: which of the two
        // tints is the message's own.
        if line.is_shaded() {
            classes.push("shaded");
        }
        let mut marks: Vec<Mark> = Vec::new();
        let mut shown_name = false;
        // A message of a chatter stands on one line in Compact: badges, then
        // the body, which starts with the name. A notice keeps its lines.
        let inline = style.inline();
        let one_line = inline && matches!(data.kind, Kind::Chat(_) | Kind::Announcement { .. });
        match &data.kind {
            Kind::Chat(chat) | Kind::Announcement { chat, .. } => {
                shown_name = !chat.action && !inline;
                if chat.action {
                    classes.push("action");
                }
                imp.name.built().set_text(&chat.name);
                imp.name
                    .built()
                    .set_tooltip_text(Some(&format!("@{}", chat.login)));
                let attributes = pango::AttrList::new();
                attributes.insert(content::foreground(content::name_color(
                    &chat.name,
                    &chat.login,
                    chat.color,
                    core.is_dark(),
                )));
                imp.name.built().set_attributes(Some(&attributes));
                if settings.show_badges {
                    marks.extend(chat.chips.iter().map(|chip| Mark {
                        label: chip.label.as_str(),
                        style: chip.style,
                        tooltip: chip.tooltip.clone(),
                    }));
                    if chat.first_message {
                        marks.push(Mark {
                            label: "FIRST",
                            style: "first",
                            tooltip: "First time this user writes here".to_owned(),
                        });
                    }
                }
                if let Some(bits) = chat.bits {
                    marks.push(Mark {
                        label: "BITS",
                        style: "bits",
                        tooltip: format!("Cheered {bits} bits"),
                    });
                }
                if let Some((name, text)) = &chat.reply_to {
                    imp.reply.built().set_text(&format!("replying to {name}"));
                    imp.reply.built().set_tooltip_text(Some(text));
                    imp.reply.built().set_visible(true);
                }
            }
            Kind::Note { text, .. } => {
                imp.note.built().set_text(text);
                imp.note.built().set_visible(true);
            }
        }
        if line.is_deleted() {
            classes.push("deleted");
            marks.push(Mark {
                label: "message deleted",
                style: "deleted",
                tooltip: "A moderator deleted this message".to_owned(),
            });
        }
        imp.name.built().set_visible(shown_name);
        // Compact has no time; the setting is the other styles'.
        let shown_time = settings.show_timestamps && !inline;
        imp.time.built().set_visible(shown_time);
        let clock = if settings.clock_24h {
            "%H:%M"
        } else {
            "%I:%M %p"
        };
        imp.time
            .built()
            .set_text(&data.at.format(clock).to_string());
        imp.time
            .built()
            .set_tooltip_text(Some(&data.at.format("%A %e %B %Y, %H:%M").to_string()));
        self.set_marks(&marks);
        self.set_css_classes(&classes);
        self.place_body(one_line);
        imp.body.built().set_content(&bodies.text);
        imp.body.built().set_visible(!bodies.text.text.is_empty());
        if self.is_mapped() {
            self.show_images(true);
        }

        let this = self.clone();
        let handler = line.connect_notify_local(Some("deleted"), move |line, _| {
            this.deleted(line.is_deleted());
        });
        imp.handlers
            .borrow_mut()
            .push((line.upcast_ref::<glib::Object>().clone(), handler));
        let this = self.clone();
        let handler = line.connect_notify_local(Some("shaded"), move |line, _| {
            this.shaded(line.is_shaded());
        });
        imp.handlers
            .borrow_mut()
            .push((line.upcast_ref::<glib::Object>().clone(), handler));
    }

    /// Forgets the message; the row shows nothing until it is bound again.
    pub fn unbind(&self) {
        let imp = self.imp();
        for (object, handler) in imp.handlers.borrow_mut().drain(..) {
            glib::signal_handler_disconnect(&object, handler);
        }
        *imp.line.borrow_mut() = None;
        *imp.channel.borrow_mut() = None;
        imp.note.built().set_visible(false);
        imp.name.built().set_visible(false);
        imp.reply.built().set_visible(false);
        imp.reply.built().set_tooltip_text(None);
        imp.body.built().set_visible(false);
        imp.body.built().set_content(&super::body::Content::empty());
        self.set_marks(&[]);
        self.set_css_classes(&[]);
    }

    /// Puts the body where its line is: under the header with the name, or in
    /// the header after the badges, taking the rest of the line. What a message
    /// replies to goes over the message either way: its line is put in its
    /// place first, since the body is put after it. A row that showed Compact
    /// has that line first, and the body would come in over the header else;
    /// so the body is asked its place, not only its parent, and moved when
    /// either is off.
    fn place_body(&self, inline: bool) {
        let imp = self.imp();
        let body = imp.body.built();
        let header = imp.header.built();
        // The line about a reply: under the header with the name, or first
        // where the header holds the message. A box only takes a child that
        // has no parent yet, so it leaves it first.
        let reply = imp.reply.built();
        let after: Option<&gtk::Widget> = if inline {
            None
        } else {
            Some(header.upcast_ref())
        };
        if reply.prev_sibling().as_ref() != after {
            reply.unparent();
            self.insert_child_after(reply, after);
        }
        let (parent, sibling): (&gtk::Box, &gtk::Widget) = if inline {
            (header, imp.chips.built().upcast_ref())
        } else {
            (self.upcast_ref(), reply.upcast_ref())
        };
        if body.parent().as_ref() != Some(parent.upcast_ref())
            || body.prev_sibling().as_ref() != Some(sibling)
        {
            if let Some(parent) = body.parent().and_downcast::<gtk::Box>() {
                parent.remove(body);
            }
            parent.insert_child_after(body, Some(sibling));
            // In the header the body takes what the badges leave, on the
            // badges' line; under it, it has the row's width and GTK's default
            // alignment, as the body's measuring needs.
            body.set_hexpand(inline);
            body.set_valign(if inline {
                gtk::Align::Baseline
            } else {
                gtk::Align::Fill
            });
        }
    }

    /// Binds the same message again, for as long as it is bound.
    pub fn rebind(&self) {
        let (channel, line) = {
            let imp = self.imp();
            (imp.channel.borrow().clone(), imp.line.borrow().clone())
        };
        if let (Some(channel), Some(line)) = (channel, line) {
            self.bind(&channel, &line);
        }
    }

    /// The message on show.
    pub fn line(&self) -> Option<Line> {
        self.imp().line.borrow().clone()
    }

    /// The text of the message, for the tests that read it.
    #[cfg(test)]
    pub(crate) fn body(&self) -> MessageBody {
        self.imp().body.built().clone()
    }

    /// The line with the badges, the name and the time; the body's too in
    /// Compact. For the tests.
    #[cfg(test)]
    pub(crate) fn header(&self) -> gtk::Box {
        self.imp().header.built().clone()
    }

    #[cfg(test)]
    pub(crate) fn time(&self) -> gtk::Label {
        self.imp().time.built().clone()
    }

    #[cfg(test)]
    pub(crate) fn name(&self) -> gtk::Label {
        self.imp().name.built().clone()
    }

    #[cfg(test)]
    pub(crate) fn reply(&self) -> gtk::Label {
        self.imp().reply.built().clone()
    }

    /// `CLEARMSG` reached a message on show: the row binds again, which strikes it
    /// through and adds the mark.
    fn deleted(&self, _deleted: bool) {
        self.rebind();
    }

    /// A message left the middle of the chat: this one, after it, takes the
    /// other tint of its style.
    fn shaded(&self, shaded: bool) {
        if shaded {
            self.add_css_class("shaded");
        } else {
            self.remove_css_class("shaded");
        }
    }

    /// Lends the body its emote images while the row is on show, and takes them
    /// back when it is not: the store may drop what nobody looks at.
    fn show_images(&self, show: bool) {
        let imp = self.imp();
        let Some(core) = imp.core.borrow().clone() else {
            return;
        };
        if show {
            imp.body.built().set_paintables(|emotes| core.place(emotes));
        } else {
            imp.body.built().set_paintables(|_| None);
        }
    }

    /// Puts the badges in the header; at most `LIMIT` of them, so a long row of
    /// badges leaves room for the name.
    fn set_marks(&self, marks: &[Mark<'_>]) {
        let chips = self.imp().chips.built();
        while let Some(child) = chips.first_child() {
            chips.remove(&child);
        }
        const LIMIT: usize = 8;
        for mark in marks.iter().take(LIMIT) {
            let label = gtk::Label::new(Some(mark.label));
            label.set_css_classes(&["chip", mark.style]);
            label.set_tooltip_text(Some(&mark.tooltip));
            label.set_valign(gtk::Align::Center);
            chips.append(&label);
        }
        chips.set_visible(!marks.is_empty());
    }

    /// Opens a link of the message in the application the system picks.
    fn open(&self, uri: &str) {
        let window = self
            .ancestor(gtk::Window::static_type())
            .and_downcast::<gtk::Window>();
        let launcher = gtk::UriLauncher::new(uri);
        launcher.launch(window.as_ref(), None::<&gio::Cancellable>, |result| {
            if let Err(error) = result {
                tracing::debug!(%error, "link not opened");
            }
        });
    }

    /// The details of the emote that was clicked, and of those stacked over it.
    fn show_emotes(&self, body: &MessageBody, index: u32, picture: &gtk::Picture) {
        let emotes = body.emotes(index);
        if emotes.is_empty() {
            return;
        }
        let popover = EmotePopover::new(&emotes);
        popover.set_parent(self);
        let rect = picture
            .compute_bounds(self)
            .map(|bounds| {
                gdk::Rectangle::new(
                    bounds.x() as i32,
                    bounds.y() as i32,
                    bounds.width().ceil() as i32,
                    bounds.height().ceil() as i32,
                )
            })
            .unwrap_or_else(|| gdk::Rectangle::new(0, 0, 0, 0));
        popover.set_pointing_to(Some(&rect));
        popover.popup();
    }
}
