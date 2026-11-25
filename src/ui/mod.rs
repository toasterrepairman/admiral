//! The widgets. `body`, `overlay` and `animated` are the spike's row renderer;
//! `images` keeps the decoded emote images; the rest makes up the window.

pub mod animated;
pub mod body;
pub mod chat;
pub mod completion;
pub mod content;
pub mod emote;
pub mod favorites;
pub mod images;
pub mod model;
pub mod overlay;
pub mod row;
pub mod settings;
pub mod style;
pub mod window;

#[cfg(test)]
mod tests;

use std::cell::OnceCell;

/// Reads a widget a subclass made when it was constructed.
pub(crate) trait Built {
    type Target;
    fn built(&self) -> &Self::Target;
}

impl<T> Built for OnceCell<T> {
    type Target = T;
    fn built(&self) -> &T {
        self.get().expect("made when the widget was constructed")
    }
}

/// Whether the tests that need a display run. They are skipped unless
/// `ADMIRAL_GUI_TESTS` is set, so that a plain `cargo test` never touches the
/// desktop of whoever runs it.
#[cfg(test)]
pub(crate) fn gui_tests() -> bool {
    std::env::var_os("ADMIRAL_GUI_TESTS").is_some()
}

/// Runs a test that needs a display: on the one thread that opened it, on the
/// main loop, one at a time; skipped unless [`gui_tests`] says so. A display
/// belongs to the thread that opened it and a loop to one thread at a time, so
/// both stay with a thread made for them. The thread holds the main loop while
/// a test runs and lets go of it in between.
#[cfg(test)]
pub(crate) fn on_desktop(test: impl FnOnce() + Send + 'static) {
    if !gui_tests() {
        return;
    }
    let (finished, outcome) = std::sync::mpsc::channel();
    let sent = display_thread().send(Box::new(move || {
        let outcome = reported(test);
        let _ = finished.send(outcome);
    }));
    let outcome = sent.ok().and_then(|()| outcome.recv().ok());
    match outcome {
        Some(Ok(())) => {}
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => panic!("the thread with the display is gone"),
    }
}

/// Runs `test` with its panics written where they can be read. A thread made by
/// a test writes into what the harness captures for that test, and the thread
/// with the display was made by the first test that needed it: what it says
/// later would go to the output of a test long over. So while the test runs, a
/// panic goes to the error output directly.
#[cfg(test)]
fn reported(test: impl FnOnce()) -> std::thread::Result<()> {
    use std::io::Write as _;

    /// Puts the hook back once the test is over.
    struct Again(Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send>);
    impl Drop for Again {
        fn drop(&mut self) {
            std::panic::set_hook(std::mem::replace(&mut self.0, Box::new(|_| {})));
        }
    }

    let _again = Again(std::panic::take_hook());
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map_or_else(
            || "somewhere".to_owned(),
            |at| format!("{}:{}:{}", at.file(), at.line(), at.column()),
        );
        let said = info.payload_as_str().unwrap_or("a panic that says nothing");
        let _ = writeln!(std::io::stderr(), "panicked at {at}:\n{said}");
    }));
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(test))
}

/// The thread that has the display, made by the first test that needs it.
#[cfg(test)]
fn display_thread() -> &'static std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>> {
    static THREAD: std::sync::OnceLock<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> =
        std::sync::OnceLock::new();
    THREAD.get_or_init(|| {
        let (tests, incoming) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        std::thread::Builder::new()
            .name("display".to_owned())
            .spawn(move || {
                gtk::init().expect("a display is there");
                let context = gtk::glib::MainContext::default();
                for test in incoming {
                    let _held = context.acquire().expect("nobody else holds the main loop");
                    test();
                }
            })
            .expect("the thread with the display starts");
        tests
    })
}
