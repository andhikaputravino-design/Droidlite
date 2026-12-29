use crate::config::ResolutionPreset;
use anyhow::{bail, Context, Result};
use std::process::Stdio;
use std::sync::mpsc::Sender;
use tokio::io::{AsyncBufReadExt, BufReader};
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

#[derive(Clone)]
pub struct AdbBridge {
    pub adb_path: String,
    pub serial: String,
}

impl AdbBridge {
    pub fn new(adb_path: String, serial: String) -> Self {
        Self { adb_path, serial }
    }

    async fn run_raw(&self, args: &[&str]) -> Result<String> {
        let mut cmd = Command::new(&self.adb_path);
        cmd.args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_no_window(&mut cmd);

        let output = cmd
            .output()
            .await
            .with_context(|| format!("Gagal mengeksekusi '{}'", self.adb_path))?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !output.status.success() {
            bail!("ADB error ({:?}): {} {}", args, stdout, stderr);
        }
        Ok(if stdout.is_empty() { stderr } else { stdout })
    }

    pub async fn connect(&self) -> Result<String> {
        self.run_raw(&["connect", &self.serial]).await
    }

    pub async fn apply_display_preset(
        &self,
        preset: ResolutionPreset,
        fps_cap: u32,
    ) -> Result<()> {
        let size = preset.wm_size();
        let dpi = preset.dpi().to_string();
        let _ = self
            .run_raw(&["-s", &self.serial, "shell", "wm", "size", size])
            .await;
        let _ = self
            .run_raw(&["-s", &self.serial, "shell", "wm", "density", &dpi])
            .await;
        let fps_str = format!("{:.1}", fps_cap as f32);
        let _ = self
            .run_raw(&[
                "-s",
                &self.serial,
                "shell",
                "settings",
                "put",
                "system",
                "peak_refresh_rate",
                &fps_str,
            ])
            .await;
        let _ = self
            .run_raw(&[
                "-s",
                &self.serial,
                "shell",
                "settings",
                "put",
                "system",
                "min_refresh_rate",
                &fps_str,
            ])
            .await;
        Ok(())
    }

    pub async fn install_apk(&self, apk_path: &str) -> Result<String> {
        self.run_raw(&["-s", &self.serial, "install", "-r", "-t", apk_path])
            .await
    }

    pub async fn launch_app(&self, package_name: &str, activity: Option<&str>) -> Result<String> {
        if let Some(act) = activity {
            let full = if act.starts_with('.') {
                format!("{}{}", package_name, act)
            } else if act.contains('/') {
                act.to_string()
            } else {
                format!("{}/{}", package_name, act)
            };
            let component = if full.contains('/') {
                full
            } else {
                format!("{}/{}", package_name, full)
            };
            if let Ok(out) = self
                .run_raw(&["-s", &self.serial, "shell", "am", "start", "-n", &component])
                .await
            {
                return Ok(out);
            }
        }
        self.run_raw(&[
            "-s",
            &self.serial,
            "shell",
            "monkey",
            "-p",
            package_name,
            "-c",
            "android.intent.category.LAUNCHER",
            "1",
        ])
        .await
    }

    pub async fn force_stop_app(&self, package_name: &str) -> Result<()> {
        let _ = self
            .run_raw(&["-s", &self.serial, "shell", "am", "force-stop", package_name])
            .await?;
        Ok(())
    }

    pub async fn send_tap(&self, x: i32, y: i32) -> Result<()> {
        let xs = x.to_string();
        let ys = y.to_string();
        let _ = self
            .run_raw(&["-s", &self.serial, "shell", "input", "tap", &xs, &ys])
            .await?;
        Ok(())
    }

    pub async fn send_keyevent(&self, keycode: u32) -> Result<()> {
        let kc = keycode.to_string();
        let _ = self
            .run_raw(&["-s", &self.serial, "shell", "input", "keyevent", &kc])
            .await?;
        Ok(())
    }

    pub async fn freeze_or_kill_emulator(&self) -> Result<()> {
        let _ = self.run_raw(&["-s", &self.serial, "emu", "kill"]).await;
        Ok(())
    }

    pub fn spawn_logcat_stream(&self, package_filter: String, log_tx: Sender<String>) -> Result<Child> {
        let mut cmd = Command::new(&self.adb_path);
        cmd.args(["-s", &self.serial, "logcat", "-v", "time"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);

        let mut child = cmd.spawn().context("Gagal memulai streaming adb logcat")?;
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                let filter_lower = package_filter.to_lowercase();
                while let Ok(Some(line)) = lines.next_line().await {
                    let lower = line.to_lowercase();
                    let is_critical = lower.contains("fatal exception")
                        || lower.contains("androidruntime")
                        || lower.contains("unsatisfiedlinkerror")
                        || lower.contains("sigsegv")
                        || lower.contains("libndk_translation")
                        || lower.contains("houdini");
                    let matches_pkg = filter_lower.is_empty() || lower.contains(&filter_lower);
                    if is_critical || matches_pkg {
                        if log_tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            });
        }
        Ok(child)
    }
}
