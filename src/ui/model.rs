//! The messages of one channel for a `ListView`, capped so that a long session
//! in a busy channel costs bounded memory, and the day sections the list puts
//! its date headers between.
//!
//! The cap is taken off the front, in batches, because a removal from the front
//! is the one change a `ListView` takes without moving what is on screen: it
//! keeps its anchor item and follows it to its new position.
//!
//! [`LineModel`] holds the messages and needs no display, so everything that
//! fills them is tested without one; [`Sectioned`] is what a list is given.
//!
//! Classic and Compact tint every second message. The tint is the message's,
//! not its row's: the model gives it as the message arrives, so it stays put
//! while messages leave at the front and rows are reused for others, and only
//! a message taken out of the middle makes the ones after it trade places.

use std::cell::{Cell, RefCell};

use chrono::NaiveDate;
use gio::subclass::prelude::*;
use glib::clone;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::line::Line;

/// The fewest messages taken off at once, and the most.
const BATCH: (usize, usize) = (50, 500);

glib::wrapper! {
    /// The messages of one channel: the latest is last.
    pub struct LineModel(ObjectSubclass<ModelImp>) @implements gio::ListModel;
}

#[derive(Default)]
pub struct ModelImp {
    lines: RefCell<Vec<Line>>,
    /// Where each day's section starts and which day it is; sorted by position.
    sections: RefCell<Vec<(u32, NaiveDate)>>,
    cap: Cell<usize>,
    /// The tint the next message takes, for the rows that alternate: it turns
    /// over with each.
    shaded: Cell<bool>,
}

#[glib::object_subclass]
impl ObjectSubclass for ModelImp {
    const NAME: &'static str = "AdmiralLineModel";
    type Type = LineModel;
    type Interfaces = (gio::ListModel,);
}

impl ObjectImpl for ModelImp {}

impl ListModelImpl for ModelImp {
    fn item_type(&self) -> glib::Type {
        Line::static_type()
    }

    fn n_items(&self) -> u32 {
        self.lines.borrow().len() as u32
    }

    fn item(&self, position: u32) -> Option<glib::Object> {
        self.lines
            .borrow()
            .get(position as usize)
            .cloned()
            .map(|line| line.upcast())
    }
}

impl LineModel {
    /// An empty model that keeps at most `cap` messages.
    pub fn new(cap: usize) -> Self {
        let model: LineModel = glib::Object::new();
        model.imp().cap.set(cap.max(1));
        model
    }

    pub fn len(&self) -> usize {
        self.imp().lines.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn line(&self, position: u32) -> Option<Line> {
        self.imp().lines.borrow().get(position as usize).cloned()
    }

    pub fn cap(&self) -> usize {
        self.imp().cap.get()
    }

    /// The section `position` is in: where it starts and where the next begins.
    pub fn section(&self, position: u32) -> (u32, u32) {
        let sections = self.imp().sections.borrow();
        let lines = self.imp().lines.borrow();
        let index = sections
            .partition_point(|(start, _)| *start <= position)
            .saturating_sub(1);
        let start = sections.get(index).map_or(0, |(start, _)| *start);
        let end = sections
            .get(index + 1)
            .map_or(lines.len() as u32, |(start, _)| *start);
        (start, end)
    }

    /// How many messages are taken off at once when the cap is passed: a tenth
    /// of the cap, between `BATCH.0` and `BATCH.1`.
    fn batch(&self) -> usize {
        (self.cap() / 10).clamp(BATCH.0, BATCH.1)
    }

    /// Keeps at most `cap` messages; what is over it goes at once.
    pub fn set_cap(&self, cap: usize) {
        let imp = self.imp();
        imp.cap.set(cap.max(1));
        let over = imp.lines.borrow().len().saturating_sub(imp.cap.get());
        if over > 0 {
            self.remove_front(over);
        }
    }

    /// Adds a message at the end, starting a new day's section when the day changes.
    pub fn push(&self, line: Line) {
        let imp = self.imp();
        // The rows of Classic and Compact alternate their tints from message
        // to message: this one takes the tint kept for it, the light one
        // first, and the next takes the other.
        let shaded = imp.shaded.replace(!imp.shaded.get());
        line.set_shaded(shaded);
        let position = {
            let mut lines = imp.lines.borrow_mut();
            let position = lines.len() as u32;
            let new_day = imp
                .sections
                .borrow()
                .last()
                .map_or(true, |(_, last)| *last != line.date());
            if new_day {
                imp.sections.borrow_mut().push((position, line.date()));
            }
            lines.push(line);
            position
        };
        self.items_changed(position, 0, 1);
        let (len, cap) = (self.len(), imp.cap.get());
        if len >= cap + self.batch() {
            self.remove_front(len - cap);
        }
    }

    /// `CLEARMSG`: the message with the id is marked deleted, or taken out.
    /// Says whether there was one.
    pub fn mark_deleted(&self, id: &str, keep: bool) -> bool {
        let imp = self.imp();
        let found = imp
            .lines
            .borrow()
            .iter()
            .rposition(|line| line.message_id().as_deref() == Some(id));
        let Some(position) = found else {
            return false;
        };
        if keep {
            imp.lines.borrow()[position].set_deleted(true);
            return true;
        }
        imp.lines.borrow_mut().remove(position);
        // The messages after it move up a place: each takes the tint of the one
        // before it, so that the rows still alternate. They are taken hold of
        // first: a row that one of them tells may ask the model.
        let rest: Vec<Line> = imp.lines.borrow()[position..].to_vec();
        for line in &rest {
            line.set_shaded(!line.is_shaded());
        }
        self.find_sections();
        self.items_changed(position as u32, 1, 0);
        true
    }

    /// Takes the first `count` messages out. The sections that survive move up
    /// with their messages, and the headers are built again from the first of them.
    fn remove_front(&self, count: usize) {
        self.imp().lines.borrow_mut().drain(..count);
        self.find_sections();
        self.items_changed(0, count as u32, 0);
    }

    /// Writes down where each day's sections start, from the messages there are.
    /// Called after messages left: the first of a day hands its section to the
    /// next of that day, when there is one.
    fn find_sections(&self) {
        let sections = {
            let lines = self.imp().lines.borrow();
            let mut sections = Vec::new();
            for (position, line) in lines.iter().enumerate() {
                if sections
                    .last()
                    .map_or(true, |(_, last)| *last != line.date())
                {
                    sections.push((position as u32, line.date()));
                }
            }
            sections
        };
        *self.imp().sections.borrow_mut() = sections;
    }
}

glib::wrapper! {
    /// A [`LineModel`] as a `ListView` reads it: the same messages, in a section
    /// per day, so the list puts a header above the first message of each. What
    /// the model says about sections is asked of it as it is, so nothing is
    /// kept twice.
    pub struct Sectioned(ObjectSubclass<SectionedImp>) @implements gio::ListModel, gtk::SectionModel;
}

#[derive(Default)]
pub struct SectionedImp {
    /// The messages, and the handler by which they tell of their changes.
    model: RefCell<Option<(LineModel, glib::SignalHandlerId)>>,
}

#[glib::object_subclass]
impl ObjectSubclass for SectionedImp {
    const NAME: &'static str = "AdmiralSectionedMessages";
    type Type = Sectioned;
    type Interfaces = (gio::ListModel, gtk::SectionModel);
}

impl ObjectImpl for SectionedImp {
    fn dispose(&self) {
        if let Some((model, handler)) = self.model.borrow_mut().take() {
            glib::signal_handler_disconnect(&model, handler);
        }
    }
}

impl ListModelImpl for SectionedImp {
    fn item_type(&self) -> glib::Type {
        Line::static_type()
    }

    fn n_items(&self) -> u32 {
        self.obj().model().map_or(0, |model| model.n_items())
    }

    fn item(&self, position: u32) -> Option<glib::Object> {
        self.obj().model().and_then(|model| model.item(position))
    }
}

impl SectionModelImpl for SectionedImp {
    fn section(&self, position: u32) -> (u32, u32) {
        self.obj()
            .model()
            .map_or((0, 0), |model| model.section(position))
    }
}

impl Sectioned {
    /// Shows `model` in sections.
    pub fn new(model: &LineModel) -> Self {
        let shown: Sectioned = glib::Object::new();
        let handler = model.connect_items_changed(clone!(
            #[weak]
            shown,
            #[upgrade_or]
            return,
            move |_, position, removed, added| shown.changed(position, removed, added)
        ));
        shown.imp().model.replace(Some((model.clone(), handler)));
        shown
    }

    /// Forwards a change of the messages. Every message from where it happened
    /// on may be in another day's section now, so their headers are made again.
    fn changed(&self, position: u32, removed: u32, added: u32) {
        self.items_changed(position, removed, added);
        self.resection(position);
    }

    /// Has the headers from `position` on built again.
    pub fn resection(&self, position: u32) {
        let rest = self.n_items().saturating_sub(position);
        if rest > 0 {
            self.sections_changed(position, rest);
        }
    }

    /// The messages shown.
    pub fn model(&self) -> Option<LineModel> {
        self.imp()
            .model
            .borrow()
            .as_ref()
            .map(|(model, _)| model.clone())
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Local, NaiveDate, TimeZone};

    use super::*;
    use crate::line::{Chat, Data, Kind};

    /// A message with the id, sent at noon on November `day`.
    fn line(day: u32, id: &str) -> Line {
        let date = NaiveDate::from_ymd_opt(2026, 11, day)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        Line::new(Data {
            at: Local.from_local_datetime(&date).unwrap(),
            kind: Kind::Chat(Chat {
                id: id.to_owned(),
                login: "someone".to_owned(),
                name: "SomeName".to_owned(),
                chips: Vec::new(),
                reply_to: None,
                bits: None,
                first_message: false,
                action: false,
                color: None,
                text: "hello".to_owned(),
                emotes: Vec::new(),
            }),
        })
    }

    #[test]
    fn the_cap_is_taken_from_the_front_in_batches() {
        let model = LineModel::new(1000);
        assert_eq!(model.batch(), 100);
        use std::rc::Rc;
        let last = Rc::new(Cell::new((0u32, 0u32, 0u32)));
        let seen = last.clone();
        model.connect_items_changed(move |_, position, removed, added| {
            seen.set((position, removed, added));
        });
        for n in 0..1100 {
            model.push(line(1, &n.to_string()));
        }
        assert_eq!(model.len(), 1000);
        assert_eq!(last.get(), (0, 100, 0));
        assert_eq!(model.line(0).unwrap().message_id().as_deref(), Some("100"));
        // A smaller cap applies at once; a larger one leaves the messages there.
        model.set_cap(900);
        assert_eq!(model.len(), 900);
        model.set_cap(2000);
        assert_eq!((model.len(), model.cap()), (900, 2000));
    }

    #[test]
    fn days_form_sections_that_move_with_a_removal() {
        let model = LineModel::new(200);
        assert_eq!(model.section(0), (0, 0));
        for n in 0..3 {
            model.push(line(20, &format!("a{n}")));
        }
        for n in 0..2 {
            model.push(line(21, &format!("b{n}")));
        }
        model.push(line(22, "c0"));
        assert_eq!(
            (
                model.section(0),
                model.section(2),
                model.section(3),
                model.section(5)
            ),
            ((0, 3), (0, 3), (3, 5), (5, 6))
        );
        // 244 more that day: 250 is the cap plus its batch of 50, so 50 go: the
        // two first days and 45 of the third.
        for n in 1..245 {
            model.push(line(22, &format!("c{n}")));
        }
        assert_eq!(
            (model.len(), model.line(0).unwrap().message_id().as_deref()),
            (200, Some("c45"))
        );
        assert_eq!((model.section(0), model.section(199)), ((0, 200), (0, 200)));
    }

    #[test]
    fn a_cleared_message_is_marked_or_removed() {
        let model = LineModel::new(50);
        for n in 0..5 {
            model.push(line(1, &format!("m{n}")));
        }
        assert!(model.mark_deleted("m2", true));
        assert!(model.line(2).unwrap().is_deleted());
        assert_eq!(model.len(), 5);
        assert!(model.mark_deleted("m3", false));
        assert_eq!(model.len(), 4);
        assert_eq!(model.line(3).unwrap().message_id().as_deref(), Some("m4"));
        assert_eq!(model.section(2), (0, 4));
        assert!(!model.mark_deleted("nope", true));
    }

    #[test]
    fn a_message_of_another_day_starts_a_section() {
        let model = LineModel::new(50);
        model.push(line(24, "late"));
        model.push(line(25, "early"));
        model.push(line(25, "later"));
        assert_eq!(
            (model.section(0), model.section(1), model.section(2)),
            ((0, 1), (1, 3), (1, 3))
        );
        assert_eq!(model.section(99), (1, 3));
        // The first message of a day that leaves hands its section to the next.
        assert!(model.mark_deleted("early", false));
        assert_eq!(
            (model.len(), model.section(0), model.section(1)),
            (2, (0, 1), (1, 2))
        );
        assert!(model.mark_deleted("later", false));
        assert_eq!(model.section(1), (0, 1));
    }

    /// The tint of the alternating rows is the message's: given as it arrives,
    /// kept while messages leave at the front, traded only when one leaves from
    /// the middle.
    #[test]
    fn every_other_message_is_shaded_and_keeps_its_tint() {
        let model = LineModel::new(50);
        for n in 0..60 {
            model.push(line(1, &format!("m{n}")));
        }
        // Every other one, from the second.
        assert!((0..60).all(|n| model.line(n).unwrap().is_shaded() == (n % 2 == 1)));
        // 45 more: the 100th is the cap and its batch, so the first 50 go. The
        // tints stay with their messages.
        for n in 60..105 {
            model.push(line(1, &format!("m{n}")));
        }
        assert_eq!(
            (model.len(), model.line(0).unwrap().message_id().as_deref()),
            (55, Some("m50"))
        );
        assert!((0..55).all(|n| model.line(n).unwrap().is_shaded() == (n % 2 == 1)));
        // The eighth goes: the ones before it keep their tints, the ones after
        // it trade, and from the top it still reads every other one.
        assert!(model.mark_deleted("m57", false));
        assert_eq!(model.len(), 54);
        assert_eq!(model.line(7).unwrap().message_id().as_deref(), Some("m58"));
        assert!(!model.line(6).unwrap().is_shaded(), "m56, as it was");
        assert!(
            model.line(7).unwrap().is_shaded(),
            "m58 takes the place and the tint of m57"
        );
        assert!((0..54).all(|n| model.line(n).unwrap().is_shaded() == (n % 2 == 1)));
    }
}
