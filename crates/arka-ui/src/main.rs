mod ansi;
mod app;
mod chat_filter;
mod forms;
mod terminal;
mod theme;

use eframe::egui;

fn main() -> eframe::Result {
    let runtime = match arka_infrastructure::bootstrap() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("No se pudo iniciar Arka: {error}");
            std::process::exit(1);
        }
    };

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
            Ok(Box::new(app) as Box<dyn eframe::App>)
        }),
    )
}
