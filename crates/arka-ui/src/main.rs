// On Windows release builds the GUI owns the process: no extra console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// Production code must not panic on unwrap/expect; tests keep the ergonomic version.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod ansi;
mod app;
mod chat_filter;
mod forms;
mod i18n;
mod sftp_panel;
mod shortcuts;
mod terminal;
mod theme;
mod tmux;

use arka_infrastructure::builder::StartupTrace;
use eframe::egui;

fn main() -> eframe::Result {
    // Opt-in phase timings (`ARKA_STARTUP_TRACE=1`). Disabled by default: the
    // trace only writes to stderr when the variable is set and never changes
    // startup order or behavior.
    let mut trace = StartupTrace::from_env();
    let runtime = match arka_infrastructure::bootstrap() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("No se pudo iniciar Arka: {error}");
            std::process::exit(1);
        }
    };
    trace.mark("runtime");

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([1000.0, 640.0])
            .with_title("Arka Terminal"),
        ..Default::default()
    };

    eframe::run_native(
        "arka-terminal",
        native_options,
        Box::new(move |cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            let app = app::ArkaApp::new(cc, runtime);
            trace.mark("ui-app");
            if trace.is_enabled() {
                // Only wrap under the trace so the normal path stays untouched.
                Ok(Box::new(FirstFrameTrace::new(app, trace)) as Box<dyn eframe::App>)
            } else {
                Ok(Box::new(app) as Box<dyn eframe::App>)
            }
        }),
    )
}

/// Reports when the first UI pass starts. It is only built when
/// `ARKA_STARTUP_TRACE` is set; the untraced path boxes `ArkaApp` directly.
struct FirstFrameTrace {
    inner: app::ArkaApp,
    trace: StartupTrace,
    first_frame: bool,
}

impl FirstFrameTrace {
    fn new(inner: app::ArkaApp, trace: StartupTrace) -> Self {
        Self { inner, trace, first_frame: true }
    }
}

impl eframe::App for FirstFrameTrace {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.inner.clear_color(visuals)
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.first_frame {
            self.first_frame = false;
            self.trace.mark("first-frame");
        }
        self.inner.ui(ui, frame);
    }
}
