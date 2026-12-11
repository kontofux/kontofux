pkgdatadir = get_option('prefix') / get_option('datadir') / meson.project_name()
gnome = import('gnome')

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
  'resources/fonts/KontofuxIBAN-Regular.ttf',
  'resources/fonts/KontofuxIBAN-LICENSE.txt',
  install_dir: pkgdatadir / 'fonts',
)
