/* name_service.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Whether host names on this system resolve without a Unix socket.
//!
//! glibc's own DNS client needs no socket but IP ones; name service modules
//! such as nss-resolve or nscd ask a daemon through a Unix socket, and
//! treat a refused socket like a daemon that isn't running. So a process
//! that resolves host names may refuse Unix sockets unless the `hosts:` line
//! of `nsswitch.conf` has no `dns` entry a lookup still reaches when every
//! socket-based module reports itself unavailable (e.g. only nss-resolve;
//! with `resolve [!UNAVAIL=return] dns` a lookup still reaches `dns`).

use std::fs;
use std::io::Read;
use std::path::Path;

/// Bound for reading `nsswitch.conf`.
const MAX_CONFIG_LEN: u64 = 64 * 1024;

/// Whether resolving host names on this system needs Unix sockets (see the
/// module docs). Reads `/etc/nsswitch.conf`: call it before Landlock hides
/// it.
pub fn name_resolution_needs_unix_sockets() -> bool {
    !dns_reachable_without_unix_sockets(read_config(Path::new("/etc/nsswitch.conf")).as_deref())
}

/// Whether a host name lookup reaches glibc's `dns` module when every
/// module that needs a Unix socket reports itself unavailable, following
/// the `hosts:` line of `nsswitch.conf` (`None`: no such file).
fn dns_reachable_without_unix_sockets(nsswitch_conf: Option<&str>) -> bool {
    // glibc's built-in default for a missing file or line.
    const DEFAULT: &str = "dns [!UNAVAIL=return] files";
    let line = nsswitch_conf
        .into_iter()
        .flat_map(str::lines)
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .find_map(|line| line.strip_prefix("hosts:"))
        .unwrap_or(DEFAULT);
    for service in nss_services(line) {
        // What a module answers for a server's host name without sockets.
        let status = match service.name.as_str() {
            "dns" => return true,
            "files" | "myhostname" => "notfound",
            _ => "unavail",
        };
        if service.actions.iter().any(|action| action.returns_on(status)) {
            return false;
        }
    }
    false
}

/// A service of an `nsswitch.conf` line.
#[derive(Debug, PartialEq, Eq)]
struct NssService {
    name: String,
    actions: Vec<NssAction>,
}

/// `[!STATUS=action]`, lowercase.
#[derive(Debug, PartialEq, Eq)]
struct NssAction {
    negated: bool,
    status: String,
    action: String,
}

impl NssAction {
    /// Whether the lookup stops when the service answers `status`.
    fn returns_on(&self, status: &str) -> bool {
        (self.status == status) != self.negated && self.action == "return"
    }
}

/// The services of an `nsswitch.conf` line with their actions.
fn nss_services(line: &str) -> Vec<NssService> {
    let mut services: Vec<NssService> = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        if let Some(inner) = rest.strip_prefix('[') {
            let (actions, after) = inner.split_once(']').unwrap_or((inner, ""));
            let parsed = compact_actions(actions)
                .split_whitespace()
                .filter_map(|item| {
                    let (status, action) = item.split_once('=')?;
                    let (negated, status) = match status.strip_prefix('!') {
                        Some(status) => (true, status),
                        None => (false, status),
                    };
                    Some(NssAction {
                        negated,
                        status: status.to_ascii_lowercase(),
                        action: action.to_ascii_lowercase(),
                    })
                })
                .collect::<Vec<_>>();
            if let Some(service) = services.last_mut() {
                service.actions.extend(parsed);
            }
            rest = after.trim_start();
        } else {
            let end = rest.find(|c: char| c.is_whitespace() || c == '[').unwrap_or(rest.len());
            services.push(NssService { name: rest[..end].to_owned(), actions: Vec::new() });
            rest = rest[end..].trim_start();
        }
    }
    services
}

/// The actions of a bracket with the optional spaces around `=` and after
/// `!` removed, so that each action is one word: `!STATUS=action`.
fn compact_actions(actions: &str) -> String {
    let mut compact = String::with_capacity(actions.len());
    let mut space = false;
    for c in actions.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        let joined = c == '=' || compact.ends_with('=') || compact.ends_with('!');
        if space && !joined && !compact.is_empty() {
            compact.push(' ');
        }
        space = false;
        compact.push(c);
    }
    compact
}

/// A configuration file's text, at most [`MAX_CONFIG_LEN`] bytes of it.
fn read_config(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(MAX_CONFIG_LEN).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_must_stay_reachable_without_unix_sockets() {
        let reachable =
            |hosts: &str| dns_reachable_without_unix_sockets(Some(&format!("passwd: files\nhosts: {hosts}\n")));
        // Debian, Ubuntu, Fedora, Arch and the GNOME runtime defaults.
        assert!(reachable("files mdns4_minimal [NOTFOUND=return] dns"));
        assert!(reachable("files myhostname mdns4_minimal [NOTFOUND=return] mymachines dns"));
        assert!(reachable("files myhostname resolve [!UNAVAIL=return] dns"));
        assert!(reachable("mymachines resolve [!UNAVAIL=return] files myhostname dns"));
        assert!(reachable("sss files dns"));
        assert!(reachable("\tfiles\tresolve [ !UNAVAIL = return ]\tdns # comment"));
        // Without a usable fallback.
        assert!(!reachable("files myhostname resolve [!UNAVAIL=return]"));
        assert!(!reachable("resolve [UNAVAIL=return] dns"));
        assert!(!reachable("files [NOTFOUND=return] dns"));
        assert!(!reachable("files"));
        assert!(!reachable(""));
        // glibc's defaults: no file, no hosts line, a commented-out line.
        assert!(dns_reachable_without_unix_sockets(None));
        assert!(dns_reachable_without_unix_sockets(Some("passwd: files\n")));
        assert!(dns_reachable_without_unix_sockets(Some("#hosts: resolve\n")));
    }

    #[test]
    fn nss_actions_are_parsed_in_every_spelling() {
        let action =
            |negated, status: &str, action: &str| NssAction { negated, status: status.into(), action: action.into() };
        let parsed = nss_services("resolve [!UNAVAIL=return NOTFOUND = continue] dns");
        assert_eq!(
            parsed,
            [
                NssService {
                    name: "resolve".into(),
                    actions: vec![action(true, "unavail", "return"), action(false, "notfound", "continue")]
                },
                NssService { name: "dns".into(), actions: vec![] },
            ]
        );
        assert_eq!(nss_services("[NOTFOUND=return] dns").len(), 1, "an action without a service is ignored");
        assert_eq!(nss_services("files [NOTFOUND=return").len(), 1, "an unclosed bracket ends the line");
        assert_eq!(nss_services("resolve [! UNAVAIL =return]")[0].actions, [action(true, "unavail", "return")]);
    }

    #[test]
    fn this_system_is_answered_from_its_nsswitch_conf() {
        let conf = read_config(Path::new("/etc/nsswitch.conf"));
        assert_eq!(name_resolution_needs_unix_sockets(), !dns_reachable_without_unix_sockets(conf.as_deref()));
    }
}
