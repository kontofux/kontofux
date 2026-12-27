/* policy.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the window lets the page do, decided from the request alone (the
//! approved manifest's login): which navigations it follows, what WebKit's
//! content filter blocks, where it fills in the form and when the user is
//! signed in. Pure; the window's GTK side only asks.

use kontofux_banking::sign_in::{https_host, is_page, on_declared_host, WindowRequest};

/// The declared hosts of a request: where the page may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub hosts: Vec<String>,
    pub login_hosts: Vec<String>,
}

impl Declared {
    pub fn of(request: &WindowRequest) -> Self {
        Declared { hosts: request.hosts.clone(), login_hosts: request.login_hosts.clone() }
    }

    /// Every declared host, the cookies' and the sign-in pages'.
    pub fn all(&self) -> impl Iterator<Item = &String> {
        self.hosts.iter().chain(&self.login_hosts)
    }

    /// Whether `url` is an https address on port 443 of a declared host.
    pub fn allows(&self, url: &str) -> bool {
        on_declared_host(url, &self.hosts, &self.login_hosts)
    }
}

/// Whether the page may navigate (a frame, the top one or another) to
/// `url`: an https address of a declared host on port 443, or an empty
/// document (`about:blank`, `about:srcdoc`, which pages use for frames).
/// Never another scheme (`http:`, `data:`, `blob:`, `file:`, `javascript:`),
/// port or host.
pub fn allows_navigation(declared: &Declared, url: &str) -> bool {
    url == "about:blank" || url == "about:srcdoc" || declared.allows(url)
}

/// Whether the top frame at `url` shows the form to fill in: the fill
/// page, on a declared host.
pub fn is_fill_page(request: &WindowRequest, url: &str) -> bool {
    Declared::of(request).allows(url) && is_page(url, &request.fill.page)
}

/// Whether the top frame at `url` means "signed in": the success address,
/// on a declared host.
pub fn is_signed_in(request: &WindowRequest, url: &str) -> bool {
    Declared::of(request).allows(url) && is_page(url, &request.success)
}

/// The address the window shows for `url`: scheme, host and path, without
/// query and fragment (which may carry tokens), at most `max` characters.
pub fn shown_address(url: &str, max: usize) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let shown: String = url[..end].chars().filter(|c| !c.is_control()).collect();
    if shown.chars().count() <= max {
        return shown;
    }
    let mut cut: String = shown.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The host of a navigation the window stopped, for its log.
pub fn stopped_host(url: &str) -> String {
    match https_host(url) {
        Some(host) => host.to_owned(),
        None => {
            let scheme = url.split(':').next().unwrap_or_default();
            format!(
                "({} address)",
                if scheme.len() <= 16 && scheme.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    scheme
                } else {
                    "unknown"
                }
            )
        }
    }
}

/// The rules of WebKit's content filter (its content-blocker JSON): every
/// load is blocked, except https on port 443 of a declared host and the
/// local `data:`, `blob:` and `about:` documents a page makes itself.
/// Host names are exact names (lowercase letters, digits, `-`, `.`), so
/// escaping their dots is all a regular expression needs.
pub fn content_filter(declared: &Declared) -> String {
    let mut rules = vec![r#"{"trigger":{"url-filter":".*"},"action":{"type":"block"}}"#.to_owned()];
    for local in ["^data:", "^blob:", "^about:"] {
        rules.push(format!(r#"{{"trigger":{{"url-filter":"{local}"}},"action":{{"type":"ignore-previous-rules"}}}}"#));
    }
    for host in declared.all() {
        let escaped = host.replace('.', "\\\\.");
        rules.push(format!(
            r#"{{"trigger":{{"url-filter":"^https://{escaped}(:443)?/"}},"action":{{"type":"ignore-previous-rules"}}}}"#
        ));
    }
    format!("[{}]", rules.join(","))
}

#[cfg(test)]
mod tests;
