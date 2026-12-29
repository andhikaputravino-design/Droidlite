use crate::config::{AppConfig, RuntimeBackend};
use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::Stdio;
use tokio::process::{Child, Command};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

#[derive(Debug, Clone)]
pub struct WhpxStatus {
    pub available: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeState {
    Stopped,
    Starting,
    Running,
    Frozen,
}

impl RuntimeState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Stopped => "Berhenti",
            Self::Starting => "Memulai...",
            Self::Running => "Aktif",
            Self::Frozen => "Dijeda (Headless/Suspend)",
        }
    }
}

pub trait AndroidRuntime: Send + Sync {
    fn backend(&self) -> RuntimeBackend;
    fn check_prereqs(&self, cfg: &AppConfig) -> Result<String>;
    fn start(&mut self, cfg: &AppConfig) -> Result<Option<Child>>;
    fn stop(&mut self, cfg: &AppConfig) -> Result<()>;
}

pub async fn check_whpx_availability() -> WhpxStatus {
    #[cfg(windows)]
    {
        let dll_exists = Path::new(r"C:\Windows\System32\WinHvPlatform.dll").exists();
        let mut cmd = Command::new("powershell");
        cmd.args([
            "-NoProfile",
            "-Command",
            "(Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform).State",
        ]);
        apply_no_window(&mut cmd);

        match cmd.output().await {
            Ok(output) => {
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if text.eq_ignore_ascii_case("Enabled") {
                    WhpxStatus {
                        available: true,
                        detail: "WHPX aktif dan siap mengakselerasi QEMU.".to_string(),
                    }
                } else if dll_exists && text.is_empty() {
                    WhpxStatus {
                        available: true,
                        detail: "WinHvPlatform.dll terdeteksi (jalankan sebagai Admin untuk verifikasi penuh fitur opsional).".to_string(),
                    }
                } else {
                    WhpxStatus {
                        available: false,
                        detail: format!(
                            "Status WHPX: '{}'. Aktifkan melalui Windows Features -> Windows Hypervisor Platform.",
                            if text.is_empty() { "Disabled / Tidak diketahui" } else { &text }
                        ),
                    }
                }
            }
            Err(e) => WhpxStatus {
                available: dll_exists,
                detail: format!("Gagal menjalankan PowerShell cek WHPX ({e}). WinHvPlatform.dll: {dll_exists}"),
            },
        }
    }

    #[cfg(not(windows))]
    {
        WhpxStatus {
            available: false,
            detail: "WHPX hanya tersedia di Windows 10/11.".to_string(),
        }
    }
}

pub struct QemuWhpxRuntime;

impl AndroidRuntime for QemuWhpxRuntime {
    fn backend(&self) -> RuntimeBackend {
        RuntimeBackend::QemuWhpx
    }

    fn check_prereqs(&self, cfg: &AppConfig) -> Result<String> {
        if !Path::new(&cfg.qemu_path).exists() {
            bail!(
                "QEMU tidak ditemukan di '{}'. Instal QEMU Windows atau arahkan path-nya di Pengaturan.",
                cfg.qemu_path
            );
        }
        if !Path::new(&cfg.android_image_path).exists() {
            bail!(
                "Image Android tidak ditemukan di '{}'. Siapkan image AOSP/GSI x86_64 (.qcow2/.img).",
                cfg.android_image_path
            );
        }
        Ok("QEMU dan image Android siap dijalankan.".to_string())
    }

    fn start(&mut self, cfg: &AppConfig) -> Result<Option<Child>> {
        self.check_prereqs(cfg)?;

        let img_format = if cfg.android_image_path.to_lowercase().ends_with(".qcow2") {
            "qcow2"
        } else {
            "raw"
        };

        let mut cmd = Command::new(&cfg.qemu_path);
        cmd.arg("-machine")
            .arg("q35,accel=whpx:tcg")
            .arg("-cpu")
            .arg("max")
            .arg("-smp")
            .arg(cfg.cpu_cores.to_string())
            .arg("-m")
            .arg(format!("{}M", cfg.ram_mb))
            .arg("-drive")
            .arg(format!(
                "file={},if=virtio,format={},cache=writeback",
                cfg.android_image_path, img_format
            ))
            .arg("-device")
            .arg("virtio-gpu-pci")
            .arg("-netdev")
            .arg(format!(
                "user,id=net0,hostfwd=tcp:127.0.0.1:{}-:5555",
                cfg.adb_port
            ))
            .arg("-device")
            .arg("virtio-net-pci,netdev=net0")
            .arg("-device")
            .arg("virtio-keyboard-pci")
            .arg("-device")
            .arg("usb-ehci")
            .arg("-device")
            .arg("usb-tablet");

        if cfg.headless_when_idle {
            cmd.args(["-display", "none"]);
        } else {
            cmd.args(["-display", "sdl,gl=on"]);
        }

        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        apply_no_window(&mut cmd);

        let child = cmd
            .spawn()
            .context("Gagal meluncurkan proses qemu-system-x86_64")?;
        Ok(Some(child))
    }

    fn stop(&mut self, _cfg: &AppConfig) -> Result<()> {
        Ok(())
    }
}

pub struct Wsl2WaydroidRuntime;

impl AndroidRuntime for Wsl2WaydroidRuntime {
    fn backend(&self) -> RuntimeBackend {
        RuntimeBackend::Wsl2Waydroid
    }

    fn check_prereqs(&self, _cfg: &AppConfig) -> Result<String> {
        Ok("Memastikan WSL2 dan paket Waydroid terpasang di distro target.".to_string())
    }

    fn start(&mut self, cfg: &AppConfig) -> Result<Option<Child>> {
        let mut cmd = Command::new("wsl");
        cmd.args([
            "-d",
            &cfg.wsl_distro,
            "--",
            "sh",
            "-c",
            "sudo waydroid container start && waydroid session start",
        ]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        apply_no_window(&mut cmd);

        let child = cmd.spawn().context("Gagal memulai Waydroid via WSL2")?;
        Ok(Some(child))
    }

    fn stop(&mut self, cfg: &AppConfig) -> Result<()> {
        let mut cmd = Command::new("wsl");
        cmd.args([
            "-d",
            &cfg.wsl_distro,
            "--",
            "sh",
            "-c",
            "waydroid session stop && sudo waydroid container stop",
        ]);
        apply_no_window(&mut cmd);
        let _ = cmd.spawn();
        Ok(())
    }
}

pub struct AdbPassthroughRuntime;

impl AndroidRuntime for AdbPassthroughRuntime {
    fn backend(&self) -> RuntimeBackend {
        RuntimeBackend::AdbPassthrough
    }

    fn check_prereqs(&self, cfg: &AppConfig) -> Result<String> {
        Ok(format!(
            "Mode passthrough akan terhubung ke perangkat ADB di {}",
            cfg.adb_serial()
        ))
    }

    fn start(&mut self, _cfg: &AppConfig) -> Result<Option<Child>> {
        Ok(None)
    }

    fn stop(&mut self, _cfg: &AppConfig) -> Result<()> {
        Ok(())
    }
}

pub fn create_runtime(backend: RuntimeBackend) -> Box<dyn AndroidRuntime> {
    match backend {
        RuntimeBackend::QemuWhpx => Box::new(QemuWhpxRuntime),
        RuntimeBackend::Wsl2Waydroid => Box::new(Wsl2WaydroidRuntime),
        RuntimeBackend::AdbPassthrough => Box::new(AdbPassthroughRuntime),
    }
}
