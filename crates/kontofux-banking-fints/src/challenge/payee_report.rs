/* challenge/payee_report.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bank's payment status report (pain.002) about a payee check, for
//! banks that give the result of a single payment only there.
//!
//! The report is untrusted input from the network: it is read here, in the
//! helper's sandbox, within the library's [`Limits`]. What it says decides
//! what the user is told before money is sent, so it counts only if it is
//! clear:
//!
//! - it must be about this one payment: at most one payment listed, with this
//!   order's end-to-end reference and payee IBAN where it names them. A
//!   report that lists none speaks for the whole order (a bank need not list
//!   a payment whose name matches);
//! - it is a match only if *every* status it has, of the document, of the
//!   block and of the payment, says so and it was read without any deviation.
//!   The library's own summary (`PayeeReport`) leaves out statuses that aren't
//!   results of a payee check, such as "pending" or "rejected", and so could
//!   turn a contradiction into a match;
//! - a mismatch, a close match or "not possible" counts as soon as one status
//!   says so: it only makes the user look closer. "Completed with mismatches"
//!   for the order as a whole doesn't say which of them it is.
//!
//! Anything else is [`Unclear`]: no result, never a match.

use std::fmt;

use kontofux_fints_formats::pain002::{self, Status, StatusReport, TransactionStatus};
use kontofux_fints_formats::{DiagnosticKind, Limits, Read, ReadError};
use kontofux_model::PayeeVerification;

/// The end-to-end reference of a payment sent without one.
const NO_REFERENCE: &str = "NOTPROVIDED";

/// The payment the bank was asked to check, as it was sent.
#[derive(Clone, PartialEq, Eq)]
pub struct CheckedPayment {
    pub end_to_end_reference: Option<String>,
    /// Normalized.
    pub payee_iban: String,
}

impl CheckedPayment {
    /// Whether `listed` can be this payment: nothing it names is another's.
    fn is(&self, listed: &TransactionStatus) -> bool {
        let reference = self.end_to_end_reference.as_deref().unwrap_or(NO_REFERENCE);
        listed.end_to_end_id().is_none_or(|listed| listed == reference)
            && listed.creditor_iban().is_none_or(|listed| listed.as_str() == self.payee_iban)
    }
}

impl fmt::Debug for CheckedPayment {
    /// The user's data isn't printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckedPayment").finish_non_exhaustive()
    }
}

/// Why the bank's answer gives no result. Its text is for the log: it holds
/// nothing of the payment.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unclear {
    /// The bank sent neither a result nor a report, or one this backend
    /// doesn't know.
    NoResult,
    Unreadable(ReadError),
    SeveralPayments,
    AnotherPayment,
    /// The statuses contradict each other, or aren't results of a check: the
    /// codes known.
    Statuses(Vec<&'static str>),
    /// It says "match", but deviates from the format in these ways.
    Deviations(Vec<DiagnosticKind>),
}

impl fmt::Display for Unclear {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoResult => f.write_str("neither a result nor a report"),
            Self::Unreadable(error) => write!(f, "the report can't be read: {error}"),
            Self::SeveralPayments => f.write_str("the report is about several payments"),
            Self::AnotherPayment => f.write_str("the report is about another payment"),
            Self::Statuses(codes) => write!(f, "the report's statuses give no clear result: {codes:?}"),
            Self::Deviations(kinds) => write!(f, "the report was not read without deviations: {kinds:?}"),
        }
    }
}

/// What the report `document` found about `payment`, and the bank's text
/// about it.
///
/// # Errors
///
/// Why it gives no result (see the module documentation).
pub(super) fn read(document: &[u8], payment: &CheckedPayment) -> Result<(PayeeVerification, String), Unclear> {
    let read = pain002::read(document, &Limits::default()).map_err(Unclear::Unreadable)?;
    result(&read, payment)
}

fn result(read: &Read<StatusReport>, payment: &CheckedPayment) -> Result<(PayeeVerification, String), Unclear> {
    let report = &read.value;
    if report.transactions().len() > 1 || report.payment_information().len() > 1 {
        return Err(Unclear::SeveralPayments);
    }
    let listed = report.transactions().first();
    if listed.is_some_and(|listed| !payment.is(listed)) {
        return Err(Unclear::AnotherPayment);
    }
    let blocks = report.payment_information().iter().filter_map(|block| block.status());
    let statuses: Vec<&Status> =
        report.group_status().into_iter().chain(blocks).chain(listed.map(TransactionStatus::status)).collect();
    let says = |status: &Status| statuses.contains(&status);

    if says(&Status::PayeeNoMatch) {
        Ok((PayeeVerification::NoMatch, String::new()))
    } else if says(&Status::PayeeNotApplicable) {
        let reason = listed
            .filter(|listed| *listed.status() == Status::PayeeNotApplicable)
            .map(|listed| listed.additional_information().join(" "));
        Ok((PayeeVerification::NotPossible, reason.unwrap_or_default()))
    } else if says(&Status::PayeeCloseMatch) {
        let name = listed.and_then(TransactionStatus::verified_name).map(str::to_owned);
        Ok((PayeeVerification::CloseMatch { suggested_name: name }, String::new()))
    } else if statuses.is_empty() || statuses.iter().any(|status| **status != Status::PayeeMatch) {
        Err(Unclear::Statuses(statuses.into_iter().map(known_code).collect()))
    } else if !read.is_clean() {
        Err(Unclear::Deviations(read.diagnostics.iter().map(|diagnostic| diagnostic.kind).collect()))
    } else {
        Ok((PayeeVerification::Match, String::new()))
    }
}

/// The code of `status`, for the log: never the bank's own text.
fn known_code(status: &Status) -> &'static str {
    match status {
        Status::Received => "RCVD",
        Status::AcceptedTechnicalValidation => "ACTC",
        Status::AcceptedCustomerProfile => "ACCP",
        Status::AcceptedWithChange => "ACWC",
        Status::AcceptedSettlementInProcess => "ACSP",
        Status::AcceptedSettlementCompleted => "ACSC",
        Status::AcceptedCreditSettlementCompleted => "ACCC",
        Status::Partial => "PART",
        Status::Pending => "PDNG",
        Status::Rejected => "RJCT",
        Status::PayeeMatch => "RCVC",
        Status::PayeeVerifiedWithMismatches => "RVCM",
        _ => "another",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IBAN: &str = "DE02120300000000202051";
    const OTHER_IBAN: &str = "DE89370400440532013000";
    const V10: &str = "urn:iso:std:iso:20022:tech:xsd:pain.002.001.10";
    const V03: &str = "urn:iso:std:iso:20022:tech:xsd:pain.002.001.03";

    fn payment() -> CheckedPayment {
        CheckedPayment { end_to_end_reference: Some("KFX-1".into()), payee_iban: IBAN.into() }
    }

    fn document(schema: &str, body: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Document xmlns=\"{schema}\"><CstmrPmtStsRpt>\
             <GrpHdr><MsgId>VOP-1</MsgId><CreDtTm>2026-12-28T10:00:00</CreDtTm></GrpHdr>{body}</CstmrPmtStsRpt></Document>"
        )
    }

    fn group(status: &str) -> String {
        let status = if status.is_empty() { String::new() } else { format!("<GrpSts>{status}</GrpSts>") };
        format!(
            "<OrgnlGrpInfAndSts><OrgnlMsgId>MSG-1</OrgnlMsgId><OrgnlMsgNmId>pain.001.001.09</OrgnlMsgNmId>\
             <OrgnlNbOfTxs>1</OrgnlNbOfTxs>{status}</OrgnlGrpInfAndSts>"
        )
    }

    fn block(status: &str, transactions: &str) -> String {
        let status = if status.is_empty() { String::new() } else { format!("<PmtInfSts>{status}</PmtInfSts>") };
        format!("<OrgnlPmtInfAndSts><OrgnlPmtInfId>PMT-1</OrgnlPmtInfId>{status}{transactions}</OrgnlPmtInfAndSts>")
    }

    /// A listed payment; an empty `reference`, `status` or `iban` is left
    /// out.
    fn listed(reference: &str, status: &str, info: &str, iban: &str) -> String {
        let element = |name: &str, value: &str| match value {
            "" => String::new(),
            value => format!("<{name}>{value}</{name}>"),
        };
        let account = match iban {
            "" => String::new(),
            iban => format!("<OrgnlTxRef><CdtrAcct><Id><IBAN>{iban}</IBAN></Id></CdtrAcct></OrgnlTxRef>"),
        };
        format!(
            "<TxInfAndSts>{}{}{info}{account}</TxInfAndSts>",
            element("OrgnlEndToEndId", reference),
            element("TxSts", status),
        )
    }

    fn info(texts: &[&str]) -> String {
        let texts: String = texts.iter().map(|text| format!("<AddtlInf>{text}</AddtlInf>")).collect();
        format!("<StsRsnInf>{texts}</StsRsnInf>")
    }

    fn ours(status: &str) -> String {
        listed("KFX-1", status, "", IBAN)
    }

    fn found(body: &str) -> Result<(PayeeVerification, String), Unclear> {
        let result = read(document(V10, body).as_bytes(), &payment());
        assert_eq!(read(document(V03, body).as_bytes(), &payment()), result, "both versions say the same: {body}");
        result
    }

    fn verified(body: &str) -> Option<PayeeVerification> {
        found(body).ok().map(|(result, _)| result)
    }

    #[test]
    fn a_match_is_one_where_every_status_says_so() {
        for body in [
            // Everything is given.
            group("RCVC") + &block("RCVC", &ours("RCVC")),
            // A bank need not list a payment that matches.
            group("RCVC"),
            group("RCVC") + &block("", ""),
            group("") + &block("RCVC", ""),
            // One level is enough, and what names nothing is no other's.
            block("", &ours("RCVC")),
            block("", &listed("", "RCVC", "", "")),
            block("", &listed("KFX-1", "RCVC", "", "")),
            block("", &listed("", "RCVC", "", IBAN)),
            // The payment has the status of its block or of the document.
            block("RCVC", &ours("")),
            group("RCVC") + &block("", &ours("")),
        ] {
            assert_eq!(found(&body), Ok((PayeeVerification::Match, String::new())), "{body}");
        }
    }

    /// The library's summary drops these statuses and would call it a match.
    #[test]
    fn a_status_beside_a_match_that_says_otherwise_is_no_result() {
        for other in ["PDNG", "RJCT", "ACTC", "ACCP", "RCVD", "PART", "RVCM", "XXXX"] {
            for body in [
                group("RCVC") + &block("", &ours(other)),
                group("RCVC") + &block(other, &ours("RCVC")),
                group("RCVC") + &block(other, ""),
                group(other) + &block("", &ours("RCVC")),
                group(other) + &block("RCVC", &ours("RCVC")),
            ] {
                assert!(matches!(found(&body), Err(Unclear::Statuses(_))), "{other}: {body}");
            }
        }
    }

    #[test]
    fn a_report_without_a_result_is_none() {
        for body in [
            String::new(),
            group(""),
            block("", ""),
            block("", &ours("")),
            group("PDNG"),
            group("ACCP") + &block("", &ours("ACCP")),
            // It says that something doesn't match, not what.
            group("RVCM"),
            group("RVCM") + &block("", &ours("")),
        ] {
            assert!(matches!(found(&body), Err(Unclear::Statuses(_))), "{body}");
        }
    }

    #[test]
    fn a_report_about_another_payment_is_no_result() {
        for status in ["RCVC", "RVMC", "RVNM", "RVNA"] {
            for (reference, iban) in
                [("KFX-2", IBAN), ("KFX-1", OTHER_IBAN), ("KFX-2", ""), ("", OTHER_IBAN), ("NOTPROVIDED", IBAN)]
            {
                let body = group("RCVC") + &block("", &listed(reference, status, "", iban));
                assert_eq!(found(&body), Err(Unclear::AnotherPayment), "{status} {reference} {iban}");
            }
        }
    }

    #[test]
    fn a_payment_sent_without_a_reference_is_reported_without_one() {
        let payment = CheckedPayment { end_to_end_reference: None, ..payment() };
        let read = |reference| {
            let body = block("", &listed(reference, "RCVC", "", IBAN));
            super::read(document(V10, &body).as_bytes(), &payment).map(|(result, _)| result)
        };
        assert_eq!(read("NOTPROVIDED"), Ok(PayeeVerification::Match));
        assert_eq!(read(""), Ok(PayeeVerification::Match));
        assert_eq!(read("KFX-1"), Err(Unclear::AnotherPayment));
    }

    #[test]
    fn a_report_about_several_payments_is_no_result() {
        for (first, second) in [("RCVC", "RCVC"), ("RCVC", "RVNM"), ("RVNM", "RCVC")] {
            for body in [
                group("RCVC") + &block("", &(ours(first) + &ours(second))),
                block("", &ours(first)) + &block("", &ours(second)),
                block(first, "") + &block(second, ""),
            ] {
                assert_eq!(found(&body), Err(Unclear::SeveralPayments), "{body}");
            }
        }
    }

    #[test]
    fn a_match_that_could_not_be_read_completely_is_no_result() {
        for body in [
            // The IBAN that would tell whose payment it is.
            block("", &listed("KFX-1", "RCVC", "", "DE00NOTANIBAN")),
            // Something this version doesn't know.
            group("RCVC") + "<Unknown/>",
            block("", &ours("RCVC").replace("</TxInfAndSts>", "<Unknown/></TxInfAndSts>")),
        ] {
            assert!(matches!(found(&body), Err(Unclear::Deviations(_))), "{body}");
        }
    }

    #[test]
    fn a_result_that_is_no_match_counts_wherever_it_stands() {
        for (status, expected) in [
            ("RVNM", PayeeVerification::NoMatch),
            ("RVMC", PayeeVerification::CloseMatch { suggested_name: None }),
            ("RVNA", PayeeVerification::NotPossible),
        ] {
            for body in [
                group(status),
                group("RCVC") + &block(status, ""),
                group("RVCM") + &block("", &ours(status)),
                group("RCVC") + &block("RCVC", &ours(status)),
                group(status) + &block("RCVC", &ours("RCVC")),
                group("PDNG") + &block("", &ours(status)),
            ] {
                assert_eq!(verified(&body), Some(expected.clone()), "{body}");
            }
        }
        // Of two, the worse one.
        assert_eq!(verified(&(group("RVMC") + &block("", &ours("RVNM")))), Some(PayeeVerification::NoMatch));
    }

    #[test]
    fn a_close_match_names_the_account_holder_and_not_possible_says_why() {
        let close = block("", &listed("KFX-1", "RVMC", &info(&["Erika Muster", "mann"]), IBAN));
        let name = Some("Erika Mustermann".to_owned());
        assert_eq!(found(&close), Ok((PayeeVerification::CloseMatch { suggested_name: name }, String::new())));
        let not_possible = block("", &listed("KFX-1", "RVNA", &info(&["Bank nicht", "erreichbar"]), IBAN));
        assert_eq!(found(&not_possible), Ok((PayeeVerification::NotPossible, "Bank nicht erreichbar".into())));
        // A text about another result is none about this one.
        let mixed = group("RVNA") + &block("", &listed("KFX-1", "RVMC", &info(&["Erika Mustermann"]), IBAN));
        assert_eq!(found(&mixed), Ok((PayeeVerification::NotPossible, String::new())));
    }

    #[test]
    fn what_is_no_readable_report_is_no_result() {
        let good = document(V10, &group("RCVC"));
        let unsupported = good.replace("pain.002.001.10", "pain.002.001.12");
        let encoding = good.replace("UTF-8", "windows-1252");
        let doctype = good.replace("<Document", "<!DOCTYPE Document [<!ENTITY a \"RCVC\">]><Document");
        let deep = document(V10, &("<a>".repeat(1_000) + &"</a>".repeat(1_000)));
        for text in ["", "RCVC", "<Document/>", &good[..good.len() - 20], &unsupported, &encoding, &doctype, &deep] {
            let result = read(text.as_bytes(), &payment());
            assert!(matches!(result, Err(Unclear::Unreadable(_))), "{result:?}: {text:.80}");
        }
        assert!(read(good.as_bytes(), &payment()).is_ok());
        assert!(matches!(read(&[0xff, 0xfe, 0], &payment()), Err(Unclear::Unreadable(_))));
    }

    #[test]
    fn why_a_report_gives_no_result_names_nothing_of_the_payment() {
        let body = group("Erika") + &block("", &ours("RCVC"));
        assert_eq!(
            found(&body).unwrap_err().to_string(),
            "the report's statuses give no clear result: [\"another\", \"RCVC\"]"
        );
        assert!(!format!("{:?}", payment()).contains(IBAN));
    }
}
