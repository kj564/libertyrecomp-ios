// Hades — WASM Entry Point
//
// Web UI: upload .ipa → recompile to WASM → execute in browser
//
// This is the main binary that runs in the browser via trunk build.

use eframe::egui;
use wasm_bindgen::prelude::*;

fn main() {
    console_error_panic_hook::set_once();
    console_log::init_with_level(log::Level::Info).ok();

    let canvas = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("hades_canvas"))
        .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
        .expect("canvas #hades_canvas not found");

    // Hide loading screen
    if let Some(window) = web_sys::window() {
        if let Some(doc) = window.document() {
            if let Some(loading) = doc.get_element_by_id("hades_loading") {
                loading.set_attribute("style", "display:none").ok();
            }
        }
    }

    wasm_bindgen_futures::spawn_local(async {
        eframe::WebRunner::new()
            .start(
                canvas,
                eframe::WebOptions::default(),
                Box::new(|_cc| Ok(Box::new(HadesApp::new()))),
            )
            .await
            .expect("failed to start eframe");
    });
}

mod console_error_panic_hook {
    pub fn set_once() {
        std::panic::set_hook(Box::new(|info| {
            web_sys::console::error_1(&format!("Hades panic: {}", info).into());
        }));
    }
}

// ─── Hades UI ──────────────────────────────────────────────────

struct HadesApp {
    /// Uploaded file data
    file_data: Option<Vec<u8>>,
    file_name: String,
    /// Recompile status
    status: String,
    /// Analysis report
    report: String,
    /// Is recompiling?
    recompiling: bool,
    /// Recompile result
    result: Option<hades::RecompileResult>,
}

impl HadesApp {
    fn new() -> Self {
        Self {
            file_data: None,
            file_name: String::new(),
            status: "Upload a .ipa or Mach-O binary to begin".into(),
            report: String::new(),
            recompiling: false,
            result: None,
        }
    }

    fn recompile(&mut self) {
        if let Some(data) = &self.file_data {
            self.status = "Parsing Mach-O binary…".into();
            self.recompiling = true;

            let data = data.clone();
            // (status updates are synchronous for now)

            // Run recompilation (synchronous for now)
            match hades::HybridRecompiler::from_binary(&data) {
                Ok(mut recompiler) => {
                    self.status = "Decoding ARM64 instructions…".into();
                    self.report = recompiler.analysis_report();

                    match recompiler.recompile(256) { // 256 pages = 16MB initial memory
                        Ok(result) => {
                            self.status = format!(
                                "✓ Recompiled! {} instructions → {} bytes WASM ({:.1}% coverage)",
                                result.instruction_count,
                                result.wasm_bytes.len(),
                                result.coverage.coverage_percent()
                            );
                            self.report = recompiler.analysis_report();
                            self.result = Some(result);
                        }
                        Err(e) => {
                            self.status = format!("✗ Recompile failed: {}", e);
                        }
                    }
                }
                Err(e) => {
                    self.status = format!("✗ Parse failed: {}", e);
                }
            }

            self.recompiling = false;
        }
    }
}

impl eframe::App for HadesApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Top panel — title + status
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(8.0);
                ui.heading(egui::RichText::new("🔥 Hades").size(28.0).color(egui::Color32::from_rgb(99, 102, 241)));
                ui.label("Mach-O ARM64 → WASM Static Recompiler");
                ui.add_space(4.0);
                ui.label(egui::RichText::new(&self.status).color(egui::Color32::from_rgb(161, 161, 170)));
                ui.add_space(8.0);
            });
        });

        // Bottom panel — file upload + recompile button
        egui::TopBottomPanel::bottom("controls").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("File:");
                ui.text_edit_singleline(&mut self.file_name);

                if ui.button("📁 Load Binary").clicked() {
                    // Trigger file input via JavaScript
                    if let Some(window) = web_sys::window() {
                        if let Some(doc) = window.document() {
                            let input = doc.create_element("input").unwrap();
                            input.set_attribute("type", "file").ok();
                            input.set_attribute("accept", ".ipa,.app,.dylib,.macho").ok();
                            // TODO: handle file read via JS callback
                            // For now: log that file upload is needed
                            web_sys::console::log_1(&"Hades: File upload triggered (implement via JS callback)".into());
                        }
                    }
                }

                let can_recompile = self.file_data.is_some() && !self.recompiling;
                if ui.add_enabled(can_recompile, egui::Button::new("⚡ Recompile")).clicked() {
                    self.recompile();
                }

                if let Some(result) = &self.result {
                    if ui.button("▶ Run WASM").clicked() {
                        // Instantiate the generated WASM module
                        web_sys::console::log_1(
                            &format!("Hades: Instantiating WASM module ({} bytes)", result.wasm_bytes.len()).into()
                        );
                        // TODO: WebAssembly.instantiate() with host bridge imports
                    }
                }
            });
            ui.add_space(4.0);
        });

        // Central panel — report
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.report.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(80.0);
                    ui.label(egui::RichText::new("Upload a .ipa file to begin recompilation")
                        .size(16.0)
                        .color(egui::Color32::from_rgb(100, 100, 110)));
                    ui.add_space(20.0);
                    ui.label("Supported: .ipa, .app executables, .dylib, raw Mach-O ARM64");
                    ui.add_space(10.0);
                    ui.label("Note: Encrypted (FairPlay DRM) binaries cannot be recompiled");
                });
            } else {
                // Show analysis report
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(egui::RichText::new(&self.report)
                        .family(egui::FontFamily::Monospace)
                        .size(12.0));
                });
            }
        });
    }
}
