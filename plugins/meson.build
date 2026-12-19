# The build's own plugins (meson option `plugins`): each a directory of
# this workspace, built for wasm32-wasip2, packed unsigned by the plugin
# developer's runner and installed where the app looks for system plugins.
# Unsigned plugins run only in dev mode (`kontofux --dev`).
if not plugin_host
  error('the option plugins needs the plugin host (-Dplugin_host=enabled)')
endif

plugins_dir = get_option('libdir') / meson.project_name() / 'plugins'
# The runner is built like the app (same target directory and profile).
runner_opt = [
  '--manifest-path', meson.project_source_root() / 'Cargo.toml',
  '--target-dir', meson.project_build_root() / 'src',
  '--locked',
]
if rust_target == 'release'
  runner_opt += [ '--release' ]
endif
build_plugin = find_program(meson.project_source_root() / 'build-aux/build-plugin.sh')
foreach plugin : get_option('plugins')
  if not import('fs').is_file(meson.current_source_dir() / plugin / 'manifest.toml')
    error('plugins: @0@ is no in-tree plugin (a directory of plugins/ with a manifest.toml)'.format(plugin))
  endif
  custom_target(
    'plugin-' + plugin,
    build_by_default: true,
    build_always_stale: true,
    output: plugin + '.kfxplugin',
    console: true,
    install: true,
    install_dir: plugins_dir,
    command: [
      'env', cargo_env,
      build_plugin, cargo_bin, meson.project_source_root(), meson.project_build_root(), plugin, '@OUTPUT@',
      rust_target,
    ] + runner_opt,
  )
endforeach
