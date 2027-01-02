/* shell.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank operation needs from the shell (the GNOME app, a later
//! native app): asking the user its questions, showing its progress, and
//! telling the user what came of it. The driver (`super::driver`) decides
//! what is asked and shown, and when; the shell only presents it with its
//! toolkit's dialogs and returns the answers.
//!
//! Everything here is called on the UI thread. Arguments are owned; secrets
//! come back only as the wiped [`Answer::Secret`]; answers arrive as
//! futures, so a shell may keep its dialogs open as long as it likes.
//! Everything shown comes from the bank or the banking backend and is
//! untrusted: a shell shows it as plain text only.

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use kontofux_banking::protocol::PromptId;
use kontofux_banking::{Answer, Prompt, Severity};

use super::driver::ProgressCancel;
use super::BankMessage;
use crate::bank_progress::{BeforeOrder, CancelWarning};
use crate::bank_prompts::{OrderContext, PinContext, RememberOffer};
use crate::host::LocalFuture;
use crate::sign_in_window::{AccessibilityChannel, ScreenReading, SignInCommand, SignInTrust};

/// The user's reply to a [`Question`], once they gave it.
pub type Answering = Pin<Box<dyn Future<Output = Reply>>>;

/// What [`BankShell::screen_reading`] found out, once it did.
pub type ScreenReadingFuture = Pin<Box<dyn Future<Output = ScreenReading>>>;

/// How [`BankShell::sign_in_window`] starts the window, once it is ready
/// to; why not, if it can't.
pub type SignInWindowFuture = Pin<Box<dyn Future<Output = Result<SignInCommand, String>>>>;

/// The shell's side of bank operations; see the module documentation.
pub trait BankShell {
    /// Asks `question`, the operation's question `id`, in a dialog and
    /// resolves with the reply. If nobody can be asked (no window is
    /// open), the reply is [`Reply::declined`] at once. The dialog closes
    /// when the user answers or when [`Self::withdraw`] says so.
    fn ask(&self, id: PromptId, question: Question) -> Answering;

    /// The question `id` became moot (the backend closed it, or the
    /// operation is over): close its dialog, whose [`Self::ask`] then
    /// resolves with a decline. An unknown `id` is ignored.
    fn withdraw(&self, id: PromptId);

    /// A progress dialog for an operation, or for a series of them; not
    /// shown until [`ProgressView::present`]. When the user asks to cancel
    /// from it (after confirming first if `warning` says so), it shows
    /// [`ProgressView::set_cancelling`] and calls [`ProgressCancel::cancel`].
    fn progress_view(&self, warning: CancelWarning, cancel: ProgressCancel) -> Rc<dyn ProgressView>;

    /// Tells the user `notice`, presented at once (before this returns).
    /// The driver waits for the future only for the notices after an
    /// operation ([`BankNotice::BankMessages`],
    /// [`BankNotice::StoredPinRejected`]): it resolves once the user has
    /// closed the notice, and until then the progress of a series stays
    /// below it. For the others the future is dropped, so a shell may
    /// resolve it at once (a toast, or an alert nothing needs to wait for).
    fn tell(&self, notice: BankNotice) -> LocalFuture;

    /// An operation and its helper have ended: what waited for that (a
    /// window that is closing) may go on.
    fn operation_finished(&self);

    /// How to start the sign-in window of a website plugin
    /// (`kontofux-login-window`, see [`crate::sign_in_window`]) trusting
    /// `trust`: natively inside its sandbox
    /// (`kontofux_sandbox::login_window`). The bank service starts it with
    /// its standard channels as the protocol (one request, one answer) and
    /// nothing else of the app. `accessibility` is how the window reaches
    /// screen readers (see
    /// [`crate::sign_in_window::accessibility_channel`]): the shell uses a
    /// socket only if it is one, and for
    /// [`AccessibilityChannel::ThroughProxy`] starts the filtering proxy
    /// (the command's [`crate::sign_in_window::Companion`]) and gives the
    /// window only the proxy's socket; if it can't, the window has none.
    /// Resolves within a few seconds; why not, if this shell has no sign-in
    /// window here.
    fn sign_in_window(&self, trust: SignInTrust, accessibility: Option<AccessibilityChannel>) -> SignInWindowFuture;

    /// Whether the app runs in the Flatpak, else whether the desktop's
    /// screen reader is on and, only then, the accessibility bus's address
    /// as the app has it (looked up on the app's own connections, never
    /// handed to the window) and the session bus's: asked each time a
    /// sign-in window starts. Off where the shell can't tell; it resolves
    /// within a few seconds.
    fn screen_reading(&self) -> ScreenReadingFuture;
}

/// A question of a bank operation, with what the app itself knows about
/// it: the shell words the dialog from this, never from the helper alone.
#[derive(Debug, Clone)]
pub struct Question {
    /// What the backend asks.
    pub prompt: Prompt,
    /// The order the operation sends, as the app built it: what a TAN,
    /// approval or payee warning dialog restates.
    /// `None` too while [`Question::before_order`].
    pub order: Option<OrderContext>,
    /// The bank asks for the login, or before it lets the backend read the list
    /// the order is compared with; the order comes after that, with its own TAN
    /// if the bank wants one. The dialog says so
    /// (`bank_prompts::before_order_hint`).
    pub before_order: Option<BeforeOrder>,
    /// Whose PIN a PIN dialog asks for: the operation's connection, as the
    /// app knows it.
    pub pin: Option<PinContext>,
    /// "Remember PIN" is offered with this PIN prompt (only ever with a
    /// [`Prompt::Secret`] of the operation's own login).
    pub remember: Option<RememberOffer>,
    /// What the operation was doing when it asked, as the app names it
    /// (e.g. "Fetching statements for Giro"): what a TAN or approval is
    /// for. `None` where it didn't say.
    pub step: Option<String>,
    /// For a plugin's [`Prompt::OpenLink`]: the address to open, from the
    /// plugin's approval (never from the plugin).
    pub link: Option<String>,
}

/// The user's reply to a [`Question`].
#[derive(Debug)]
pub struct Reply {
    pub answer: Answer,
    /// "Remember PIN" was checked (only meaningful where it was offered).
    pub remember: bool,
}

impl Reply {
    /// The question was declined (cancelled, closed, or nobody to ask).
    pub fn declined() -> Self {
        Reply { answer: Answer::Cancel, remember: false }
    }
}

/// The shell's progress dialog of an operation or a series; see
/// [`BankShell::progress_view`]. When it shows is decided by the driver
/// (`ProgressGate`): never on top of a question or notice.
pub trait ProgressView {
    /// Shows the dialog (on the window the user works in).
    fn present(&self);

    /// Closes the dialog for good, with any question it asked itself.
    fn close(&self);

    /// Another operation of a series starts in this dialog: shown as
    /// running again, cancelled with `warning`'s confirmation. The log
    /// stays.
    fn begin_run(&self, warning: CancelWarning);

    /// Names the operation of a series that runs, or nothing.
    fn set_subtitle(&self, text: Option<String>);

    /// Says what the operation is doing now, e.g. "Fetching transactions
    /// for Giro"; `None`: the default status. Ignored once cancelling.
    fn set_status(&self, text: Option<String>);

    /// Shows that cancelling was requested; Cancel can't be used again.
    fn set_cancelling(&self);

    /// Adds a line to the dialog's log: the bank's text as it is, or the
    /// backend's report worded in the user's language.
    fn add_line(&self, severity: Severity, text: String);
}

/// Where a series shows its progress instead of a dialog (see
/// `ProgressScope::inline`): the backend's reports, worded (not the bank's
/// own log lines).
pub trait InlineStatus {
    fn show(&self, text: String);
}

impl<F: Fn(String)> InlineStatus for F {
    fn show(&self, text: String) {
        self(text)
    }
}

/// What a bank operation tells the user apart from its questions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BankNotice {
    /// Online banking runs with reduced protection on this system (told
    /// once per run, without alarm; see the troubleshooting information).
    ReducedProtection,
    /// The bank's messages of an operation (worded by
    /// `bank_messages_texts`), shown when it is over.
    BankMessages(Vec<BankMessage>),
    /// The bank rejected the stored PIN, which has been deleted (shown
    /// when the operation is over).
    StoredPinRejected,
    /// The sign-in page of the plugin `plugin` lacked a field its manifest
    /// declares: the plugin is out of date (shown when the operation is
    /// over; see `crate::sign_in_window::page_changed_texts`).
    SignInPageChanged { plugin: String },
    /// The backend's record settled payment orders: `executed_despite`
    /// were recorded as not executed but the bank accepted them (the user
    /// may have sent them again), `accepted` had an unknown outcome.
    PaymentsReconciled { executed_despite: u32, accepted: u32 },
}
