/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_banking::secret::Secret;

use super::*;
use crate::test_request::request;

fn text<'a>(arguments: &'a FillArguments<'_>, name: &str) -> Option<&'a Argument<'a>> {
    arguments.arguments.iter().find(|(key, _)| *key == name).map(|(_, value)| value)
}

#[test]
fn the_values_travel_as_arguments_never_in_the_code() {
    let mut request = request();
    request.fill.username = "input[name=\"u\"]'); alert(1); ('".into();
    request.username = Some("o'brien\"</script>${x}`".into());
    let arguments = FillArguments::new(&request, Some("p\"w`${1+1}</script>"));

    assert_eq!(text(&arguments, "username_field"), Some(&Argument::Text("input[name=\"u\"]'); alert(1); ('")));
    assert_eq!(text(&arguments, "username"), Some(&Argument::Text("o'brien\"</script>${x}`")));
    assert_eq!(text(&arguments, "password"), Some(&Argument::Text("p\"w`${1+1}</script>")));
    assert_eq!(text(&arguments, "page"), Some(&Argument::Text("https://login.bank.test/signin")));
    // The code is the same constant whatever the values are.
    assert!(!FILL_FUNCTION.contains("erika") && !FILL_FUNCTION.contains("brien"));
}

#[test]
fn an_absent_value_is_not_filled_in_its_field_only_looked_for() {
    let mut request = request();
    request.username = None;
    let arguments = FillArguments::new(&request, None);
    assert_eq!(text(&arguments, "fill_username"), Some(&Argument::Flag(false)));
    assert_eq!(text(&arguments, "fill_password"), Some(&Argument::Flag(false)));
    assert_eq!(text(&arguments, "password"), Some(&Argument::Text("")));
    let full = FillArguments::new(&request, Some("pw"));
    assert_eq!(text(&full, "fill_password"), Some(&Argument::Flag(true)));
}

#[test]
fn the_function_names_exactly_its_arguments() {
    let request = request();
    let arguments = FillArguments::new(&request, Some("pw"));
    for (name, _) in &arguments.arguments {
        assert!(FILL_FUNCTION.contains(name), "{name}");
    }
    assert_eq!(arguments.arguments.len(), 7);
    // It reads nothing back but its verdict.
    for answer in ["\"filled\"", "\"missing\"", "\"moved\""] {
        assert!(FILL_FUNCTION.contains(&format!("return {answer};")), "{answer}");
    }
    assert_eq!(FILL_FUNCTION.matches("return").count(), 5, "{FILL_FUNCTION}");
    // The edit signal: only real input, only its own handler, no content.
    assert!(FILL_FUNCTION.contains("if (event.isTrusted && !told)"));
    assert!(FILL_FUNCTION.contains(&format!("window.webkit.messageHandlers.{EDITED_HANDLER}.postMessage(1)")));
    assert_eq!(FILL_FUNCTION.matches("postMessage").count(), 1);
}

#[test]
fn anything_but_filled_or_moved_counts_as_a_missing_field() {
    assert_eq!(Filled::from_answer(Some("filled")), Filled::Filled);
    assert_eq!(Filled::from_answer(Some("moved")), Filled::Moved);
    assert_eq!(Filled::from_answer(Some("missing")), Filled::Missing);
    assert_eq!(Filled::from_answer(Some("Filled")), Filled::Missing);
    assert_eq!(Filled::from_answer(None), Filled::Missing);
}

#[test]
fn the_tries_are_few_and_short() {
    assert!(TRIES_MS.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(TRIES_MS.last().is_some_and(|last| *last <= 5_000));
}

#[test]
fn the_password_is_held_only_until_it_was_filled_in() {
    let mut password = Password::new(Some(Secret::new("pw".into())));
    assert_eq!(password.to_fill(), Some("pw"));
    password.wipe();
    assert_eq!(password.to_fill(), None);
    assert_eq!(Password::new(None).to_fill(), None);
}

/// Only a password filled in, not refused (the form didn't load again) and
/// not edited by the user counts as having worked.
#[test]
fn only_an_unedited_unrefused_filled_password_worked() {
    assert!(password_worked(true, false, false), "control");
    assert!(!password_worked(true, false, true), "edited on the page");
    assert!(!password_worked(true, true, false), "the form came back");
    assert!(!password_worked(false, false, false), "nothing filled in");
}
