/* fill.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The one script Kontofux runs in a page: filling in the login form.
//!
//! It is a fixed function ([`FILL_FUNCTION`]) that WebKit runs in an
//! isolated script world of its own (the page's scripts can't see or
//! change its objects, e.g. replace `HTMLInputElement`'s value setter),
//! in the top frame only. The selectors and values are its *arguments*
//! ([`FillArguments`]), never part of its code, so no selector or value
//! can become script. It checks that the top frame is still the fill page,
//! that each selector names exactly one `input` (the user name not hidden,
//! the password of type `password`), sets the values the way typing would
//! (the value, then `input` and `change` events) and answers only
//! "filled", "missing" or "moved": nothing of the page is read back.

use kontofux_banking::secret::Secret;
use kontofux_banking::sign_in::WindowRequest;

/// The isolated script world the fill function runs in.
pub const WORLD: &str = "kontofux-fill";

/// The script message handler (in [`WORLD`] only) by which the fill
/// function says the user edited the filled-in password.
pub const EDITED_HANDLER: &str = "kontofuxEdited";

/// The body of the fill function: its arguments are the variables `page`,
/// `username_field`, `password_field`, `username`, `password` (strings),
/// `fill_username` and `fill_password` (numbers: 1 to fill in, 0 not; WebKit
/// passes no booleans).
pub const FILL_FUNCTION: &str = r#"
if (!String(document.location.href).startsWith(page)) {
  return "moved";
}
const one = (selector) => {
  let found;
  try {
    found = document.querySelectorAll(selector);
  } catch (error) {
    return null;
  }
  return found.length === 1 && found[0] instanceof HTMLInputElement ? found[0] : null;
};
const user = one(username_field);
const pass = one(password_field);
if (user === null || pass === null || user.type === "hidden" || user.type === "password" || pass.type !== "password") {
  return "missing";
}
const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
const type = (field, value) => {
  setValue.call(field, value);
  field.dispatchEvent(new Event("input", { bubbles: true }));
  field.dispatchEvent(new Event("change", { bubbles: true }));
};
if (fill_username) {
  type(user, username);
}
if (fill_password) {
  type(pass, password);
  // The user changing the filled-in password (typing, pasting) makes the
  // site's verdict not the remembered password's: say so, once, with no
  // content. Only real input counts (a page's script can't fake it), and
  // only this world can post to the handler.
  // (Not `once`: a page's own, untrusted event first would end it.)
  let told = false;
  pass.addEventListener("input", (event) => {
    if (event.isTrusted && !told) {
      told = true;
      window.webkit.messageHandlers.kontofuxEdited.postMessage(1);
    }
  });
}
return "filled";
"#;

/// The remembered password, held only until it was filled in once or
/// the sign-in ended (wiped then: it is a `Secret`).
#[derive(Debug, Default)]
pub struct Password(Option<Secret>);

impl Password {
    pub fn new(password: Option<Secret>) -> Self {
        Password(password)
    }

    /// The password to fill in, if it is still held.
    pub fn to_fill(&self) -> Option<&str> {
        self.0.as_ref().map(Secret::expose)
    }

    /// The form was filled in, or the sign-in ended: the password is wiped.
    pub fn wipe(&mut self) {
        self.0 = None;
    }
}

/// Whether the site took the password the window filled in, as far as the
/// window can tell: it filled one in, the form page didn't load again
/// after that, and the user didn't edit the filled-in field. Only then
/// does the app store a password the user typed.
pub fn password_worked(password_filled: bool, form_again: bool, edited: bool) -> bool {
    password_filled && !form_again && !edited
}

/// One argument of the fill function.
#[derive(Debug, PartialEq, Eq)]
pub enum Argument<'a> {
    Text(&'a str),
    Flag(bool),
}

/// The fill function's arguments for a request: the fill page and field
/// selectors from the manifest, the user name and password if the request
/// has them (an absent one is not filled in, its field only looked for).
#[derive(Debug, PartialEq, Eq)]
pub struct FillArguments<'a> {
    pub arguments: Vec<(&'static str, Argument<'a>)>,
}

impl<'a> FillArguments<'a> {
    /// `password` is the request's, if it still holds it (the window drops
    /// it once it was filled in).
    pub fn new(request: &'a WindowRequest, password: Option<&'a str>) -> Self {
        let username = request.username.as_deref();
        FillArguments {
            arguments: vec![
                ("page", Argument::Text(&request.fill.page)),
                ("username_field", Argument::Text(&request.fill.username)),
                ("password_field", Argument::Text(&request.fill.password)),
                ("username", Argument::Text(username.unwrap_or_default())),
                ("password", Argument::Text(password.unwrap_or_default())),
                ("fill_username", Argument::Flag(username.is_some())),
                ("fill_password", Argument::Flag(password.is_some())),
            ],
        }
    }
}

/// What the fill function answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filled {
    /// Both fields found (and filled in, where there was a value).
    Filled,
    /// A field is missing or not of its kind: the page changed.
    Missing,
    /// The top frame is no longer the fill page.
    Moved,
}

impl Filled {
    /// The function's answer; anything else (the page interfered, the
    /// call failed) counts as a missing field.
    pub fn from_answer(answer: Option<&str>) -> Self {
        match answer {
            Some("filled") => Filled::Filled,
            Some("moved") => Filled::Moved,
            _ => Filled::Missing,
        }
    }
}

/// When the window tries to fill in the form after the fill page loaded,
/// in milliseconds after the load finished: pages that draw their form
/// with a script get a few seconds. A field still missing after the last
/// try means the page changed.
pub const TRIES_MS: &[u64] = &[0, 300, 800, 1600, 3000];

#[cfg(test)]
mod tests;
