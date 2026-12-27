/* world.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The released worlds of the plugin interface, and which one a component
//! is built for.
//!
//! Every released world stays as it was (`plugin-api/wit/<major>.<minor>/`,
//! its files pinned by `tests/worlds.rs`), and the host runs plugins of
//! every one of them. Within a major version a later world only adds: new
//! interfaces, new functions of the interfaces the host provides, new
//! types; it never changes a function, a record, a variant or an enum of an
//! earlier one, and never adds a function to an exported interface. So the
//! host links every
//! world of its major version against the bindings of its newest one
//! (`crate::bindings`): wasmtime matches a component's `@1.m.0` imports to
//! the host's `@1.n.0` by name and checks each function's type. It also
//! matches the other way round (a component's `@1.2.0` to a host's
//! `@1.0.0`, as far as the functions it imports exist), so the version a
//! component is built for is checked here first, and a later one than the
//! host knows is refused, never half run.
//!
//! An export a later world adds (always a new interface) is optional: a
//! plugin of an earlier world doesn't have it, and the host calls it only
//! where the component exports it ([`Fit::offers`]).

use std::fmt;

use kontofux_banking::plugin::PluginApi;

/// The package every plugin interface belongs to; an import or export
/// named `<PACKAGE>/<interface>@<version>` is one of the plugin world's.
pub const PACKAGE: &str = "kontofux:plugin";

/// A released world of the plugin interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct World {
    pub api: PluginApi,
    /// The interfaces a plugin of it may import.
    pub imports: &'static [&'static str],
    /// The interfaces every plugin of it exports.
    pub exports: &'static [&'static str],
    /// The interfaces it added to its major version's exports: a plugin may
    /// leave them out.
    pub optional_exports: &'static [&'static str],
}

/// Every released world the host runs, oldest first; the last one is the
/// host's bindings' (`kontofux_banking::plugin::PLUGIN_API`). A new world
/// is appended, never one changed or removed within a major version.
pub const WORLDS: &[World] = &[World {
    api: PluginApi { major: 1, minor: 0 },
    imports: &["types", "host", "http", "prompts"],
    exports: &["reader"],
    optional_exports: &[],
}];

/// Why a component isn't a plugin the host runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldError {
    /// It imports and exports nothing of the plugin interface.
    NotAPlugin,
    /// Its plugin interfaces are of different versions.
    Mixed,
    /// A version that isn't `major.minor.patch`.
    Malformed(String),
    /// A later world than the host knows.
    NeedsNewerKontofux(String),
    /// A world the host doesn't run: one before 1.0 (never released), or
    /// one of an earlier major version.
    NotRun(String),
    /// An interface its world doesn't have.
    Unknown(String),
    /// It lacks an export every plugin of its world has.
    Missing(&'static str),
}

impl fmt::Display for WorldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorldError::NotAPlugin => f.write_str("the component is no plugin: it has no plugin interface"),
            WorldError::Mixed => f.write_str("the plugin mixes versions of the plugin interface"),
            WorldError::Malformed(version) => write!(f, "the plugin names the plugin interface {version:?}"),
            WorldError::NeedsNewerKontofux(version) => {
                write!(f, "the plugin is built for the plugin interface {version}, which needs a newer Kontofux")
            }
            WorldError::NotRun(version) => {
                write!(f, "the plugin is built for the plugin interface {version}, which Kontofux doesn't run")
            }
            WorldError::Unknown(name) => write!(f, "the plugin uses {name:?}, which its plugin interface lacks"),
            WorldError::Missing(name) => write!(f, "the plugin doesn't export {PACKAGE}/{name}"),
        }
    }
}

/// A component's world, as [`fit`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fit<'w> {
    pub world: &'w World,
    /// The optional exports the component has.
    pub offered: Vec<&'static str>,
}

impl Fit<'_> {
    /// Whether the plugin exports the optional interface `name` (one of its
    /// world's `optional_exports`).
    pub fn offers(&self, name: &str) -> bool {
        self.offered.contains(&name)
    }
}

/// A plugin interface's name split: `kontofux:plugin/host@1.0.0` →
/// (`host`, `1.0.0`); `None` for a name of another package.
fn split(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix(PACKAGE)?.strip_prefix('/')?;
    Some(rest.split_once('@').unwrap_or((rest, "")))
}

/// `major.minor.patch`, plain decimal numbers, nothing else.
fn version(text: &str) -> Option<(u16, u16, u16)> {
    let number = |part: &str| {
        let plain =
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part == "0" || !part.starts_with('0'));
        plain.then(|| part.parse::<u16>().ok()).flatten()
    };
    let mut parts = text.split('.');
    let parsed = (number(parts.next()?)?, number(parts.next()?)?, number(parts.next()?)?);
    parts.next().is_none().then_some(parsed)
}

/// The version of the plugin interface a component with these imports and
/// exports names (as written, and its parts): one for all its plugin
/// interfaces.
pub fn named_version<'n>(imports: &[&'n str], exports: &[&'n str]) -> Result<(&'n str, (u16, u16, u16)), WorldError> {
    let mut versions = imports.iter().chain(exports).filter_map(|name| split(name)).map(|(_, version)| version);
    let Some(named) = versions.next() else {
        return Err(WorldError::NotAPlugin);
    };
    if versions.any(|other| other != named) {
        return Err(WorldError::Mixed);
    }
    let parts = version(named).ok_or_else(|| WorldError::Malformed(named.chars().take(32).collect()))?;
    Ok((named, parts))
}

/// The world of `worlds` a component with these imports and exports (all
/// of them, by name) is built for. Names of other packages (WASI) are left
/// to the caller.
pub fn fit<'w>(worlds: &'w [World], imports: &[&str], exports: &[&str]) -> Result<Fit<'w>, WorldError> {
    let imported: Vec<(&str, &str)> = imports.iter().filter_map(|name| split(name)).collect();
    let exported: Vec<(&str, &str)> = exports.iter().filter_map(|name| split(name)).collect();
    let (named, (major, minor, patch)) = named_version(imports, exports)?;
    let released = worlds.iter().find(|world| world.api == PluginApi { major, minor } && patch == 0);
    let Some(world) = released else {
        let newest = worlds.last().map_or((0, 0, 0), |world| (world.api.major, world.api.minor, 0));
        return Err(if (major, minor, patch) > newest {
            WorldError::NeedsNewerKontofux(named.to_owned())
        } else {
            WorldError::NotRun(named.to_owned())
        });
    };
    let shown = |interface: &str| format!("{PACKAGE}/{}", interface.chars().take(64).collect::<String>());
    if let Some((interface, _)) = imported.iter().find(|(interface, _)| !world.imports.contains(interface)) {
        return Err(WorldError::Unknown(shown(interface)));
    }
    let known = |interface: &&str| world.exports.contains(interface) || world.optional_exports.contains(interface);
    if let Some((interface, _)) = exported.iter().find(|(interface, _)| !known(interface)) {
        return Err(WorldError::Unknown(shown(interface)));
    }
    if let Some(missing) = world.exports.iter().find(|required| !exported.iter().any(|(name, _)| name == *required)) {
        return Err(WorldError::Missing(missing));
    }
    let offered =
        world.optional_exports.iter().copied().filter(|optional| exported.iter().any(|(name, _)| name == optional));
    Ok(Fit { world, offered: offered.collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1_0: World = World {
        api: PluginApi { major: 1, minor: 0 },
        imports: &["types", "host"],
        exports: &["reader"],
        optional_exports: &[],
    };
    /// A later world as one would look: an added import and an added,
    /// optional export.
    const V1_1: World = World {
        api: PluginApi { major: 1, minor: 1 },
        imports: &["types", "host", "documents-host"],
        exports: &["reader"],
        optional_exports: &["documents"],
    };
    const WORLDS: &[World] = &[V1_0, V1_1];

    fn names(interfaces: &[&str], version: &str) -> Vec<String> {
        interfaces.iter().map(|interface| format!("kontofux:plugin/{interface}@{version}")).collect()
    }

    fn fit_of(imports: &[String], exports: &[String]) -> Result<Fit<'static>, WorldError> {
        let imports: Vec<&str> = imports.iter().map(String::as_str).chain(["wasi:io/streams@0.2.6"]).collect();
        let exports: Vec<&str> = exports.iter().map(String::as_str).collect();
        fit(WORLDS, &imports, &exports)
    }

    #[test]
    fn each_released_world_is_found_by_its_version() {
        let fit = fit_of(&names(&["types", "host"], "1.0.0"), &names(&["reader"], "1.0.0")).unwrap();
        assert_eq!((fit.world, fit.offered.as_slice()), (&V1_0, &[][..]));
        let fit = fit_of(&names(&["host"], "1.1.0"), &names(&["reader"], "1.1.0")).unwrap();
        assert_eq!(fit.world, &V1_1, "imports are a subset of the world's");
    }

    /// An export a later world added is optional, and the host knows
    /// whether it is there.
    #[test]
    fn an_optional_export_may_be_left_out() {
        let without = fit_of(&names(&["host"], "1.1.0"), &names(&["reader"], "1.1.0")).unwrap();
        assert!(!without.offers("documents"));
        let with = fit_of(&names(&["host"], "1.1.0"), &names(&["reader", "documents"], "1.1.0")).unwrap();
        assert!(with.offers("documents"));
        assert!(!with.offers("reader"), "only optional exports are offered");
        assert_eq!(
            fit_of(&names(&["host"], "1.0.0"), &names(&["reader", "documents"], "1.0.0")),
            Err(WorldError::Unknown("kontofux:plugin/documents".into())),
            "not one of 1.0"
        );
        assert_eq!(
            fit_of(&names(&["host"], "1.1.0"), &names(&["documents"], "1.1.0")),
            Err(WorldError::Missing("reader")),
            "a required one stays required"
        );
    }

    #[test]
    fn a_later_world_needs_a_newer_kontofux() {
        for later in ["1.2.0", "2.0.0", "1.1.1", "10.0.0"] {
            let fit = fit_of(&names(&["host"], later), &names(&["reader"], later));
            assert_eq!(fit, Err(WorldError::NeedsNewerKontofux(later.into())), "{later}");
        }
        let error = WorldError::NeedsNewerKontofux("1.2.0".into());
        assert!(error.to_string().contains("needs a newer Kontofux"), "{error}");
    }

    #[test]
    fn an_unreleased_or_unknown_world_is_not_run() {
        for before in ["0.1.0", "0.9.3", "1.0.1"] {
            let fit = fit_of(&names(&["host"], before), &names(&["reader"], before));
            assert_eq!(fit, Err(WorldError::NotRun(before.into())), "{before}");
        }
        for malformed in ["", "1.0", "1.0.0.0", "1.0.0-rc.1", "01.0.0", "1.x.0"] {
            let fit = fit_of(&names(&["host"], malformed), &names(&["reader"], malformed));
            assert_eq!(fit, Err(WorldError::Malformed(malformed.into())), "{malformed:?}");
        }
    }

    #[test]
    fn one_component_is_of_one_world() {
        let mixed = fit_of(&names(&["host"], "1.0.0"), &names(&["reader"], "1.1.0"));
        assert_eq!(mixed, Err(WorldError::Mixed));
        assert_eq!(fit_of(&[], &[]), Err(WorldError::NotAPlugin), "WASI alone");
        let unknown = fit_of(&names(&["host", "files"], "1.0.0"), &names(&["reader"], "1.0.0"));
        assert_eq!(unknown, Err(WorldError::Unknown("kontofux:plugin/files".into())));
        let later_import = fit_of(&names(&["documents-host"], "1.0.0"), &names(&["reader"], "1.0.0"));
        assert_eq!(later_import, Err(WorldError::Unknown("kontofux:plugin/documents-host".into())), "a 1.1 import");
        let missing = fit_of(&names(&["host"], "1.0.0"), &[]);
        assert_eq!(missing, Err(WorldError::Missing("reader")));
        assert_eq!(split("kontofux:plugins/host@1.0.0"), None, "another package");
    }
}
