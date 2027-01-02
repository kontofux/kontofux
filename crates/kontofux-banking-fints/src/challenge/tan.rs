/* challenge/tan.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A TAN challenge as the app's TAN prompt.
//!
//! The library hands over the bank's text and "Challenge HHD_UC" as the
//! bank sent it. What to show is decided from the challenge's own data;
//! the method's class in the bank's parameters ([`TanPresentation`]) only
//! says whether a challenge without data is chipTAN, never its name:
//!
//! - an image in the photoTAN container ([`MatrixCode`]) is decoded here,
//!   in the helper's sandbox ([`kontofux_banking::image::decode`]): the app
//!   gets pixels and runs no image decoder;
//! - other data is chipTAN's raw challenge, re-encoded as the flicker
//!   payload ([`FlickerCode`]): the app shows the flicker code with its
//!   parts for manual entry as the alternative (a chipTAN generator either
//!   reads the code or takes the parts typed in, and the parameters don't
//!   say which one the user has);
//! - an HHD 1.3 challenge embedded in the text (`CHLGUC`) likewise;
//! - no data: chipTAN's start code is in the bank's text, typed in by hand
//!   ([`TanChallenge::ChipTanManual`]) for a chipTAN method, otherwise the
//!   text is the challenge ([`TanChallenge::Text`]);
//! - data Kontofux can't show: [`TanChallenge::Unsupported`] with the
//!   bank's text.
//!
//! The challenge data names the order: only its size is ever logged.

use kontofux_banking::hhd::FlickerCode;
use kontofux_banking::{image, Interrupted, PayeeCheck, TanChallenge, TanPrompt};
use kontofux_fints_banking::blocking::{Stepped, Store, Transport};
use kontofux_fints_banking::ops::Operation as Call;
use kontofux_fints_banking::{EmbeddedChallenge, MatrixCode, Request, Tan, TanPresentation};

use super::{payee, Failure, Session};
use crate::registration;

/// The longest TAN accepted (PINTAN "TAN", an..99).
const MAX_TAN_LEN: u32 = 99;

/// Asks for the TAN of `challenge` and resumes the call with it, or
/// cancels the challenge if the user declines or skips it.
pub(super) fn answer<T: Transport, S: Store, O: Request + Call>(
    session: &mut Session<'_, '_, T, S>,
    challenge: kontofux_fints_banking::TanChallenge<O>,
) -> Result<Stepped<O::Value, O>, Failure> {
    let payee_check = challenge.prompt().payee().map(|check| payee::with_notice(session.note_payee(check), check));
    let chiptan = session.bank.selected_tan_method().is_some_and(|method| is_chiptan(method.presentation()));
    let prompt = tan_prompt(challenge.prompt(), chiptan, session.skippable(), payee_check);
    match session.op.ask_tan(prompt) {
        Ok(secret) => {
            // The copy moves into the TAN, which erases it when dropped.
            let tan = Tan::new(secret.expose().to_owned());
            session.resume(challenge.answer(tan))
        }
        Err(declined) => session.give_up(challenge.cancel(), declined == Interrupted::Cancelled),
    }
}

/// The app's prompt for the bank's TAN `prompt`; `chiptan` if the TAN
/// method is chipTAN ([`is_chiptan`]), `skippable` if the user may skip it,
/// `payee_check` what the bank found about the payee of the order.
fn tan_prompt(
    prompt: &kontofux_fints_banking::TanPrompt,
    chiptan: bool,
    skippable: bool,
    payee_check: Option<PayeeCheck>,
) -> TanPrompt {
    let (challenge, text) = presentation(prompt.hhd_uc(), prompt.text(), chiptan);
    TanPrompt {
        text: registration::scrub(text).into_owned(),
        challenge,
        medium: prompt.medium().map(str::to_owned),
        payee_check,
        min_len: 1,
        max_len: MAX_TAN_LEN,
        numeric: false,
        skippable,
    }
}

/// How to show a challenge with `data` ("Challenge HHD_UC") and the bank's
/// `text`, and the text to show with it; `chiptan` if the method is
/// chipTAN.
fn presentation<'t>(data: Option<&[u8]>, text: &'t str, chiptan: bool) -> (TanChallenge, &'t str) {
    if let Some(data) = data {
        let challenge = match MatrixCode::decode(data) {
            Some(code) => image_challenge(code.image()),
            None => std::str::from_utf8(data).map_or(TanChallenge::Unsupported, flicker),
        };
        return (challenge, text);
    }
    match EmbeddedChallenge::split(text) {
        Some(embedded) => (flicker(embedded.data()), embedded.text()),
        None if chiptan => (TanChallenge::ChipTanManual { code: None }, text),
        None => (TanChallenge::Text, text),
    }
}

/// Whether a method of this class is chipTAN, whose start code a challenge
/// without data carries in its text.
fn is_chiptan(presentation: &TanPresentation) -> bool {
    matches!(presentation, TanPresentation::ChipTan | TanPresentation::ChipTanOptical | TanPresentation::ChipTanCoupled)
}

/// The photoTAN or QR-TAN image, decoded; the MIME type the bank states
/// is not trusted (the data says what it is).
fn image_challenge(data: &[u8]) -> TanChallenge {
    match image::decode(data) {
        Ok(decoded) => TanChallenge::Image(decoded),
        Err(error) => {
            log::warn!("TAN image refused ({} bytes): {error}", data.len());
            TanChallenge::Unsupported
        }
    }
}

/// chipTAN's raw challenge (HHD 1.3 or 1.4) as the flicker payload, shown
/// with its parts for manual entry.
fn flicker(raw: &str) -> TanChallenge {
    match FlickerCode::from_challenge(raw) {
        Ok(code) => TanChallenge::Flicker { code: code.payload() },
        Err(error) => {
            log::warn!("chipTAN challenge refused ({} bytes): {error}", raw.len());
            TanChallenge::Unsupported
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A raw HHD 1.4 challenge and its flicker payload.
    const RAW: &str = "039870110490631098765432100812345678041,00";
    const PAYLOAD: &str = "1784011049063F059876543210041234567844312C303019";

    /// `image` in the photoTAN container banks use.
    fn container(mime: &str, image: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        for part in [mime.as_bytes(), image] {
            data.extend(u16::try_from(part.len()).unwrap().to_be_bytes());
            data.extend(part);
        }
        data
    }

    #[test]
    fn chiptan_data_becomes_the_flicker_code_whatever_the_method() {
        for chiptan in [false, true] {
            let shown = presentation(Some(RAW.as_bytes()), "Bitte TAN", chiptan);
            assert_eq!(shown, (TanChallenge::Flicker { code: PAYLOAD.into() }, "Bitte TAN"));
        }
    }

    #[test]
    fn an_hhd_13_challenge_in_the_text_is_split_off() {
        let text = format!("CHLGUC{:04}{RAW}CHLGTEXT Bitte TAN eingeben", RAW.len());
        let (challenge, shown) = presentation(None, &text, false);
        assert_eq!(challenge, TanChallenge::Flicker { code: PAYLOAD.into() });
        assert_eq!(shown, "Bitte TAN eingeben");
    }

    #[test]
    fn without_data_the_text_is_the_challenge() {
        assert_eq!(presentation(None, "SMS gesendet", false), (TanChallenge::Text, "SMS gesendet"));
        let manual = presentation(None, "Startcode 1234", true);
        assert_eq!(manual, (TanChallenge::ChipTanManual { code: None }, "Startcode 1234"));
    }

    #[test]
    fn an_image_is_decoded_and_its_stated_type_ignored() {
        let png = include_bytes!("../../../kontofux-banking/tests/fixtures/tan-4x3.png");
        let (challenge, _) = presentation(Some(&container("image/jpeg", png)), "Scannen", false);
        let TanChallenge::Image(image) = challenge else { panic!("{challenge:?}") };
        assert_eq!((image.width(), image.height()), (4, 3));
    }

    #[test]
    fn data_kontofux_cant_show_is_unsupported_but_keeps_the_text() {
        let broken_image = container("image/png", b"\x89PNG\r\n\x1a\nnot really");
        for data in [broken_image.as_slice(), b"\xff\xfe binary", b"12AB not a challenge"] {
            assert_eq!(presentation(Some(data), "Text", false), (TanChallenge::Unsupported, "Text"), "{data:?}");
        }
    }

    #[test]
    fn chiptan_is_told_by_the_methods_class_not_its_name() {
        for class in [TanPresentation::ChipTan, TanPresentation::ChipTanOptical, TanPresentation::ChipTanCoupled] {
            assert!(is_chiptan(&class), "{class:?}");
        }
        let others = [
            TanPresentation::MobileTan,
            TanPresentation::App,
            TanPresentation::Decoupled,
            TanPresentation::Unclassified,
            TanPresentation::Other("HHD".into()),
        ];
        for class in others {
            assert!(!is_chiptan(&class), "{class:?}");
        }
    }
}
