pkgdatadir = get_option('prefix') / get_option('datadir') / meson.project_name()
gnome = import('gnome')

gnome.compile_resources('kontofux',
  'resources/kontofux.gresource.xml',
  source_dir: 'resources',
  gresource_bundle: true,
  install: true,
  install_dir: pkgdatadir,
)
