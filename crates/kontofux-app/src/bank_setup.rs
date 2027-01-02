/* bank_setup.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What setting up a bank connection checks, decides and says (the GNOME
// app's `bank_setup` is the assistant): which bank the user named (a bank
// code or a German IBAN), what is wrong with the login input, how TAN
// methods are named and which method and medium are preselected, what to
// do with each account the bank reported (never two links to one
// Kontofux account, a securities account only to a securities account or
// to one without transactions; one another connection keeps up to date is
// kept there, switched or kept twice, see `crate::source_switch`), which
// steps may remember the PIN, and how a failed step is named.

use kontofux_banking::{
    BankErrorKind, ConnectionRef, LoginInfo, SetupRequest, SetupResponse, TanMediumInfo, TanMethodInfo,
};
use kontofux_core::fints::{self, FinTsInputError};
use kontofux_core::sepa::{self, IbanError};
use kontofux_core::{AccountType, BankAccount, LinkDecision, LinkProposal, LinkedAt, PinStorage, SwitchStart};

use crate::bank_service::BankFailure;
use crate::i18n::gettext;

/// Which login field an input check is about, for its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputField {
    LoginName,
    CustomerId,
    ServerAddress,
    TanMedium,
}

/// What is wrong with the input in `field`, as a whole sentence.
pub fn input_problem_text(error: FinTsInputError, field: InputField) -> String {
    match (error, field) {
        (FinTsInputError::Empty, InputField::LoginName) => gettext("Enter your login name."),
        (FinTsInputError::Empty, InputField::ServerAddress) => gettext("Enter the bank’s FinTS server address."),
        (FinTsInputError::Empty, _) => gettext("This field must not be empty."),
        (FinTsInputError::BankCodeNotEightDigits, _) => {
            gettext("Enter your bank’s 8-digit bank code or your German IBAN.")
        }
        (FinTsInputError::NotHttps, _) => gettext(
            "The server address must start with https://. Kontofux only connects to banks over encrypted connections.",
        ),
        (FinTsInputError::MalformedUrl, _) => {
            gettext("This is not a valid server address. Copy it exactly from your bank’s website, without spaces.")
        }
        (FinTsInputError::TooLong, InputField::LoginName) => gettext("The login name is too long."),
        (FinTsInputError::TooLong, InputField::CustomerId) => gettext("The customer ID is too long."),
        (FinTsInputError::TooLong, InputField::ServerAddress) => gettext("The server address is too long."),
        (FinTsInputError::TooLong, InputField::TanMedium) => gettext("The name of the TAN medium is too long."),
        (FinTsInputError::InvalidCharacters, InputField::LoginName) => {
            gettext("The login name contains characters that are not allowed.")
        }
        (FinTsInputError::InvalidCharacters, InputField::CustomerId) => {
            gettext("The customer ID contains characters that are not allowed.")
        }
        (FinTsInputError::InvalidCharacters, InputField::ServerAddress) => {
            gettext("The server address contains characters that are not allowed.")
        }
        (FinTsInputError::InvalidCharacters, InputField::TanMedium) => {
            gettext("The name of the TAN medium contains characters that are not allowed.")
        }
    }
}

/// Why the first row of the assistant doesn't identify a bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BankInputError {
    /// Neither a bank code nor an IBAN.
    NotABankCode,
    Iban(IbanError),
    /// An IBAN of a bank outside Germany: FinTS is German.
    NotGerman,
}

/// The bank code the user identified their bank with: the code itself
/// (spaces allowed) or a German IBAN, which contains it.
pub fn bank_code_of(input: &str) -> Result<String, BankInputError> {
    if let Ok(code) = fints::normalize_bank_code(input) {
        return Ok(code);
    }
    let compact = sepa::normalize_iban(input);
    if !compact.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(BankInputError::NotABankCode);
    }
    let iban = sepa::validate_iban(&compact).map_err(BankInputError::Iban)?;
    sepa::german_bank_code(&iban).ok_or(BankInputError::NotGerman)
}

/// What is wrong with the first row, as a whole sentence.
pub fn bank_input_problem_text(error: BankInputError) -> String {
    match error {
        BankInputError::NotABankCode => gettext("Enter your bank’s 8-digit bank code or your German IBAN."),
        BankInputError::Iban(IbanError::Checksum) => {
            gettext("The IBAN's check digits don't match. Please check it for typos.")
        }
        BankInputError::Iban(_) => gettext("This is not a valid IBAN. Check it, or enter your bank’s bank code."),
        BankInputError::NotGerman => {
            gettext("Kontofux connects to German banks only. Enter the IBAN or bank code of a German account.")
        }
    }
}

/// How a TAN method is listed: the bank's name, or its number.
pub fn tan_method_title(method: &TanMethodInfo) -> String {
    tan_method_label(method.function, method.name.as_deref())
}

/// The bank's name of TAN method `function`, or its number if it has none.
pub fn tan_method_label(function: u32, name: Option<&str>) -> String {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_owned(),
        // Translators: {} is a FinTS security function number, e.g. 942.
        None => gettext("TAN method {}").replace("{}", &function.to_string()),
    }
}

/// The method pre-selected in the form: the current one, else the only
/// one.
pub fn preselected_method(methods: &[TanMethodInfo], current: Option<u32>) -> Option<u32> {
    current
        .filter(|current| methods.iter().any(|m| m.function == *current))
        .or_else(|| (methods.len() == 1).then(|| methods[0].function))
}

/// The medium pre-selected in the form: the current one, else the only
/// active one.
pub fn preselected_medium<'a>(media: &'a [TanMediumInfo], current: Option<&str>) -> Option<&'a str> {
    let active: Vec<&TanMediumInfo> = media.iter().filter(|medium| medium.active).collect();
    current
        .and_then(|current| media.iter().find(|medium| medium.name == current))
        .or(match active.as_slice() {
            [only] => Some(*only),
            _ => None,
        })
        .map(|medium| medium.name.as_str())
}

/// The TAN media the bank listed for choosing one, from the result of a
/// [`SetupRequest::ListTanMedia`]. A bank that doesn't offer the list, or
/// refuses it, leaves the user to type the name: no media then.
pub fn tan_media_of(result: Result<SetupResponse, BankFailure>) -> Result<Vec<TanMediumInfo>, BankFailure> {
    match result {
        Ok(SetupResponse::TanMedia(media)) => Ok(media),
        Ok(_) => Err(BankFailure::Interrupted("unexpected response".into())),
        Err(BankFailure::Bank(error))
            if matches!(
                error.kind,
                BankErrorKind::Unsupported | BankErrorKind::Rejected | BankErrorKind::TanRefused
            ) =>
        {
            log::info!("The bank did not list the TAN media: {error}");
            Ok(Vec::new())
        }
        Err(failure) => Err(failure),
    }
}

/// One option for a bank account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Several Kontofux accounts match; the user must choose.
    Undecided,
    New,
    Skip,
    Existing(u64),
    /// Keep the connection that keeps the account up to date now: the bank
    /// account stays unlinked (like [`Self::Skip`]).
    Keep(LinkedAt),
    /// Switch the account to this connection.
    Switch(LinkedAt),
    /// "Keep as a Separate Account": a new account, a copy of this one.
    Separate(u64),
    /// "This Is Another Card": not the account it may be, a new one.
    AnotherCard,
}

/// The options for a bank account with `proposal`, given the Kontofux
/// accounts it could be linked to (`candidates`, unlinked) and those of
/// the accounts another connection keeps up to date that may switch to
/// this one (`switchable`, see `Database::switch_refusal`), and the one to
/// preselect: for an account kept elsewhere its source (with several, or
/// for a hint, nothing).
pub fn row_choices(proposal: &LinkProposal, candidates: &[u64], switchable: &[u64]) -> (Vec<Choice>, usize) {
    let mut choices = Vec::new();
    let elsewhere = |choices: &mut Vec<Choice>, linked: &[LinkedAt]| {
        match linked {
            [one] => choices.push(Choice::Keep(*one)),
            _ => choices.push(Choice::Skip),
        }
        let switches = linked.iter().filter(|at| switchable.contains(&at.account));
        choices.extend(switches.copied().map(Choice::Switch));
    };
    let wanted = match proposal {
        LinkProposal::LinkedElsewhere { linked, unlinked } => {
            let clear = linked.len() == 1 && unlinked.is_empty();
            if !clear {
                choices.push(Choice::Undecided);
            }
            elsewhere(&mut choices, linked);
            choices.extend(unlinked.iter().copied().map(Choice::Existing));
            choices.extend(linked.first().map(|at| Choice::Separate(at.account)));
            match (clear, linked.first()) {
                (true, Some(one)) => Choice::Keep(*one),
                _ => Choice::Undecided,
            }
        }
        LinkProposal::MaybeLinkedElsewhere(linked) => {
            choices.extend([Choice::Undecided, Choice::AnotherCard]);
            elsewhere(&mut choices, linked);
            choices.extend(linked.first().map(|at| Choice::Separate(at.account)));
            choices.extend(candidates.iter().copied().map(Choice::Existing));
            Choice::Undecided
        }
        LinkProposal::Linked(id) | LinkProposal::Match(id) => {
            choices.extend([Choice::New, Choice::Skip]);
            choices.extend(candidates.iter().copied().map(Choice::Existing));
            if matches!(proposal, LinkProposal::Linked(_)) && !candidates.contains(id) {
                choices.push(Choice::Existing(*id));
            }
            Choice::Existing(*id)
        }
        LinkProposal::Ambiguous(_) => {
            choices.extend([Choice::Undecided, Choice::New, Choice::Skip]);
            choices.extend(candidates.iter().copied().map(Choice::Existing));
            Choice::Undecided
        }
        LinkProposal::New => {
            choices.extend([Choice::New, Choice::Skip]);
            choices.extend(candidates.iter().copied().map(Choice::Existing));
            Choice::New
        }
    };
    let selected = choices.iter().position(|choice| *choice == wanted).unwrap_or(0);
    (choices, selected)
}

/// A name for a new Kontofux account made from a bank account.
pub fn account_title(account: &BankAccount) -> String {
    account
        .name
        .clone()
        .or_else(|| account.iban.clone())
        .or_else(|| account.account_number.clone())
        .unwrap_or_else(|| gettext("Bank Account"))
}

/// Whether the bank reports `account` as a securities account.
pub fn is_depot(account: &BankAccount) -> bool {
    account.account_type == Some(AccountType::Depot)
}

/// The group a new Kontofux account made from `account` goes to: a
/// securities account to "Investments", any other to the connection's
/// `group`.
fn new_account_group(account: &BankAccount, group: &str) -> String {
    if is_depot(account) {
        gettext("Investments")
    } else {
        group.to_owned()
    }
}

/// Which of the unlinked Kontofux accounts `unlinked` (id, type, whether it
/// has transactions) `account` may be linked to: a securities account only
/// to a securities account or to one without transactions (which becomes
/// one, see `Database::link_bank_accounts`); another account not to a
/// securities account.
pub fn link_candidates(account: &BankAccount, unlinked: &[(u64, AccountType, bool)]) -> Vec<u64> {
    let depot = is_depot(account);
    unlinked
        .iter()
        .filter(|(_, account_type, has_transactions)| {
            let target_is_depot = *account_type == AccountType::Depot;
            if depot {
                target_is_depot || !has_transactions
            } else {
                !target_is_depot
            }
        })
        .map(|(id, ..)| *id)
        .collect()
}

/// What the user chose for every bank account, as link decisions; `None`
/// while one is undecided or two would link (or switch) the same Kontofux
/// account. A switch starts as `switch_start` says for the account (see
/// `Database::default_switch_start`).
pub fn decisions(
    accounts: &[BankAccount],
    chosen: &[Choice],
    group: &str,
    switch_start: impl Fn(u64) -> SwitchStart,
) -> Option<Vec<(BankAccount, LinkDecision)>> {
    let mut targets = Vec::new();
    let mut take = |id: u64| match targets.contains(&id) {
        true => None,
        false => {
            targets.push(id);
            Some(())
        }
    };
    accounts
        .iter()
        .zip(chosen)
        .map(|(account, choice)| {
            let create =
                || LinkDecision::Create { group: new_account_group(account, group), name: account_title(account) };
            let decision = match choice {
                Choice::Undecided => return None,
                Choice::New | Choice::AnotherCard => create(),
                Choice::Skip | Choice::Keep(_) => LinkDecision::Skip,
                Choice::Existing(id) => {
                    take(*id)?;
                    LinkDecision::Link(*id)
                }
                Choice::Switch(at) => {
                    take(at.account)?;
                    LinkDecision::Switch { account: at.account, start: switch_start(at.account) }
                }
                Choice::Separate(original) => LinkDecision::Separate {
                    group: new_account_group(account, group),
                    name: account_title(account),
                    original: *original,
                },
            };
            Some((account.clone(), decision))
        })
        .collect()
}

/// The step of the assistant a request belongs to, for naming a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupStep {
    Connect,
    SetTanMethod,
    ListTanMedia,
    FetchAccounts,
}

impl SetupStep {
    pub fn failure_heading(self) -> String {
        match self {
            SetupStep::Connect => gettext("Could Not Connect"),
            SetupStep::SetTanMethod => gettext("Could Not Set the TAN Method"),
            SetupStep::ListTanMedia => gettext("Could Not List the TAN Media"),
            SetupStep::FetchAccounts => gettext("Could Not Fetch the Accounts"),
        }
    }
}

/// Linking accounts failed in the database (not at the bank).
pub fn accounts_not_linked_text() -> String {
    gettext("The accounts could not be linked. Nothing was changed.")
}

/// What the summary says will happen with the PIN.
pub fn pin_summary(pin: &PinStorage) -> String {
    if pin.is_on() {
        gettext("Remembered in the encrypted database")
    } else {
        gettext("Asked for every time")
    }
}

/// The login of a setup step that may ask for its PIN (it contacts the
/// bank), whose PIN prompts offer "Remember PIN"; for a plugin's new login
/// (which reaches its service) the reference the app chose for it.
pub fn pin_login(request: &SetupRequest) -> Option<String> {
    match request {
        SetupRequest::CreateLogin { login, .. } => login.clone(),
        SetupRequest::ActivateLogin { connection }
        | SetupRequest::ListTanMedia { connection }
        | SetupRequest::RefreshAccounts { connection } => connection.backend_ref.clone(),
        _ => None,
    }
}

/// The reference the backend needs for a login.
pub fn connection_of(login: &LoginInfo) -> ConnectionRef {
    ConnectionRef { kind: login.kind.clone(), backend_ref: Some(login.backend_ref.clone()) }
}

#[cfg(test)]
mod tests {
    use kontofux_banking::LoginStatus;
    use kontofux_core::{ConnectionKind, FinTsPinTan};

    use super::*;

    #[test]
    fn only_steps_that_contact_the_bank_offer_remember_pin() {
        let login = LoginInfo {
            backend_ref: "7".into(),
            kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "user".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            tan_methods: vec![],
            status: LoginStatus::Ready,
        };
        let connection = || connection_of(&login);
        for online in [
            SetupRequest::ActivateLogin { connection: connection() },
            SetupRequest::ListTanMedia { connection: connection() },
            SetupRequest::RefreshAccounts { connection: connection() },
        ] {
            assert_eq!(pin_login(&online).as_deref(), Some("7"), "{online:?}");
        }
        let offline = [
            SetupRequest::LookupBank { country: "de".into(), bank_code: "12030000".into() },
            SetupRequest::ReadLogin { connection: connection() },
            SetupRequest::SelectTanMethod { connection: connection(), method: 942, medium: None },
            SetupRequest::CreateLogin { name: "Bank".into(), kind: login.kind.clone(), login: None },
        ];
        for request in offline {
            assert_eq!(pin_login(&request), None, "{request:?}");
        }
    }

    #[test]
    fn every_input_problem_has_its_own_sentence() {
        let errors = [
            FinTsInputError::Empty,
            FinTsInputError::BankCodeNotEightDigits,
            FinTsInputError::NotHttps,
            FinTsInputError::MalformedUrl,
            FinTsInputError::TooLong,
            FinTsInputError::InvalidCharacters,
        ];
        let fields = [InputField::LoginName, InputField::CustomerId, InputField::ServerAddress, InputField::TanMedium];
        for field in fields {
            let texts: Vec<String> = errors.iter().map(|error| input_problem_text(*error, field)).collect();
            for (index, text) in texts.iter().enumerate() {
                assert!(text.ends_with('.'), "{field:?}: {text}");
                assert!(!texts[..index].contains(text), "{field:?}: {text}");
            }
        }
        assert!(input_problem_text(FinTsInputError::NotHttps, InputField::ServerAddress).contains("https://"));
    }

    #[test]
    fn a_bank_is_identified_by_its_code_or_a_german_iban() {
        assert_eq!(bank_code_of("120 300 00"), Ok("12030000".into()));
        assert_eq!(bank_code_of("DE02 1203 0000 0000 2020 51"), Ok("12030000".into()));
        assert_eq!(bank_code_of("de02120300000000202051"), Ok("12030000".into()));
        assert_eq!(bank_code_of("1203000"), Err(BankInputError::NotABankCode));
        assert_eq!(bank_code_of("DE02120300000000202052"), Err(BankInputError::Iban(IbanError::Checksum)));
        assert_eq!(bank_code_of("AT611904300234573201"), Err(BankInputError::NotGerman));
        let texts = [
            bank_input_problem_text(BankInputError::NotABankCode),
            bank_input_problem_text(BankInputError::Iban(IbanError::Checksum)),
            bank_input_problem_text(BankInputError::Iban(IbanError::InvalidCharacters)),
            bank_input_problem_text(BankInputError::NotGerman),
        ];
        for (index, text) in texts.iter().enumerate() {
            assert!(!texts[..index].contains(text), "{text}");
        }
    }

    #[test]
    fn the_summary_says_whether_the_pin_is_stored() {
        assert_ne!(pin_summary(&PinStorage::Off), pin_summary(&PinStorage::Pending));
    }

    #[test]
    fn a_failed_step_is_named() {
        assert_eq!(SetupStep::SetTanMethod.failure_heading(), "Could Not Set the TAN Method");
        assert_eq!(SetupStep::FetchAccounts.failure_heading(), "Could Not Fetch the Accounts");
        assert_eq!(SetupStep::ListTanMedia.failure_heading(), "Could Not List the TAN Media");
    }

    fn method(function: u32, name: Option<&str>) -> TanMethodInfo {
        TanMethodInfo { function, name: name.map(Into::into), medium_required: false }
    }

    fn medium(name: &str, active: bool) -> TanMediumInfo {
        TanMediumInfo { name: name.into(), active }
    }

    #[test]
    fn the_current_or_only_active_tan_medium_is_preselected() {
        let media = [medium("Alte Karte", false), medium("Handy", true)];
        assert_eq!(preselected_medium(&media, Some("Alte Karte")), Some("Alte Karte"));
        assert_eq!(preselected_medium(&media, None), Some("Handy"), "the only active one");
        assert_eq!(preselected_medium(&media, Some("Typed")), Some("Handy"));
        let two = [medium("Handy", true), medium("Tablet", true)];
        assert_eq!(preselected_medium(&two, None), None, "the user chooses");
        assert_eq!(preselected_medium(&[], None), None);
    }

    #[test]
    fn media_the_bank_wont_list_leave_the_name_to_the_user() {
        let refused = |kind| Err(BankFailure::Bank(kontofux_banking::BankError::new(kind, "x")));
        assert_eq!(tan_media_of(refused(BankErrorKind::Unsupported)).unwrap(), []);
        assert_eq!(tan_media_of(refused(BankErrorKind::Rejected)).unwrap(), []);
        assert!(tan_media_of(refused(BankErrorKind::BadCredentials)).is_err(), "a refused PIN stops");
        assert!(tan_media_of(refused(BankErrorKind::Cancelled)).is_err());
        let listed = tan_media_of(Ok(SetupResponse::TanMedia(vec![medium("Handy", true)])));
        assert_eq!(listed.unwrap(), [medium("Handy", true)]);
    }

    #[test]
    fn tan_methods_are_named_by_the_bank_or_by_number() {
        assert_eq!(tan_method_title(&method(942, Some("pushTAN 2.0"))), "pushTAN 2.0");
        assert_eq!(tan_method_title(&method(942, Some("  "))), "TAN method 942");
        assert_eq!(tan_method_title(&method(912, None)), "TAN method 912");
    }

    #[test]
    fn the_current_or_only_tan_method_is_preselected() {
        let methods = [method(942, None), method(912, None)];
        assert_eq!(preselected_method(&methods, Some(912)), Some(912));
        assert_eq!(preselected_method(&methods, Some(999)), None);
        assert_eq!(preselected_method(&methods, None), None);
        assert_eq!(preselected_method(&methods[..1], None), Some(942));
    }

    #[test]
    fn choices_follow_the_proposal() {
        let (choices, selected) = row_choices(&LinkProposal::Match(7), &[3, 7], &[]);
        assert_eq!(choices, [Choice::New, Choice::Skip, Choice::Existing(3), Choice::Existing(7)]);
        assert_eq!(choices[selected], Choice::Existing(7));

        let (choices, selected) = row_choices(&LinkProposal::New, &[3], &[]);
        assert_eq!(choices[selected], Choice::New);

        let (choices, selected) = row_choices(&LinkProposal::Ambiguous(vec![3, 7]), &[3, 7], &[]);
        assert_eq!(choices[selected], Choice::Undecided);

        // An already linked account isn't among the unlinked candidates.
        let (choices, selected) = row_choices(&LinkProposal::Linked(9), &[3], &[]);
        assert_eq!(choices.last(), Some(&Choice::Existing(9)));
        assert_eq!(choices[selected], Choice::Existing(9));
    }

    const GIRO: LinkedAt = LinkedAt { account: 4, connection: 1 };
    const COPY: LinkedAt = LinkedAt { account: 6, connection: 2 };

    #[test]
    fn an_account_kept_elsewhere_keeps_its_source_unless_switched() {
        let elsewhere = LinkProposal::LinkedElsewhere { linked: vec![GIRO], unlinked: Vec::new() };

        let (choices, selected) = row_choices(&elsewhere, &[3], &[4]);

        assert_eq!(choices, [Choice::Keep(GIRO), Choice::Switch(GIRO), Choice::Separate(4)]);
        assert_eq!(choices[selected], Choice::Keep(GIRO), "never a separate account by default");
        // Neither a new account nor any unlinked one: that would keep it twice.
        assert!(!choices.contains(&Choice::New) && !choices.contains(&Choice::Existing(3)));
        // A refused switch isn't offered.
        let (choices, _) = row_choices(&elsewhere, &[3], &[]);
        assert_eq!(choices, [Choice::Keep(GIRO), Choice::Separate(4)]);
    }

    #[test]
    fn an_account_kept_twice_or_matching_unlinked_ones_too_is_left_to_the_user() {
        let twice = LinkProposal::LinkedElsewhere { linked: vec![GIRO, COPY], unlinked: Vec::new() };
        let (choices, selected) = row_choices(&twice, &[], &[4, 6]);
        assert_eq!(
            choices,
            [Choice::Undecided, Choice::Skip, Choice::Switch(GIRO), Choice::Switch(COPY), Choice::Separate(4)]
        );
        assert_eq!(choices[selected], Choice::Undecided);

        let with_unlinked = LinkProposal::LinkedElsewhere { linked: vec![GIRO], unlinked: vec![7] };
        let (choices, selected) = row_choices(&with_unlinked, &[3, 7], &[4]);
        assert_eq!(
            choices,
            [Choice::Undecided, Choice::Keep(GIRO), Choice::Switch(GIRO), Choice::Existing(7), Choice::Separate(4)]
        );
        assert_eq!(choices[selected], Choice::Undecided);
    }

    #[test]
    fn a_card_that_may_be_one_kept_elsewhere_is_a_question() {
        let maybe = LinkProposal::MaybeLinkedElsewhere(vec![GIRO]);
        let (choices, selected) = row_choices(&maybe, &[3], &[4]);
        assert_eq!(
            choices,
            [
                Choice::Undecided,
                Choice::AnotherCard,
                Choice::Keep(GIRO),
                Choice::Switch(GIRO),
                Choice::Separate(4),
                Choice::Existing(3)
            ]
        );
        assert_eq!(choices[selected], Choice::Undecided);
    }

    #[test]
    fn kept_switched_and_separate_accounts_become_their_decisions() {
        let accounts = [account(Some("Giro"), None), account(Some("Visa"), None), account(Some("Tagesgeld"), None)];
        let start = |id: u64| {
            if id == 4 {
                SwitchStart::Continue
            } else {
                SwitchStart::From(kontofux_core::Date::new(2026, 5, 1).unwrap())
            }
        };

        let decided =
            decisions(&accounts, &[Choice::Switch(GIRO), Choice::AnotherCard, Choice::Keep(COPY)], "Bank", start)
                .unwrap();

        assert_eq!(decided[0].1, LinkDecision::Switch { account: 4, start: SwitchStart::Continue });
        assert_eq!(decided[1].1, LinkDecision::Create { group: "Bank".into(), name: "Visa".into() });
        assert_eq!(decided[2].1, LinkDecision::Skip);
        let separate = decisions(&accounts[..1], &[Choice::Separate(4)], "Bank", start).unwrap();
        assert_eq!(separate[0].1, LinkDecision::Separate { group: "Bank".into(), name: "Giro".into(), original: 4 });
        let switch_copy = decisions(&accounts[..1], &[Choice::Switch(COPY)], "Bank", start).unwrap();
        assert!(matches!(switch_copy[0].1, LinkDecision::Switch { account: 6, start: SwitchStart::From(_) }));
        // One account isn't switched twice, nor switched and linked.
        assert!(decisions(&accounts[..2], &[Choice::Switch(GIRO), Choice::Switch(GIRO)], "Bank", start).is_none());
        assert!(decisions(&accounts[..2], &[Choice::Switch(GIRO), Choice::Existing(4)], "Bank", start).is_none());
    }

    fn account(name: Option<&str>, iban: Option<&str>) -> BankAccount {
        BankAccount { name: name.map(Into::into), iban: iban.map(Into::into), ..BankAccount::default() }
    }

    #[test]
    fn decisions_need_every_account_decided_and_distinct_targets() {
        let accounts = [account(Some("Giro"), None), account(None, Some("DE02120300000000202051"))];
        let start = |_| SwitchStart::Continue;
        let decided = decisions(&accounts, &[Choice::New, Choice::Existing(4)], "Bank", start).unwrap();
        assert_eq!(decided[0].1, LinkDecision::Create { group: "Bank".into(), name: "Giro".into() });
        assert_eq!(decided[1].1, LinkDecision::Link(4));
        assert!(decisions(&accounts, &[Choice::Undecided, Choice::Skip], "Bank", start).is_none());
        assert!(decisions(&accounts, &[Choice::Existing(4), Choice::Existing(4)], "Bank", start).is_none());
        assert_eq!(decisions(&[], &[], "Bank", start), Some(vec![]));
    }

    #[test]
    fn a_new_securities_account_goes_to_investments() {
        let depot = BankAccount { account_type: Some(AccountType::Depot), ..account(Some("Depot"), None) };
        let decided =
            decisions(std::slice::from_ref(&depot), &[Choice::New], "Bank", |_| SwitchStart::Continue).unwrap();
        assert_eq!(decided[0].1, LinkDecision::Create { group: "Investments".into(), name: "Depot".into() });
        assert_eq!(new_account_group(&account(Some("Giro"), None), "Bank"), "Bank");
    }

    #[test]
    fn a_securities_account_links_only_to_one_or_to_an_account_without_transactions() {
        let unlinked = [
            (1, AccountType::Checking, true),
            (2, AccountType::Checking, false),
            (3, AccountType::Depot, false),
            (4, AccountType::Savings, true),
        ];
        let depot = BankAccount { account_type: Some(AccountType::Depot), ..BankAccount::default() };
        let giro = BankAccount { account_type: Some(AccountType::Checking), ..BankAccount::default() };
        let unknown = BankAccount::default();

        assert_eq!(link_candidates(&depot, &unlinked), [2, 3]);
        assert_eq!(link_candidates(&giro, &unlinked), [1, 2, 4], "not to a securities account");
        assert_eq!(link_candidates(&unknown, &unlinked), [1, 2, 4]);
    }

    #[test]
    fn new_accounts_are_named_after_the_bank_account() {
        assert_eq!(account_title(&account(Some("Tagesgeld"), Some("DE1"))), "Tagesgeld");
        assert_eq!(account_title(&account(None, Some("DE1"))), "DE1");
        assert_eq!(account_title(&account(None, None)), "Bank Account");
    }
}
