//! Connecting to the signals a subclass declares. glib 0.22 writes no typed
//! `connect_*` method for those: the arguments arrive as generic values. This
//! takes the sender and the arguments out of them, typed.

use glib::prelude::*;

/// What a handler gets besides the sender.
pub(crate) trait Arguments: Sized {
    /// The arguments after the sender's, or `None` when they do not fit.
    fn take(arguments: &[glib::Value]) -> Option<Self>;
}

impl Arguments for () {
    fn take(_arguments: &[glib::Value]) -> Option<Self> {
        Some(())
    }
}

impl Arguments for String {
    fn take(arguments: &[glib::Value]) -> Option<Self> {
        arguments.first()?.get::<String>().ok()
    }
}

/// Calls `handle` with the sender and the arguments whenever `obj` emits `signal`.
pub(crate) fn connect<T, A, F>(obj: &T, signal: &str, handle: F) -> glib::SignalHandlerId
where
    T: glib::object::ObjectType + IsA<glib::Object>,
    A: Arguments,
    F: Fn(&T, A) + 'static,
{
    obj.upcast_ref::<glib::Object>()
        .connect_local(signal, false, move |values| {
            let (Ok(sender), Some(arguments)) = (values[0].get::<T>(), A::take(&values[1..]))
            else {
                return None;
            };
            handle(&sender, arguments);
            None
        })
}
