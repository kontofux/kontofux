project('kontofux', 'rust', 
          version: '0.1.0',
    meson_version: '>= 1.0.0',
  default_options: [ 'warning_level=2', 'werror=false', ],
)

# The application id (reverse DNS of the GitHub project). Data files in data/
# are named after it; crates/kontofux-gnome/src/config.rs (APP_ID) and the
# GResource prefix in crates/kontofux-gnome/resources/kontofux.gresource.xml
# must match it (a unit test checks this).
application_id = 'io.github.kontofux.Kontofux'

i18n = import('i18n')
gnome = import('gnome')

# The bank helper's TLS (rustls with aws-lc, through the kontofux-fints
# library) compiles C with the system's C compiler while cargo builds it:
# checked here so a missing compiler fails at `meson setup`, clearly.
add_languages('c', native: false)

subdir('data')
subdir('src')
subdir('crates/kontofux-gnome')
subdir('po')

gnome.post_install(
     glib_compile_schemas: true,
    gtk_update_icon_cache: true,
  update_desktop_database: true,
)
