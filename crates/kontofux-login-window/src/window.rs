/* window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The window: a web view in an ephemeral network session whose every
//! request goes through the window's proxy, the connection's name, the
//! page's address (always shown) and Cancel.
//!
//! What it does with the page, and nothing else:
//!
//! - it follows only navigations to the declared hosts (https, port 443;
//!   `policy::allows_navigation`), opens no other windows, downloads
//!   nothing, answers every permission request with no, shows no file
//!   chooser and no context menu, never goes full screen; WebRTC and media capture are off; a
//!   content filter blocks every load but the declared hosts';
//! - on the fill page (top frame, after a load finished) it runs the fill
//!   function (`fill`) until both fields were found, once; then it drops
//!   the password, and notes whether the form page loads again (the site
//!   refused it), so the app stores a typed password only if it worked;
//! - when the top frame reaches the success address it reads the cookies,
//!   keeps those of the declared `hosts` and ends;
//! - a certificate error ends the sign-in (never "proceed anyway"), as do
//!   Cancel, closing the window and the timeout.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use kontofux_banking::sign_in::{Cookie, Cookies, WindowEnd, WindowReply, WindowRequest};
use kontofux_login_window::fill::{
    password_worked, Argument, FillArguments, Filled, Password, EDITED_HANDLER, FILL_FUNCTION, TRIES_MS, WORLD,
};
use kontofux_login_window::policy::{self, Declared};
use webkit6::prelude::*;
use webkit6::{
    NavigationPolicyDecision, NetworkProxyMode, NetworkProxySettings, NetworkSession, PolicyDecision,
    PolicyDecisionType, ResponsePolicyDecision, TLSErrorsPolicy, UserContentFilterStore, UserContentManager, WebView,
};

/// The longest address shown, in characters.
const SHOWN_ADDRESS_LEN: usize = 120;

/// One sign-in.
struct SignIn {
    /// The request, without its password.
    request: WindowRequest,
    /// The password until it was filled in (or the sign-in ended).
    password: RefCell<Password>,
    declared: Declared,
    reply: RefCell<Option<WindowReply>>,
    /// The form was filled in (once).
    filled: Cell<bool>,
    /// A password was filled in.
    password_filled: Cell<bool>,
    /// The form page finished loading again after it was filled in (the
    /// site refused what was filled in, or the user started over).
    form_again: Cell<bool>,
    /// The user edited the filled-in password (the fill function said so).
    password_edited: Cell<bool>,
    /// The fill page loaded and a field stayed missing.
    missing: Cell<bool>,
    /// Counts the top frame's loads, so a fill attempt of an earlier load
    /// stops.
    loads: Cell<u64>,
    main_loop: glib::MainLoop,
}

impl SignIn {
    fn fields_missing(&self) -> bool {
        self.missing.get() && !self.filled.get()
    }

    fn is_over(&self) -> bool {
        self.reply.borrow().is_some()
    }

    /// Ends the sign-in with `reply` (the first one counts) and wipes the
    /// password.
    fn finish(&self, reply: WindowReply) {
        if self.is_over() {
            return;
        }
        self.password.borrow_mut().wipe();
        self.reply.replace(Some(reply));
        self.main_loop.quit();
    }

    fn end(&self, end: WindowEnd) {
        self.finish(WindowReply::Ended { end, fields_missing: self.fields_missing() });
    }
}

/// Runs the window for `request` until it ends; `proxy_port` is the
/// window's proxy, `certificate` the demo page's (PEM) in dev mode.
pub fn run(
    mut request: WindowRequest,
    proxy_port: u16,
    certificate: Option<String>,
    main_loop: &glib::MainLoop,
) -> Option<WindowReply> {
    let password = RefCell::new(Password::new(request.password.take()));
    if gtk::init().is_err() {
        log::warn!("sign-in window: no display");
        return Some(WindowReply::Ended { end: WindowEnd::Unavailable, fields_missing: false });
    }
    glib::log_set_default_handler(glib::rust_log_handler);
    adw::init().ok()?;
    let declared = Declared::of(&request);
    let sign_in = Rc::new(SignIn {
        request,
        password,
        declared,
        reply: RefCell::new(None),
        filled: Cell::new(false),
        password_filled: Cell::new(false),
        form_again: Cell::new(false),
        password_edited: Cell::new(false),
        missing: Cell::new(false),
        loads: Cell::new(0),
        main_loop: main_loop.clone(),
    });

    let session = network_session(&sign_in, proxy_port, certificate.as_deref());
    let manager = UserContentManager::new();
    {
        // Only the fill function's isolated world can post here.
        manager.register_script_message_handler(EDITED_HANDLER, Some(WORLD));
        let sign_in = Rc::downgrade(&sign_in);
        manager.connect_script_message_received(Some(EDITED_HANDLER), move |_, _| {
            if let Some(sign_in) = sign_in.upgrade() {
                log::info!("sign-in window: the filled-in password was edited");
                sign_in.password_edited.set(true);
            }
        });
    }
    let view =
        WebView::builder().network_session(&session).user_content_manager(&manager).settings(&settings()).build();
    connect_policies(&sign_in, &view);
    let (window, address, banner) = build_window(&sign_in, &view);
    connect_progress(&sign_in, &view, &session, &address);
    {
        let sign_in = Rc::clone(&sign_in);
        view.connect_decide_policy(move |_, decision, kind| decide(&sign_in, &banner, decision, kind));
    }
    {
        let sign_in = Rc::downgrade(&sign_in);
        glib::timeout_add_seconds_local_once(sign_in.upgrade().map_or(1, |s| s.request.timeout_secs), move || {
            if let Some(sign_in) = sign_in.upgrade() {
                sign_in.end(WindowEnd::TimedOut);
            }
        });
    }
    if sign_in.request.shown {
        window.present();
    }
    start_loading(&sign_in, &view, &manager);
    main_loop.run();
    window.destroy();
    let reply = sign_in.reply.take();
    sign_in.password.borrow_mut().wipe();
    reply
}

/// An ephemeral session (nothing on disk) whose every request goes through
/// the window's proxy, which fails on certificate errors, downloads
/// nothing, and in dev mode trusts the demo page's certificate for the
/// declared hosts.
fn network_session(sign_in: &Rc<SignIn>, proxy_port: u16, certificate: Option<&str>) -> NetworkSession {
    let session = NetworkSession::new_ephemeral();
    let proxy = NetworkProxySettings::new(Some(&format!("http://127.0.0.1:{proxy_port}")), &[]);
    session.set_proxy_settings(NetworkProxyMode::Custom, Some(&proxy));
    session.set_tls_errors_policy(TLSErrorsPolicy::Fail);
    session.connect_download_started(|_, download| {
        log::info!("sign-in window: a download was stopped");
        download.cancel();
    });
    if let Some(pem) = certificate {
        match gio::TlsCertificate::from_pem(pem) {
            Ok(certificate) => {
                for host in sign_in.declared.all() {
                    session.allow_tls_certificate_for_host(&certificate, host);
                }
            }
            Err(e) => log::warn!("sign-in window: the demo page's certificate is unusable: {e}"),
        }
    }
    session
}

fn settings() -> webkit6::Settings {
    let settings = webkit6::Settings::new();
    settings.set_enable_webrtc(false);
    settings.set_enable_media_stream(false);
    settings.set_enable_encrypted_media(false);
    settings.set_enable_developer_extras(false);
    settings.set_javascript_can_open_windows_automatically(false);
    settings.set_allow_file_access_from_file_urls(false);
    settings.set_allow_universal_access_from_file_urls(false);
    settings.set_enable_page_cache(false);
    settings.set_enable_back_forward_navigation_gestures(false);
    settings
}

/// No permission, no file chooser, no context menu (with its "Open in New
/// Window" and "Download"); WebKit opens no other window without a
/// `create` handler. A web process that ended ends the sign-in.
fn connect_policies(sign_in: &Rc<SignIn>, view: &WebView) {
    view.connect_permission_request(|_, request| {
        request.deny();
        true
    });
    view.connect_run_file_chooser(|_, request| {
        request.cancel();
        true
    });
    view.connect_context_menu(|_, _, _| true);
    // Never full screen: the address and Cancel stay in sight.
    view.connect_enter_fullscreen(|_| true);
    {
        let sign_in = Rc::clone(sign_in);
        view.connect_load_failed_with_tls_errors(move |_, _, _, errors| {
            log::info!("sign-in window: certificate error ({errors:?}): the sign-in ends");
            sign_in.end(WindowEnd::Refused);
            true
        });
    }
    let sign_in = Rc::clone(sign_in);
    view.connect_load_failed(|_, _, url, error| {
        log::info!("sign-in window: {} didn't load: {error}", policy::shown_address(url, SHOWN_ADDRESS_LEN));
        false
    });
    view.connect_web_process_terminated(move |_, reason| {
        log::warn!("sign-in window: the web process ended ({reason:?})");
        sign_in.end(WindowEnd::Unavailable);
    });
}

/// Follows a navigation only to the declared hosts; no new windows; no
/// response WebKit can't show (a download).
fn decide(sign_in: &SignIn, banner: &adw::Banner, decision: &PolicyDecision, kind: PolicyDecisionType) -> bool {
    match kind {
        PolicyDecisionType::NavigationAction => {
            let url = decision
                .downcast_ref::<NavigationPolicyDecision>()
                .and_then(|decision| decision.navigation_action())
                .and_then(|mut action| action.request())
                .and_then(|request| request.uri())
                .map(String::from)
                .unwrap_or_default();
            if policy::allows_navigation(&sign_in.declared, &url) {
                log::debug!("sign-in window: going to {}", policy::shown_address(&url, SHOWN_ADDRESS_LEN));
                decision.use_();
            } else {
                log::info!("sign-in window: stopped a page outside the sign-in: {}", policy::stopped_host(&url));
                banner.set_revealed(true);
                decision.ignore();
            }
        }
        PolicyDecisionType::NewWindowAction => decision.ignore(),
        PolicyDecisionType::Response => {
            let shown = decision
                .downcast_ref::<ResponsePolicyDecision>()
                .is_some_and(|response| response.is_mime_type_supported());
            if shown {
                decision.use_();
            } else {
                decision.ignore();
            }
        }
        _ => decision.ignore(),
    }
    true
}

/// The window: the connection's name and the page's address in the header,
/// Cancel, the banner for a stopped page, the web view.
fn build_window(sign_in: &Rc<SignIn>, view: &WebView) -> (adw::Window, adw::WindowTitle, adw::Banner) {
    let texts = &sign_in.request.texts;
    let address = adw::WindowTitle::new(&texts.title, "");
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&address));
    let cancel = gtk::Button::with_mnemonic(&texts.cancel);
    header.pack_start(&cancel);
    let banner = adw::Banner::new(&texts.blocked);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&banner);
    view.set_vexpand(true);
    toolbar.set_content(Some(view));
    let window =
        adw::Window::builder().title(&texts.title).default_width(960).default_height(760).content(&toolbar).build();
    {
        let sign_in = Rc::clone(sign_in);
        cancel.connect_clicked(move |_| sign_in.end(WindowEnd::Cancelled));
    }
    let sign_in = Rc::clone(sign_in);
    window.connect_close_request(move |_| {
        sign_in.end(WindowEnd::Cancelled);
        glib::Propagation::Proceed
    });
    (window, address, banner)
}

/// Watches the top frame: shows its address, fills the form on the fill
/// page and ends at the success address.
fn connect_progress(sign_in: &Rc<SignIn>, view: &WebView, session: &NetworkSession, address: &adw::WindowTitle) {
    {
        let (sign_in, session, address) = (Rc::clone(sign_in), session.clone(), address.clone());
        view.connect_uri_notify(move |view| {
            let url = view.uri().map(String::from).unwrap_or_default();
            address.set_subtitle(&policy::shown_address(&url, SHOWN_ADDRESS_LEN));
            // A page that changes its address without loading (a script).
            if !view.is_loading() {
                check_success(&sign_in, &session, &url);
            }
        });
    }
    let (sign_in, session) = (Rc::clone(sign_in), session.clone());
    view.connect_load_changed(move |view, event| {
        log::debug!("sign-in window: load {event:?}");
        if event == webkit6::LoadEvent::Started {
            sign_in.loads.set(sign_in.loads.get() + 1);
        }
        if event != webkit6::LoadEvent::Finished || sign_in.is_over() {
            return;
        }
        let url = view.uri().map(String::from).unwrap_or_default();
        log::debug!("sign-in window: loaded {}", policy::shown_address(&url, SHOWN_ADDRESS_LEN));
        if check_success(&sign_in, &session, &url) {
            return;
        }
        if !policy::is_fill_page(&sign_in.request, &url) {
            return;
        }
        if sign_in.filled.get() {
            sign_in.form_again.set(true);
        } else {
            try_fill(&sign_in, view, sign_in.loads.get(), 0);
        }
    });
}

/// At the success address: reads the cookies and ends. Whether it was.
fn check_success(sign_in: &Rc<SignIn>, session: &NetworkSession, url: &str) -> bool {
    if sign_in.is_over() || !policy::is_signed_in(&sign_in.request, url) {
        return false;
    }
    let Some(manager) = session.cookie_manager() else {
        sign_in.end(WindowEnd::Unavailable);
        return true;
    };
    let sign_in = Rc::clone(sign_in);
    manager.all_cookies(None::<&gio::Cancellable>, move |result| {
        let all = match result {
            Ok(all) => all,
            Err(e) => {
                log::warn!("sign-in window: can't read the cookies: {e}");
                return sign_in.end(WindowEnd::Unavailable);
            }
        };
        let cookies = all.iter().map(cookie).collect();
        match Cookies::for_hosts(cookies, &sign_in.declared.hosts) {
            Ok(cookies) => {
                log::info!("sign-in window: signed in, {} cookies of the declared hosts", cookies.len());
                let fields_missing = sign_in.fields_missing();
                let password_worked = password_worked(
                    sign_in.password_filled.get(),
                    sign_in.form_again.get(),
                    sign_in.password_edited.get(),
                );
                sign_in.finish(WindowReply::SignedIn { cookies, fields_missing, password_worked });
            }
            Err(too_large) => {
                log::warn!("sign-in window: the session's cookies are too large ({too_large:?})");
                sign_in.end(WindowEnd::Unavailable);
            }
        }
    });
    true
}

fn cookie(cookie: &webkit6::soup::Cookie) -> Cookie {
    let text = |value: Option<glib::GString>| value.map(String::from).unwrap_or_default();
    let mut cookie = cookie.clone();
    Cookie {
        name: text(cookie.name()),
        value: text(cookie.value()),
        domain: text(cookie.domain()),
        path: text(cookie.path()),
        secure: cookie.is_secure(),
        http_only: cookie.is_http_only(),
        expires: cookie.expires().map(|expires| expires.to_unix()),
    }
}

/// Runs the fill function on the fill page, again after the next delay of
/// [`TRIES_MS`] while a field is missing, as long as the top frame is still
/// in the load `load`.
fn try_fill(sign_in: &Rc<SignIn>, view: &WebView, load: u64, attempt: usize) {
    if sign_in.is_over() || sign_in.filled.get() || sign_in.loads.get() != load {
        return;
    }
    let url = view.uri().map(String::from).unwrap_or_default();
    if !policy::is_fill_page(&sign_in.request, &url) {
        return;
    }
    let arguments = {
        let password = sign_in.password.borrow();
        let arguments = FillArguments::new(&sign_in.request, password.to_fill());
        let dictionary = glib::VariantDict::new(None);
        for (name, argument) in &arguments.arguments {
            match argument {
                Argument::Text(text) => dictionary.insert_value(name, &text.to_variant()),
                // WebKit passes numbers, strings and dictionaries only.
                Argument::Flag(flag) => dictionary.insert_value(name, &i32::from(*flag).to_variant()),
            }
        }
        dictionary.end()
    };
    let (sign_in, weak_view) = (Rc::clone(sign_in), view.downgrade());
    view.call_async_javascript_function(
        FILL_FUNCTION,
        Some(&arguments),
        Some(WORLD),
        None,
        None::<&gio::Cancellable>,
        move |result| {
            let answer = match result {
                Ok(value) => Some(value.to_str().to_string()),
                Err(e) => {
                    log::debug!("sign-in window: the fill function failed: {e}");
                    None
                }
            };
            match Filled::from_answer(answer.as_deref()) {
                Filled::Filled => {
                    log::info!("sign-in window: filled in the form");
                    sign_in.filled.set(true);
                    sign_in.password_filled.set(sign_in.password.borrow().to_fill().is_some());
                    sign_in.password.borrow_mut().wipe();
                }
                Filled::Moved => {}
                Filled::Missing => match (TRIES_MS.get(attempt), TRIES_MS.get(attempt + 1), weak_view.upgrade()) {
                    (Some(now), Some(next), Some(view)) => {
                        let wait = Duration::from_millis(next - now);
                        glib::timeout_add_local_once(wait, move || try_fill(&sign_in, &view, load, attempt + 1));
                    }
                    _ => {
                        log::warn!("sign-in window: a declared field is missing on the sign-in page");
                        sign_in.missing.set(true);
                    }
                },
            }
        },
    );
}

/// Compiles the content filter, then opens the start page; a filter that
/// can't be made ends the sign-in (nothing loads without it).
fn start_loading(sign_in: &Rc<SignIn>, view: &WebView, manager: &UserContentManager) {
    let directory = glib::user_cache_dir().join("content-filters");
    let store = UserContentFilterStore::new(&directory.to_string_lossy());
    let rules = glib::Bytes::from_owned(policy::content_filter(&sign_in.declared).into_bytes());
    let (sign_in, view, manager) = (Rc::clone(sign_in), view.clone(), manager.clone());
    store.save("kontofux-sign-in", &rules, None::<&gio::Cancellable>, move |filter| match filter {
        Ok(filter) => {
            log::debug!("sign-in window: content filter ready");
            manager.add_filter(&filter);
            view.load_uri(&sign_in.request.start);
        }
        Err(e) => {
            log::warn!("sign-in window: can't make its content filter: {e}");
            sign_in.end(WindowEnd::Unavailable);
        }
    });
}
