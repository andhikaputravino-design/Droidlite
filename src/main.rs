#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adb_bridge;
mod apk_parser;
mod config;
mod runtime;

use adb_bridge::AdbBridge;
use apk_parser::{parse_apk, ApkInfo};
use config::{AppConfig, ResolutionPreset, RuntimeBackend};
use eframe::egui;
use runtime::{check_whpx_availability, create_runtime, RuntimeState};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use tokio::process::Child;
use tokio::runtime::Runtime as TokioRuntime;
use tokio::sync::Mutex;

const MAX_LOG_LINES: usize = 300;

enum UiEvent {
    Log(String),
    WhpxChecked(bool, String),
    RuntimeStateChanged(RuntimeState),
    StatusMessage(String),
}

struct DroidLiteApp {
    rt: Arc<TokioRuntime>,
    cfg: AppConfig,
    apk: Option<ApkInfo>,
    runtime_state: RuntimeState,
    runtime_child: Arc<Mutex<Option<Child>>>,
    logcat_child: Arc<Mutex<Option<Child>>>,
    whpx_info: String,
    whpx_ok: Option<bool>,
    status_line: String,
    logs: VecDeque<String>,
    log_filter_text: String,
    show_settings_tab: bool,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
}

impl DroidLiteApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("Gagal membuat tokio runtime"),
        );
        let (tx, rx) = mpsc::channel();
        let cfg = AppConfig::load();

        Self {
            rt,
            cfg,
            apk: None,
            runtime_state: RuntimeState::Stopped,
            runtime_child: Arc::new(Mutex::new(None)),
            logcat_child: Arc::new(Mutex::new(None)),
            whpx_info: "Belum diperiksa — klik 'Cek WHPX'.".to_string(),
            whpx_ok: None,
            status_line: "Siap. Drag & drop file .apk ke jendela ini.".to_string(),
            logs: VecDeque::new(),
            log_filter_text: String::new(),
            show_settings_tab: false,
            tx,
            rx,
        }
    }

    fn push_log(&mut self, msg: impl Into<String>) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(msg.into());
    }

    fn load_apk_path(&mut self, path: std::path::PathBuf) {
        match parse_apk(&path) {
            Ok(info) => {
                self.push_log(format!(
                    "[APK] Loaded: {} v{} ({}) | ABI: {} | Est. RAM: {} MB",
                    info.package_name,
                    info.version_name,
                    info.version_code,
                    info.abi_summary(),
                    info.estimated_ram_mb
                ));
                if info.requires_arm_translation() && !self.cfg.enable_arm_translation {
                    self.push_log(
                        "[PERINGATAN] APK ini arm64/armeabi-only. Aktifkan libndk_translation/houdini di guest x86_64."
                            .to_string(),
                    );
                }
                self.status_line = format!("APK siap: {}", info.package_name);
                self.apk = Some(info);
            }
            Err(e) => {
                self.status_line = format!("Gagal membaca APK: {e}");
                self.push_log(format!("[ERROR] Parse APK gagal: {e}"));
            }
        }
    }

    fn trigger_check_whpx(&self) {
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let status = check_whpx_availability().await;
            let _ = tx.send(UiEvent::WhpxChecked(status.available, status.detail));
        });
    }

    fn trigger_start_runtime(&mut self) {
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let child_slot = self.runtime_child.clone();

        self.runtime_state = RuntimeState::Starting;
        self.status_line = format!("Memulai runtime {}...", cfg.backend.label());
        self.push_log(format!("[RUNTIME] Menjalankan backend {}", cfg.backend.label()));

        self.rt.spawn(async move {
            let mut backend = create_runtime(cfg.backend);
            match backend.start(&cfg) {
                Ok(child_opt) => {
                    if let Some(child) = child_opt {
                        *child_slot.lock().await = Some(child);
                    }
                    let adb = AdbBridge::new(cfg.adb_path.clone(), cfg.adb_serial());
                    if let Ok(conn_out) = adb.connect().await {
                        let _ = tx.send(UiEvent::Log(format!("[ADB] {conn_out}")));
                    }
                    let _ = adb.apply_display_preset(cfg.resolution, cfg.fps_cap).await;
                    let _ = tx.send(UiEvent::RuntimeStateChanged(RuntimeState::Running));
                    let _ = tx.send(UiEvent::StatusMessage(
                        "Runtime aktif dan terhubung ke ADB.".to_string(),
                    ));
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::Log(format!("[ERROR] Start runtime gagal: {e}")));
                    let _ = tx.send(UiEvent::RuntimeStateChanged(RuntimeState::Stopped));
                    let _ = tx.send(UiEvent::StatusMessage(format!("Gagal start: {e}")));
                }
            }
        });
    }

    fn trigger_kill_runtime(&mut self) {
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let child_slot = self.runtime_child.clone();
        let logcat_slot = self.logcat_child.clone();

        self.rt.spawn(async move {
            if let Some(mut lc) = logcat_slot.lock().await.take() {
                let _ = lc.kill().await;
            }
            let adb = AdbBridge::new(cfg.adb_path.clone(), cfg.adb_serial());
            let _ = adb.freeze_or_kill_emulator().await;
            let mut backend = create_runtime(cfg.backend);
            let _ = backend.stop(&cfg);
            if let Some(mut ch) = child_slot.lock().await.take() {
                let _ = ch.kill().await;
            }
            let _ = tx.send(UiEvent::RuntimeStateChanged(RuntimeState::Stopped));
            let _ = tx.send(UiEvent::Log(
                "[RUNTIME] Proses dimatikan. RAM host telah dibebaskan.".to_string(),
            ));
            let _ = tx.send(UiEvent::StatusMessage("Runtime dihentikan.".to_string()));
        });
    }

    fn trigger_install_and_run(&mut self) {
        let Some(apk) = self.apk.clone() else {
            self.status_line = "Pilih file .apk terlebih dahulu.".to_string();
            return;
        };
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let logcat_slot = self.logcat_child.clone();

        self.status_line = format!("Menginstal {}...", apk.package_name);
        self.push_log(format!("[ADB] Instalasi dimulai: {}", apk.file_path));

        self.rt.spawn(async move {
            let adb = AdbBridge::new(cfg.adb_path.clone(), cfg.adb_serial());
            if let Ok(out) = adb.connect().await {
                let _ = tx.send(UiEvent::Log(format!("[ADB] {out}")));
            }
            let _ = adb.apply_display_preset(cfg.resolution, cfg.fps_cap).await;

            match adb.install_apk(&apk.file_path).await {
                Ok(out) => {
                    let _ = tx.send(UiEvent::Log(format!("[ADB] Install OK: {out}")));
                    match adb
                        .launch_app(&apk.package_name, apk.launch_activity.as_deref())
                        .await
                    {
                        Ok(launch_out) => {
                            let _ = tx.send(UiEvent::Log(format!("[RUN] {launch_out}")));
                            let _ = tx.send(UiEvent::StatusMessage(format!(
                                "Berjalan: {}",
                                apk.package_name
                            )));
                        }
                        Err(e) => {
                            let _ = tx.send(UiEvent::Log(format!("[ERROR] Launch gagal: {e}")));
                        }
                    }

                    if let Some(mut old) = logcat_slot.lock().await.take() {
                        let _ = old.kill().await;
                    }
                    let (ltx, lrx) = std::sync::mpsc::channel::<String>();
                    if let Ok(child) = adb.spawn_logcat_stream(apk.package_name.clone(), ltx) {
                        *logcat_slot.lock().await = Some(child);
                        let tx_fwd = tx.clone();
                        std::thread::spawn(move || {
                            while let Ok(line) = lrx.recv() {
                                if tx_fwd.send(UiEvent::Log(line)).is_err() {
                                    break;
                                }
                            }
                        });
                    }
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::Log(format!("[ERROR] Install gagal: {e}")));
                    let _ = tx.send(UiEvent::StatusMessage(format!("Install gagal: {e}")));
                }
            }
        });
    }

    fn handle_keymapping(&self, ctx: &egui::Context) {
        if !self.cfg.keymapping_enabled || self.runtime_state != RuntimeState::Running {
            return;
        }
        let mut action: Option<(Option<(i32, i32)>, Option<u32>)> = None;
        ctx.input(|i| {
            if i.key_pressed(egui::Key::W) {
                action = Some((Some((360, 820)), None));
            } else if i.key_pressed(egui::Key::S) {
                action = Some((Some((360, 1020)), None));
            } else if i.key_pressed(egui::Key::A) {
                action = Some((Some((240, 920)), None));
            } else if i.key_pressed(egui::Key::D) {
                action = Some((Some((480, 920)), None));
            } else if i.key_pressed(egui::Key::Space) {
                action = Some((Some((540, 980)), None));
            } else if i.key_pressed(egui::Key::Escape) {
                action = Some((None, Some(4)));
            }
        });

        if let Some((tap, keycode)) = action {
            let adb = AdbBridge::new(self.cfg.adb_path.clone(), self.cfg.adb_serial());
            self.rt.spawn(async move {
                if let Some((x, y)) = tap {
                    let _ = adb.send_tap(x, y).await;
                }
                if let Some(kc) = keycode {
                    let _ = adb.send_keyevent(kc).await;
                }
            });
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let mut dirty = false;
        while let Ok(ev) = self.rx.try_recv() {
            dirty = true;
            match ev {
                UiEvent::Log(line) => self.push_log(line),
                UiEvent::WhpxChecked(ok, msg) => {
                    self.whpx_ok = Some(ok);
                    self.whpx_info = msg.clone();
                    self.push_log(format!("[WHPX] {msg}"));
                }
                UiEvent::RuntimeStateChanged(st) => self.runtime_state = st,
                UiEvent::StatusMessage(msg) => self.status_line = msg,
            }
        }
        if dirty {
            ctx.request_repaint();
        }
    }
}

impl Drop for DroidLiteApp {
    fn drop(&mut self) {
        let _ = self.cfg.save();
        if self.cfg.auto_pause_on_close && self.runtime_state == RuntimeState::Running {
            let cfg = self.cfg.clone();
            let _ = self.rt.block_on(async move {
                let adb = AdbBridge::new(cfg.adb_path.clone(), cfg.adb_serial());
                let _ = adb.freeze_or_kill_emulator().await;
            });
        }
    }
}

impl eframe::App for DroidLiteApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);
        self.handle_keymapping(ctx);

        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            if let Some(path) = file.path {
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("apk"))
                    .unwrap_or(false)
                {
                    self.load_apk_path(path);
                }
            }
        }

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("DroidLite Rust");
                ui.separator();
                ui.label(format!("Status Runtime: {}", self.runtime_state.label()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .selectable_label(self.show_settings_tab, "Pengaturan Runtime")
                        .clicked()
                    {
                        self.show_settings_tab = true;
                    }
                    if ui
                        .selectable_label(!self.show_settings_tab, "Launcher & Log")
                        .clicked()
                    {
                        self.show_settings_tab = false;
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status_line);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!(
                        "{} MB RAM • {} Core • {} FPS",
                        self.cfg.ram_mb, self.cfg.cpu_cores, self.cfg.fps_cap
                    ));
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            if self.show_settings_tab {
                self.render_settings(ui);
            } else {
                self.render_launcher(ui);
            }
        });
    }
}

impl DroidLiteApp {
    fn render_launcher(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Pilih File APK...").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Android Package", &["apk"])
                    .pick_file()
                {
                    self.load_apk_path(path);
                }
            }
            if ui.button("Cek WHPX").clicked() {
                self.trigger_check_whpx();
            }
            if ui.button("Start Runtime").clicked() {
                self.trigger_start_runtime();
            }
            if ui.button("Install & Run APK").clicked() {
                self.trigger_install_and_run();
            }
            if ui.button("Freeze / Kill (Bebaskan RAM)").clicked() {
                self.trigger_kill_runtime();
            }
        });

        ui.add_space(6.0);
        ui.label(format!("WHPX: {}", self.whpx_info));
        ui.separator();

        egui::Frame::group(ui.style()).show(ui, |ui| {
            if let Some(apk) = &self.apk {
                ui.strong("Informasi APK");
                ui.label(format!(
                    "Paket: {}  (v{} / code {})",
                    apk.package_name, apk.version_name, apk.version_code
                ));
                ui.label(format!(
                    "SDK: minSdk {} / targetSdk {}  •  Ukuran: {:.2} MB",
                    apk.min_sdk, apk.target_sdk, apk.apk_size_mb
                ));
                ui.label(format!(
                    "ABI: {}  •  Estimasi RAM: {} MB",
                    apk.abi_summary(),
                    apk.estimated_ram_mb
                ));
                ui.label(format!(
                    "Main Activity: {}",
                    apk.launch_activity
                        .as_deref()
                        .unwrap_or("(otomatis via monkey launcher)")
                ));
                if apk.requires_arm_translation() {
                    ui.colored_label(
                        egui::Color32::from_rgb(240, 180, 60),
                        "Catatan: APK arm64-only memerlukan libndk_translation atau houdini di image x86_64.",
                    );
                }
            } else {
                ui.label("Belum ada APK. Drag & drop file .apk ke jendela ini atau klik 'Pilih File APK...'.");
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.cfg.keymapping_enabled,
                "Keymapping Dasar (WASD/Space -> Tap, Esc -> Back)",
            );
            ui.separator();
            ui.label("Filter Log:");
            ui.text_edit_singleline(&mut self.log_filter_text);
            if ui.button("Bersihkan Log").clicked() {
                self.logs.clear();
            }
        });

        ui.add_space(4.0);
        ui.strong("Log Console Real-Time (adb logcat & runtime)");
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let q = self.log_filter_text.to_lowercase();
                for line in &self.logs {
                    if q.is_empty() || line.to_lowercase().contains(&q) {
                        ui.monospace(line);
                    }
                }
            });
    }

    fn render_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Konfigurasi Runtime & Hemat Resource");
        ui.add_space(6.0);

        egui::ComboBox::from_id_salt("backend_combo")
            .selected_text(self.cfg.backend.label())
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut self.cfg.backend,
                    RuntimeBackend::QemuWhpx,
                    RuntimeBackend::QemuWhpx.label(),
                );
                ui.selectable_value(
                    &mut self.cfg.backend,
                    RuntimeBackend::Wsl2Waydroid,
                    RuntimeBackend::Wsl2Waydroid.label(),
                );
                ui.selectable_value(
                    &mut self.cfg.backend,
                    RuntimeBackend::AdbPassthrough,
                    RuntimeBackend::AdbPassthrough.label(),
                );
            });

        ui.add_space(6.0);
        ui.add(
            egui::Slider::new(&mut self.cfg.ram_mb, 1536..=4096)
                .step_by(256.0)
                .text("Batas RAM (MB)"),
        );
        ui.add(egui::Slider::new(&mut self.cfg.cpu_cores, 1..=8).text("Jumlah Core CPU"));

        ui.horizontal(|ui| {
            ui.label("Batas FPS:");
            ui.selectable_value(&mut self.cfg.fps_cap, 30, "30 FPS (Hemat)");
            ui.selectable_value(&mut self.cfg.fps_cap, 60, "60 FPS (Mulus)");
        });

        egui::ComboBox::from_id_salt("resolution_combo")
            .selected_text(self.cfg.resolution.label())
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut self.cfg.resolution,
                    ResolutionPreset::Portrait720,
                    ResolutionPreset::Portrait720.label(),
                );
                ui.selectable_value(
                    &mut self.cfg.resolution,
                    ResolutionPreset::Landscape720,
                    ResolutionPreset::Landscape720.label(),
                );
                ui.selectable_value(
                    &mut self.cfg.resolution,
                    ResolutionPreset::Landscape1080,
                    ResolutionPreset::Landscape1080.label(),
                );
            });

        ui.checkbox(&mut self.cfg.headless_when_idle, "Mode Headless (hemat GPU/RAM saat idle)");
        ui.checkbox(&mut self.cfg.auto_pause_on_close, "Auto-Pause / Kill saat jendela ditutup");
        ui.checkbox(
            &mut self.cfg.enable_arm_translation,
            "Image guest mendukung translasi ARM (libndk_translation / houdini)",
        );

        ui.separator();
        ui.label("Path QEMU (qemu-system-x86_64.exe):");
        ui.text_edit_singleline(&mut self.cfg.qemu_path);
        ui.label("Path Image Android (AOSP/GSI .qcow2/.img):");
        ui.text_edit_singleline(&mut self.cfg.android_image_path);
        ui.label("Path ADB:");
        ui.text_edit_singleline(&mut self.cfg.adb_path);
        ui.horizontal(|ui| {
            ui.label("Port ADB Lokal:");
            ui.add(egui::DragValue::new(&mut self.cfg.adb_port).range(1024..=65535));
            ui.label("Distro WSL2:");
            ui.text_edit_singleline(&mut self.cfg.wsl_distro);
        });

        ui.add_space(8.0);
        if ui.button("Simpan Konfigurasi").clicked() {
            match self.cfg.save() {
                Ok(()) => self.status_line = "Konfigurasi disimpan ke droidlite_config.json.".to_string(),
                Err(e) => self.status_line = format!("Gagal menyimpan konfigurasi: {e}"),
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt::init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1020.0, 660.0])
            .with_min_inner_size([820.0, 520.0])
            .with_title("DroidLite Rust — Lightweight APK Runner"),
        ..Default::default()
    };

    eframe::run_native(
        "DroidLite Rust",
        options,
        Box::new(|cc| Ok(Box::new(DroidLiteApp::new(cc)))),
    )
}
