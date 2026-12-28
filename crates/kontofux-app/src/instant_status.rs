/* instant_status.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Whether an instant transfer sent with Kontofux arrived, as one short row:
// in the result after sending, in the details of the transaction it was
// booked as, and in Payment Orders.
//
// The bank is asked right after sending, and for a while with every
// synchronization. The result may say "not yet", but what is shown any time
// later says that a status that wasn't final is the one the bank last named,
// and when, not that something is still going on.
//
// Only what the bank reported counts. A booking on the user's account shows
// that the money left it, never that the payee has it.

use kontofux_core::{InstantReport, InstantStatus, PaymentOrder, PaymentOrderKind, PaymentOrderState, Timestamp};

use crate::dates::format_timestamp;
use crate::detail_row::{DetailTexts, StatusMark};
use crate::i18n::gettext;

/// Where an instant transfer the bank accepted stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstantTransferStatus {
    /// The bank reported it executed: the payee has the money.
    Received,
    /// The bank hadn't reported a final status when Kontofux last asked, or
    /// couldn't be asked.
    NotConfirmed,
    /// It failed after the bank had accepted it: the money comes back.
    Failed,
    /// Accepted, but no status was ever recorded, e.g. because only its
    /// booking showed that the bank had executed it.
    NotReported,
}

impl InstantTransferStatus {
    /// The status of an order of `kind` in `state` for which the bank
    /// `reported` this; `None` for any other order than an instant transfer,
    /// and for one the bank didn't accept (its state says all there is).
    pub fn of(kind: &PaymentOrderKind, state: &PaymentOrderState, reported: Option<InstantStatus>) -> Option<Self> {
        if *kind != PaymentOrderKind::InstantTransfer || *state != PaymentOrderState::Accepted {
            return None;
        }
        Some(reported.map_or(Self::NotReported, Self::reported))
    }

    fn reported(status: InstantStatus) -> Self {
        match status {
            InstantStatus::Executed => Self::Received,
            InstantStatus::InProcess => Self::NotConfirmed,
            InstantStatus::Failed => Self::Failed,
        }
    }

    /// The status in a few words, right after sending.
    fn text(self) -> String {
        match self {
            // Translators: status of an instant transfer: the money is on
            // the payee's account.
            Self::Received => gettext("Received by Payee"),
            // Translators: status of an instant transfer: the bank hasn't
            // said yet whether the money arrived.
            Self::NotConfirmed => gettext("Not Confirmed Yet"),
            // Translators: status of an instant transfer.
            Self::Failed => gettext("Failed"),
            // Translators: status of an instant transfer: the bank said
            // nothing about whether the money arrived.
            Self::NotReported => gettext("Not Reported by Bank"),
        }
    }

    fn mark(self) -> StatusMark {
        match self {
            Self::Received => StatusMark::Done,
            Self::NotConfirmed => StatusMark::Waiting,
            Self::Failed => StatusMark::Failed,
            Self::NotReported => StatusMark::Unknown,
        }
    }

    /// The row "Instant Transfer Status" right after sending, where the
    /// text beside it explains a failure.
    pub fn result_row(self) -> DetailTexts {
        DetailTexts::new(title(), &self.text()).marked(self.mark())
    }

    /// The row "Instant Transfer Status" any time later: a status that
    /// wasn't final is worded as of the bank's last answer, given `at`, and a
    /// failure says what it means for the money.
    pub fn recorded_row(self, at: Option<Timestamp>) -> DetailTexts {
        match self {
            Self::NotConfirmed => {
                // Translators: status of an instant transfer: the bank hadn't
                // said whether the money arrived when Kontofux last asked, which
                // may be long ago.
                let text = gettext("Not Confirmed When Last Asked");
                // Translators: {date} is a date and a time.
                let note = |at| gettext("Last answer of your bank: {date}").replace("{date}", &format_timestamp(at));
                DetailTexts::new(title(), &text).marked(StatusMark::Unknown).with_note(at.map(note))
            }
            Self::Failed => self.result_row().with_note(Some(gettext(
                "It failed after your bank had accepted it: the money should come back to your account. Check that it did before you send it again.",
            ))),
            Self::Received | Self::NotReported => self.result_row(),
        }
    }
}

/// The row for `order` ([`InstantTransferStatus::recorded_row`]); `None` for
/// one without a status ([`InstantTransferStatus::of`]).
pub fn order_row(order: &PaymentOrder) -> Option<DetailTexts> {
    let status = InstantTransferStatus::of(order.kind(), order.state(), order.instant_status())?;
    Some(status.recorded_row(order.instant_report().and_then(|report| report.at)))
}

/// The row for a status kept without its order.
pub fn kept_row(report: InstantReport) -> DetailTexts {
    InstantTransferStatus::reported(report.status).recorded_row(report.at)
}

fn title() -> String {
    gettext("Instant Transfer Status")
}

#[cfg(test)]
mod tests {
    use kontofux_core::NotSentReason;

    use super::*;

    const ALL: [InstantTransferStatus; 4] = [
        InstantTransferStatus::Received,
        InstantTransferStatus::NotConfirmed,
        InstantTransferStatus::Failed,
        InstantTransferStatus::NotReported,
    ];

    #[test]
    fn only_the_banks_word_makes_it_received() {
        let of = |reported| {
            InstantTransferStatus::of(&PaymentOrderKind::InstantTransfer, &PaymentOrderState::Accepted, reported)
        };
        assert_eq!(of(Some(InstantStatus::Executed)), Some(InstantTransferStatus::Received));
        assert_eq!(of(Some(InstantStatus::InProcess)), Some(InstantTransferStatus::NotConfirmed));
        assert_eq!(of(Some(InstantStatus::Failed)), Some(InstantTransferStatus::Failed));
        assert_eq!(of(None), Some(InstantTransferStatus::NotReported));
    }

    #[test]
    fn other_orders_and_ones_not_accepted_have_no_status() {
        let accepted = PaymentOrderState::Accepted;
        assert_eq!(InstantTransferStatus::of(&PaymentOrderKind::Transfer, &accepted, None), None);
        for state in [
            PaymentOrderState::Sending,
            PaymentOrderState::Unknown,
            PaymentOrderState::Cancelled,
            PaymentOrderState::Rejected { reason: None },
            PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None },
        ] {
            assert_eq!(InstantTransferStatus::of(&PaymentOrderKind::InstantTransfer, &state, None), None, "{state:?}");
        }
    }

    #[test]
    fn every_status_has_its_own_words_and_icon_and_only_a_failure_is_marked_failed() {
        let rows = ALL.map(InstantTransferStatus::result_row);
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row.title, "Instant Transfer Status");
            let mark = row.mark.expect("a status has a mark");
            for other in &rows[..index] {
                assert_ne!(row.value.text, other.value.text);
                assert_ne!(mark.icon_name(), other.mark.unwrap().icon_name());
            }
            assert_eq!(mark == StatusMark::Failed, ALL[index] == InstantTransferStatus::Failed);
        }
        assert_eq!(rows[0].value.text, "Received by Payee");
    }

    /// Asking the bank again ends some day, so it must not read as if the
    /// transfer were still under way.
    #[test]
    fn later_a_status_that_was_not_final_is_the_one_of_the_last_query() {
        for status in ALL {
            let (result, recorded) = (status.result_row(), status.recorded_row(None));
            let same = (&result.value, result.mark) == (&recorded.value, recorded.mark);
            assert_eq!(same, status != InstantTransferStatus::NotConfirmed, "{status:?}");
        }
        let recorded = InstantTransferStatus::NotConfirmed.recorded_row(None);
        assert_eq!(recorded.value.text, "Not Confirmed When Last Asked");
        assert_eq!(recorded.mark, Some(StatusMark::Unknown), "neither waiting nor failed");
    }

    #[test]
    fn a_failure_is_explained_and_an_open_status_dated() {
        let at = Timestamp(1_798_000_000);
        let notes = ALL.map(|status| status.recorded_row(Some(at)).note);
        let [None, Some(open), Some(failed), None] = &notes else { panic!("{notes:?}") };
        assert!(open.starts_with("Last answer of your bank: ") && open.contains(&format_timestamp(at)), "{open}");
        assert!(failed.contains("come back"), "{failed}");
        assert_eq!(InstantTransferStatus::NotConfirmed.recorded_row(None).note, None);
    }
}
