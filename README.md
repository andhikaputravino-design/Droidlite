# DroidLite Rust

Lightweight single-binary Windows APK runner powered by **Rust + eframe/egui + WHPX/WSL2/ADB**.

## Cara Build `.exe` lewat GitHub Actions (tanpa install Rust)
1. Ekstrak ZIP ini, lalu upload seluruh isinya ke repository GitHub baru (pastikan folder `.github/workflows/build-exe.yml` ikut terupload).
2. Buka tab **Actions** di GitHub.
3. Workflow **Build DroidLite Windows EXE** akan otomatis berjalan (atau klik **Run workflow**).
4. Setelah selesai, unduh file `droidlite.exe` dari bagian **Artifacts → `droidlite-windows-x86_64`**.

## Prasyarat Windows
- Aktifkan **Windows Hypervisor Platform (WHPX)** di *Turn Windows features on or off*.
- Pasang **QEMU for Windows** (`qemu-system-x86_64.exe`) dan **Android Platform Tools** (`adb.exe`).
- Siapkan image **AOSP / GSI x86_64** (`.qcow2` / `.img`, mis. Android 13 atau 14 minimal).
