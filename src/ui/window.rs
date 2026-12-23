//! The window: a tab per channel, the menu, and what the actions do.

use std::cell::{OnceCell, RefCell};

use adw::prelude::*;
use glib::clone;
use gtk::gio;
use gtk::glib;
use gtk::subclass::prelude::*;

use super::Built;
use super::chat::ChatView;
use super::favorites;
use super::settings;
use super::style;
use crate::config::login;
use crate::core::AppCore;

glib::wrapper! {
    /// The window of the app.
    pub struct MainWindow(ObjectSubclass<WindowImp>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native,
        gtk::Root, gtk::ShortcutManager, gio::ActionGroup, gio::ActionMap;
}

#[derive(Default)]
pub struct WindowImp {
    core: RefCell<Option<AppCore>>,
    toast: OnceCell<adw::ToastOverlay>,
    tabs: OnceCell<adw::TabView>,
}

#[glib::object_subclass]
impl ObjectSubclass for WindowImp {
    const NAME: &'static str = "AdmiralMainWindow";
    type Type = MainWindow;
    type ParentType = adw::ApplicationWindow;
}

impl ObjectImpl for WindowImp {
    fn constructed(&self) {
        self.parent_constructed();
        let obj = self.obj();
        obj.set_title(Some("Admiral"));
        obj.set_default_size(860, 640);
    }
}
impl WidgetImpl for WindowImp {}

impl WindowImpl for WindowImp {}

impl ApplicationWindowImpl for WindowImp {}

impl adw::subclass::prelude::AdwApplicationWindowImpl for WindowImp {}

impl MainWindow {
    pub fn new(app: &adw::Application, core: &AppCore) -> Self {
        let window: MainWindow = glib::Object::new();
        window.set_application(Some(app));
        window.imp().core.replace(Some(core.clone()));
        window.wire(core);
        window
    }

    /// An empty tab, in front, with the keyboard in its channel field.
    pub fn new_tab(&self) -> adw::TabPage {
        let imp = self.imp();
        let core = imp
            .core
            .borrow()
            .clone()
            .expect("the window is made over a core");
        let view = ChatView::new(&core);
        self.adopt(&view);
        let page = imp.tabs.built().append(&view);
        page.set_title("New tab");
        view.set_page(Some(&page));
        imp.tabs.built().set_selected_page(&page);
        view.focus_entry();
        self.save_session();
        page
    }

    /// Shows `channel`: on its tab when it has one, otherwise on the tab in
    /// front if that one is empty, otherwise on a new tab. Joins it.
    pub fn open(&self, channel: &str) {
        let login = login(channel);
        if login.is_empty() {
            return;
        }
        let imp = self.imp();
        let core = imp
            .core
            .borrow()
            .clone()
            .expect("the window is made over a core");
        let mut empty = None;
        for (page, view) in self.chats() {
            match view.login() {
                Some(found) if found == login => {
                    imp.tabs.built().set_selected_page(&page);
                    view.focus_entry();
                    core.join(&login);
                    self.save_session();
                    return;
                }
                _ => {
                    if page.is_selected() && view.login().is_none() {
                        empty = Some((page, view));
                    }
                }
            }
        }
        let (page, view) = empty.unwrap_or_else(|| {
            let page = self.new_tab();
            let view = Self::chat(&page).expect("a page holds a chat");
            (page, view)
        });
        view.set_channel(&login);
        page.set_title(&format!("#{login}"));
        page.set_tooltip(&format!("Twitch chat: #{login}"));
        core.join(&login);
        self.save_session();
    }

    /// Brings the tab of `channel` to the front.
    pub fn select(&self, channel: &str) {
        let tabs = self.imp().tabs.built();
        for (page, view) in self.chats() {
            if view.login().as_deref() == Some(login(channel).as_str()) {
                tabs.set_selected_page(&page);
            }
        }
    }

    /// Remembers the channels of the open tabs, and the one in front.
    pub fn save_session(&self) {
        let imp = self.imp();
        let Some(core) = imp.core.borrow().clone() else {
            return;
        };
        let mut session = Vec::new();
        let mut active = None;
        for (page, view) in self.chats() {
            if let Some(login) = view.login() {
                if page.is_selected() {
                    active = Some(login.clone());
                }
                session.push(login);
            }
        }
        core.save_session(session, active);
    }

    /// What a chat view says to the window.
    fn adopt(&self, view: &ChatView) {
        let window = self.clone();
        view.connect_open_channel(clone!(
            #[weak]
            window,
            #[upgrade_or]
            return,
            move |_, channel: &str| {
                window.open(channel);
            }
        ));
    }

    /// The widgets, and what they say.
    fn wire(&self, core: &AppCore) {
        let imp = self.imp();
        let window = self.clone();

        let tabs = adw::TabView::new();
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&tabs));

        let overview = adw::TabOverview::builder()
            .view(&tabs)
            .enable_new_tab(true)
            .build();
        overview.set_child(Some(&toolbar));
        overview.connect_create_tab(clone!(
            #[weak]
            window,
            #[upgrade_or]
            unreachable!("the overview belongs to the window"),
            move |_| window.new_tab()
        ));
        let toast = adw::ToastOverlay::new();
        toast.set_child(Some(&overview));
        self.set_content(Some(&toast));

        // The menu.
        let menu = gio::Menu::new();
        for (label, action) in [
            ("Settings", "win.settings"),
            ("Keyboard Shortcuts", "win.shortcuts"),
            ("About Admiral", "win.about"),
        ] {
            menu.append(Some(label), Some(action));
        }
        let button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .primary(true)
            .build();
        button.set_tooltip_text(Some("Menu"));
        header.pack_end(&button);

        // The tabs, and the channels. The bar goes under the header, where it
        // can take the whole width; with at most one tab it hides (autohide)
        // and the header falls back to the window's title, "Admiral".
        let tab_bar = adw::TabBar::builder()
            .view(&tabs)
            .autohide(true)
            .expand_tabs(true)
            .build();
        toolbar.add_top_bar(&tab_bar);
        let channels = favorites::popover(
            core,
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |channel: &str| {
                    window.open(channel);
                }
            ),
        );
        let button = gtk::MenuButton::builder()
            .icon_name("user-bookmarks-symbolic")
            .popover(&channels)
            .build();
        button.set_tooltip_text(Some("Channels"));
        header.pack_start(&button);

        imp.toast.set(toast).expect("set once");
        imp.tabs.set(tabs.clone()).expect("set once");

        // Tabs come and go.
        tabs.connect_close_page(clone!(
            #[weak]
            window,
            #[upgrade_or]
            return glib::Propagation::Proceed,
            move |tabs, page| {
                window.forget(page);
                tabs.close_page_finish(page, true);
                glib::Propagation::Stop
            }
        ));
        tabs.connect_n_pages_notify(clone!(
            #[weak]
            window,
            #[upgrade_or]
            return,
            move |tabs| {
                if tabs.n_pages() == 0 {
                    window.new_tab();
                }
            }
        ));
        tabs.connect_selected_page_notify(clone!(
            #[weak]
            window,
            #[upgrade_or]
            return,
            move |_| window.save_session()
        ));
        self.connect_close_request(clone!(
            #[weak]
            window,
            #[upgrade_or]
            return glib::Propagation::Proceed,
            move |_| {
                window.save_session();
                glib::Propagation::Proceed
            }
        ));

        // What the core says.
        self.connect_scale_factor_notify(clone!(
            #[weak]
            core,
            #[upgrade_or]
            return,
            move |window| {
                core.set_scale(window.scale_factor());
            }
        ));
        core.connect_settings_changed(clone!(
            #[weak]
            core,
            #[upgrade_or]
            return,
            move |_| {
                let settings = core.settings();
                style::set_text_scale(settings.font_scale);
                style::set_row_darkening(settings.row_darkening);
            }
        ));
        core.connect_toast(clone!(
            #[weak]
            window,
            #[upgrade_or]
            return,
            move |_, text: &str| {
                window.imp().toast.built().add_toast(adw::Toast::new(text));
            }
        ));
        // The actions outlive this function, so they keep their own core.
        let core = core.clone();
        self.action(
            "new-tab",
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |_, _| {
                    window.new_tab();
                }
            ),
        );
        self.action(
            "close-tab",
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |_, _| window.close_tab()
            ),
        );
        self.action(
            "toggle-starred",
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |_, _| window.toggle_starred()
            ),
        );
        self.action(
            "settings",
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |_, _| settings::dialog(&core).present(Some(&window))
            ),
        );
        self.action(
            "shortcuts",
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |_, _| settings::shortcuts().present(Some(&window))
            ),
        );
        self.action(
            "about",
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |_, _| settings::about().present(Some(&window))
            ),
        );
        self.action(
            "quit",
            clone!(
                #[weak]
                window,
                #[upgrade_or]
                return,
                move |_, _| window.close()
            ),
        );
    }

    /// An action of the window, without a parameter.
    fn action(
        &self,
        name: &str,
        activate: impl Fn(&gio::SimpleAction, Option<&glib::Variant>) + 'static,
    ) {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(activate);
        self.add_action(&action);
    }

    /// A tab closed: the channel is left and forgotten.
    fn forget(&self, page: &adw::TabPage) {
        let login = Self::chat(page).and_then(|view| view.login());
        if let (Some(core), Some(login)) = (self.imp().core.borrow().clone(), login) {
            core.close(&login);
        }
    }

    /// Every tab with its chat, in the order of the tab bar. The pages are not
    /// the widget children of the view, which holds its own widgets only.
    pub(crate) fn chats(&self) -> Vec<(adw::TabPage, ChatView)> {
        let tabs = self.imp().tabs.built();
        (0..tabs.n_pages())
            .filter_map(|index| {
                let page = tabs.nth_page(index);
                Self::chat_of(&page.child()).map(|view| (page, view))
            })
            .collect()
    }

    /// The chat of a tab page.
    fn chat(page: &adw::TabPage) -> Option<ChatView> {
        Self::chat_of(&page.child())
    }

    /// The chat that is a child of the tab view.
    fn chat_of(child: &gtk::Widget) -> Option<ChatView> {
        child.clone().downcast::<ChatView>().ok()
    }

    /// The tab in front, when there is one.
    fn front(&self) -> Option<adw::TabPage> {
        self.imp().tabs.built().selected_page()
    }

    fn close_tab(&self) {
        if let Some(page) = self.front() {
            self.imp().tabs.built().close_page(&page);
        }
    }

    fn toggle_starred(&self) {
        if let Some(view) = self.front().and_then(|page| Self::chat(&page)) {
            view.toggle_star();
        }
    }
}
