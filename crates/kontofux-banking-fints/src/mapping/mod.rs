/* mapping/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The library's data as the app's (docs/architecture.md, "File import"): amounts
//! and dates here, statements in [`transactions`], a statement file's
//! accounts in [`accounts`], what a bank says beyond a transaction's fields
//! in `extras`, a depot's holdings and movements in [`securities`]. Used
//! for everything the bank reports and every file read, so that the same
//! booking always maps the same way (its fingerprint included).
//!
//! What can't be represented exactly is left out, never rounded or
//! guessed: an amount with more decimals than its currency has, one beyond
//! 64 bits, a currency code that is none. What is said beyond the fields
//! keeps such amounts as the bank wrote them ([`exact`]).

pub mod accounts;
mod balance;
mod extras;
pub mod securities;
pub mod transactions;

use kontofux_banking::types::Balance;
use kontofux_fints_banking::{Amount, Date as BankDate};
use kontofux_model::extras::ExactAmount;
use kontofux_model::{Currency, Date, Decimal, Money};

pub use balance::balance_details;
pub use extras::Budget;

/// `amount` as the app's money; `None` if it can't be represented exactly.
pub fn money(amount: Amount) -> Option<Money> {
    let currency = Currency::new(amount.currency.as_str()).ok()?;
    let scale = u8::try_from(currency.exponent()).ok()?;
    let minor = amount.value.to_minor_units(scale)?;
    Some(Money::from_minor(minor, currency))
}

/// A balance of `amount` on `date`; `None` (logged, without the amount) if it
/// can't be represented exactly. It isn't counted with the skipped entries: a
/// balance is none.
pub fn app_balance(amount: Amount, date: Option<Date>) -> Option<Balance> {
    let amount = money(amount);
    if amount.is_none() {
        log::warn!("a balance can't be represented and is left out");
    }
    Some(Balance { amount: amount?, date })
}

/// `amount` as the bank wrote it, also where [`money`] can't hold it.
pub fn exact(amount: Amount) -> Option<ExactAmount> {
    Some(ExactAmount { value: decimal(amount.value)?, currency: Currency::new(amount.currency.as_str()).ok()? })
}

/// The library's decimal as the app's: the same value, scale included.
pub fn decimal(value: kontofux_fints_banking::Decimal) -> Option<Decimal> {
    Decimal::new(value.mantissa(), value.scale()).ok()
}

/// `date` as the app's date.
pub fn date(date: BankDate) -> Option<Date> {
    Date::new(i32::from(date.year()), u32::from(date.month()), u32::from(date.day()))
}

/// The app's `date` as the library's; `None` outside the years FinTS
/// dates have.
pub fn bank_date(date: Date) -> Option<BankDate> {
    let part = |value: u32| u8::try_from(value).ok();
    BankDate::new(u16::try_from(date.year()).ok()?, part(date.month())?, part(date.day())?).ok()
}

#[cfg(test)]
mod tests {
    use kontofux_fints_banking::{Currency as BankCurrency, Decimal};

    use super::*;

    fn amount(mantissa: i64, scale: u8, currency: &str) -> Amount {
        Amount::new(Decimal::new(mantissa, scale).unwrap(), BankCurrency::new(currency).unwrap())
    }

    #[test]
    fn amounts_keep_their_value_in_the_minor_unit_of_their_currency() {
        assert_eq!(money(amount(-1_250, 2, "EUR")), Some(Money::from_minor(-1_250, Currency::EUR)));
        assert_eq!(money(amount(125, 1, "EUR")), Some(Money::from_minor(1_250, Currency::EUR)));
        let yen = Currency::new("JPY").unwrap();
        assert_eq!(money(amount(500, 0, "JPY")), Some(Money::from_minor(500, yen)));
    }

    #[test]
    fn amounts_that_cant_be_represented_exactly_are_refused() {
        assert_eq!(money(amount(1_001, 3, "EUR")), None, "a tenth of a cent");
        assert_eq!(money(amount(501, 1, "JPY")), None, "yen have no minor unit");
        assert_eq!(money(amount(i64::MAX, 0, "EUR")), None, "beyond 64 bits in cents");
    }

    #[test]
    fn dates_are_the_same_day_both_ways() {
        let day = BankDate::new(2026, 2, 28).unwrap();
        assert_eq!(date(day), Date::new(2026, 2, 28));
        assert_eq!(bank_date(Date::new(2026, 2, 28).unwrap()), Some(day));
    }
}
