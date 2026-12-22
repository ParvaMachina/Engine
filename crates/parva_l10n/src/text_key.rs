//! The Fluent name of a content text key.

use std::borrow::Cow;

/// The message id of the text key `key`: every dot is a hyphen, so the text of
/// `event.harvest_failure.title` is the message `event-harvest_failure-title`.
///
/// A text key has no hyphen, so no two keys share a message; a Fluent id has no
/// dot, so an id is its own message id. Lookups ([`Localization`](crate::Localization),
/// [`check`](crate::check)) apply this, and so does a tool that compares content
/// keys with message names.
pub fn message_id(key: &str) -> Cow<'_, str> {
    if key.contains('.') {
        Cow::Owned(key.replace('.', "-"))
    } else {
        Cow::Borrowed(key)
    }
}
