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
cargo_env += [
  'KONTOFUX_LOCALEDIR=' + get_option('prefix') / get_option('localedir'),
  'KONTOFUX_PKGDATADIR=' + get_option('prefix') / get_option('datadir') / meson.project_name(),
  'KONTOFUX_BANK_HELPER=' + get_option('prefix') / get_option('libexecdir') / bank_helper_name,
]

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
cargo_build = custom_target(
  'cargo-build',
  build_by_default: true,
  build_always_stale: true,
  output: [meson.project_name(), bank_helper_name],
  console: true,
  install: true,
  install_dir: [get_option('bindir'), get_option('libexecdir')],
  command: [
    'env', cargo_env,
    cargo_bin, 'build', '--workspace',
    cargo_opt,
    '&&', 'cp', 'src' / rust_target / meson.project_name(), '@OUTPUT0@',
    '&&', 'cp', 'src' / rust_target / bank_helper_name, '@OUTPUT1@',
  ]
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
