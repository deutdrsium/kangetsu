use adw::{
    prelude::*,
    subclass::prelude::*,
};
use gtk::glib;

mod imp {

    use gtk::{
        CssProvider,
        gdk::Display,
    };

    use crate::ui::SETTINGS;

    use super::*;

    #[derive(Debug, Default)]
    pub struct TsukimiApplication;

    #[glib::object_subclass]
    impl ObjectSubclass for TsukimiApplication {
        const NAME: &'static str = "TsukimiApplication";
        type Type = super::TsukimiApplication;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for TsukimiApplication {
        fn constructed(&self) {
            self.parent_constructed();
            self.load_style_sheet();

            let obj = self.obj();
            obj.set_application_id(Some(crate::APP_ID));
            obj.set_resource_base_path(Some(crate::APP_RESOURCE_PATH));

            obj.set_accels_for_action("win.about", &["<Ctrl>N"]);
        }
    }

    impl ApplicationImpl for TsukimiApplication {
        fn activate(&self) {
            self.parent_activate();

            let window = crate::Window::new(&self.obj());
            #[cfg(windows)]
            let placement = crate::window_placement::prepare(&window);
            #[cfg(not(windows))]
            window.load_window_state();
            #[cfg(windows)]
            if std::env::var_os("KANGETSU_DPI_LOG").is_some() {
                window.connect_map(|window| {
                    if let Some(renderer) = window.renderer() {
                        tracing::info!("Active GSK renderer={}", renderer.type_().name());
                    }
                    if let Some(surface) = window.surface() {
                        log_dpi(&surface);
                        surface.connect_scale_notify(log_dpi);
                    }
                });
            }
            window.present();
            #[cfg(windows)]
            {
                // Win32 overwrites pre-map positions with CW_USEDEFAULT.
                placement.restore(&window);
                window.load_window_state();
            }
        }
    }

    impl GtkApplicationImpl for TsukimiApplication {}

    impl AdwApplicationImpl for TsukimiApplication {}

    impl TsukimiApplication {
        fn load_style_sheet(&self) {
            let provider = CssProvider::new();

            let accent_color = SETTINGS.accent_color_code();

            provider.load_from_string(&format!(
                "
                :root {{
                    --accent-color:{accent_color};
                }}

                :root {{
                    --accent-bg-color:{accent_color};
                }}",
            ));

            gtk::style_context_add_provider_for_display(
                &Display::default().expect("Could not connect to a display."),
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    }
}

#[cfg(windows)]
fn log_dpi(surface: &gtk::gdk::Surface) {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;

    let dpi = unsafe { GetDpiForWindow(crate::window_placement::hwnd(surface)) };
    let settings = gtk::Settings::for_display(&surface.display());
    tracing::info!(
        "GTK {}.{}.{} GetDpiForWindow={} GDK surface scale={} gtk-xft-dpi={} gtk-font-name={}",
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
        dpi,
        surface.scale(),
        settings.gtk_xft_dpi(),
        settings.gtk_font_name().unwrap_or_default(),
    );
}

glib::wrapper! {
    pub struct TsukimiApplication(ObjectSubclass<imp::TsukimiApplication>)
        @extends gtk::gio::Application, gtk::Application, adw::Application, @implements gtk::gio::ActionGroup, gtk::gio::ActionMap;
}

impl Default for TsukimiApplication {
    fn default() -> Self {
        Self::new()
    }
}

impl TsukimiApplication {
    pub fn new() -> Self {
        glib::Object::new()
    }
}
