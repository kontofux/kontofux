/* secure_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Reading secrets (password, PIN, TAN) out of entries with as few copies
//! as possible.
//!
//! `Editable::text()` returns a `GString` copy that is freed without being
//! wiped. These functions copy the widget's own buffer straight into
//! zeroize-on-drop memory instead. GTK's entry buffers wipe their old
//! contents themselves when the text changes, and `GtkPasswordEntry` keeps
//! its text in non-pageable memory; what remains is outside the app's
//! control (see docs/threat-model.md, "Secrets in memory").

use std::ffi::{c_char, CStr};

use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use zeroize::Zeroizing;

/// Runs `f` on the entry's text without copying it. `f` must not change
/// the entry's text (it only inspects or copies it).
pub fn with_text<R>(editable: &impl IsA<gtk::Editable>, f: impl FnOnce(&str) -> R) -> R {
    let editable: &gtk::Editable = editable.upcast_ref();
    // SAFETY: gtk_editable_get_text returns the widget's own NUL-terminated
    // UTF-8 buffer (transfer none) or NULL, valid until the text changes;
    // nothing changes it while `f` runs (see above), and GTK widgets are
    // only ever used on this thread.
    unsafe {
        let text = gtk::ffi::gtk_editable_get_text(editable.to_glib_none().0);
        f(borrowed_text(text))
    }
}

/// The text of a NUL-terminated C string, borrowed; empty for NULL and for
/// text that isn't UTF-8 (GTK's text always is; anything else would be a
/// GTK bug, and an empty secret fails safely).
///
/// # Safety
///
/// `text` is NULL or points to a NUL-terminated string that stays valid
/// and unchanged for `'a`.
unsafe fn borrowed_text<'a>(text: *const c_char) -> &'a str {
    if text.is_null() {
        return "";
    }
    // SAFETY: non-NULL and NUL-terminated, valid for 'a (see above).
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
    std::str::from_utf8(bytes).unwrap_or_default()
}

/// `text` copied once into wiped memory of exactly its size (so no
/// reallocation leaves an unwiped copy behind).
fn wiped_copy(text: &str) -> Zeroizing<String> {
    let mut copy = Zeroizing::new(String::with_capacity(text.len()));
    copy.push_str(text);
    copy
}

/// The entry's text, copied once into wiped memory.
pub fn read_text(editable: &impl IsA<gtk::Editable>) -> Zeroizing<String> {
    with_text(editable, wiped_copy)
}

/// The entry's text, copied once into wiped memory; the entry is emptied.
pub fn take_text(editable: &impl IsA<gtk::Editable>) -> Zeroizing<String> {
    let text = read_text(editable);
    editable.set_text("");
    text
}

// The widget functions need a display (GTK can't be initialised without
// one); what they do with the widget's buffer is tested here.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_buffer_reads_as_empty() {
        // SAFETY: NULL is allowed.
        assert_eq!(unsafe { borrowed_text(std::ptr::null()) }, "");
    }

    #[test]
    fn the_buffer_is_borrowed_up_to_its_nul() {
        let buffer = c"Pässwörd 1234";
        // SAFETY: a valid C string literal.
        let text = unsafe { borrowed_text(buffer.as_ptr()) };
        assert_eq!(text, "Pässwörd 1234");
        assert_eq!(text.as_ptr().cast::<c_char>(), buffer.as_ptr(), "borrowed, not copied");
    }

    #[test]
    fn a_buffer_that_is_not_utf8_reads_as_empty() {
        let buffer = c"\xff\xfe";
        // SAFETY: a valid C string literal.
        assert_eq!(unsafe { borrowed_text(buffer.as_ptr()) }, "");
    }

    #[test]
    fn copies_are_exactly_sized() {
        for text in ["", "1234", "ein längeres Passwort mit Umlauten"] {
            let copy = wiped_copy(text);
            assert_eq!(copy.as_str(), text);
            assert_eq!(copy.capacity(), text.len(), "no spare capacity a reallocation would have left behind");
        }
    }
}
