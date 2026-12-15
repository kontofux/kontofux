/* challenge/payee.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Verification of Payee: the bank's result as the app's prompt.
//!
//! A result still being computed is asked for again after the time the
//! bank asks for (at most two minutes), without bothering the user. Any other result is the
//! user's to confirm, with the bank's notice about authorising despite it
//! ("Aufklärungstext") shown as the bank words it: plain text, or, where
//! the bank's parameters allow formatting marks, turned into plain text
//! ([`notice_text`]). Cancelling abandons the order before it is
//! authorised.

use kontofux_banking::{PayeeCheck, PayeeVerificationPrompt};
use kontofux_fints_banking::blocking::{Stepped, Store, Transport};
use kontofux_fints_banking::ops::Operation as Call;
use kontofux_fints_banking::{Challenge, PayeeChallenge, PayeeStatus, Request, Step};
use kontofux_model::PayeeVerification;

use super::{Failure, Session};
use crate::registration;

/// Asks the bank again while the result is being computed, then lets the
/// user confirm or cancel it.
pub(super) fn confirm<T: Transport, S: Store, O: Request + Call>(
    session: &mut Session<'_, '_, T, S>,
    mut challenge: PayeeChallenge<O>,
) -> Result<Stepped<O::Value, O>, Failure> {
    while let PayeeStatus::Pending { wait } = challenge.check().status() {
        if session.op.pause(super::bounded_wait(*wait)).is_err() {
            return session.resume(challenge.cancel());
        }
        match session.resume(challenge.poll())? {
            Ok(Step::Challenge(Challenge::Payee(next))) => challenge = next,
            other => return Ok(other),
        }
    }
    let check = challenge.check();
    session.note_payee(check);
    let prompt = PayeeVerificationPrompt {
        bank_message: check
            .notice()
            .map(|notice| registration::scrub(&notice_text(notice, check.notice_is_structured())).into_owned())
            .unwrap_or_default(),
        check: neutral_check(check),
    };
    match session.op.confirm_payee(prompt) {
        Ok(()) => {
            session.payee.confirmed = true;
            session.resume(challenge.confirm())
        }
        Err(_) => session.resume(challenge.cancel()),
    }
}

/// The result of `check` and the bank's text about it, if it has one.
pub(crate) fn result_of(check: &kontofux_fints_banking::PayeeCheck) -> Option<(PayeeVerification, String)> {
    let PayeeCheck { result, detail } = neutral_check(check);
    Some((result?, detail))
}

/// The check shown beside a TAN or an approval: its result, and the
/// bank's notice if it sent one.
pub(super) fn shown_check(check: &kontofux_fints_banking::PayeeCheck) -> Option<PayeeCheck> {
    let mut shown = neutral_check(check);
    if shown.result.is_none() && check.notice().is_none() {
        return None;
    }
    if let Some(notice) = check.notice() {
        let notice = notice_text(notice, check.notice_is_structured());
        shown.detail = [shown.detail.as_str(), notice.as_str()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    Some(shown)
}

/// The result of `check` and the bank's text about it.
fn neutral_check(check: &kontofux_fints_banking::PayeeCheck) -> PayeeCheck {
    let (result, detail) = match check.status() {
        PayeeStatus::Match => (Some(PayeeVerification::Match), None),
        PayeeStatus::NoDeviationReported { text } => (Some(PayeeVerification::NoDeviationReported), text.as_deref()),
        PayeeStatus::CloseMatch { actual_name } => {
            (Some(PayeeVerification::CloseMatch { suggested_name: actual_name.clone() }), None)
        }
        PayeeStatus::NoMatch => (Some(PayeeVerification::NoMatch), None),
        PayeeStatus::NotApplicable { reason } => (Some(PayeeVerification::NotPossible), reason.as_deref()),
        // Batches only, still pending, or a status this backend doesn't
        // know: no result of its own.
        _ => (None, None),
    };
    PayeeCheck { result, detail: detail.unwrap_or_default().to_owned() }
}

/// The bank's notice as plain text. A notice the bank's parameters allow
/// to be structured may carry `<br>`, `<p>`, `<b>`, `<i>`, `<u>`, `<ul>`,
/// `<ol>`, `<li>` and `<a href="…">` [VOP D, "Aufklärungstext
/// strukturiert"]: line breaks and list items become text, a link's target
/// is written out after its text (never a live link), and anything else is
/// shown as it is.
pub(crate) fn notice_text(notice: &str, structured: bool) -> String {
    if !structured {
        return notice.to_owned();
    }
    let mut text = String::with_capacity(notice.len());
    let mut rest = notice;
    // The target of the link being written, if one is open.
    let mut link: Option<&str> = None;
    while let Some(start) = rest.find('<') {
        text.push_str(&rest[..start]);
        let tag_and_rest = &rest[start..];
        let Some(end) = tag_and_rest.find('>') else {
            text.push_str(tag_and_rest);
            rest = "";
            break;
        };
        let tag = &tag_and_rest[1..end];
        if tag.contains('<') {
            // A plain "<", not a mark.
            text.push('<');
            rest = &tag_and_rest[1..];
            continue;
        }
        match mark(tag) {
            Some(Mark::Break) => text.push('\n'),
            Some(Mark::ParagraphEnd) => text.push_str("\n\n"),
            Some(Mark::Item) => text.push_str("\n• "),
            Some(Mark::Ignored) => {}
            Some(Mark::LinkStart(target)) => link = Some(target),
            Some(Mark::LinkEnd) => {
                if let Some(target) = link.take() {
                    text.push_str(&format!(" ({target})"));
                }
            }
            None => text.push_str(&tag_and_rest[..=end]),
        }
        rest = &tag_and_rest[end + 1..];
    }
    text.push_str(rest);
    text.trim().to_owned()
}

/// A formatting mark of a structured notice.
#[derive(Debug, PartialEq, Eq)]
enum Mark<'a> {
    Break,
    ParagraphEnd,
    Item,
    /// Formatting without a text equivalent.
    Ignored,
    LinkStart(&'a str),
    LinkEnd,
}

/// The mark `tag` (between `<` and `>`) is, if it is one the bank may use.
fn mark(tag: &str) -> Option<Mark<'_>> {
    let lower = tag.trim().to_ascii_lowercase();
    let name = lower.trim_end_matches('/').trim();
    match name {
        "br" => Some(Mark::Break),
        "/p" => Some(Mark::ParagraphEnd),
        "li" => Some(Mark::Item),
        "p" | "b" | "/b" | "i" | "/i" | "u" | "/u" | "ul" | "/ul" | "ol" | "/ol" | "/li" => Some(Mark::Ignored),
        "/a" => Some(Mark::LinkEnd),
        _ => link_target(tag).map(Mark::LinkStart),
    }
}

/// The target of `a href="…"`.
fn link_target(tag: &str) -> Option<&str> {
    let rest = tag.trim();
    let rest = rest.strip_prefix("a ").or_else(|| rest.strip_prefix("A "))?.trim_start();
    let value = rest.get(..5).filter(|name| name.eq_ignore_ascii_case("href="))?;
    let quoted = &rest[value.len()..];
    let quote = quoted.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let target = &quoted[1..];
    target.find(quote).map(|end| &target[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_notice_is_shown_as_it_is() {
        let notice = "Bitte <b>prüfen</b> Sie den Namen.";
        assert_eq!(notice_text(notice, false), notice);
    }

    #[test]
    fn a_structured_notice_becomes_plain_text() {
        let notice = "<p>Der Name weicht ab.</p><p>Wenn Sie <b>trotzdem</b> freigeben:<br/>\
                      <ul><li>Geld weg</li><li>Haftung bei Ihnen</li></ul></p>\
                      Mehr unter <a href=\"https://bank.example/vop\">VoP</a>.";
        assert_eq!(
            notice_text(notice, true),
            "Der Name weicht ab.\n\nWenn Sie trotzdem freigeben:\n\n• Geld weg\n• Haftung bei Ihnen\n\n\
             Mehr unter VoP (https://bank.example/vop)."
        );
    }

    #[test]
    fn unknown_or_broken_marks_are_shown_as_they_are() {
        assert_eq!(notice_text("a <script>x</script> b", true), "a <script>x</script> b");
        assert_eq!(notice_text("1 < 2 and <B>bold", true), "1 < 2 and bold");
        assert_eq!(notice_text("<a href=x>link</a>", true), "<a href=x>link");
        assert_eq!(notice_text("open <br", true), "open <br");
    }

    #[test]
    fn marks_are_read_case_insensitively() {
        assert_eq!(notice_text("A<BR>B<Br />C", true), "A\nB\nC");
        assert_eq!(notice_text("<A HREF='https://x.example'>x</A>", true), "x (https://x.example)");
    }
}
