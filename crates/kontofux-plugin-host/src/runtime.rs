/* runtime.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugin runtime: wasmtime with the plugin world and the host's WASI
//! subset, and nothing else.
//!
//! Loading compiles the component (Cranelift), finds the released world of
//! the plugin interface it is built for ([`crate::world`]), which must be
//! the one its manifest names, and checks its other imports by name and
//! version against the WASI the host provides ([`check_component`]),
//! before anything of it runs. Each call into the plugin gets a fresh
//! instance in a fresh store, with
//!
//! - its memories, tables and instances bounded ([`RuntimeLimits`]); a
//!   memory that would grow beyond the limit traps;
//! - a deadline on the plugin's own computing time (wall time minus the
//!   time the host spends in blocking imports for it), enforced by epoch
//!   interruption: a ticker thread advances the engine's epoch every
//!   [`EPOCH_TICK`], and the store checks the plugin's time at each one;
//! - a bounded stack.
//!
//! No compilation cache, no profiling, no debugging support: the host
//! writes nothing and loads no machine code it didn't compile itself.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kontofux_banking::log_forward::LogFilter;
use kontofux_banking::plugin::{PluginApi, PluginCode, PluginGrant, PromptBudget};
use kontofux_banking::{BankError, BankErrorKind, Operation};
use kontofux_model::{Date, PluginId, PluginVersion, SignerId};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, UpdateDeadline};

use crate::bindings::plugin::{Plugin, PluginPre};
use crate::bindings::wasi::WasiSubset;
use crate::egress::{self, Destination, Egress, Resolve};
use crate::redact::Redactor;
use crate::state::{CallClock, CallRules, HostState, Limiter, LineBuffer, PluginLog, Stop};
use crate::world::{self, Fit, WORLDS};

/// How often the ticker advances the engine's epoch: how soon a plugin
/// over its time is stopped.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);

/// The bounds of one call into a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeLimits {
    /// Memory of all its linear memories together.
    pub memory: usize,
    /// Its own computing time.
    pub time: Duration,
    /// The whole operation, but for the time the user takes to answer.
    pub operation: Duration,
    /// Its stack.
    pub stack: usize,
    pub instances: usize,
    pub tables: usize,
    pub table_elements: usize,
    pub memories: usize,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            memory: 256 << 20,
            time: Duration::from_secs(60),
            operation: Duration::from_secs(600),
            stack: 1 << 20,
            instances: 32,
            tables: 32,
            table_elements: 1 << 20,
            memories: 8,
        }
    }
}

/// What the host gives every call besides the request.
pub struct HostConfig {
    pub limits: RuntimeLimits,
    pub http: egress::Limits,
    /// Where requests that reach the service go.
    pub destination: Destination,
    /// Looks up the granted host names.
    pub resolver: Box<dyn Fn() -> Box<dyn Resolve>>,
    pub today: Date,
    pub locale: String,
    /// The user's `KONTOFUX_LOG`, for the plugin's log.
    pub log_filter: LogFilter,
    /// The developer's runner's replay or recording ([`egress::Tap`]);
    /// always `None` in the plugin host.
    pub tap: Option<Arc<dyn egress::Tap>>,
    /// What becomes of an extra left out ([`crate::extras`]): logged in the
    /// plugin host, an error in the developer's runner.
    pub extras: crate::extras::LeftOut,
}

/// Who the loaded plugin is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginInfo {
    pub plugin: PluginId,
    pub signer: SignerId,
    pub version: PluginVersion,
    pub grant: PluginGrant,
}

/// Advances the engine's epoch until dropped.
struct Ticker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Ticker {
    fn start(engine: Engine) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("plugin-epoch".into())
            .spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    std::thread::sleep(EPOCH_TICK);
                    engine.increment_epoch();
                }
            })
            .map_err(|e| format!("can't start the epoch ticker: {e}"))?;
        Ok(Self { stop, thread: Some(thread) })
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A loaded plugin, ready to be called.
pub struct PluginRuntime {
    engine: Engine,
    pre: PluginPre<HostState>,
    /// Its world, and the optional exports it has.
    fit: Fit<'static>,
    info: PluginInfo,
    config: HostConfig,
    epoch: Instant,
    _ticker: Ticker,
}

/// The released world `component` is built for, or why it can't be run:
/// a world the host doesn't run, or an import the host doesn't provide.
/// Its manifest says the code is built for `api`, and only exactly that
/// world runs: checked first, so a plugin of a later world whose manifest
/// names an earlier one is refused for what it is.
pub fn check_component(engine: &Engine, component: &Component, api: PluginApi) -> Result<Fit<'static>, String> {
    let kind = component.component_type();
    let imports: Vec<&str> = kind.imports(engine).map(|(name, _)| name).collect();
    let exports: Vec<&str> = kind.exports(engine).map(|(name, _)| name).collect();
    let (named, parts) = world::named_version(&imports, &exports).map_err(|error| error.to_string())?;
    if parts != (api.major, api.minor, 0) {
        return Err(format!("the plugin is built for the plugin interface {named}, but its manifest says {api}"));
    }
    let fit = world::fit(WORLDS, &imports, &exports).map_err(|error| error.to_string())?;
    let plugin_interface =
        |name: &str| name.starts_with(world::PACKAGE) && name[world::PACKAGE.len()..].starts_with('/');
    for name in imports {
        if !plugin_interface(name) && !crate::wasi::is_provided(name) {
            let shown: String = name.chars().take(128).collect();
            return Err(format!("the plugin imports {shown:?}, which plugins can't use"));
        }
    }
    Ok(fit)
}

/// The released-world version `code` (a component) names, for a plugin
/// author's tools: compiled, never run.
pub fn built_for(code: &[u8]) -> Result<PluginApi, String> {
    let engine = engine(&RuntimeLimits::default())?;
    let component = Component::new(&engine, code).map_err(|e| format!("not a plugin component: {e}"))?;
    let kind = component.component_type();
    let imports: Vec<&str> = kind.imports(&engine).map(|(name, _)| name).collect();
    let exports: Vec<&str> = kind.exports(&engine).map(|(name, _)| name).collect();
    let (named, (major, minor, patch)) = world::named_version(&imports, &exports).map_err(|error| error.to_string())?;
    if patch != 0 {
        return Err(format!("the plugin names the plugin interface {named}, which isn't a released world"));
    }
    Ok(PluginApi { major, minor })
}

/// The engine every plugin runs on.
fn engine(limits: &RuntimeLimits) -> Result<Engine, String> {
    let mut config = Config::new();
    config.epoch_interruption(true);
    config.max_wasm_stack(limits.stack);
    config.wasm_component_model(true);
    Engine::new(&config).map_err(|e| format!("can't set up the plugin runtime: {e}"))
}

impl PluginRuntime {
    /// Compiles `code` and checks it can run here (see the module docs).
    pub fn load(code: PluginCode, config: HostConfig) -> Result<Self, String> {
        let engine = engine(&config.limits)?;
        let started = Instant::now();
        let component = Component::new(&engine, &code.code).map_err(|e| format!("not a plugin component: {e}"))?;
        let fit = check_component(&engine, &component, code.api)?;
        // Every world of the host's major version links against its newest
        // world's bindings: a later world only adds (see `crate::world`).
        let mut linker: Linker<HostState> = Linker::new(&engine);
        WasiSubset::add_to_linker::<HostState, HasSelf<HostState>>(&mut linker, |state| state)
            .and_then(|()| Plugin::add_to_linker::<HostState, HasSelf<HostState>>(&mut linker, |state| state))
            .map_err(|e| format!("can't link the plugin interface: {e}"))?;
        let pre = linker
            .instantiate_pre(&component)
            .and_then(PluginPre::new)
            .map_err(|e| format!("the plugin doesn't fit the plugin interface: {e}"))?;
        log::debug!("plugin {} {} compiled in {:?}", code.plugin, code.version, started.elapsed());
        let ticker = Ticker::start(engine.clone())?;
        let info = PluginInfo { plugin: code.plugin, signer: code.signer, version: code.version, grant: code.grant };
        Ok(Self { engine, pre, fit, info, config, epoch: Instant::now(), _ticker: ticker })
    }

    pub fn info(&self) -> &PluginInfo {
        &self.info
    }

    /// What becomes of the plugin's extras that are left out.
    pub fn extras_left_out(&self) -> crate::extras::LeftOut {
        self.config.extras
    }

    /// The released world the plugin is built for, and the optional
    /// exports it has: call one only where [`Fit::offers`] says so.
    pub fn world(&self) -> &Fit<'static> {
        &self.fit
    }

    /// Runs `call` on a fresh instance for the operation `op`, under
    /// `rules`; `online` if the request may reach the service.
    pub fn call<R>(
        &self,
        op: &Operation,
        rules: CallRules,
        online: bool,
        call: impl FnOnce(&Plugin, &mut Store<HostState>) -> wasmtime::Result<R>,
    ) -> Result<R, BankError> {
        let limits = self.config.limits;
        let destination = if online { self.config.destination.clone() } else { Destination::Offline };
        let egress =
            Egress::new(self.info.grant.hosts.clone(), destination, (self.config.resolver)(), self.config.http)
                .map_err(|e| BankError::new(BankErrorKind::Unavailable, e))?
                .with_tap(self.config.tap.clone());
        let state = HostState {
            table: ResourceTable::new(),
            resources: 0,
            limits: Limiter::new(
                limits.memory,
                limits.table_elements,
                limits.instances,
                limits.tables,
                limits.memories,
            ),
            op: op.clone(),
            grant: self.info.grant.clone(),
            rules,
            egress,
            redactor: Redactor::default(),
            budget: PromptBudget::default(),
            log: PluginLog::new(&self.info.plugin, &self.config.log_filter),
            consent_said: false,
            secret_handed_out: false,
            clock: CallClock::new(limits.time, limits.operation),
            stop: None,
            today: self.config.today,
            locale: self.config.locale.clone(),
            stdout: LineBuffer::default(),
            stderr: LineBuffer::default(),
            epoch: self.epoch,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|mut context| {
            if context.data().clock.is_out() {
                let state = context.data_mut();
                let stop =
                    if state.clock.operation_left().is_zero() { Stop::OperationTooLong } else { Stop::OutOfTime };
                state.stop.get_or_insert(stop);
                return Err(wasmtime::Error::msg("the plugin ran out of time"));
            }
            Ok(UpdateDeadline::Continue(1))
        });
        let result = self.pre.instantiate(&mut store).and_then(|plugin| call(&plugin, &mut store));
        store.data_mut().flush_output();
        let stop = store.data().stop.or(store.data().limits.exceeded.then_some(Stop::OutOfMemory));
        result.map_err(|error| failure(stop, &error))
    }
}

/// What a trapped call means for the app: a fixed text (or wasmtime's
/// name for the trap). Nothing of the plugin's own (its function names in
/// a backtrace, say) reaches the app's error or log.
fn failure(stop: Option<Stop>, error: &wasmtime::Error) -> BankError {
    let detail = match stop {
        Some(Stop::OutOfTime) => "the plugin computed too long".to_owned(),
        Some(Stop::OperationTooLong) => "the plugin's operation took too long".to_owned(),
        Some(Stop::OutOfMemory) => "the plugin used too much memory".to_owned(),
        Some(Stop::TooManyResources) => "the plugin held too many resources".to_owned(),
        Some(Stop::Exited) => "the plugin exited".to_owned(),
        Some(Stop::Violation) => "the plugin broke the plugin interface".to_owned(),
        None => match error.downcast_ref::<wasmtime::Trap>() {
            Some(trap) => format!("the plugin stopped: {trap}"),
            None => "the plugin stopped".to_owned(),
        },
    };
    log::warn!("{detail}");
    BankError::new(BankErrorKind::Backend, detail)
}
