// ── toolchain.rs ─────────────────────────────────────────────────────────────
// "Happy Meal" Toolchain Manager
//
// แทนที่จะให้ Rust ไปสั่งดาวน์โหลด ESP-IDF, Python, Git ทีละตัว
// โมดูลนี้จะดาวน์โหลด pre-packaged ZIP (kb_compiler_v1.zip) จาก Cloud
// แล้วแตกไฟล์ลงใน AppData ทันที — ผู้ใช้แค่รอ Loading bar ครั้งแรกครั้งเดียว
//
// Flow:
//   1. check_toolchain()    → ตรวจสอบว่ามีอยู่แล้วหรือยัง
//   2. download_toolchain() → โหลด ZIP + แตกไฟล์ พร้อม emit progress events
//   3. get_toolchain_dir()  → คืนค่า path ของ toolchain ให้ build_firmware() ใช้
// ─────────────────────────────────────────────────────────────────────────────

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use tauri::{AppHandle, Emitter, Manager};

// ── Constants ─────────────────────────────────────────────────────────────────

/// GitHub Releases framework & toolchain — มี 2 ไฟล์แยกกัน:
///   frameworks.zip  (~300 MB)  → แตกลง toolchain/
///   tools.zip       (~1.98 GB) → แตกลง toolchain/
///
/// โครงสร้างหลังแตกไฟล์:
///   toolchain/
///     frameworks/esp-idf-v*/  ← frameworks.zip
///     tools/                  ← tools.zip
///     .toolchain_ready  ← sentinel file
///
/// รองรับ Google Drive URL ด้วย (แปลงอัตโนมัติ)
const TOOLCHAIN_PARTS: &[(&str, &str)] = &[
    // (URL, label)
    (
        "https://github.com/Natthaphon-SNT/vibeKidbright/releases/download/framework/frameworks.zip",
        "frameworks (~300 MB)",
    ),
    (
        "https://github.com/Natthaphon-SNT/vibeKidbright/releases/download/toolchain/tools.zip",
        "tools (~1.98 GB)",
    ),
];

/// Installation marker only. The SDK can be damaged or moved after installation.
const SENTINEL_FILE: &str = ".toolchain_ready";

/// เวอร์ชัน toolchain
const TOOLCHAIN_VERSION: &str = "1.0.1";

// ── Global cancel flag ────────────────────────────────────────────────────────

static CANCEL_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static INSTALL_IN_PROGRESS: OnceLock<Arc<AtomicBool>> = OnceLock::new();

fn cancel_flag() -> Arc<AtomicBool> {
    CANCEL_FLAG
        .get_or_init(|| Arc::new(AtomicBool::new(false)))
        .clone()
}

#[derive(Debug)]
struct InstallGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for InstallGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

fn try_acquire_install(flag: Arc<AtomicBool>) -> Result<InstallGuard, String> {
    flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .map(|_| InstallGuard { flag })
        .map_err(|_| "already_in_progress".to_string())
}

fn install_flag() -> Arc<AtomicBool> {
    INSTALL_IN_PROGRESS
        .get_or_init(|| Arc::new(AtomicBool::new(false)))
        .clone()
}

async fn activate_toolchain(staging_dir: &Path, final_dir: &Path) -> Result<(), String> {
    // An archive cannot vouch for the interpreter on this machine.
    let marker = staging_dir.join(SENTINEL_FILE);
    if marker.exists() {
        std::fs::remove_file(&marker)
            .map_err(|e| format!("Cannot clear {}: {e}", marker.display()))?;
    }
    let backup_dir = final_dir.with_extension("backup");
    if backup_dir.exists() {
        if !final_dir.exists() {
            std::fs::rename(&backup_dir, final_dir)
                .map_err(|e| format!("Cannot recover previous toolchain: {e}"))?;
        } else {
            std::fs::remove_dir_all(&backup_dir)
                .map_err(|e| format!("Failed to remove stale toolchain backup: {}", e))?;
        }
    }

    let had_previous = final_dir.exists();
    if had_previous {
        std::fs::rename(final_dir, &backup_dir)
            .map_err(|e| format!("Failed to stage previous toolchain: {}", e))?;
    }

    let activation = async {
        std::fs::rename(staging_dir, final_dir)
            .map_err(|e| format!("Cannot activate SDK at {}: {e}", final_dir.display()))?;
        verify_and_mark(final_dir).await
    }
    .await;
    if let Err(error) = activation {
        if !staging_dir.exists() {
            std::fs::rename(final_dir, staging_dir).map_err(|e| {
                format!(
                    "{error}. Cannot move failed SDK aside: {e}. Backup: {}",
                    backup_dir.display()
                )
            })?;
        }
        if had_previous {
            std::fs::rename(&backup_dir, final_dir)
                .map_err(|e| format!("{error}. Restore {} failed: {e}", backup_dir.display()))?;
        }
        return Err(error);
    }

    if had_previous {
        let _ = std::fs::remove_dir_all(backup_dir);
    }
    Ok(())
}

async fn repair_and_verify(root: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::windows_idf::Sdk::managed(root)?
            .repair_and_verify()
            .await
    }
    #[cfg(not(windows))]
    {
        patch_venv_paths(root)
    }
}

async fn verify_and_mark(root: &Path) -> Result<(), String> {
    let marker = root.join(SENTINEL_FILE);
    // An interrupted or failed repair must not fall back to the quick check.
    if marker.is_file() {
        std::fs::remove_file(&marker)
            .map_err(|e| format!("Cannot clear {} before repair: {e}", marker.display()))?;
    }
    repair_and_verify(root).await?;
    std::fs::write(&marker, TOOLCHAIN_VERSION)
        .map_err(|e| format!("Cannot mark SDK ready at {}: {e}", marker.display()))
}

// ── Progress event payload ────────────────────────────────────────────────────

#[derive(Clone, serde::Serialize)]
pub struct ToolchainProgress {
    /// "downloading" | "extracting" | "done" | "error" | "cancelled"
    pub stage: String,
    /// 0–100
    pub percent: u8,
    pub message: String,
}

fn emit_progress(app: &AppHandle, stage: &str, percent: u8, message: &str) {
    let _ = app.emit(
        "toolchain-progress",
        ToolchainProgress {
            stage: stage.to_string(),
            percent,
            message: message.to_string(),
        },
    );
}

// ── Helper: resolve toolchain directory ──────────────────────────────────────

/// คืนค่า path ของโฟลเดอร์ toolchain ใน AppData
/// ตำแหน่งจริงมาจาก Tauri `app_data_dir()` ของผู้ใช้แต่ละเครื่อง
pub fn get_toolchain_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Cannot resolve AppData: {}", e))?;
    crate::toolchain_storage::resolve_location(&base)
}

/// A completed installation still requires a live Python check on Windows.
fn has_install_marker(toolchain_dir: &Path) -> bool {
    toolchain_dir.join(SENTINEL_FILE).is_file()
}

#[cfg(windows)]
async fn windows_status(
    root: &Path,
    active: Result<(PathBuf, PathBuf), String>,
) -> serde_json::Value {
    let managed = active.as_ref().map_or(true, |pair| {
        crate::esp_idf::resolve_managed_idf_pair(root).as_ref() == Some(pair)
    });
    if active.is_err() && !has_install_marker(root) {
        return serde_json::json!({"status":"not_installed", "version":null, "path":null,
            "platform":"windows", "managed":true});
    }
    let path = match &active {
        Ok((idf, _)) if !managed => idf.clone(),
        _ => root.to_path_buf(),
    };
    let checked = async {
        let pair = active.map_err(|_| {
            format!(
                "Missing ESP-IDF tools/idf.py or tools directory under {}",
                root.display()
            )
        })?;
        let sdk = crate::windows_idf::Sdk::from_paths(pair)?;
        if managed && !has_install_marker(root) {
            return Err(
                "SDK verification incomplete. Run Repair Python Paths or reinstall ESP-IDF.".into(),
            );
        }
        sdk.check().await?;
        Ok::<_, String>(sdk)
    }
    .await;
    match checked {
        Ok(sdk) => {
            let version = if managed {
                std::fs::read_to_string(root.join(SENTINEL_FILE))
                    .ok()
                    .map(|s| s.trim().to_owned())
            } else {
                None
            };
            serde_json::json!({"status":"ready", "version":version, "path":path, "platform":"windows",
                "managed":managed, "idf_path":sdk.idf, "tools_path":sdk.tools,
                "python_venv":sdk.venv, "python_bin":sdk.python})
        }
        Err(error) => serde_json::json!({"status":"needs_repair", "version":null, "path":path,
            "platform":"windows", "managed":managed, "message":error}),
    }
}

// ── Tauri Commands ────────────────────────────────────────────────────────────

/// Read actual available space and propose an app-owned SDK directory.
#[tauri::command]
pub async fn get_toolchain_storage(app_handle: AppHandle, directory: Option<String>)
    -> Result<crate::toolchain_storage::StoragePlan, String>
{
    let data = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || crate::toolchain_storage::inspect(&data, directory.as_deref().map(Path::new)))
        .await.map_err(|e| format!("ตรวจพื้นที่จัดเก็บไม่สำเร็จ: {e}"))?
}


/// ตรวจสอบสถานะ toolchain — frontend เรียกตอนเปิดแอป
/// Returns ready, needs_repair or not_installed with the selected SDK location.
#[tauri::command]
pub async fn check_toolchain(app_handle: AppHandle) -> Result<serde_json::Value, String> {
    #[cfg(target_os = "macos")]
    {
        return check_native_toolchain(app_handle).await;
    }
    let dir = get_toolchain_dir(&app_handle)?;
    crate::esp_idf::invalidate_idf_environment();
    #[cfg(windows)]
    {
        let paths = crate::esp_idf::resolve_idf_paths(&app_handle);
        let report = windows_status(&dir, paths).await;
        if let Some(message) = report["message"].as_str() {
            crate::windows_idf::log_failure(&app_handle, "check", message);
        }
        Ok(report)
    }
    #[cfg(not(windows))]
    {
        auto_repair_on_startup(&dir);

        if has_install_marker(&dir) {
            // อ่าน version จาก sentinel file
            let sentinel = dir.join(SENTINEL_FILE);
            let version = std::fs::read_to_string(&sentinel)
                .unwrap_or_else(|_| "unknown".to_string())
                .trim()
                .to_string();

            Ok(serde_json::json!({
                "status": "ready",
                "version": version,
                "path": dir.to_string_lossy()
            }))
        } else {
            Ok(serde_json::json!({
                "status": "not_installed",
                "version": null,
                "path": null
            }))
        }
    }
}

/// ดาวน์โหลดและแตกไฟล์ toolchain — เรียกแค่ครั้งเดียวในชีวิต
/// emit events: "toolchain-progress" ระหว่างทำงาน
#[tauri::command]
pub async fn download_toolchain(
    app_handle: AppHandle,
    url: Option<String>,
    install_dir: Option<String>,
) -> Result<String, String> {
    let _install_guard = try_acquire_install(install_flag())?;
    #[cfg(target_os = "macos")]
    { return download_native_toolchain(app_handle, url, install_dir).await; }


    // ถ้ามี custom URL ให้ใช้เป็น single-entry มิฉะนั้นใช้ค่าเริ่มต้น (GitHub Release)
    let parts: Vec<(String, String)> = url
        .filter(|u| !u.trim().is_empty())
        .map(|u| vec![(u, "custom".to_string())])
        .unwrap_or_else(|| {
            TOOLCHAIN_PARTS
                .iter()
                .map(|(u, l)| (u.to_string(), l.to_string()))
                .collect()
        });

    let app_data = app_handle.path().app_data_dir().map_err(|e| e.to_string())?;
    let current_dir = get_toolchain_dir(&app_handle)?;
    let requested = install_dir.as_deref().map(Path::new);
    if let Some(dir) = requested { crate::toolchain_storage::validate_location(&app_data, dir)?; }
    // Do not demand 12 GiB or move anything when the selected SDK is already ready.
    let existing = requested.unwrap_or(&current_dir);
    if has_install_marker(existing) {
        emit_progress(&app_handle, "extracting", 0, "Checking the existing ESP-IDF installation...");
        match repair_and_verify(existing).await {
            Ok(()) => {
                if existing != current_dir { crate::toolchain_storage::save_location(&app_data, existing)?; }
                crate::esp_idf::invalidate_idf_environment();
                emit_progress(&app_handle, "done", 100, "Toolchain verified.");
                return Ok(format!("Toolchain already installed at {}", existing.display()));
            }
            Err(error) => {
                #[cfg(windows)]
                crate::windows_idf::log_failure(&app_handle, "existing SDK", &error);
                emit_progress(&app_handle, "downloading", 0, &format!("Reinstalling SDK after verification failed: {error}"));
            }
        }
    }
    let toolchain_dir = crate::toolchain_storage::select_install_dir(&app_data, requested)?;

    // Reset cancel flag
    cancel_flag().store(false, Ordering::SeqCst);

    // Extract separately. Verify at the final path before committing the marker.
    let staging_dir = toolchain_dir.with_extension("installing");
    if staging_dir.exists() {
        std::fs::remove_dir_all(&staging_dir)
            .map_err(|e| format!("Failed to clean stale install directory: {}", e))?;
    }
    std::fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("Failed to create install directory: {}", e))?;

    emit_progress(
        &app_handle,
        "downloading",
        0,
        &format!(
            "Starting download ({} file(s)): {}",
            parts.len(),
            parts
                .iter()
                .map(|(_, l)| l.as_str())
                .collect::<Vec<_>>()
                .join(" + ")
        ),
    );

    let app_clone = app_handle.clone();
    let dir_clone = staging_dir.clone();
    let cancel = cancel_flag();

    // รันใน blocking thread
    let result = tokio::task::spawn_blocking(move || {
        download_and_extract(&app_clone, &parts, &dir_clone, cancel)
    })
    .await
    .map_err(|e| format!("Task panicked: {}", e))?;

    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(error);
    }

    emit_progress(&app_handle, "extracting", 99, "Verifying ESP-IDF and Python...");
    if let Err(error) = activate_toolchain(&staging_dir, &toolchain_dir).await {
        #[cfg(windows)]
        crate::windows_idf::log_failure(&app_handle, "activation", &error);
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(error);
    }
    // Commit the location only after activation succeeded; failed installs keep the old setting.
    crate::toolchain_storage::save_location(&app_data, &toolchain_dir)?;
    crate::esp_idf::invalidate_idf_environment();
    emit_progress(&app_handle, "done", 100, "Toolchain ready; paths refreshed.");
    Ok(format!(
        "Toolchain installed at {}",
        toolchain_dir.display()
    ))
}

/// ยกเลิกการดาวน์โหลดที่กำลังดำเนินอยู่
#[tauri::command]
pub async fn cancel_toolchain_download() -> Result<(), String> {
    cancel_flag().store(true, Ordering::SeqCst);
    Ok(())
}

/// ลบ toolchain ทั้งหมดออก (สำหรับ "Reinstall" หรือแก้ปัญหา)
#[tauri::command]
pub async fn remove_toolchain(app_handle: AppHandle) -> Result<String, String> {
    let toolchain_dir = get_toolchain_dir(&app_handle)?;

    if !toolchain_dir.exists() {
        return Ok("Toolchain directory does not exist, nothing to remove.".to_string());
    }

    crate::esp_idf::invalidate_idf_environment();
    std::fs::remove_dir_all(&toolchain_dir)
        .map_err(|e| format!("Failed to remove toolchain: {}", e))?;

    Ok(format!(
        "Toolchain removed from {}",
        toolchain_dir.display()
    ))
}

/// แก้ไข Python venv paths ที่ยังชี้ไปยังเครื่องต้นทางเครื่องอื่น
/// เรียกใช้บนเครื่องที่ติดตั้ง toolchain แล้วแต่ build ไม่ผ่านด้วย "No Python at ..." error
#[tauri::command]
pub async fn repair_toolchain_paths(app_handle: AppHandle) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        return download_toolchain(app_handle, None, None).await;
    }
    let _install_guard = try_acquire_install(install_flag())?;
    let toolchain_dir = get_toolchain_dir(&app_handle)?;
    if !toolchain_dir.exists() {
        return Err("Toolchain not installed yet. Please install it first.".to_string());
    }

    #[cfg(windows)]
    if let Ok(active) = crate::esp_idf::resolve_idf_paths(&app_handle) {
        if crate::esp_idf::resolve_managed_idf_pair(&toolchain_dir).as_ref() != Some(&active) {
            return Err(
                "A custom SDK is active. Check the IDF and tools paths in Setup / Repair ESP-IDF."
                    .into(),
            );
        }
    }
    #[cfg(windows)]
    verify_and_mark(&toolchain_dir).await.inspect_err(|error| {
        crate::windows_idf::log_failure(&app_handle, "repair", error);
    })?;
    #[cfg(not(windows))]
    repair_and_verify(&toolchain_dir).await?;

    crate::esp_idf::invalidate_idf_environment();
    Ok(format!(
        "Python venv paths repaired successfully in {}",
        toolchain_dir.display()
    ))
}

/// คืนค่า path สำคัญต่างๆ ของ toolchain ให้ frontend ตรวจสอบ
#[tauri::command]
pub async fn get_toolchain_paths(app_handle: AppHandle) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        let base = get_toolchain_dir(&app_handle)?;
        let report = check_toolchain(app_handle.clone()).await?;
        let ready = report["status"] == "ready";
        let paths = crate::esp_idf::resolve_idf_paths(&app_handle).ok();
        return Ok(serde_json::json!({
            "toolchain_dir":base, "idf_path":paths.as_ref().map(|pair| &pair.0),
            "tools_path":paths.as_ref().map(|pair| &pair.1),
            "idf_exists":paths.as_ref().is_some_and(|pair| pair.0.join("tools/idf.py").is_file()),
            "tools_exists":paths.as_ref().is_some_and(|pair| pair.1.is_dir()),
            "python_venv":report["python_venv"], "python_bin":report["python_bin"],
            "python_ready":ready, "ready":ready, "message":report["message"]
        }));
    }
    #[cfg(target_os = "macos")]
    {
        let base = get_toolchain_dir(&app_handle)?;
        let sdk = native_sdk(&app_handle)?;
        let python = crate::macos_idf::find_python(&sdk).ok();
        let report = check_native_toolchain(app_handle).await?;
        return Ok(
            serde_json::json!({"toolchain_dir":base,"idf_path":sdk.idf,"tools_path":sdk.tools,
            "idf_exists":sdk.idf.join("tools/idf.py").exists(),"tools_exists":sdk.tools.exists(),
            "python_bin":python,"python_ready":report["status"]=="ready","ready":report["status"]=="ready"}),
        );
    }
    #[cfg(not(windows))]
    {
        let base = get_toolchain_dir(&app_handle)?;
        let idf_path = base.join("esp-idf");
        let tools_path = base.join(".espressif");
        let python_env_dir = tools_path.join("python_env");

        // หา python venv ที่มีอยู่
        let python_venv = find_first_venv(&python_env_dir);
        let python_bin = python_venv.as_deref().map(|v| {
            if cfg!(windows) {
                v.join("Scripts").join("python.exe")
            } else {
                v.join("bin").join("python3")
            }
        });

        Ok(serde_json::json!({
            "toolchain_dir":  base.to_string_lossy(),
            "idf_path":       idf_path.to_string_lossy(),
            "tools_path":     tools_path.to_string_lossy(),
            "idf_exists":     idf_path.join("tools/idf.py").exists(),
            "tools_exists":   tools_path.exists(),
            "python_venv":    python_venv.as_deref().map(|p| p.to_string_lossy().to_string()),
            "python_bin":     python_bin.as_deref().map(|p| p.to_string_lossy().to_string()),
            "python_ready":   python_bin.map(|p| p.exists()).unwrap_or(false),
            "ready":          has_install_marker(&base),
        }))
    }
}

// ── Core Logic: Download + Extract ───────────────────────────────────────────

/// สร้าง HTTP client พร้อม cookie store (จำเป็นสำหรับ Google Drive)
fn make_http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30)) // ค้าง connect ได้สูงสุด 30s
        .timeout(std::time::Duration::from_secs(600)) // total timeout 10 นาที
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .redirect(reqwest::redirect::Policy::limited(15))
        .cookie_store(true) // จำเป็นสำหรับ Google Drive confirmation cookie
        .tcp_keepalive(std::time::Duration::from_secs(30)) // keepalive ป้องกัน connection drop
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))
}

/// แปลง URL ให้เป็น direct download URL
/// - Google Drive share URL → drive.usercontent.google.com/download?id=...&confirm=t
/// - URL อื่นๆ → คืนค่าเดิม
fn resolve_download_url(url: &str) -> String {
    // ตรวจว่าเป็น Google Drive URL หรือไม่
    if !url.contains("drive.google.com") && !url.contains("docs.google.com") {
        return url.to_string();
    }

    // แยก file ID จาก URL หลายรูปแบบ
    // รูปแบบ: /file/d/{id}/
    let file_id = if let Some(part) = url.split("/file/d/").nth(1) {
        part.split('/')
            .next()
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("")
    }
    // รูปแบบ: ?id={id}
    else if let Some(part) = url
        .split("?id=")
        .nth(1)
        .or_else(|| url.split("&id=").nth(1))
    {
        part.split('&').next().unwrap_or("")
    }
    // รูปแบบ: /open?id={id}
    else if let Some(part) = url.split("open?id=").nth(1) {
        part.split('&').next().unwrap_or("")
    } else {
        ""
    };

    if file_id.is_empty() {
        return url.to_string();
    }

    // ใช้ drive.usercontent.google.com พร้อม confirm=t เพื่อข้าม virus-scan page
    format!(
        "https://drive.usercontent.google.com/download?id={}&export=download&confirm=t&uuid=1",
        file_id
    )
}

fn download_and_extract(
    app: &AppHandle,
    parts: &[(String, String)], // (url, label)
    dest_dir: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<String, String> {
    let client = make_http_client()?;
    let total_parts = parts.len();

    // Aggregate both GET streams, without extra serial HEAD requests.
    let progress = Arc::new(std::sync::Mutex::new(crate::toolchain_download_progress::Downloads::new(total_parts)));
    let started = std::time::Instant::now();

    let zip_paths: Vec<PathBuf> = (0..total_parts)
        .map(|i| dest_dir.join(format!("_download_{}.zip", i)))
        .collect();

    // ใช้ thread::scope ดาวน์โหลดทุกไฟล์พร้อมกัน
    emit_progress(
        app,
        "downloading",
        1,
        &format!("เริ่มดาวน์โหลด {} ไฟล์พร้อมกัน...", total_parts),
    );

    let download_errors: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = parts
            .iter()
            .zip(zip_paths.iter())
            .enumerate()
            .map(|(idx, ((url, label), zip_path))| {
                let client = client.clone();
                let app = app.clone();
                let cancel = cancel.clone();
                let progress = progress.clone();
                let url = url.clone();
                let label = label.clone();
                let zip_path = zip_path.clone();

                scope.spawn(move || -> Result<(), String> {
                    let resolved = resolve_download_url(&url);
                    emit_progress(&app, "downloading", 1,
                        &format!("[{}/{}] Connecting {}...", idx + 1, total_parts, label));

                    // Connect
                    let mut resp = client.get(&resolved)
                        .header("Accept", "application/octet-stream,*/*")
                        .send()
                        .map_err(|e| format!("Connect failed ({}): {}", label, e))?;

                    // จัดการ GDrive HTML confirm page
                    let ct = resp.headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("").to_string();
                    if ct.contains("text/html") && url.contains("drive.google.com") {
                        let html = resp.text().map_err(|e| e.to_string())?;
                        let token = extract_gdrive_token(&html);
                        let file_id = resolved.split("id=").nth(1)
                            .and_then(|s| s.split('&').next()).unwrap_or("");
                        let retry = if let Some(t) = token {
                            format!("https://drive.usercontent.google.com/download?id={}&export=download&confirm={}", file_id, t)
                        } else {
                            format!("https://drive.google.com/uc?export=download&id={}&confirm=t", file_id)
                        };
                        resp = client.get(&retry)
                            .header("Accept", "application/octet-stream,*/*")
                            .send().map_err(|e| format!("GDrive retry failed: {}", e))?;
                    }

                    if !resp.status().is_success() {
                        return Err(format!("Server {} for {}", resp.status(), label));
                    }

                    progress.lock().map_err(|_| "Download progress unavailable")?.set_size(idx, resp.content_length());

                    // Stream ลงไฟล์ด้วย BufWriter (8 MB read buffer + 4 MB write buffer)
                    let raw_file = std::fs::File::create(&zip_path)
                        .map_err(|e| format!("Cannot create temp ({}): {}", label, e))?;
                    let mut file = BufWriter::with_capacity(4 * 1024 * 1024, raw_file);
                    let mut buf = vec![0u8; 8 * 1024 * 1024]; // 8 MB read buffer
                    let mut local_done: u64 = 0;

                    loop {
                        if cancel.load(Ordering::SeqCst) {
                            let _ = std::fs::remove_file(&zip_path);
                            return Err("Cancelled.".to_string());
                        }

                        let n = resp.read(&mut buf)
                            .map_err(|e| format!("Read error ({}): {}", label, e))?;
                        if n == 0 { break; }

                        file.write_all(&buf[..n])
                            .map_err(|e| format!("Write error ({}): {}", label, e))?;

                        local_done += n as u64;
                        let mut state = progress.lock().map_err(|_| "Download progress unavailable")?;
                        if let Some(snapshot) = state.update(idx, local_done, started.elapsed(), false) {
                            emit_progress(&app, "downloading", snapshot.percent, &snapshot.message());
                        }
                    }

                    {
                        let mut state = progress.lock().map_err(|_| "Download progress unavailable")?;
                        if let Some(snapshot) = state.update(idx, local_done, started.elapsed(), true) {
                            emit_progress(&app, "downloading", snapshot.percent, &snapshot.message());
                        }
                    }

                    // Flush BufWriter ก่อนปิด
                    file.flush()
                        .map_err(|e| format!("Flush error ({}): {}", label, e))?;

                    Ok(())
                })
            })
            .collect();

        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("Thread panicked".to_string()))
            })
            .collect()
    });

    // ตรวจสอบ error จาก download threads
    for (i, res) in download_errors.into_iter().enumerate() {
        if let Err(e) = res {
            // ลบ temp ที่สำเร็จแล้ว
            for zip_path in &zip_paths {
                let _ = std::fs::remove_file(zip_path);
            }
            return Err(format!("ดาวน์โหลดไฟล์ที่ {} ล้มเหลว: {}", i + 1, e));
        }
    }

    // ZIPs are already on the destination volume: reserve exact expanded bytes for ALL archives.
    let required = crate::toolchain_storage::required_extraction_bytes(&zip_paths)?;
    crate::toolchain_storage::ensure_space(dest_dir, required)?;

    // ─── Phase 3: Extract ทีละไฟล์ (sequential) ───────────────────────────────
    for (file_idx, ((_, label), zip_path)) in parts.iter().zip(zip_paths.iter()).enumerate() {
        if cancel.load(Ordering::SeqCst) {
            for zp in &zip_paths {
                let _ = std::fs::remove_file(zp);
            }
            return Err("Cancelled before extraction.".to_string());
        }

        let extract_base = 50u8 + (file_idx as u8 * (49 / total_parts as u8));
        let extract_range = 49u8 / total_parts as u8;

        emit_progress(
            app,
            "extracting",
            extract_base,
            &format!("[{}/{}] Extracting {}...", file_idx + 1, total_parts, label),
        );

        let res = extract_zip_ranged(
            app,
            zip_path,
            dest_dir,
            &cancel,
            extract_base,
            extract_range,
        );
        let _ = std::fs::remove_file(zip_path);
        res?;
    }

    Ok(format!("Toolchain installed at {}", dest_dir.display()))
}

/// `base_percent` = \u0e40\u0e23\u0e34\u0e48\u0e21\u0e15\u0e49\u0e19\u0e17\u0e35\u0e48 (0–99), `range` = \u0e08\u0e33\u0e19\u0e27\u0e19 percent \u0e17\u0e35\u0e48\u0e43\u0e0a\u0e49\u0e2a\u0e33\u0e2b\u0e23\u0e31\u0e1a\u0e44\u0e1f\u0e25\u0e4c\u0e19\u0e35\u0e49
fn extract_zip_ranged(
    app: &AppHandle,
    zip_path: &Path,
    dest_dir: &Path,
    cancel: &Arc<AtomicBool>,
    base_percent: u8,
    range: u8,
) -> Result<(), String> {
    let file = std::fs::File::open(zip_path).map_err(|e| format!("Cannot open ZIP file: {}", e))?;

    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("Invalid ZIP file: {}", e))?;

    let total = archive.len();

    for i in 0..total {
        if cancel.load(Ordering::SeqCst) {
            return Err("Cancelled during extraction.".to_string());
        }

        let mut zip_file = archive
            .by_index(i)
            .map_err(|e| format!("ZIP read error at index {}: {}", i, e))?;

        let out_path = match zip_file.enclosed_name() {
            Some(p) => dest_dir.join(p),
            None => continue,
        };

        let percent = base_percent + ((i as f64 / total as f64) * range as f64) as u8;

        if i % 500 == 0 || i == total - 1 {
            emit_progress(
                app,
                "extracting",
                percent,
                &format!("Extracting... ({}/{}) {}", i + 1, total, zip_file.name()),
            );
        }

        if zip_file.is_dir() {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| format!("Cannot create dir {}: {}", out_path.display(), e))?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create parent dir: {}", e))?;
            }

            let raw_out = std::fs::File::create(&out_path)
                .map_err(|e| format!("Cannot create file {}: {}", out_path.display(), e))?;
            let mut out_file = BufWriter::with_capacity(512 * 1024, raw_out); // 512 KB write buffer

            std::io::copy(&mut zip_file, &mut out_file)
                .map_err(|e| format!("Cannot extract {}: {}", zip_file.name(), e))?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Some(mode) = zip_file.unix_mode() {
                    let _ =
                        std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(mode));
                }
            }
        }
    }

    Ok(())
}

// ── Build Firmware using bundled toolchain ────────────────────────────────────

/// สั่ง build firmware โดยใช้ toolchain ที่โหลดมาไว้ใน AppData
/// ไม่ต้องพึ่ง Python หรือ Git ของระบบ Windows เลย!
#[tauri::command]
pub async fn build_firmware_with_toolchain(
    app_handle: AppHandle,
    project_dir: String,
    extra_args: Option<Vec<String>>,
) -> Result<(), String> {
    if cfg!(any(target_os = "macos", windows)) {
        let mut args = vec!["build".to_string()];
        args.extend(extra_args.unwrap_or_default());
        let result = crate::esp_idf::run_shell_command(app_handle, "idf.py".into(), args, Some(project_dir)).await?;
        if !result.success {
            return Err(format!("idf.py failed (exit {:?}). ตรวจข้อความใน Terminal", result.code));
        }
        return Ok(());
    }
    let toolchain_dir = get_toolchain_dir(&app_handle)?;

    if !has_install_marker(&toolchain_dir) {
        return Err(
            "Toolchain is not installed yet. Please run download_toolchain() first.".to_string(),
        );
    }

    let project_path = std::path::PathBuf::from(&project_dir);
    if !project_path.exists() {
        return Err(format!("Project directory not found: {}", project_dir));
    }

    let idf_path = toolchain_dir.join("esp-idf");
    let tools_path = toolchain_dir.join(".espressif");

    if !idf_path.join("tools/idf.py").exists() {
        return Err(format!(
            "ESP-IDF not found in toolchain at {}",
            idf_path.display()
        ));
    }

    // หา Python จาก toolchain โดยตรง (ไม่พึ่ง venv launcher stub ที่มี hardcoded path)
    // Priority: 1) idf-python bundled  2) venv python (ถ้า pyvenv.cfg ถูก patch แล้ว)
    let (python_bin, python_venv) = find_toolchain_python(&tools_path).ok_or_else(|| {
        format!(
            "Cannot find Python in toolchain at {}. \
                Try clicking 'Repair Python Paths' or reinstall the toolchain.",
            tools_path.display()
        )
    })?;

    // สร้าง PATH ที่ชี้ไปยัง toolchain ของเรา
    let custom_path = build_toolchain_path(&tools_path);

    let mut args = vec!["build".to_string()];
    if let Some(extra) = extra_args {
        args.extend(extra);
    }

    // ── Auto-clean stale build directory ────────────────────────────────
    // Reuse the same detection logic from esp_idf.rs
    {
        let build_dir = project_path.join("build");
        if build_dir.exists() {
            let needs_clean =
                crate::esp_idf::is_build_dir_stale(&build_dir, &idf_path, &tools_path);
            if needs_clean {
                let _ = app_handle.emit(
                    "terminal-output",
                    "⚠️ Detected stale build directory. Auto-cleaning...".to_string(),
                );
                match std::fs::remove_dir_all(&build_dir) {
                    Ok(_) => {
                        let _ = app_handle.emit(
                            "terminal-output",
                            "✅ Build directory cleaned. CMake will reconfigure from scratch."
                                .to_string(),
                        );
                    }
                    Err(e) => {
                        let _ = app_handle.emit("terminal-output",
                            format!("⚠️ Failed to clean build dir: {}. Try manually deleting the 'build' folder.", e));
                    }
                }
            }
        }
    }

    let recovered_args = crate::esp_idf::recover_idf_build_args(&project_path, &args);
    if recovered_args != args {
        let _ = app_handle.emit("terminal-output",
            "⚠️ Build configuration is incomplete. Running reconfigure before build.".to_string());
    }
    args = recovered_args;

    emit_progress(&app_handle, "building", 0, "Starting build...");

    let app_clone = app_handle.clone();
    let python_bin_clone = python_bin.clone();
    let idf_py = idf_path.join("tools/idf.py");
    let idf_path_clone = idf_path.clone();
    let tools_path_clone = tools_path.clone();
    let python_venv_clone = python_venv.clone();
    let custom_path_clone = custom_path.clone();

    tokio::task::spawn_blocking(move || {
        use std::io::BufRead;
        use std::process::{Command, Stdio};

        let mut cmd = Command::new(&python_bin_clone);
        cmd.arg(&idf_py)
            .args(&args)
            .current_dir(&project_path)
            .env("IDF_PATH", &idf_path_clone)
            .env("IDF_TOOLS_PATH", &tools_path_clone)
            .env("IDF_PYTHON_ENV_PATH", &python_venv_clone)
            .env("PATH", &custom_path_clone)
            // Always set IDF_TARGET so cmake never has to guess from sdkconfig
            .env("IDF_TARGET", "esp32")
            // Enable ccache — dramatically speeds up rebuild times by caching
            // compiled objects across projects. Silently ignored if ccache is not installed.
            .env("IDF_CCACHE_ENABLE", "1")
            // Use all available CPU cores for parallel compilation
            .env(
                "NINJA_NUM_THREADS",
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .to_string(),
            )
            // Force Python to use UTF-8 regardless of Windows system locale (cp874, cp932, etc.)
            // This fixes kconfgen UnicodeDecodeError on non-English Windows machines.
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONLEGACYWINDOWSSTDIO", "0");
        if let Some(rom_elf_dir) = crate::esp_idf::find_esp_rom_elf_dir(&tools_path_clone) {
            cmd.env("ESP_ROM_ELF_DIR", rom_elf_dir);
        }
        // Inject ccache into PATH if available. Searches common install locations
        // without hardcoding any version-specific path — works on any machine.
        if let Some(ccache_dir) = find_ccache_dir() {
            let current_path = cmd
                .get_envs()
                .find(|(k, _)| *k == "PATH")
                .and_then(|(_, v)| v)
                .map(|v| v.to_os_string())
                .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default());
            let mut new_path = ccache_dir.into_os_string();
            new_path.push(";");
            new_path.push(current_path);
            cmd.env("PATH", new_path);
        }
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Failed to start build: {}", e))?;

        let stdout = child.stdout.take().ok_or("Failed to capture stdout")?;
        let stderr = child.stderr.take().ok_or("Failed to capture stderr")?;

        let app_out = app_clone.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = app_out.emit("terminal-output", &line);
            }
        });

        let app_err = app_clone.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = app_err.emit("terminal-output", format!("\x1b[31m{}\x1b[0m", line));
            }
        });

        let status = child
            .wait()
            .map_err(|e| format!("Build process error: {}", e))?;

        if status.success() {
            let _ = app_clone.emit(
                "toolchain-progress",
                ToolchainProgress {
                    stage: "done".to_string(),
                    percent: 100,
                    message: "Build complete! Firmware is ready.".to_string(),
                },
            );
            Ok(())
        } else {
            Err("Build failed. Check terminal output for details.".to_string())
        }
    })
    .await
    .map_err(|e| format!("Task panicked: {}", e))?
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn find_first_venv(python_env_dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(python_env_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("idf") && name.contains("_py") && name.ends_with("_env") {
            return Some(entry.path());
        }
    }
    None
}

/// Find Python that will actually work on the current machine.
///
/// Strategy (most reliable first):
///   1. Bundled idf-python inside toolchain/tools/idf-python/<ver>/python.exe
///      — This is the standalone CPython that ESP-IDF ships, no venv stub involved.
///   2. Venv launcher in python_env/<env>/Scripts/python.exe
///      — Only works if pyvenv.cfg has been patched to point to the current machine.
///
/// Returns (python_binary, venv_directory).
fn find_toolchain_python(tools_path: &Path) -> Option<(PathBuf, PathBuf)> {
    let venv_dir = find_first_venv(&tools_path.join("python_env"))?;

    // ── Option 1: bundled idf-python (preferred — machine-independent) ─────
    let idf_python_bin = find_bundled_python(tools_path);
    if let Some(ref bin) = idf_python_bin {
        if bin.exists() {
            eprintln!("[Toolchain] Using bundled idf-python: {}", bin.display());
            return Some((bin.clone(), venv_dir.clone()));
        }
    }

    // ── Option 2: venv launcher (works only after pyvenv.cfg patch) ─────────
    // Read home= from pyvenv.cfg and verify that Python actually exists there.
    let cfg_path = venv_dir.join("pyvenv.cfg");
    if let Ok(cfg) = std::fs::read_to_string(&cfg_path) {
        let home = cfg
            .lines()
            .find(|l| l.trim().to_lowercase().starts_with("home") && l.contains('='))
            .and_then(|l| l.split_once('=').map(|(_, value)| value))
            .map(|s| s.trim().to_string());

        if let Some(home_dir) = home {
            let home_path = PathBuf::from(&home_dir);
            // Verify the home= Python actually exists on THIS machine
            let home_python = if cfg!(windows) {
                home_path.join("python.exe")
            } else {
                home_path.join("python3")
            };
            if home_python.exists() {
                // home= is valid — the venv launcher should work
                let venv_python = if cfg!(windows) {
                    venv_dir.join("Scripts").join("python.exe")
                } else {
                    venv_dir.join("bin").join("python3")
                };
                if venv_python.exists() {
                    eprintln!(
                        "[Toolchain] Using venv python (home= valid): {}",
                        venv_python.display()
                    );
                    return Some((venv_python, venv_dir));
                }
            } else {
                // home= points to a path that is unavailable on this machine — auto-patch now
                eprintln!(
                    "[Toolchain] pyvenv.cfg home= not found ({}), auto-patching...",
                    home_dir
                );
                if let Some(ref fresh_python) = idf_python_bin {
                    // Patch pyvenv.cfg inline
                    let new_home = fresh_python
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let patched = cfg
                        .lines()
                        .map(|line| {
                            if line.trim().to_lowercase().starts_with("home") && line.contains('=')
                            {
                                format!("home = {}", new_home)
                            } else {
                                line.to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\r\n");
                    let _ = std::fs::write(&cfg_path, &patched);
                    eprintln!(
                        "[Toolchain] Patched {} home= → {}",
                        cfg_path.display(),
                        new_home
                    );
                    return Some((fresh_python.clone(), venv_dir));
                }
            }
        }
    }

    None
}

/// Find the bundled idf-python binary in the toolchain tools directory.
/// Searches: tools/idf-python/<version>/python.exe and similar layouts.
fn find_bundled_python(tools_path: &Path) -> Option<PathBuf> {
    let idf_python_root = tools_path.join("tools").join("idf-python");
    if idf_python_root.is_dir() {
        let mut versions: Vec<PathBuf> = std::fs::read_dir(&idf_python_root)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        versions.sort(); // highest version last
        versions.reverse();
        for ver_dir in &versions {
            // python.exe directly in version dir (e.g. idf-python/3.11.2/python.exe)
            if cfg!(windows) {
                let candidate = ver_dir.join("python.exe");
                if candidate.exists() {
                    return Some(candidate);
                }
            } else {
                for name in &["python3", "python"] {
                    let candidate = ver_dir.join(name);
                    if candidate.exists() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    // Fallback: scan tools/tools/ at depth ≤3
    find_python_in_dir(&tools_path.join("tools"), 0, 3)
        .or_else(|| find_python_in_dir(tools_path, 0, 3))
}

/// Walk a directory tree looking for python.exe / python3 (max_depth limit).
fn find_python_in_dir(dir: &Path, depth: u32, max_depth: u32) -> Option<PathBuf> {
    if depth > max_depth {
        return None;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if name == "python.exe" || name == "python3" || name == "python" {
                return Some(p);
            }
        } else if p.is_dir() {
            dirs.push(p);
        }
    }
    for d in dirs {
        if let Some(found) = find_python_in_dir(&d, depth + 1, max_depth) {
            return Some(found);
        }
    }
    None
}

/// Called at app startup: silently patch pyvenv.cfg files so Python paths always
/// reflect the current machine's toolchain install location.
/// Safe to call even if toolchain is not installed (no-op).
#[cfg(not(windows))]
pub fn auto_repair_on_startup(toolchain_dir: &Path) {
    // Native virtualenvs must retain their real base Python, not point at bin/.
    #[cfg(target_os = "macos")]
    { let _ = toolchain_dir; return; }
    if !toolchain_dir.join(SENTINEL_FILE).exists() {
        return;
    }
    if let Err(e) = patch_venv_paths(toolchain_dir) {
        eprintln!("[Startup] pyvenv auto-repair warning: {}", e);
    } else {
        eprintln!("[Startup] pyvenv paths verified/patched for this machine.");
    }
}

/// Patch all pyvenv.cfg files found under `toolchain_dir` so that the `home =` line
/// points to the **bundled** idf-python bin directory on the current machine.
///
/// Background: Python venvs store an absolute `home =` path in pyvenv.cfg that
/// references the Python interpreter used to create the venv.  When the toolchain
/// ZIP was built on another machine, that absolute path is
/// baked in and will not exist on any other PC, causing:
///   No Python at '<path-from-another-machine>' error.
///
/// We fix this by:
///   1. Finding the bundled idf-python executable under toolchain/tools/idf-python/
///   2. Rewriting `home = <anything>` → `home = <bundled_python_dir>` in every pyvenv.cfg.
#[cfg(not(windows))]
fn patch_venv_paths(toolchain_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    { let _ = toolchain_dir; return Ok(()); }
    // ── Step 1: locate bundled idf-python ─────────────────────────────────
    // Expected layout after extraction:
    //   toolchain/tools/idf-python/<version>/python.exe   (Windows)
    //   toolchain/tools/idf-python/<version>/python3      (Unix)
    let tools_dir = toolchain_dir.join("tools");
    let idf_python_dir = tools_dir.join("idf-python");

    let bundled_python_bin_dir: Option<PathBuf> = (|| -> Option<PathBuf> {
        // Walk: idf-python/<version>/python.exe
        if idf_python_dir.is_dir() {
            let versions: Vec<_> = std::fs::read_dir(&idf_python_dir)
                .ok()?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            for ver in &versions {
                // Direct python.exe in version dir
                if cfg!(windows) {
                    if ver.join("python.exe").exists() {
                        return Some(ver.clone());
                    }
                } else {
                    if ver.join("python3").exists() || ver.join("python").exists() {
                        return Some(ver.clone());
                    }
                }
                // python.exe inside bin/
                let bin = ver.join("bin");
                if bin.exists() {
                    return Some(bin);
                }
            }
        }
        // Fallback: scan tools/ for any directory containing python.exe at depth ≤3
        find_python_dir(&tools_dir, 0, 3)
    })();

    // ── Step 2: find all pyvenv.cfg files under toolchain/ ────────────────
    let mut cfg_files: Vec<PathBuf> = Vec::new();
    collect_pyvenv_cfgs(toolchain_dir, &mut cfg_files);

    if cfg_files.is_empty() {
        eprintln!(
            "[Patch] No pyvenv.cfg found under {} — skipping patch",
            toolchain_dir.display()
        );
        return Ok(());
    }

    eprintln!("[Patch] Found {} pyvenv.cfg file(s)", cfg_files.len());

    // ── Step 3: rewrite `home = ...` in each cfg ──────────────────────────
    for cfg_path in &cfg_files {
        let content = match std::fs::read_to_string(cfg_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[Patch] Cannot read {}: {}", cfg_path.display(), e);
                continue;
            }
        };

        // Determine the correct `home` value:
        // Prefer bundled idf-python dir; fall back to the venv's own Scripts/bin dir.
        let new_home: String = if let Some(ref bp) = bundled_python_bin_dir {
            bp.to_string_lossy().into_owned()
        } else {
            // If no bundled python found, keep the venv's own Scripts/bin
            let venv_dir = cfg_path.parent().unwrap_or(cfg_path);
            let bin = if cfg!(windows) {
                venv_dir.join("Scripts")
            } else {
                venv_dir.join("bin")
            };
            bin.to_string_lossy().into_owned()
        };

        let patched = content
            .lines()
            .map(|line| {
                let trimmed = line.trim();
                if trimmed.to_lowercase().starts_with("home") && trimmed.contains('=') {
                    format!("home = {}", new_home)
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\r\n"); // keep Windows line endings

        if let Err(e) = std::fs::write(cfg_path, &patched) {
            eprintln!("[Patch] Cannot write {}: {}", cfg_path.display(), e);
        } else {
            eprintln!(
                "[Patch] Patched {} → home = {}",
                cfg_path.display(),
                new_home
            );
        }
    }

    Ok(())
}

/// Recursively collect all `pyvenv.cfg` files under `dir` (max depth 8).
#[cfg(not(windows))]
fn collect_pyvenv_cfgs(dir: &Path, out: &mut Vec<PathBuf>) {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        if depth > 8 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, depth + 1, out);
            } else if p.file_name().map(|n| n == "pyvenv.cfg").unwrap_or(false) {
                out.push(p);
            }
        }
    }
    walk(dir, 0, out);
}

/// Walk `dir` up to `max_depth` and return the first directory containing python.exe / python3.
#[cfg(not(windows))]
fn find_python_dir(dir: &Path, depth: u32, max_depth: u32) -> Option<PathBuf> {
    if depth > max_depth {
        return None;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if name == "python.exe" || name == "python3" || name == "python" {
                return p.parent().map(|d| d.to_path_buf());
            }
        } else if p.is_dir() {
            if let Some(found) = find_python_dir(&p, depth + 1, max_depth) {
                return Some(found);
            }
        }
    }
    None
}

fn build_toolchain_path(tools_path: &Path) -> std::ffi::OsString {
    let mut paths: Vec<PathBuf> = Vec::new();

    // 1. venv Scripts/bin (Python) — must come first so idf.py picks up the right python
    if let Some(venv) = find_first_venv(&tools_path.join("python_env")) {
        let bin = if cfg!(windows) {
            venv.join("Scripts")
        } else {
            venv.join("bin")
        };
        if bin.exists() {
            paths.push(bin);
        }
    }
    // Also add bundled idf-python directory
    if let Some(py) = find_bundled_python(tools_path) {
        if let Some(py_dir) = py.parent() {
            paths.push(py_dir.to_path_buf());
        }
    }

    // 2. Scan .espressif/tools/ — adds ninja, cmake, compiler bin dirs, etc.
    //    Uses scan_esp_tool_dirs which handles BOTH:
    //      <tool>/<ver>/bin/<exe>  (cmake, gcc, ...)
    //      <tool>/<ver>/<exe>      (ninja.exe directly in version dir)
    scan_esp_tool_dirs(&tools_path.join("tools"), &mut paths);
    scan_esp_tool_dirs(tools_path, &mut paths);

    // 3. System PATH (fallback)
    if let Some(system_path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&system_path));
    }

    std::env::join_paths(paths).unwrap_or_else(|_| std::ffi::OsString::from(""))
}

/// Find the directory containing ccache.exe on any machine, regardless of how it was installed.
/// Checks (in priority order):
///   1. System PATH — already in PATH (simplest, covers most cases)
///   2. WinGet packages dir — dynamically scans, any version
///   3. Chocolatey
///   4. Scoop (user or system)
///   5. Common manual install locations
///
/// Returns the *directory* containing ccache.exe, or None if not found anywhere.
fn find_ccache_dir() -> Option<PathBuf> {
    // 1. Already in PATH — check first, zero overhead
    if which_in_path("ccache") {
        return None; // already findable, no need to inject
    }

    // 2. WinGet packages — scan dynamically (no hardcoded version)
    let candidates_winget = [
        std::env::var("LOCALAPPDATA").unwrap_or_default() + "\\Microsoft\\WinGet\\Packages",
        std::env::var("PROGRAMFILES").unwrap_or_default() + "\\WinGet\\Packages",
    ];
    for base in &candidates_winget {
        let base = PathBuf::from(base);
        if let Ok(entries) = std::fs::read_dir(&base) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if name.starts_with("ccache") {
                    // Recurse one level to find the bin dir with ccache.exe
                    if let Some(dir) = find_exe_in_dir(&entry.path(), "ccache.exe", 2) {
                        return Some(dir);
                    }
                }
            }
        }
    }

    // 3. Chocolatey
    let choco = PathBuf::from(
        std::env::var("ChocolateyInstall")
            .unwrap_or_else(|_| "C:\\ProgramData\\chocolatey".to_string()),
    )
    .join("bin");
    if choco.join("ccache.exe").exists() {
        return Some(choco);
    }

    // 4. Scoop (user install, then system-wide)
    let scoop_candidates = [
        std::env::var("USERPROFILE").unwrap_or_default() + "\\scoop\\shims",
        "C:\\ProgramData\\scoop\\shims".to_string(),
        std::env::var("USERPROFILE").unwrap_or_default() + "\\scoop\\apps\\ccache\\current",
    ];
    for s in &scoop_candidates {
        let p = PathBuf::from(s);
        if p.join("ccache.exe").exists() {
            return Some(p);
        }
    }

    // 5. Common manual install locations
    let manual = [
        "C:\\ccache",
        "C:\\tools\\ccache",
        "C:\\Program Files\\ccache",
    ];
    for m in &manual {
        let p = PathBuf::from(m);
        if p.join("ccache.exe").exists() {
            return Some(p);
        }
    }

    None
}

/// Check if an executable is already visible in the process's PATH.
fn which_in_path(exe: &str) -> bool {
    let exe_name = if cfg!(windows) {
        format!("{exe}.exe")
    } else {
        exe.to_string()
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(&exe_name).exists() {
                return true;
            }
        }
    }
    false
}

/// Recursively search `root` up to `max_depth` levels deep for a file named `exe_name`.
/// Returns the *parent directory* of the found executable.
fn find_exe_in_dir(root: &Path, exe_name: &str, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 {
        return None;
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .as_deref()
                    == Some(&exe_name.to_lowercase())
                {
                    return path.parent().map(|p| p.to_path_buf());
                }
            } else if path.is_dir() {
                if let Some(found) = find_exe_in_dir(&path, exe_name, max_depth - 1) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Scan an ESP-IDF tools directory structure and collect all directories that
/// contain executable files.  Handles the two common ESP-IDF tool layouts:
///   a) <tool>/<version>/bin/<exe>      → adds bin/
///   b) <tool>/<version>/<exe>          → adds version/ directly (ninja, idf-python)
///   c) <tool>/<variant>/<ver>/bin/     → adds bin/ (xtensa-esp-elf sub-variants)
fn scan_esp_tool_dirs(tools_dir: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(tools) = std::fs::read_dir(tools_dir) else {
        return;
    };
    for tool_entry in tools.flatten() {
        let tool_path = tool_entry.path();
        if !tool_path.is_dir() {
            continue;
        }
        let Ok(versions) = std::fs::read_dir(&tool_path) else {
            continue;
        };
        for ver_entry in versions.flatten() {
            let ver_path = ver_entry.path();
            if !ver_path.is_dir() {
                continue;
            }
            // Layout a: bin/ subdir
            let bin_dir = ver_path.join("bin");
            if bin_dir.is_dir() {
                paths.push(bin_dir);
            }
            // Layout b: executables directly in version dir
            if dir_has_executables(&ver_path) {
                paths.push(ver_path.clone());
            }
            // Layout c: one more level deep
            let Ok(sub_entries) = std::fs::read_dir(&ver_path) else {
                continue;
            };
            for sub_entry in sub_entries.flatten() {
                let sub = sub_entry.path();
                if !sub.is_dir() {
                    continue;
                }
                let sub_bin = sub.join("bin");
                if sub_bin.is_dir() {
                    paths.push(sub_bin);
                }
                if dir_has_executables(&sub) {
                    paths.push(sub);
                }
            }
        }
    }
}

/// Returns true if a directory directly contains at least one executable file.
fn dir_has_executables(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if cfg!(windows) {
            if p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
            {
                return true;
            }
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = p.metadata() {
                    if meta.permissions().mode() & 0o111 != 0 {
                        return true;
                    }
                }
            }
        }
    }
    false
}

// ── Google Drive Token Extractor ──────────────────────────────────────────────

/// หา download confirmation token จาก HTML ที่ Google Drive ส่งมา
/// Google Drive ใช้ form action หรือ query param หลายรูปแบบ
fn extract_gdrive_token(html: &str) -> Option<String> {
    for pattern in &["confirm=", "&amp;confirm="] {
        if let Some(pos) = html.find(pattern) {
            let rest = &html[pos + pattern.len()..];
            let token: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !token.is_empty() && token != "t" {
                return Some(token);
            }
        }
    }
    None
}

// ── Unit Tests ────────────────────────────────────────────────────────────────
// Pure-logic tests for URL resolution, token extraction and filesystem scans.

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn install_lock_rejects_concurrent_attempt_and_releases_on_drop() {
        let flag = Arc::new(AtomicBool::new(false));
        let first = try_acquire_install(flag.clone()).unwrap();
        assert_eq!(
            try_acquire_install(flag.clone()).unwrap_err(),
            "already_in_progress"
        );

        drop(first);
        assert!(try_acquire_install(flag).is_ok());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn failed_activation_restores_the_previous_sdk_and_rejects_an_archived_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let final_dir = tmp.path().join("toolchain");
        let staging_dir = tmp.path().join("toolchain.installing");
        fs::create_dir_all(&final_dir).unwrap();
        fs::write(final_dir.join(SENTINEL_FILE), "previous").unwrap();
        fs::create_dir_all(&staging_dir).unwrap();
        fs::write(staging_dir.join(SENTINEL_FILE), TOOLCHAIN_VERSION).unwrap();

        let error = activate_toolchain(&staging_dir, &final_dir).await.unwrap_err();
        assert!(error.contains("idf.py"), "{error}");
        assert!(!has_install_marker(&staging_dir));
        assert_eq!(fs::read_to_string(final_dir.join(SENTINEL_FILE)).unwrap(), "previous");
    }

    #[cfg(all(not(target_os = "macos"), not(windows)))]
    #[tokio::test]
    async fn activation_patches_python_to_final_path_before_becoming_ready() {
        let temp = tempfile::tempdir().unwrap();
        let installed = temp.path().join("toolchain");
        let staging = temp.path().join("toolchain.installing");
        let python = staging.join("tools/idf-python/3.11.2");
        let venv = staging.join("tools/python_env/idf5.5_py3.11_env");
        fs::create_dir_all(&python).unwrap();
        fs::create_dir_all(&venv).unwrap();
        fs::write(python.join(if cfg!(windows) { "python.exe" } else { "python3" }), "fixture").unwrap();
        fs::write(venv.join("pyvenv.cfg"), "home = stale-machine-path\n").unwrap();
        assert!(!has_install_marker(&installed));
        activate_toolchain(&staging, &installed).await.unwrap();
        let config = fs::read_to_string(installed.join("tools/python_env/idf5.5_py3.11_env/pyvenv.cfg")).unwrap();
        let home = config.lines().find_map(|line| line.strip_prefix("home = ")).unwrap();
        assert_eq!(dunce::canonicalize(home).unwrap(), dunce::canonicalize(installed.join("tools/idf-python/3.11.2")).unwrap());
        assert!(!config.contains(".installing"));
        assert!(!staging.exists());
        assert!(has_install_marker(&installed));
    }

    // ── extract_gdrive_token ──────────────────────────────────────────────────

    #[test]
    fn gdrive_token_extracted_from_confirm_param() {
        let html = "https://drive.usercontent.google.com/download?id=1&confirm=Abc_9-X&x=y";
        assert_eq!(extract_gdrive_token(html), Some("Abc_9-X".to_string()));
    }

    #[test]
    fn gdrive_token_extracted_after_html_entity() {
        // First "confirm=" yields empty token → must fall through to "&amp;confirm="
        let html = "confirm=&amp;confirm=z12_3";
        assert_eq!(extract_gdrive_token(html), Some("z12_3".to_string()));
    }

    #[test]
    fn gdrive_token_bare_t_is_rejected() {
        // "t" is the placeholder sentinel — must not be treated as a real token
        assert_eq!(extract_gdrive_token("?id=x&confirm=t"), None);
    }

    #[test]
    fn gdrive_token_absent_returns_none() {
        assert_eq!(extract_gdrive_token("nothing to see here"), None);
    }

    // ── resolve_download_url ──────────────────────────────────────────────────

    #[test]
    fn resolve_download_url_passthrough_non_gdrive() {
        let url = "https://example.com/toolchain.zip";
        assert_eq!(resolve_download_url(url), url);
    }

    #[test]
    fn resolve_download_url_file_d_form() {
        let out = resolve_download_url("https://drive.google.com/file/d/FILE123/view?usp=sharing");
        assert!(
            out.contains("download?id=FILE123"),
            "expected FILE123 in rewritten URL, got: {}",
            out
        );
        assert!(out.contains("confirm=t"));
    }

    #[test]
    fn resolve_download_url_query_id_form() {
        let out = resolve_download_url("https://docs.google.com/uc?id=ABC456&export=download");
        assert!(
            out.contains("download?id=ABC456"),
            "expected ABC456 in rewritten URL, got: {}",
            out
        );
    }

    #[test]
    fn resolve_download_url_gdrive_without_id_is_passthrough() {
        let url = "https://drive.google.com/folder";
        assert_eq!(resolve_download_url(url), url);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn marker_alone_or_missing_or_broken_python_never_reports_ready() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("เครื่อง ทดสอบ");
        fs::create_dir_all(&root).unwrap();
        let status = windows_status(&root, Err("missing SDK".into())).await;
        assert_eq!(status["status"], "not_installed");
        fs::write(root.join(SENTINEL_FILE), "1.0.1").unwrap();
        let status = windows_status(&root, Err("missing SDK".into())).await;
        assert_eq!(status["status"], "needs_repair");
        assert!(status["message"].as_str().unwrap().contains("idf.py"));

        let framework = root.join("frameworks/esp-idf-v5.5.4/tools");
        let scripts = root.join("tools/python_env/idf5.5_py3.11_env/Scripts");
        fs::create_dir_all(&framework).unwrap();
        fs::create_dir_all(&scripts).unwrap();
        fs::write(framework.join("idf.py"), "# fixture").unwrap();
        let pair = crate::esp_idf::resolve_managed_idf_pair(&root).unwrap();
        let missing = windows_status(&root, Ok(pair.clone())).await;
        assert_eq!(missing["status"], "needs_repair");
        assert!(missing["message"].as_str().unwrap().contains("Python"));

        fs::write(scripts.join("python.exe"), "invalid executable").unwrap();
        let broken = windows_status(&root, Ok(pair)).await;
        assert_eq!(broken["status"], "needs_repair");
        assert!(broken["message"].as_str().unwrap().contains("python.exe"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn repair_only_changes_active_config_and_propagates_read_write_and_launch_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ชื่อ ไทย");
        let framework = root.join("frameworks/esp-idf-v5.5.4/tools");
        let venv = root.join("tools/python_env/idf5.5_py3.11_env");
        let python = root.join("tools/idf-python/3.11.2");
        fs::create_dir_all(&framework).unwrap();
        fs::create_dir_all(venv.join("Scripts")).unwrap();
        fs::create_dir_all(&python).unwrap();
        fs::write(framework.join("idf.py"), "# fixture").unwrap();
        fs::write(framework.join("pyvenv.cfg"), "other venv").unwrap();
        fs::write(python.join("python.exe"), "fixture").unwrap();
        fs::write(venv.join("Scripts/python.exe"), "invalid executable").unwrap();

        let cfg = venv.join("pyvenv.cfg");
        let error = repair_and_verify(&root).await.unwrap_err();
        assert!(
            error.contains("Cannot read") && error.contains("pyvenv.cfg"),
            "{error}"
        );
        let stale = "home = stale\r\nversion = 3.11.2\r\n";
        fs::write(&cfg, stale).unwrap();
        let writable = fs::metadata(&cfg).unwrap().permissions();
        let mut readonly = writable.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&cfg, readonly).unwrap();
        fs::write(root.join(SENTINEL_FILE), "1.0.1").unwrap();
        let failed = verify_and_mark(&root).await;
        fs::set_permissions(&cfg, writable).unwrap();
        assert!(failed.unwrap_err().contains("Cannot write"));
        assert!(!has_install_marker(&root));
        let pair = crate::esp_idf::resolve_managed_idf_pair(&root).unwrap();
        assert_eq!(
            windows_status(&root, Ok(pair)).await["status"],
            "needs_repair"
        );
        assert_eq!(fs::read_to_string(&cfg).unwrap(), stale);

        let error = repair_and_verify(&root).await.unwrap_err();
        assert!(error.contains("python.exe"), "{error}");
        let home = format!("home = {}", dunce::canonicalize(&python).unwrap().display());
        assert_eq!(
            fs::read_to_string(&cfg).unwrap(),
            format!("{home}\r\nversion = 3.11.2\r\n")
        );
        assert_eq!(
            fs::read_to_string(framework.join("pyvenv.cfg")).unwrap(),
            "other venv"
        );
        assert!(!has_install_marker(&root));
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires a real Windows SDK in VIBEKIDBRIGHT_TEST_SDK"]
    async fn existing_windows_sdk_is_ready_and_custom_paths_take_precedence() {
        let root = PathBuf::from(std::env::var_os("VIBEKIDBRIGHT_TEST_SDK").unwrap());
        let pair = crate::esp_idf::resolve_managed_idf_pair(&root).unwrap();
        let report = windows_status(&root, Ok(pair.clone())).await;
        assert_eq!(report["status"], "ready", "{report}");
        assert_eq!(report["managed"], true);
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(SENTINEL_FILE), "broken").unwrap();
        let custom = windows_status(tmp.path(), Ok(pair)).await;
        assert_eq!(custom["status"], "ready", "{custom}");
        assert_eq!(custom["managed"], false);
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires an unpacked disposable SDK copy in VIBEKIDBRIGHT_TEST_STAGING"]
    async fn activate_and_repair_disposable_windows_sdk() {
        let staging = PathBuf::from(std::env::var_os("VIBEKIDBRIGHT_TEST_STAGING").unwrap());
        assert!(staging.ends_with("toolchain.installing") && !has_install_marker(&staging));
        let root = staging.with_extension("");
        assert!(!root.exists() && !root.with_extension("backup").exists());
        activate_toolchain(&staging, &root).await.unwrap();
        let pair = crate::esp_idf::resolve_managed_idf_pair(&root).unwrap();
        let checked = windows_status(&root, Ok(pair.clone())).await;
        assert_eq!(checked["status"], "ready", "{checked}");
        let sdk = crate::windows_idf::Sdk::managed(&root).unwrap();
        let cfg = sdk.venv.join("pyvenv.cfg");
        let original = fs::read_to_string(&cfg).unwrap();
        assert!(original.contains(&root.display().to_string()));
        fs::write(
            &cfg,
            "home = Z:\\missing-idf-python\r\nversion = 3.11.2\r\n",
        )
        .unwrap();
        let broken = windows_status(&root, Ok(pair.clone())).await;
        assert_eq!(broken["status"], "needs_repair", "{broken}");
        verify_and_mark(&root).await.unwrap();
        let repaired = windows_status(&root, Ok(pair)).await;
        assert_eq!(repaired["status"], "ready", "{repaired}");
        fs::write(&cfg, original).unwrap();
    }
}

#[cfg(any(target_os = "macos", test))]
fn native_sdk(app: &AppHandle) -> Result<crate::macos_idf::Sdk, String> {
    if let Ok((idf,tools)) = crate::esp_idf::resolve_idf_paths(app) {
        return Ok(crate::macos_idf::Sdk {idf,tools});
    }
    crate::macos_idf::paths(&get_toolchain_dir(app)?,std::env::consts::ARCH)
}

#[cfg(any(target_os = "macos", test))]
async fn check_native_toolchain(app: AppHandle) -> Result<serde_json::Value,String> {
    let sdk=native_sdk(&app)?;
    let installed=sdk.idf.exists() || sdk.tools.exists();
    let display=sdk.tools.clone();
    let version = crate::macos_idf::sdk_series(&sdk.idf);
    let idf_path = sdk.idf.clone();
    let validation=tokio::task::spawn_blocking(move || crate::macos_idf::validate(&sdk,&AtomicBool::new(false)))
        .await.map_err(|e|e.to_string())?;
    Ok(match validation {
        Ok(_)=>serde_json::json!({"status":"ready","version":version,"path":display,"idf_path":idf_path,"platform":"macos"}),
        Err(error)=>serde_json::json!({"status":if installed {"needs_repair"}else{"not_installed"},"version":null,"path":display,
            "platform":"macos","message":if installed { format!("{error}\nตรวจ Manual Path หรือใช้ Auto Install เพื่อติดตั้งเครื่องมือของ Mac นี้") } else { String::new() }}),
    })
}

#[cfg(any(target_os = "macos", test))]
async fn download_native_toolchain(app: AppHandle, url: Option<String>, install_dir: Option<String>) -> Result<String,String> {
    cancel_flag().store(false,Ordering::SeqCst);
    if url.is_some_and(|u|!u.trim().is_empty()) {
        return Err("Custom ZIP installation is not supported on macOS. Clear the custom URL and use the native Mac installer.".into());
    }
    let app_data=app.path().app_data_dir().map_err(|e|e.to_string())?;
    let current=get_toolchain_dir(&app)?;
    let requested=install_dir.as_deref().map(Path::new);
    let root=requested.unwrap_or(&current).to_path_buf();
    crate::toolchain_storage::validate_location(&app_data,&root)?;
    crate::macos_idf::check_path(&root,"SDK install path")?;
    let sdk=crate::macos_idf::paths(&root,std::env::consts::ARCH)?;
    // A validated installation does not need another 12 GiB reservation.
    let check=sdk.clone();
    let validating_cancel=cancel_flag();
    let usable=tokio::task::spawn_blocking(move ||crate::macos_idf::validate(&check,&validating_cancel).is_ok()).await.map_err(|e|e.to_string())?;
    if cancel_flag().load(Ordering::SeqCst){return Err("Cancelled".into());}
    if !usable {crate::toolchain_storage::select_install_dir(&app_data,Some(&root))?;}
    let cancelled=cancel_flag();
    let worker_app=app.clone();let worker_root=root.clone();
    emit_progress(&app,"downloading",0,"Preparing native macOS ESP-IDF installation");
    let result=tokio::task::spawn_blocking(move ||crate::macos_idf::install(&worker_root,&cancelled,&|percent,line|{
        emit_progress(&worker_app,if percent<35 {"downloading"}else{"extracting"},percent,line);
    })).await.map_err(|e|e.to_string())?;
    let sdk=match result {Ok(sdk)=>sdk,Err(error)=>{
        emit_progress(&app,if cancel_flag().load(Ordering::SeqCst){"cancelled"}else{"error"},0,&error);
        return Err(error);
    }};
    if cancel_flag().load(Ordering::SeqCst){return Err("Cancelled".into());}
    crate::toolchain_storage::save_location(&app_data,&root)?;
    crate::esp_idf::save_native_idf_paths(&sdk)?;
    std::fs::write(root.join(SENTINEL_FILE),format!("macos-native-{}",crate::macos_idf::VERSION)).map_err(|e|e.to_string())?;
    emit_progress(&app,"done",100,"Native macOS compiler and Python environment verified");
    Ok(format!("Native macOS ESP-IDF installed at {}",sdk.idf.display()))
}

#[cfg(all(test,target_os="macos"))]
mod native_venv_preservation_tests {
    #[test] fn legacy_startup_and_repair_never_rewrite_a_native_home() {
        let root=tempfile::tempdir().unwrap();
        let file=root.path().join("tools/python_env/idf5.5_py3.12_env/pyvenv.cfg");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let original="home = /Library/Frameworks/Python.framework/Versions/3.12/bin\n";
        std::fs::write(&file,original).unwrap();
        std::fs::write(root.path().join(super::SENTINEL_FILE),"legacy").unwrap();
        super::auto_repair_on_startup(root.path());super::patch_venv_paths(root.path()).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(),original);
    }
}
