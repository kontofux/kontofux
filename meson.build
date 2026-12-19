project('kontofux', 'rust',
          version: '0.0.7',
    meson_version: '>= 1.0.0',
  default_options: [ 'warning_level=2', 'werror=false', ],
)

# The version is Cargo.toml's (workspace.package), which the programs are
# built with; meson's must be the same (meson can't take it from there).
cargo_version_line = 'version = "' + meson.project_version() + '"'
if not import('fs').read('Cargo.toml').split('\n').contains(cargo_version_line)
  error('meson.build\'s version @0@ is not the workspace version in Cargo.toml'.format(meson.project_version()))
endif

# The application id (reverse DNS of the GitHub project). Data files in
# apps/gnome/data/ are named after it; apps/gnome/src/config.rs (APP_ID) and
# the GResource prefix in apps/gnome/resources/kontofux.gresource.xml must
# match it (a unit test checks this).
application_id = 'io.github.kontofux.Kontofux'

i18n = import('i18n')
gnome = import('gnome')

# The bank helper's TLS (rustls with aws-lc, through the kontofux-fints
# library) compiles C with the system's C compiler while cargo builds it:
# checked here so a missing compiler fails at `meson setup`, clearly.
add_languages('c', native: false)

subdir('apps/gnome')
if get_option('plugins').length() > 0
  subdir('plugins')
endif
subdir('po')

gnome.post_install(
     glib_compile_schemas: true,
    gtk_update_icon_cache: true,
  update_desktop_database: true,
)
