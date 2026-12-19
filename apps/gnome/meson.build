subdir('data')

cargo_bin  = find_program('cargo')
cargo_opt  = [ '--manifest-path', meson.project_source_root() / 'Cargo.toml' ]
cargo_opt += [ '--target-dir', meson.project_build_root() / 'src' ]
# Build exactly the dependency versions in Cargo.lock.
cargo_opt += [ '--locked' ]
# Use the CARGO_HOME given in the environment, if any: the Flatpak build
# points it at the configuration for its vendored (offline) crates.
# Otherwise cargo's downloads stay inside the build directory.
cargo_home = run_command('sh', '-c', 'printf %s "${CARGO_HOME:-}"', check: true).stdout()
if cargo_home == ''
  cargo_home = meson.project_build_root() / 'cargo-home'
endif
cargo_env  = [ 'CARGO_HOME=' + cargo_home ]
# Install locations for src/config.rs, which reads them at compile time
# with option_env!(). (The version is Cargo.toml's.)
bank_helper_name = 'kontofux-bank-helper'
plugin_host_name = 'kontofux-plugin-host'
login_window_name = 'kontofux-login-window'
cargo_env += [
  'KONTOFUX_LOCALEDIR=' + get_option('prefix') / get_option('localedir'),
  'KONTOFUX_PKGDATADIR=' + get_option('prefix') / get_option('datadir') / meson.project_name(),
  'KONTOFUX_BANK_HELPER=' + get_option('prefix') / get_option('libexecdir') / bank_helper_name,
]
# Plugin support (meson option `plugin_host`): the plugin host, installed
# to libexecdir, and the directory of the build's own plugins. Without it
# the host isn't built and the app runs no plugin (its connections' data
# stays).
plugin_host = get_option('plugin_host').allowed()
# The plugin developer's runner is never part of the app: it is built only
# to pack the build's own plugins (meson option `plugins`, plugins/meson.build).
plugin_dev_name = 'kontofux-plugin-dev'
cargo_opt += [ '--exclude', plugin_dev_name ]
if plugin_host
  cargo_env += [
    'KONTOFUX_PLUGIN_HOST=' + get_option('prefix') / get_option('libexecdir') / plugin_host_name,
    'KONTOFUX_PLUGINS_DIR=' + get_option('prefix') / get_option('libdir') / meson.project_name() / 'plugins',
  ]
else
  cargo_opt += [ '--exclude', plugin_host_name ]
endif
# Plugin extensions (the Flatpak's extension point): only with the host,
# and only an absolute directory.
plugin_extensions_dir = get_option('plugin_extensions_dir')
if plugin_extensions_dir != ''
  if not plugin_host
    error('-Dplugin_extensions_dir needs -Dplugin_host=enabled')
  endif
  if not plugin_extensions_dir.startswith('/')
    error('-Dplugin_extensions_dir must be an absolute directory, not @0@'.format(plugin_extensions_dir))
  endif
  cargo_env += [ 'KONTOFUX_PLUGIN_EXTENSIONS_DIR=' + plugin_extensions_dir ]
endif
# The sign-in window of website plugins (meson option `login_window`,
# only with the plugin host): installed to libexecdir. It links WebKitGTK,
# which the app itself never does.
# `auto` builds it where the WebKitGTK 6.0 development files are found.
login_window = false
if plugin_host
  webkit = dependency('webkitgtk-6.0', version: '>= 2.42',
                      required: get_option('login_window'),
                      not_found_message: 'the sign-in window needs the WebKitGTK 6.0 development files (or -Dlogin_window=disabled)')
  login_window = webkit.found()
endif
if login_window
  cargo_env += [
    'KONTOFUX_LOGIN_WINDOW=' + get_option('prefix') / get_option('libexecdir') / login_window_name,
  ]
else
  cargo_opt += [ '--exclude', login_window_name ]
endif

# Cargo's debug profile only for meson's `debug` build type (the default of
# a plain `meson setup`, for development); every other build type
# (`release`, `debugoptimized`, and `plain`, which distribution packaging
# passes) gets the optimised release profile of Cargo.toml.
if get_option('buildtype') == 'debug'
  rust_target = 'debug'
else
  cargo_opt += [ '--release' ]
  rust_target = 'release'
endif

# Builds the whole workspace (`--workspace`: without it cargo builds only
# Cargo.toml's `default-members`, the portable crates): the app (installed
# to bindir) and the bank helper, which the app starts for online banking
# (installed to libexecdir, where the app expects it: KONTOFUX_BANK_HELPER
# above).
cargo_outputs = [meson.project_name(), bank_helper_name]
cargo_install_dirs = [get_option('bindir'), get_option('libexecdir')]
cargo_copy = [
  '&&', 'cp', 'src' / rust_target / meson.project_name(), '@OUTPUT0@',
  '&&', 'cp', 'src' / rust_target / bank_helper_name, '@OUTPUT1@',
]
if plugin_host
  cargo_outputs += [plugin_host_name]
  cargo_install_dirs += [get_option('libexecdir')]
  cargo_copy += ['&&', 'cp', 'src' / rust_target / plugin_host_name, '@OUTPUT2@']
endif
if login_window
  cargo_copy += ['&&', 'cp', 'src' / rust_target / login_window_name, '@OUTPUT@0@@'.format(cargo_outputs.length())]
  cargo_outputs += [login_window_name]
  cargo_install_dirs += [get_option('libexecdir')]
endif
cargo_build = custom_target(
  'cargo-build',
  build_by_default: true,
  build_always_stale: true,
  output: cargo_outputs,
  console: true,
  install: true,
  install_dir: cargo_install_dirs,
  command: [
    'env', cargo_env,
    cargo_bin, 'build', '--workspace',
    cargo_opt,
  ] + cargo_copy,
)

test(
  'cargo-test',
  cargo_bin,
  args: [ 'test', '--workspace' ] + cargo_opt,
  env: cargo_env,
  timeout: 300,
  suite: 'cargo',
)

pkgdatadir = get_option('prefix') / get_option('datadir') / meson.project_name()

gnome.compile_resources('kontofux',
  'resources/kontofux.gresource.xml',
  source_dir: 'resources',
  gresource_bundle: true,
  install: true,
  install_dir: pkgdatadir,
)

# The font IBANs are shown in (src/iban_font.rs), with its licence, which
# has to come with every copy of it.
install_data(
  meson.project_source_root() / 'assets/fonts/KontofuxIBAN-Regular.ttf',
  meson.project_source_root() / 'assets/fonts/KontofuxIBAN-LICENSE.txt',
  install_dir: pkgdatadir / 'fonts',
)
