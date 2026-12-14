// Hades-APK — WASM entry point.
//
// Phase 0/1 milestone: load an .apk (or raw classes.dex), parse it in the
// browser, list classes/methods, and execute trivial static DEX methods with
// the subset interpreter, showing the result in the UI.
//
// Renderer note: eframe is built with the `glow` (WebGL) backend, NOT wgpu.
// Safari iOS has no WebGPU; the previous wgpu-only build failed
// WebRunner::start() and left a permanent black screen. The loading overlay
// is hidden only after start() succeeds, and startup errors are written to
// the DOM so failures are visible instead of a silent black canvas.

use eframe::egui;
use hades::apk::{sample_apk_bytes, ApkFile};
use hades::dex::{opcode_coverage, DexFile, Interpreter};
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::prelude::*;

fn set_loading(html: &str, hide: bool) {
    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        if let Some(el) = doc.get_element_by_id("hades_loading") {
            if hide {
                el.set_attribute("style", "display:none").ok();
            } else {
                el.set_inner_html(html);
            }
        }
    }
}

fn main() {
    console_error_panic_hook::set_once();
    console_log::init_with_level(log::Level::Info).ok();

    let canvas = match web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("hades_canvas"))
        .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok())
    {
        Some(c) => c,
        None => {
            set_loading("<div class=\"title\">Hades gagal start</div><div class=\"subtitle\">canvas #hades_canvas tidak ditemukan</div>", false);
            return;
        }
    };

    wasm_bindgen_futures::spawn_local(async {
        let result = eframe::WebRunner::new()
            .start(
                canvas,
                eframe::WebOptions::default(),
                Box::new(|_cc| {
                    let mut app = HadesApp::new();
                    // Milestone proof on first paint: parse the bundled sample
                    // APK and execute compute() without needing a click.
                    let bytes = sample_apk_bytes();
                    app.load_bytes("sample-calculator.apk", &bytes);
                    Ok(Box::new(app))
                }),
            )
            .await;
        match result {
            Ok(()) => set_loading("", true),
            Err(e) => {
                let msg = format!("{e:?}");
                web_sys::console::error_1(&format!("Hades start failed: {msg}").into());
                set_loading(
                    &format!(
                        "<div class=\"title\">Hades gagal start</div><div class=\"subtitle\">{}</div>",
                        msg.replace('<', "&lt;")
                    ),
                    false,
                );
            }
        }
    });
}

mod console_error_panic_hook {
    pub fn set_once() {
        std::panic::set_hook(Box::new(|info| {
            web_sys::console::error_1(&format!("Hades panic: {}", info).into());
        }));
    }
}

// ─── UI ──────────────────────────────────────────────────────────

type Inbox = Rc<RefCell<Option<(String, Vec<u8>)>>>;

struct HadesApp {
    status: String,
    apk_summary: String,
    dex: Option<DexFile>,
    log: Vec<String>,
    arg_a: String,
    arg_b: String,
    inbox: Inbox,
}

impl HadesApp {
    fn new() -> Self {
        let (n, total, pct) = opcode_coverage();
        Self {
            status: "Muat contoh APK atau pilih file .apk / classes.dex".into(),
            apk_summary: String::new(),
            dex: None,
            log: vec![format!(
                "Interpreter DEX subset: {n}/{total} opcode terimplementasi ({pct:.1}%)"
            )],
            arg_a: "20".into(),
            arg_b: "22".into(),
            inbox: Rc::new(RefCell::new(None)),
        }
    }

    fn load_bytes(&mut self, name: &str, bytes: &[u8]) {
        self.log.push(format!("Memuat {name} ({} byte)…", bytes.len()));
        // Raw DEX?
        if bytes.starts_with(b"dex\n") {
            self.apk_summary = "Raw classes.dex".into();
            self.load_dex(bytes);
            return;
        }
        match ApkFile::parse(bytes) {
            Ok(apk) => {
                self.apk_summary = apk.summary();
                self.log.push(self.apk_summary.clone());
                for e in &apk.entries {
                    self.log.push(format!(
                        "  entry {} (method {}, {} → {} byte)",
                        e.name, e.method, e.compressed_size, e.uncompressed_size
                    ));
                }
                match apk.dex_entries().first() {
                    Some(entry) => match apk.extract(entry) {
                        Ok(dex_bytes) => self.load_dex(&dex_bytes),
                        Err(e) => {
                            self.status = format!("✗ Ekstrak DEX gagal: {e}");
                            self.log.push(self.status.clone());
                        }
                    },
                    None => {
                        self.status = "✗ Tidak ada classes.dex di APK ini".into();
                        self.log.push(self.status.clone());
                    }
                }
            }
            Err(e) => {
                self.status = format!("✗ Parse APK gagal: {e}");
                self.log.push(self.status.clone());
            }
        }
    }

    fn load_dex(&mut self, bytes: &[u8]) {
        match DexFile::parse(bytes) {
            Ok(dex) => {
                self.log.push(dex.summary());
                for class in &dex.classes {
                    self.log.push(format!(
                        "class {} extends {} ({} direct, {} virtual methods)",
                        class.class,
                        class.superclass.as_deref().unwrap_or("-"),
                        class.direct_methods.len(),
                        class.virtual_methods.len()
                    ));
                    for m in class.direct_methods.iter().chain(class.virtual_methods.iter()) {
                        if let Some(mid) = dex.methods.get(m.method_idx as usize) {
                            self.log.push(format!("  method {}", mid.display()));
                        }
                    }
                }
                self.status = "✓ DEX ter-parse. Jalankan method di bawah.".into();
                self.dex = Some(dex);
                // Milestone proof: auto-run compute() if present.
                self.run_method("LCalculator;", "compute", "()I", &[]);
            }
            Err(e) => {
                self.status = format!("✗ Parse DEX gagal: {e}");
                self.log.push(self.status.clone());
            }
        }
    }

    fn run_method(&mut self, class: &str, name: &str, signature: &str, args: &[i32]) {
        let Some(dex) = &self.dex else {
            self.log.push("Belum ada DEX yang dimuat.".into());
            return;
        };
        let mut interp = Interpreter::new(dex);
        match interp.invoke_ints(class, name, signature, args) {
            Ok(v) => {
                let line = format!(
                    "▶ {class}->{name}{signature}({}) = {}  [{} langkah, {} opcode terpakai]",
                    args.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", "),
                    v.display(),
                    interp.steps,
                    interp.executed_opcodes.len()
                );
                self.status = format!("✓ {name}{signature} = {}", v.display());
                self.log.push(line);
            }
            Err(e) => {
                self.status = format!("✗ {name}{signature} gagal: {e}");
                self.log.push(self.status.clone());
            }
        }
    }

    fn open_file_picker(&self) {
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else { return };
        let Ok(el) = doc.create_element("input") else { return };
        let Ok(input) = el.dyn_into::<web_sys::HtmlInputElement>() else { return };
        input.set_attribute("type", "file").ok();
        input.set_attribute("accept", ".apk,.dex").ok();
        let inbox = self.inbox.clone();
        let input_clone = input.clone();
        let onchange = Closure::wrap(Box::new(move || {
            let Some(files) = input_clone.files() else { return };
            let Some(file) = files.get(0) else { return };
            let name = file.name();
            let Ok(reader) = web_sys::FileReader::new() else { return };
            let inbox2 = inbox.clone();
            let reader_clone = reader.clone();
            let onload = Closure::wrap(Box::new(move || {
                if let Ok(result) = reader_clone.result() {
                    let array = js_sys::Uint8Array::new(&result);
                    let mut bytes = vec![0u8; array.length() as usize];
                    array.copy_to(&mut bytes);
                    *inbox2.borrow_mut() = Some((name.clone(), bytes));
                }
            }) as Box<dyn FnMut()>);
            reader.set_onload(Some(onload.as_ref().unchecked_ref()));
            onload.forget();
            reader.read_as_array_buffer(&file).ok();
        }) as Box<dyn FnMut()>);
        input.set_onchange(Some(onchange.as_ref().unchecked_ref()));
        onchange.forget();
        input.click();
    }
}

impl eframe::App for HadesApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // File picker result?
        let picked = { self.inbox.borrow_mut().take() };
        if let Some((name, bytes)) = picked {
            self.load_bytes(&name, &bytes);
        }
        // Drag & drop
        let dropped: Vec<(String, Vec<u8>)> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.bytes.as_ref().map(|b| (f.name.clone(), b.to_vec())))
                .collect()
        });
        for (name, bytes) in dropped {
            self.load_bytes(&name, &bytes);
        }

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(8.0);
                ui.heading(
                    egui::RichText::new("🔥 Hades-APK")
                        .size(28.0)
                        .color(egui::Color32::from_rgb(99, 102, 241)),
                );
                ui.label("Android .apk → DEX interpreter di browser (Fase 0/1)");
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(&self.status)
                        .color(egui::Color32::from_rgb(161, 161, 170)),
                );
                ui.add_space(8.0);
            });
        });

        egui::TopBottomPanel::bottom("controls").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("▶ Muat Contoh APK (Calculator)").clicked() {
                    let bytes = sample_apk_bytes();
                    self.load_bytes("sample-calculator.apk", &bytes);
                }
                if ui.button("📁 Pilih .apk / .dex").clicked() {
                    self.open_file_picker();
                }
                ui.separator();
                ui.label("a:");
                ui.add(egui::TextEdit::singleline(&mut self.arg_a).desired_width(48.0));
                ui.label("b:");
                ui.add(egui::TextEdit::singleline(&mut self.arg_b).desired_width(48.0));
                let a: i32 = self.arg_a.trim().parse().unwrap_or(0);
                let b: i32 = self.arg_b.trim().parse().unwrap_or(0);
                if ui.button("add(a, b)").clicked() {
                    self.run_method("LCalculator;", "add", "(II)I", &[a, b]);
                }
                if ui.button("compute()").clicked() {
                    self.run_method("LCalculator;", "compute", "()I", &[]);
                }
                if ui.button("sumTo(a)").clicked() {
                    self.run_method("LCalculator;", "sumTo", "(I)I", &[a]);
                }
            });
            ui.label("Atau drag & drop file .apk / classes.dex ke jendela ini.");
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            if !self.apk_summary.is_empty() {
                ui.label(egui::RichText::new(&self.apk_summary).strong());
                ui.separator();
            }
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.label(
                            egui::RichText::new(line)
                                .family(egui::FontFamily::Monospace)
                                .size(12.5),
                        );
                    }
                });
        });

        // Keep polling the inbox while a file read may be in flight.
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}
