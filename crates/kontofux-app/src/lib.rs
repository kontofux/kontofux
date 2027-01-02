/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The Kontofux application without a user interface toolkit: what every
//! Kontofux app shows and decides, whatever draws it. The GNOME app
//! (`apps/gnome`) is a shell over it: widgets, drawing and the desktop's
//! services stay there, the texts, view models, rules and the session's
//! logic live here, written once and tested without a display
//! (docs/architecture.md, "Crates").
//!
//! User-visible texts are translated through [`i18n`], with the translator
//! the app installs at start-up.

#![forbid(unsafe_code)]

pub mod account_dialog;
pub mod account_groups;
pub mod accounts;
pub mod add_button;
pub mod address_book;
pub mod amount_entry;
pub mod analysis;
pub mod application;
pub mod asked_once;
pub mod auto_lock;
pub mod backups;
pub mod bank_connections;
pub mod bank_details;
pub mod bank_facts;
pub mod bank_progress;
pub mod bank_prompts;
pub mod bank_service;
pub mod bank_setup;
pub mod bank_sync;
pub mod budget_dialog;
pub mod categories;
pub mod categories_dialog;
pub mod categorise_dialog;
pub mod category_picker;
pub mod change;
pub mod chart;
pub mod chart_pan;
pub mod consent;
pub mod data_guard;
pub mod date_row;
pub mod dates;
pub mod debit_returns;
pub mod depot_bank_details;
pub mod depot_edit;
pub mod depot_payments;
pub mod depot_rows;
pub mod detail_row;
pub mod dev_mode;
pub mod development;
pub mod exemption_orders;
pub mod flicker;
pub mod forecast_chart;
pub mod forecast_text;
pub mod held_fetching;
pub mod held_orders;
pub mod host;
pub mod i18n;
pub mod iban_rows;
pub mod iban_text;
pub mod import_dialog;
pub mod import_history;
pub mod import_profiles;
pub mod import_table;
pub mod instant_status;
pub mod lifecycle;
pub mod message;
pub mod order_review;
pub mod overview;
pub mod palette;
pub mod password_dialog;
pub mod paths;
pub mod payment_dialog;
pub mod payment_form;
pub mod payment_orders_view;
pub mod plugin_setup;
pub mod plugins;
pub mod plugins_page;
pub mod purpose_text;
pub mod recipient_picker;
pub mod recurring_dialog;
pub mod report_charts;
pub mod report_text;
pub mod reports;
pub mod row_columns;
pub mod row_list;
pub mod rule_dialog;
pub mod salary_dialog;
pub mod save_copy;
pub mod saver;
pub mod search_text;
pub mod search_warmup;
pub mod session;
pub mod settings_dialog;
pub mod sidebar_moves;
pub mod sign_in_window;
pub mod source_switch;
pub mod statement_export;
pub mod statement_fetch;
pub mod statement_import;
pub mod statement_schedule;
pub mod statements_view;
pub mod tan_image;
pub mod transaction_details;
pub mod transaction_dialog;
pub mod transaction_rows;
pub mod trusted_payees;
pub mod undo;
pub mod unlock_page;
pub mod window;
mod worker;

/// The application version: the workspace's in Cargo.toml, which every
/// crate inherits (the bank helper's too).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
