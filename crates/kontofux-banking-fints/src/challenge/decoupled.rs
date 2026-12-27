/* challenge/decoupled.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! An approval on another device (decoupled).
//!
//! The request to approve stays open in the app while the adapter asks the
//! bank whether the user approved: by itself after the time the bank asks
//! to wait (at most two minutes), where the bank allows automatic checks,
//! and when the user says so ("Check Now"), never sooner than the bank's
//! waiting time since the last check. The library never sleeps; the waiting is the operation's
//! ([`Approval::wait`], [`Operation::pause`](kontofux_banking::Operation::pause)).
//! A check the user asked for that finds no approval yet asks the user
//! again. Once the bank allows no further check (`polls_left` is 0), the
//! user gives up or skips it, or a check could not be sent for want of the
//! record (the library's store), the challenge is cancelled: the library
//! then keeps an order as in doubt, since the approval may have been given
//! all the same. Where the user may skip the call, anything but the user's
//! Cancel skips it.
//! The checks themselves write the record best effort, so they need no
//! checkpoint and an approval may take as many as the bank allows.

use std::time::{Duration, Instant};

use kontofux_banking::{Approval, DecoupledPrompt, Interrupted, PayeeCheck, WaitEnd};
use kontofux_fints_banking::blocking::{Stepped, Store, Transport};
use kontofux_fints_banking::ops::Operation as Call;
use kontofux_fints_banking::protocol::Error as CoreError;
use kontofux_fints_banking::{Challenge, DecoupledChallenge, Request, Step};

use super::{payee, Failure, Session};
use crate::registration;

/// Waits for the approval of `challenge`, checking with the bank, until it
/// is given or the challenge is cancelled; returns the step after it.
pub(super) fn approve<T: Transport, S: Store, O: Request + Call>(
    session: &mut Session<'_, '_, T, S>,
    mut challenge: DecoupledChallenge<O>,
) -> Result<Stepped<O::Value, O>, Failure> {
    let op = session.op;
    let mut approval: Option<Approval<'_>> = None;
    // The user asked for a check that found no approval.
    let mut retry = false;
    // The bank tells it once; it stays shown when the user is asked again.
    let mut payee_check: Option<PayeeCheck> = None;
    loop {
        if let Some(check) = challenge.prompt().payee() {
            payee_check = Some(payee::with_notice(session.note_payee(check), check));
        }
        let prompt = challenge.prompt();
        if prompt.polls_left() == Some(0) {
            log::info!("the bank allows no further check of the approval");
            drop(approval);
            return session.give_up(challenge.cancel(), false);
        }
        let automatic = prompt.automatic_polling_allowed();
        let earliest = Instant::now() + super::bounded_wait(prompt.wait());
        let open = match approval.as_mut() {
            Some(open) => open,
            None => {
                match op.await_approval(decoupled_prompt(prompt, retry, session.skippable(), payee_check.clone())) {
                    Ok(opened) => approval.insert(opened),
                    Err(declined) => return session.give_up(challenge.cancel(), declined == Interrupted::Cancelled),
                }
            }
        };
        match wait(open, earliest, automatic) {
            Ok(WaitEnd::Elapsed) => {}
            Ok(WaitEnd::CheckNow) => {
                // Answered: the next prompt, if any, says it was too early.
                approval = None;
                retry = true;
                let left = earliest.saturating_duration_since(Instant::now());
                let paused = if left.is_zero() { Ok(()) } else { op.pause(left) };
                if let Err(stopped) = paused {
                    return session.give_up(challenge.cancel(), stopped == Interrupted::Cancelled);
                }
            }
            // The prompt is closed already.
            Err(declined) => return session.give_up(challenge.cancel(), declined == Interrupted::Cancelled),
        }
        match session.resume(challenge.poll())? {
            Ok(Step::Challenge(unsent)) if matches!(unsent.not_sent(), Some(CoreError::Store(_))) => {
                // The record the check depends on can't be written: asking
                // again would fail the same way.
                log::warn!("the approval could not be checked: the backend's record could not be stored");
                drop(approval);
                return session.give_up(unsent.cancel(), false);
            }
            Ok(Step::Challenge(Challenge::Decoupled(pending))) => challenge = pending,
            // Approved (or refused, or another challenge): the prompt
            // closes as `approval` goes.
            other => return Ok(other),
        }
    }
}

/// Waits on the open prompt until `earliest` if the adapter may check by
/// itself, else until the user asks. `Err` if the user gave up or skipped
/// it, or the operation stopped.
fn wait(approval: &mut Approval<'_>, earliest: Instant, automatic: bool) -> Result<WaitEnd, Interrupted> {
    loop {
        let timeout = if automatic { earliest.saturating_duration_since(Instant::now()) } else { Duration::MAX };
        match approval.wait(timeout) {
            Ok(WaitEnd::Elapsed) if !automatic => {}
            other => return other,
        }
    }
}

/// The app's prompt for the bank's approval request `prompt`; `skippable`
/// if the user may skip it, `payee_check` what the bank found about the payee
/// of the order.
fn decoupled_prompt(
    prompt: &kontofux_fints_banking::DecoupledPrompt,
    retry: bool,
    skippable: bool,
    payee_check: Option<PayeeCheck>,
) -> DecoupledPrompt {
    DecoupledPrompt {
        text: registration::scrub(prompt.text()).into_owned(),
        polls_left: prompt.polls_left(),
        automatic: prompt.automatic_polling_allowed(),
        retry,
        payee_check,
        skippable,
    }
}
