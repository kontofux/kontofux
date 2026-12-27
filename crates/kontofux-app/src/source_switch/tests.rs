/* source_switch/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_core::plugin::{PluginId, PluginLogin, PluginSettings, SignerId};
use kontofux_core::{AccountType, Currency, FinTsPinTan, LinkedAt, Money, StatementSchedule};

use super::*;

const IBAN: &str = "DE02120300000000202051";

fn fints() -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "erika".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    })
}

fn plugin() -> ConnectionKind {
    ConnectionKind::Plugin(PluginLogin {
        plugin: PluginId::new("example-service").unwrap(),
        signer: SignerId::from_bytes([1; 32]),
        settings: PluginSettings::default(),
    })
}

fn remote(iban: Option<&str>) -> BankAccount {
    BankAccount {
        backend_ref: Some("1".into()),
        iban: iban.map(Into::into),
        currency: Some(Currency::EUR),
        ..Default::default()
    }
}

/// "Giro" kept up to date by "Sparkasse" (FinTS), synced through
/// 2026-05-20; the connection "Aggregator" (a plugin) reports it too.
struct Setup {
    db: Database,
    bank: u64,
    aggregator: u64,
    giro: u64,
}

fn setup() -> Setup {
    let mut db = Database::default();
    let backend = BackendId::new("fake").unwrap();
    let bank = db.add_bank_connection("Sparkasse".into(), fints(), backend.clone(), None);
    let aggregator = db.add_bank_connection("Aggregator".into(), plugin(), backend, None);
    let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    db.link_bank_accounts(bank, &[(remote(Some(IBAN)), LinkDecision::Link(giro))]).unwrap();
    db.account_links[0].synced_through = Some(Date::new(2026, 5, 20).unwrap());
    Setup { db, bank, aggregator, giro }
}

fn elsewhere(s: &Setup) -> LinkProposal {
    LinkProposal::LinkedElsewhere {
        linked: vec![LinkedAt { account: s.giro, connection: s.bank }],
        unlinked: Vec::new(),
    }
}

#[test]
fn the_question_names_the_account_and_who_keeps_it_up_to_date() {
    let s = setup();
    let texts = conflict_texts(&s.db, &elsewhere(&s), "Aggregator", &[]).unwrap();
    assert_eq!(texts.title, "“Giro” is already kept up to date by Sparkasse");
    assert!(texts.description.contains("Aggregator"));
    assert!(texts.description.contains("appear twice in totals and reports"), "the warning for a separate account");

    let refused = conflict_texts(&s.db, &elsewhere(&s), "Aggregator", &[(s.giro, SwitchRefusal::PaymentOpen)]).unwrap();
    assert!(refused
        .description
        .ends_with("check the outcome of the payment first; it would lose its link to the bank."));
    assert_eq!(conflict_texts(&s.db, &LinkProposal::New, "Aggregator", &[]), None);
    let maybe = LinkProposal::MaybeLinkedElsewhere(vec![LinkedAt { account: s.giro, connection: s.bank }]);
    assert!(conflict_texts(&s.db, &maybe, "Aggregator", &[]).unwrap().title.starts_with("This card may be “Giro”"));
}

#[test]
fn only_accounts_that_may_switch_are_switchable() {
    let mut s = setup();
    let proposal = elsewhere(&s);
    assert_eq!(switchable(&s.db, None, &remote(Some(IBAN)), &proposal), [s.giro], "while set up");
    assert_eq!(switchable(&s.db, Some(s.aggregator), &remote(Some(IBAN)), &proposal), [s.giro]);
    assert!(switchable(&s.db, Some(s.bank), &remote(Some(IBAN)), &proposal).is_empty(), "its own connection");
    assert!(refusals(&s.db, None, &remote(Some(IBAN)), &proposal).is_empty());
    s.db.account_mut(s.giro).unwrap().account_type = AccountType::Depot;
    assert!(switchable(&s.db, None, &remote(Some(IBAN)), &proposal).is_empty());
    assert_eq!(refusals(&s.db, None, &remote(Some(IBAN)), &proposal), [(s.giro, SwitchRefusal::Depot)]);
    assert!(switchable(&s.db, None, &remote(Some(IBAN)), &LinkProposal::Match(s.giro)).is_empty());
}

#[test]
fn every_choice_has_its_own_label() {
    let s = setup();
    let at = LinkedAt { account: s.giro, connection: s.bank };
    let choices = [
        Choice::Undecided,
        Choice::New,
        Choice::Skip,
        Choice::Existing(s.giro),
        Choice::Keep(at),
        Choice::Switch(at),
        Choice::Separate(s.giro),
        Choice::AnotherCard,
    ];
    let mut labels: Vec<String> = choices.into_iter().map(|choice| choice_label(&s.db, choice, "Aggregator")).collect();
    assert_eq!(labels[4], "Keep Sparkasse");
    assert_eq!(labels[5], "Switch “Giro” to Aggregator");
    labels.sort();
    labels.dedup();
    assert_eq!(labels.len(), choices.len());
}

#[test]
fn switching_away_from_online_banking_lists_what_the_account_loses() {
    let mut s = setup();
    let losses_to_plugin = losses(&s.db, s.giro, &plugin());
    assert_eq!(losses_to_plugin.len(), 4);
    assert!(losses_to_plugin[0].starts_with("transfers"));
    assert!(losses(&s.db, s.giro, &fints()).is_empty(), "another login of online banking offers the same");

    s.db.account_links[0].statement_fetch.schedule = Some(StatementSchedule::EveryDays(7));
    assert_eq!(losses(&s.db, s.giro, &fints()).len(), 1, "only its statement schedule");
    // From an account service, nothing that it had.
    s.db.switch_account_source(s.giro, s.aggregator, &remote(Some(IBAN)), SwitchStart::Continue).unwrap();
    assert!(losses(&s.db, s.giro, &fints()).is_empty());
}

#[test]
fn the_switch_question_says_what_happens_to_the_bookings() {
    let mut s = setup();
    let question = SwitchQuestion::of(&s.db, s.giro, "Aggregator", &plugin(), SwitchStart::Continue).unwrap();
    assert_eq!(question.heading, "Switch “Giro” to Aggregator?");
    assert!(question.body.contains("Sparkasse fetched them"));
    assert!(question.body.contains(&format_date(Date::new(2026, 5, 20).unwrap())));
    assert!(question.body.contains("It loses:\n• transfers"));
    assert!(question.body.contains("A backup is made first"));
    assert_eq!(question.first_day, None);

    s.db.account_links[0].synced_through = None;
    let today = Date::new(2026, 5, 25).unwrap();
    let start = s.db.default_switch_start(s.giro, today);
    let question = SwitchQuestion::of(&s.db, s.giro, "Aggregator", &plugin(), start).unwrap();
    assert_eq!(question.first_day, Some(today), "a day to choose, today preselected");
    assert!(question.body.contains("Sparkasse never fetched its transactions"));
    assert_eq!(SwitchQuestion::of(&s.db, 99, "Aggregator", &plugin(), start), None);

    // The day chosen: earlier is fine, later never (it would leave days out).
    let earlier = Date::new(2026, 5, 1).unwrap();
    assert_eq!(question.start(Some(earlier)), SwitchStart::From(earlier));
    assert_eq!(question.start(Some(Date::new(2026, 6, 1).unwrap())), SwitchStart::From(today));
    assert_eq!(question.start(None), SwitchStart::From(today));
}

#[test]
fn switching_on_from_a_source_that_never_synced_says_until_when_the_bookings_go() {
    let mut s = setup();
    s.db.switch_account_source(s.giro, s.aggregator, &remote(Some(IBAN)), SwitchStart::Continue).unwrap();
    let booking = kontofux_core::Transaction {
        id: 1,
        account_id: s.giro,
        booking_date: Date::new(2026, 5, 19).unwrap(),
        provenance: kontofux_core::TransactionProvenance {
            source: kontofux_core::TransactionSource::BankSync { connection_id: s.bank },
            ..Default::default()
        },
        ..Default::default()
    };
    s.db.transactions.push(booking);
    let start = s.db.default_switch_start(s.giro, Date::new(2026, 5, 30).unwrap());
    assert_eq!(start, SwitchStart::From(Date::new(2026, 5, 21).unwrap()), "where the aggregator took over");

    let question = SwitchQuestion::of(&s.db, s.giro, "Sparkasse", &fints(), start).unwrap();

    assert!(question
        .body
        .contains(&format!("Its bookings so far go until {}", format_date(Date::new(2026, 5, 19).unwrap()))));
    assert!(question.body.contains(&format!("{} at the latest", format_date(Date::new(2026, 5, 21).unwrap()))));
    assert_eq!(question.start(None), start);
    // Switching on to a source that synced: nothing to choose.
    let question = SwitchQuestion::of(&s.db, s.giro, "Sparkasse", &fints(), SwitchStart::Continue).unwrap();
    assert_eq!(question.start(Some(Date::new(2026, 5, 1).unwrap())), SwitchStart::Continue);
}

#[test]
fn the_summary_says_what_becomes_of_each_bank_account() {
    let s = setup();
    let switch = LinkDecision::Switch { account: s.giro, start: SwitchStart::Continue };
    assert_eq!(summary_text(&s.db, &switch), "“Giro” switches from Sparkasse");
    let separate = LinkDecision::Separate { group: "Bank".into(), name: "Giro".into(), original: s.giro };
    assert_eq!(summary_text(&s.db, &separate), "Added as a separate account; “Giro” stays as it is");
    assert_eq!(summary_text(&s.db, &LinkDecision::Link(s.giro)), "Linked to “Giro”");
}

#[test]
fn a_sync_notes_what_it_left_out_and_marked() {
    use kontofux_core::{LeftOutEntry, MatchedElsewhere, SwitchLeftOut, SyncSummary};
    let sync_notes = |summary: &SyncSummary| sync_notes(summary, Settings::default());
    assert!(sync_notes(&SyncSummary::default()).is_empty());
    let first_day = Date::new(2026, 5, 11).unwrap();
    let entry = |day| LeftOutEntry {
        day: Date::new(2026, 5, day).unwrap(),
        amount: Money::from_minor(-1_250, Currency::EUR),
        counterparty: "A name that goes on and on, longer than anybody reads".into(),
    };
    let summary = SyncSummary {
        switch_left_out: Some(SwitchLeftOut { first_day, known: 1, other: 2 }),
        matched_elsewhere: MatchedElsewhere { count: 40, first: vec![entry(19), entry(18), entry(17)] },
        possible_duplicates: 3,
        ..SyncSummary::default()
    };
    let notes = sync_notes(&summary);
    assert_eq!(notes[0], "1 older booking was left out: the account has it from its earlier connection.");
    assert_eq!(
        notes[1],
        format!(
            "2 bookings before {} were left out: the account takes this connection’s bookings from then on.",
            format_date(first_day)
        )
    );
    let start = "40 bookings were left out as ones the account has from another source, among them: \
                 2026-05-19, -12,50 €, A name that goes on and on, longer than…; 2026-05-18, ";
    assert!(notes[2].starts_with(start), "{}", notes[2]);
    assert_eq!(notes[2].matches("; ").count(), 2);
    assert!(notes[3].starts_with("3 bookings may already be in the account from another source"));
    let only_known = SyncSummary {
        switch_left_out: Some(SwitchLeftOut { first_day, known: 1, other: 0 }),
        ..SyncSummary::default()
    };
    assert_eq!(sync_notes(&only_known).len(), 1);
}
