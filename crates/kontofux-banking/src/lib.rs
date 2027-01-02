/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Backend-neutral online banking for Kontofux.
//!
//! Kontofux talks to banks through a *banking backend* (an adapter crate
//! implementing [`BankBackend`]) that runs in a separate helper process.
//! This crate is everything both sides share, and nothing backend-specific:
//!
//! - [`BankBackend`]: the interface a backend implements, with neutral data
//!   types ([`types`]) and Kontofux's own user-interaction model
//!   ([`Prompt`], [`Answer`], [`Event`]), driven through an [`Operation`].
//! - The protocol between app and helper ([`protocol`], [`framing`]):
//!   length-prefixed postcard frames after a version handshake, strictly
//!   validated on both sides ([`Validate`]).
//! - The service loop ([`service::serve`]) that runs a backend behind the
//!   protocol (in the helper), and the client-side session logic
//!   ([`client::ClientSession`]) the app drives from its main loop.
//! - Log forwarding from the helper to the app ([`log_forward`]) and the
//!   rules for text the app shows ([`display`]).
//!
//! It knows Kontofux's value types (`kontofux-model`) but not the database:
//! the bank helper links this crate, and what the app does with the
//! database (sync, payments, statements, remembered PINs) is in
//! `kontofux-banking-app`.
//!
//! See docs/architecture.md ("Bank helper process", "How to replace the
//! banking backend").

#![forbid(unsafe_code)]

pub mod backend;
pub mod child_log;
pub mod client;
pub mod display;
pub mod error;
pub mod framing;
pub mod held;
pub mod hhd;
pub mod image;
pub mod import;
pub mod instant;
pub mod log_forward;
pub mod operation;
pub mod orders;
pub mod plugin;
pub mod prompt;
pub mod protocol;
pub mod sandbox;
pub mod secret;
pub mod service;
pub mod sign_in;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod types;
pub mod validate;

pub use backend::BankBackend;
pub use error::{BankError, BankErrorKind, RequestProblem};
pub use held::{AccountHeldOrders, HeldListing, HeldOrdersBatch, HeldOrdersFetch, SyncHeldOrders, TrustedPayees};
pub use image::ImageFormat;
pub use import::{
    DateOrder, Dialect, DialectCandidate, EncodingSource, FileContent, ImportFileKind, ReadHints, TableRead, TableRow,
};
pub use instant::{InstantAnswer, InstantOrder, InstantOutcome};
pub use operation::{Approval, Interaction, Interrupted, Operation, WaitEnd};
pub use orders::{
    FieldConversion, InstantStatus, OrderField, OrderKind, OrderRequest, OrderResult, OrderSummary, PaymentKind,
    PaymentOutcome, PaymentRequest, PreparedOrder, StandingOrderRequest,
};
pub use prompt::{
    Answer, CredentialPrompt, DecoupledPrompt, Event, LeftOut, LinkPrompt, PayeeCheck, PayeeVerificationPrompt,
    Progress, Prompt, SecretPrompt, Severity, SignInAnswer, SignInPrompt, TanChallenge, TanPrompt,
};
pub use protocol::{Request, Response, SetupRequest, SetupResponse, StateLogin, PROTOCOL_VERSION};
pub use secret::Secret;
pub use types::{
    AccountData, AccountFetch, AccountFetchResult, AccountRef, AccountServicesReport, AccountStatements,
    AccountStatementsResult, Balance, BankDirectoryEntry, Capabilities, ClientInfo, ComponentVersion,
    ConnectionProtocol, ConnectionRef, DateRange, FetchRequest, FetchedData, FileFormat, ImportFileRequest,
    ImportedAccount, ImportedFile, LoginInfo, LoginReport, LoginStatus, RemoteAccount, RemoteTransaction, Statement,
    StatementsRequest, SupportedOperations, SupportedTanKinds, SyncStatements, SyncStatementsResult, TanMediumInfo,
    TanMethodInfo,
};
pub use validate::{Validate, ValidationError};
