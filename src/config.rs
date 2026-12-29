use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeBackend {
    QemuWhpx,
    Wsl2Waydroid,
    AdbPassthrough,
}

impl RuntimeBackend {
    pub fn label(&self) -> &'static str {
        match self {
            Self::QemuWhpx => "QEMU + WHPX (Utama)",
            Self::Wsl2Waydroid => "WSL2 + Waydroid/LXC",
            Self::AdbPassthrough => "ADB Passthrough (Lokal)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionPreset {
    Portrait720,
    Landscape720,
    Landscape1080,
}

impl ResolutionPreset {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Portrait720 => "Mobile Portrait (720×1280)",
            Self::Landscape720 => "HD Landscape (1280×720)",
            Self::Landscape1080 => "Full HD (1920×1080)",
        }
    }

    pub fn wm_size(&self) -> &'static str {
        match self {
            Self::Portrait720 => "720x1280",
            Self::Landscape720 => "1280x720",
            Self::Landscape1080 => "1920x1080",
        }
    }

    pub fn dpi(&self) -> u32 {
        match self {
            Self::Portrait720 => 320,
            Self::Landscape720 => 240,
            Self::Landscape1080 => 320,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub backend: RuntimeBackend,
    pub ram_mb: u32,
    pub cpu_cores: u32,
    pub fps_cap: u32,
    pub resolution: ResolutionPreset,
    pub headless_when_idle: bool,
    pub auto_pause_on_close: bool,
    pub enable_arm_translation: bool,
    pub keymapping_enabled: bool,
    pub qemu_path: String,
    pub android_image_path: String,
    pub adb_path: String,
    pub adb_port: u16,
    pub wsl_distro: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            backend: RuntimeBackend::QemuWhpx,
            ram_mb: 2048,
            cpu_cores: 2,
            fps_cap: 30,
            resolution: ResolutionPreset::Portrait720,
            headless_when_idle: true,
            auto_pause_on_close: true,
            enable_arm_translation: false,
            keymapping_enabled: true,
            qemu_path: r"C:\Program Files\qemu\qemu-system-x86_64.exe".to_string(),
            android_image_path: r".\images\android-14-gsi-x86_64.qcow2".to_string(),
            adb_path: "adb".to_string(),
            adb_port: 5555,
            wsl_distro: "Ubuntu".to_string(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("droidlite_config.json");
            }
        }
        PathBuf::from("droidlite_config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<Self>(&raw) {
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        let data = serde_json::to_string_pretty(self).context("Gagal serialize konfigurasi")?;
        fs::write(&path, data).with_context(|| format!("Gagal menulis {}", path.display()))?;
        Ok(())
    }

    pub fn adb_serial(&self) -> String {
        format!("127.0.0.1:{}", self.adb_port)
    }
}
