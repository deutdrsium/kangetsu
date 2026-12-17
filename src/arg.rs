use std::{
    env,
    fs::File,
    io,
    sync::Mutex,
};

use clap::Parser;
use tracing::{
    error,
    info,
    level_filters::LevelFilter,
};
use tracing_subscriber::fmt::time::ChronoLocal;

use crate::dyn_event;

#[cfg(windows)]
// DirectComposition preserves transparent window and popover shadows with
// Vulkan. The WGL path can present those regions as opaque black.
const DEFAULT_RENDERER: &str = "vulkan";
#[cfg(not(windows))]
const DEFAULT_RENDERER: &str = "ngl";

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    /// File to write the log to. If not specified, logs will be written to
    /// stderr.
    #[clap(long, short = 'f')]
    log_file: Option<String>,

    /// Log level. Possible values are: error, warn, info, debug, trace.
    #[clap(long, short)]
    log_level: Option<String>,

    /// GSK renderer to use. Possible values are: gl, ngl, vulkan and cairo (CPU rendering).
    #[clap(long, short)]
    gsk_renderer: Option<String>,

    /// Override the Windows cache directory (default %LOCALAPPDATA%\Kangetsu\cache).
    #[clap(long)]
    xdg_cache_home: Option<String>,
}

impl Args {
    /// Build the tracing subscriber using parameters from the command line
    /// arguments
    ///
    /// ## Panics
    ///
    /// Panics if the log file cannot be opened.
    fn init_tracing_subscriber(&self) {
        let builder = tracing_subscriber::fmt().with_timer(ChronoLocal::rfc_3339());

        let builder = match self.log_level.as_deref() {
            Some("error") => builder.with_max_level(LevelFilter::ERROR),
            Some("warn") => builder.with_max_level(LevelFilter::WARN),
            Some("info") => builder.with_max_level(LevelFilter::INFO),
            Some("debug") => builder.with_max_level(LevelFilter::DEBUG),
            Some("trace") => builder.with_max_level(LevelFilter::TRACE),
            _ => builder.with_max_level(LevelFilter::INFO),
        };

        match &self.log_file {
            None => builder.with_writer(io::stderr).init(),
            Some(f) => {
                let tracing_writer = match File::create(f) {
                    Ok(f) => f,
                    Err(e) => {
                        error!("Failed to create tracing file {}", e);
                        return;
                    }
                };

                info!("Logging to file {}", f);
                builder
                    .with_ansi(false)
                    .with_writer(Mutex::new(tracing_writer))
                    .init()
            }
        }
    }

    /// Set the GSK renderer environment variable
    fn init_gsk_renderer(&self) {
        let renderer = self
            .gsk_renderer
            .clone()
            .or_else(|| env::var("GSK_RENDERER").ok())
            .unwrap_or_else(|| DEFAULT_RENDERER.to_owned());
        info!("Setting GSK_RENDERER to {renderer}");
        // Set before GTK starts. The private Win32 GTK requires DirectComposition
        // for both GPU renderers. Keep Cairo available without it for recovery.
        unsafe {
            env::set_var("GSK_RENDERER", &renderer);
            #[cfg(windows)]
            if matches!(renderer.as_str(), "gl" | "ngl" | "vulkan") {
                let mut flags = env::var_os("GDK_DEBUG").unwrap_or_default();
                if !flags.is_empty() {
                    flags.push(",");
                }
                flags.push("dcomp");
                env::set_var("GDK_DEBUG", flags);
            }
        }
    }

    fn init_glib_to_tracing(&self) {
        gtk::glib::log_set_writer_func(|level, x| {
            let domain = x
                .iter()
                .find(|&it| it.key() == "GLIB_DOMAIN")
                .and_then(|it| it.value_str());
            let Some(message) = x
                .iter()
                .find(|&it| it.key() == "MESSAGE")
                .and_then(|it| it.value_str())
            else {
                return gtk::glib::LogWriterOutput::Unhandled;
            };

            match domain {
                Some(domain) => {
                    dyn_event!(level, domain = %domain, message);
                }
                None => {
                    dyn_event!(level, message);
                }
            }
            gtk::glib::LogWriterOutput::Handled
        });

        info!("Glib logging redirected to tracing");
    }

    #[cfg(target_os = "windows")]
    fn init_config_dirs(&self) {
        let root = dirs::config_local_dir()
            .expect("Failed to get %LOCALAPPDATA%")
            .join(crate::CLIENT_ID);
        let cache = self.xdg_cache_home.as_ref().map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join("cache"));
        // Configure GLib before it caches the paths or starts worker threads.
        unsafe {
            env::set_var("XDG_CACHE_HOME", cache);
            env::set_var("XDG_CONFIG_HOME", root.join("config"));
            env::set_var("GSETTINGS_BACKEND", "keyfile");
        }
    }

    pub fn init(&self) {
        self.init_tracing_subscriber();
        self.init_gsk_renderer();
        self.init_glib_to_tracing();

        #[cfg(target_os = "windows")]
        self.init_config_dirs();

        std::panic::set_hook(Box::new(|info| {
            if let Some(s) = info.payload().downcast_ref::<&str>() {
                eprintln!("{s}");
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                eprintln!("{s}");
            }
            if let Some(loc) = info.location() {
                eprintln!("At {}:{}", loc.file(), loc.line());
            }
        }));

        info!("Args: {:?}", self);

        info!(
            "Application Version: {}, Platform: {} {}, CPU Architecture: {}",
            crate::config::version(),
            env::consts::OS,
            env::consts::FAMILY,
            env::consts::ARCH
        );
    }
}
