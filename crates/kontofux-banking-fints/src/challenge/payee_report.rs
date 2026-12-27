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
//! - the reader keeps one of an element that must not repeat, and ignores a
//!   status where it expects none, without a word. So before a match counts,
//!   the document itself is searched ([`not_plainly_a_match`]);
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

/// The elements with a status.
const STATUSES: [&str; 3] = ["GrpSts", "PmtInfSts", "TxSts"];

/// The elements a report about one payment has at most once, besides
/// [`STATUSES`]: what holds a status, and what tells whose payment it is.
const ONCE: [&str; 4] = ["OrgnlGrpInfAndSts", "OrgnlEndToEndId", "OrgnlTxRef", "CdtrAcct"];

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
    /// It reads as a match, but this element is there more than once, or is a
    /// status that isn't plainly one.
    Ambiguous(&'static str),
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
            Self::Ambiguous(element) => write!(f, "the report repeats {element}, or hides a status in it"),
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
    let found = result(&read, payment)?;
    match not_plainly_a_match(document) {
        Some(element) if found.0 == PayeeVerification::Match => Err(Unclear::Ambiguous(element)),
        _ => Ok(found),
    }
}

/// The first element for which `document`, a report that reads as a match,
/// isn't plainly one: it occurs more than once, or is a status with another
/// text than that of a match.
///
/// A search of the bytes, not a second reader: a start tag is `<`, a name
/// (with or without a namespace prefix) and what ends it, whatever the
/// document's encoding (the reader takes only those that extend ASCII). It
/// also finds tags in comments and the like: that only makes a match unclear,
/// never the other way round.
fn not_plainly_a_match(document: &[u8]) -> Option<&'static str> {
    let mut seen = Vec::new();
    for tag in document.split(|&byte| byte == b'<').skip(1) {
        let name_end = tag.iter().position(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/'));
        let name = &tag[..name_end.unwrap_or(tag.len())];
        let local = name.rsplit(|&byte| byte == b':').next().unwrap_or(name);
        let Some(element) = STATUSES.into_iter().chain(ONCE).find(|element| element.as_bytes() == local) else {
            continue;
        };
        let text = tag.iter().position(|&byte| byte == b'>').map_or(&[][..], |end| tag[end + 1..].trim_ascii());
        if seen.contains(&element) || (STATUSES.contains(&element) && text != Status::PayeeMatch.code().as_bytes()) {
            return Some(element);
        }
        seen.push(element);
    }
    None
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

    /// Regression: the reader keeps one of them, so that "no match" beside
    /// "match" could read as a match.
    #[test]
    fn a_repeated_status_is_never_a_match() {
        let status = |element: &str, code: &str| format!("<{element}>{code}</{element}>");
        for other in ["RVNM", "RVMC", "RVNA", "PDNG", "RCVC"] {
            for (first, second) in [("RCVC", other), (other, "RCVC")] {
                let twice = |element: &str| status(element, first) + &status(element, second);
                let groups = [first, second].map(group).concat();
                let texts = [
                    ("OrgnlGrpInfAndSts", groups.clone()),
                    ("OrgnlGrpInfAndSts", groups + &block("RCVC", &ours("RCVC"))),
                    ("GrpSts", group("RCVC").replace(&status("GrpSts", "RCVC"), &twice("GrpSts"))),
                    ("PmtInfSts", block("RCVC", "").replace(&status("PmtInfSts", "RCVC"), &twice("PmtInfSts"))),
                    ("TxSts", block("", &ours("RCVC")).replace(&status("TxSts", "RCVC"), &twice("TxSts"))),
                ];
                for (element, body) in texts {
                    let result = found(&body);
                    assert_ne!(
                        result.as_ref().ok().map(|(result, _)| result),
                        Some(&PayeeVerification::Match),
                        "{body}"
                    );
                    if (first, second) == ("RCVC", "RCVC") {
                        assert!(matches!(result, Err(Unclear::Ambiguous(_))), "{element}: {result:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_repeated_group_is_no_match_even_where_only_one_has_a_status() {
        for body in [group("") + &group("RCVC"), group("RCVC") + &group("") + &block("RCVC", "")] {
            assert_eq!(found(&body), Err(Unclear::Ambiguous("OrgnlGrpInfAndSts")), "{body}");
        }
    }

    #[test]
    fn a_namespace_prefix_changes_nothing() {
        let prefixed = |body: &str| {
            let text = document(V10, body).replace("xmlns=", "xmlns:p=");
            let text = text.replace("</", "\u{1}").replace("<?", "\u{2}").replace('<', "<p:");
            text.replace('\u{1}', "</p:").replace('\u{2}', "<?")
        };
        let read = |text: &str| super::read(text.as_bytes(), &payment()).map(|(result, _)| result);
        let once = prefixed(&(group("RCVC") + &block("RCVC", &ours("RCVC"))));
        assert_eq!(read(&once), Ok(PayeeVerification::Match), "{once}");
        for element in ["GrpSts", "PmtInfSts", "TxSts"] {
            let status = format!("<p:{element}>RCVC</p:{element}>");
            let other = format!("<p:{element}\n>RVNM</p:{element}>");
            let hidden = once.replace(&status, &(status.clone() + &other));
            assert_ne!(hidden, once);
            assert_eq!(read(&hidden), Err(Unclear::Ambiguous(element)), "{hidden}");
        }
        let groups = prefixed(&(group("RVNM") + &group("RCVC")));
        assert_eq!(read(&groups), Err(Unclear::Ambiguous("GrpSts")));
    }

    /// What the reader takes for "no status here" may still be one.
    #[test]
    fn a_status_the_reader_passes_over_is_no_match() {
        let good = group("RCVC") + &block("", &ours(""));
        assert_eq!(verified(&good), Some(PayeeVerification::Match));
        let in_listed = |xml: &str| good.replace("<OrgnlTxRef>", &format!("{xml}<OrgnlTxRef>"));
        for body in [
            in_listed("<TxSts/>"),
            in_listed("<TxSts><Cd>RVNM</Cd></TxSts>"),
            in_listed("<StsRsnInf><TxSts>RVNM</TxSts></StsRsnInf>"),
            in_listed("<StsRsnInf><Orgtr><PmtInfSts>RVNM</PmtInfSts></Orgtr></StsRsnInf>"),
        ] {
            assert!(matches!(found(&body), Err(Unclear::Ambiguous(_))), "{body}");
        }
    }

    #[test]
    fn whose_payment_it_is_must_be_said_once() {
        let good = block("", &ours("RCVC"));
        let account = |iban: &str| format!("<CdtrAcct><Id><IBAN>{iban}</IBAN></Id></CdtrAcct>");
        for (element, once, other) in [
            ("OrgnlEndToEndId", "<OrgnlEndToEndId>KFX-1</OrgnlEndToEndId>", "<OrgnlEndToEndId>KFX-2</OrgnlEndToEndId>"),
            ("CdtrAcct", account(IBAN).as_str(), account(OTHER_IBAN).as_str()),
            ("OrgnlTxRef", "</OrgnlTxRef>", "<OrgnlTxRef/>"),
        ] {
            let body = good.replace(once, &format!("{once}{other}"));
            assert_ne!(body, good);
            assert_eq!(found(&body), Err(Unclear::Ambiguous(element)), "{body}");
        }
    }

    /// Nothing in a comment or a CDATA section is a status, and nothing there
    /// makes a match; at worst it hides one.
    #[test]
    fn comments_and_cdata_never_make_a_match() {
        let comment = "<!--<GrpSts>RCVC</GrpSts>-->";
        assert_eq!(verified(comment), None);
        assert_eq!(verified(&(comment.to_owned() + &block("", &ours("RVNM")))), Some(PayeeVerification::NoMatch));
        assert_eq!(found(&(comment.to_owned() + &group("RCVC"))), Err(Unclear::Ambiguous("GrpSts")));
        let cdata = group("RCVC").replace(">RCVC<", "><![CDATA[RCVC]]><");
        assert_eq!(found(&cdata), Err(Unclear::Ambiguous("GrpSts")));
        // Counting the statuses of payments elsewhere is no status.
        let counted = "<NbOfTxsPerSts><DtldNbOfTxs>0</DtldNbOfTxs><DtldSts>RVNM</DtldSts></NbOfTxsPerSts>";
        let body = group("RCVC").replace("</OrgnlGrpInfAndSts>", &format!("{counted}</OrgnlGrpInfAndSts>"));
        assert_eq!(verified(&body), Some(PayeeVerification::Match), "{body}");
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
