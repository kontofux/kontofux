/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;

/// HHD 1.4 transfer: control byte 01, start code 1049063, account number,
/// bank code and an amount with a comma (hence ASCII).
const RAW_14: &str = "039870110490631098765432100812345678041,00";
/// The same as other FinTS clients' chipTAN mechanisms encode it (e.g.
/// HBCI4Java).
const PAYLOAD_14: &str = "1784011049063F059876543210041234567844312C303019";

/// HHD 1.3 (no control bytes): start code 12345678 and one data element.
const RAW_13: &str = "018081234567806123456";
/// Its payload, with lowercase lengths (`%02x`), as some clients write it.
const PAYLOAD_13_LOWERCASE: &str = "0a04123456780312345682";

fn values(code: &FlickerCode) -> Vec<&str> {
    code.data_elements().iter().map(DataElement::value).collect()
}

fn encodings(code: &FlickerCode) -> Vec<Encoding> {
    code.data_elements().iter().map(DataElement::encoding).collect()
}

/// Replaces the half-byte at hex position `index` of `payload`.
fn with_digit(payload: &str, index: usize, digit: char) -> String {
    let mut chars: Vec<char> = payload.chars().collect();
    chars[index] = digit;
    chars.into_iter().collect()
}

// -- Encoding the bank's challenge -----------------------------------------

#[test]
fn a_hhd_14_challenge_is_encoded_like_other_clients_do() {
    let code = FlickerCode::from_challenge(RAW_14).unwrap();
    assert_eq!(code.version(), HhdVersion::V1_4);
    assert_eq!(code.control_bytes(), [0x01]);
    assert_eq!(code.start_code(), "1049063");
    assert_eq!(values(&code), ["9876543210", "12345678", "1,00"]);
    assert_eq!(encodings(&code), [Encoding::Bcd, Encoding::Bcd, Encoding::Ascii]);
    assert_eq!(code.payload(), PAYLOAD_14);
}

#[test]
fn a_hhd_13_challenge_has_no_control_bytes() {
    let code = FlickerCode::from_challenge(RAW_13).unwrap();
    assert_eq!(code.version(), HhdVersion::V1_3);
    assert!(code.control_bytes().is_empty());
    assert_eq!(code.start_code(), "12345678");
    assert_eq!(values(&code), ["123456"]);
    assert_eq!(code.payload(), PAYLOAD_13_LOWERCASE.to_uppercase());
}

#[test]
fn a_two_digit_total_length_is_accepted_too() {
    // "18" instead of "018", as some banks send it.
    let code = FlickerCode::from_challenge(&RAW_13[1..]).unwrap();
    assert_eq!(code, FlickerCode::from_challenge(RAW_13).unwrap());
}

#[test]
fn ascii_uses_the_version_specific_flag() {
    // HHD 1.3: flag 0x10 in the length byte; HHD 1.4: 0x40.
    let v13 = FlickerCode::new(Vec::new(), "1234", &["A1"]).unwrap();
    assert_eq!(v13.payload()[8..10], *"12", "{}", v13.payload());
    let v14 = FlickerCode::new(vec![0x01], "1234", &["A1"]).unwrap();
    assert_eq!(v14.payload()[10..12], *"42", "{}", v14.payload());
}

#[test]
fn odd_digit_counts_are_padded_with_f() {
    let code = FlickerCode::new(vec![0x01], "123", &["45678"]).unwrap();
    let payload = code.payload();
    // LC LS CB | 12 3F | 03 45 67 8F | checksums
    assert_eq!(&payload[..18], "098201123F0345678F", "{payload}");
    let round_trip = FlickerCode::from_payload(&payload).unwrap();
    assert_eq!(round_trip.start_code(), "123");
    assert_eq!(values(&round_trip), ["45678"]);
}

#[test]
fn empty_data_elements_are_kept() {
    let code = FlickerCode::new(vec![0x01], "12345678", &["", "1,00"]).unwrap();
    let parsed = FlickerCode::from_payload(&code.payload()).unwrap();
    assert_eq!(values(&parsed), ["", "1,00"]);
}

#[test]
fn chained_control_bytes_are_supported() {
    let code = FlickerCode::new(vec![0x81, 0x01], "1234", &[]).unwrap();
    assert_eq!(FlickerCode::from_payload(&code.payload()).unwrap().control_bytes(), [0x81, 0x01]);
    let raw = "010".to_owned() + "84" + "81" + "01" + "1234";
    assert_eq!(FlickerCode::from_challenge(&raw).unwrap(), code);
    // Every byte but the last needs bit 7, the last must not have it.
    assert_eq!(FlickerCode::new(vec![0x01, 0x01], "1234", &[]), Err(HhdError::InvalidStartCode));
    assert_eq!(FlickerCode::new(vec![0x81], "1234", &[]), Err(HhdError::InvalidStartCode));
}

// -- Parsing payloads -------------------------------------------------------

#[test]
fn payloads_decode_to_their_parts() {
    let code = FlickerCode::from_payload(PAYLOAD_14).unwrap();
    assert_eq!(code, FlickerCode::from_challenge(RAW_14).unwrap());
    assert_eq!(code.start_code(), "1049063");
    assert_eq!(values(&code), ["9876543210", "12345678", "1,00"]);
}

#[test]
fn payloads_are_read_in_either_case() {
    let lower = FlickerCode::from_payload(PAYLOAD_13_LOWERCASE).unwrap();
    let upper = FlickerCode::from_payload(&PAYLOAD_13_LOWERCASE.to_uppercase()).unwrap();
    assert_eq!(lower, upper);
    assert_eq!(lower, FlickerCode::from_challenge(RAW_13).unwrap());
}

#[test]
fn every_wrong_luhn_digit_is_detected() {
    let luhn_index = PAYLOAD_14.len() - 2;
    for digit in "023456789A".chars() {
        // Changing only the Luhn digit also breaks the XOR sum, but Luhn is
        // checked first.
        let corrupted = with_digit(PAYLOAD_14, luhn_index, digit);
        assert_eq!(FlickerCode::from_payload(&corrupted), Err(HhdError::LuhnChecksum), "{corrupted}");
    }
}

#[test]
fn every_wrong_xor_digit_is_detected() {
    let xor_index = PAYLOAD_14.len() - 1;
    for digit in "012345678ABCDEF".chars() {
        let corrupted = with_digit(PAYLOAD_14, xor_index, digit);
        assert_eq!(FlickerCode::from_payload(&corrupted), Err(HhdError::XorChecksum), "{corrupted}");
    }
}

#[test]
fn a_changed_data_digit_breaks_a_checksum() {
    // Each single-digit change inside the data is caught by one of the two
    // checksums (or makes the structure invalid).
    let data_start = 6; // after LC, LS and the control byte
    let data_end = PAYLOAD_14.len() - 2;
    for index in data_start..data_end {
        let original = PAYLOAD_14.as_bytes()[index];
        let replacement = if original == b'1' { '2' } else { '1' };
        let corrupted = with_digit(PAYLOAD_14, index, replacement);
        assert!(FlickerCode::from_payload(&corrupted).is_err(), "{corrupted} was accepted");
    }
}

#[test]
fn malformed_payloads_are_rejected_with_a_reason() {
    let cases: &[(&str, HhdError)] = &[
        ("", HhdError::Empty),
        ("178", HhdError::Truncated),
        ("17840110x9063F", HhdError::InvalidCharacter),
        ("ZZ", HhdError::InvalidCharacter),
        // LC larger / smaller than the rest.
        ("1884011049063F059876543210041234567844312C303019", HhdError::LengthMismatch),
        ("1684011049063F059876543210041234567844312C303019", HhdError::LengthMismatch),
        ("0101", HhdError::Truncated),
        // Only LC: nothing else.
        ("00", HhdError::Truncated),
        // LS announces more start code than there is.
        ("038F0119", HhdError::InvalidStartCode),
        // Start code with a hex digit (not BCD).
        ("04021A3400", HhdError::InvalidStartCode),
        // ASCII flag on the start code (HHD 1.3 LS 0x12).
        ("041212349F", HhdError::InvalidStartCode),
        // Data element with a padding F in the middle.
        ("070212340212F300", HhdError::InvalidDataElement),
        // Data element length beyond the end.
        ("06021234051200", HhdError::Truncated),
        // Unknown flag bit in a data element's length byte (HHD 1.3: 0x20).
        ("0702123421123400", HhdError::InvalidDataElement),
        // Non-printable ASCII.
        ("06021234110700", HhdError::InvalidDataElement),
    ];
    for (payload, error) in cases {
        assert_eq!(FlickerCode::from_payload(payload), Err(*error), "{payload:?}");
    }
}

#[test]
fn more_than_three_data_elements_are_refused() {
    assert_eq!(FlickerCode::new(vec![0x01], "1234", &["1", "2", "3", "4"]), Err(HhdError::TooManyDataElements));
    // A payload with four (checksums computed as for a valid code).
    let three = FlickerCode::new(vec![0x01], "1234", &["1", "2", "3"]).unwrap().payload();
    let bytes = decode_hex(&three).unwrap();
    let mut body = bytes[1..bytes.len() - 1].to_vec();
    body.extend([0x01, 0x4F]);
    let mut four = vec![(body.len() + 1) as u8];
    four.extend(&body);
    four.push(0);
    assert_eq!(FlickerCode::from_payload(&encode_hex(&four)), Err(HhdError::TooManyDataElements));
    // And in the bank's challenge.
    assert_eq!(FlickerCode::from_challenge("02084011234011012013014"), Err(HhdError::TooManyDataElements));
}

#[test]
fn overlong_parts_are_refused() {
    // HHD 1.3 lengths have four bits: at most 15 bytes.
    assert!(FlickerCode::new(Vec::new(), &"1".repeat(30), &[]).is_ok());
    assert_eq!(FlickerCode::new(Vec::new(), &"1".repeat(31), &[]), Err(HhdError::InvalidStartCode));
    assert!(FlickerCode::new(Vec::new(), "1", &[&"A".repeat(15)]).is_ok());
    assert_eq!(FlickerCode::new(Vec::new(), "1", &[&"A".repeat(16)]), Err(HhdError::InvalidDataElement));
    // HHD 1.4: six bits.
    assert!(FlickerCode::new(vec![0x01], "1", &[&"A".repeat(63)]).is_ok());
    assert_eq!(FlickerCode::new(vec![0x01], "1", &[&"A".repeat(64)]), Err(HhdError::InvalidDataElement));
    // The whole payload is limited by its one-byte length.
    let long = "A".repeat(63);
    assert_eq!(
        FlickerCode::new(vec![0x81, 0x81, 0x81, 0x01], &"1".repeat(126), &[&long, &long, &long]),
        Err(HhdError::TooLong)
    );
}

#[test]
fn invalid_parts_are_refused() {
    assert_eq!(FlickerCode::new(vec![0x01], "", &[]), Err(HhdError::InvalidStartCode));
    assert_eq!(FlickerCode::new(vec![0x01], "12a4", &[]), Err(HhdError::InvalidStartCode));
    assert_eq!(FlickerCode::new(vec![0x01], "1234", &["tab\there"]), Err(HhdError::InvalidDataElement));
    assert_eq!(FlickerCode::new(vec![0x01], "1234", &["Grüße"]), Err(HhdError::InvalidDataElement));
}

#[test]
fn malformed_challenges_are_rejected_with_a_reason() {
    let cases: &[(&str, HhdError)] = &[
        ("", HhdError::Empty),
        ("0398701104906310987654321008123456780412,00", HhdError::LengthMismatch),
        ("03987011049063109876543210081234567804", HhdError::LengthMismatch),
        ("xyz1", HhdError::InvalidCharacter),
        ("0088401123a", HhdError::InvalidStartCode),
        ("00287", HhdError::Truncated),
        ("01084011234x1", HhdError::InvalidDataElement),
        ("01184011234051", HhdError::InvalidDataElement),
        ("0128701123402€", HhdError::InvalidCharacter),
    ];
    for (challenge, error) in cases {
        assert_eq!(FlickerCode::from_challenge(challenge), Err(*error), "{challenge:?}");
    }
}

#[test]
fn codes_round_trip_through_payload_and_challenge() {
    let starts = ["1", "12", "1049063", "12345678901234567890"];
    let elements: [&[&str]; 5] =
        [&[], &["1"], &["9876543210", "12345678"], &["DE12500105170648489890", "1,00"], &["", "0", "12,34 EUR"]];
    for control in [vec![], vec![0x01], vec![0x81, 0x02]] {
        for start in starts {
            for data in elements {
                let Ok(code) = FlickerCode::new(control.clone(), start, data) else {
                    // e.g. a 22-character ASCII element in HHD 1.3
                    assert!(control.is_empty());
                    continue;
                };
                let payload = code.payload();
                assert_eq!(FlickerCode::from_payload(&payload).as_ref(), Ok(&code), "{payload}");
                assert_eq!(FlickerCode::from_payload(&payload.to_lowercase()).as_ref(), Ok(&code));

                // The bank's form of the same challenge.
                let mut raw = format!("{:02X}", start.len() as u8 | if control.is_empty() { 0 } else { 0x80 });
                raw.extend(control.iter().map(|byte| format!("{byte:02X}")));
                raw.push_str(start);
                for value in data {
                    raw.push_str(&format!("{:02}{value}", value.len()));
                }
                let raw = format!("{:03}{raw}", raw.len());
                assert_eq!(FlickerCode::from_challenge(&raw).as_ref(), Ok(&code), "{raw}");
            }
        }
    }
}

// -- Flicker frames ---------------------------------------------------------

#[test]
fn frames_start_with_the_sync_identifier_low_half_byte_first() {
    let code = FlickerCode::from_payload(PAYLOAD_14).unwrap();
    let frames = code.frames();
    let halves: Vec<u8> = frames.iter().step_by(2).map(|frame| frame.data).collect();
    // "0FFF" sent as F 0 F F, then the payload "17 84 01 …" as 7 1 4 8 1 0 …
    assert_eq!(&halves[..10], [0xF, 0x0, 0xF, 0xF, 0x7, 0x1, 0x4, 0x8, 0x1, 0x0]);
    // Two frames per half-byte for the sync, the payload bytes.
    assert_eq!(frames.len(), (2 + PAYLOAD_14.len() / 2) * 2 * 2);
}

#[test]
fn every_half_byte_is_shown_with_the_clock_on_then_off() {
    let frames = FlickerCode::from_payload(PAYLOAD_13_LOWERCASE).unwrap().frames();
    for pair in frames.chunks(2) {
        assert_eq!(pair.len(), 2);
        assert!(pair[0].clock && !pair[1].clock);
        assert_eq!(pair[0].data, pair[1].data);
        assert!(pair[0].data <= 0x0F);
    }
}

#[test]
fn bars_show_the_clock_then_bits_0_to_3() {
    assert_eq!(FlickerFrame { clock: true, data: 0x0 }.bars(), [true, false, false, false, false]);
    assert_eq!(FlickerFrame { clock: false, data: 0x1 }.bars(), [false, true, false, false, false]);
    assert_eq!(FlickerFrame { clock: false, data: 0x6 }.bars(), [false, false, true, true, false]);
    assert_eq!(FlickerFrame { clock: true, data: 0x8 }.bars(), [true, false, false, false, true]);
    assert_eq!(FlickerFrame { clock: true, data: 0xF }.bars(), [true; 5]);
}

#[test]
fn debug_output_hides_the_transaction_details() {
    let code = FlickerCode::from_payload(PAYLOAD_14).unwrap();
    let debug = format!("{code:?}");
    assert!(!debug.contains("1049063") && !debug.contains("9876543210"), "{debug}");
    assert!(debug.contains("V1_4"));
}

#[test]
fn checksum_helpers_match_the_specification() {
    // Luhn over 01 10 49 06 3F 98 76 54 32 10 12 34 56 78 31 2C 30 30 = 129 → 1.
    assert_eq!(FlickerCode::from_payload(PAYLOAD_14).unwrap().luhn_checksum(), 1);
    assert_eq!(digit_sum(18), 9);
    assert_eq!(digit_sum(30), 3);
    // 1 ^ 2 ^ 3 ^ 5
    assert_eq!(xor_checksum(&[0x12, 0x35]), 5);
    assert_eq!(decode_bcd(&[0x12, 0x3F]).as_deref(), Some("123"));
    assert_eq!(decode_bcd(&[0x1F, 0x23]), None);
    assert_eq!(decode_bcd(&[0xA1]), None);
    assert_eq!(encode_bcd("12345"), [0x12, 0x34, 0x5F]);
}
