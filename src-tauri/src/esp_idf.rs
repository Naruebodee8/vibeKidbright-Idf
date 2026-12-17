use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

/// Windows: ซ่อน console window ที่โผล่ขึ้นมาระหว่าง idf.py/cmake/ninja
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn apply_no_window(cmd: &mut Command) {
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
}

static CACHED_ESP_IDF_CONFIG: OnceLock<Mutex<Option<serde_json::Value>>> = OnceLock::new();

#[derive(Clone, serde::Serialize, Debug, PartialEq, Eq)]
pub struct CommandOutcome {
    pub success: bool,
    pub code: Option<i32>,
}

fn wait_for_child(mut child: std::process::Child) -> Result<CommandOutcome, String> {
    let status = child
        .wait()
        .map_err(|e| format!("Failed to wait for command: {}", e))?;
    let outcome = CommandOutcome {
        success: status.success(),
        code: status.code(),
    };
    if outcome.success {
        Ok(outcome)
    } else {
        Err(format!(
            "Command failed with exit code {}",
            outcome
                .code
                .map_or_else(|| "unknown".to_string(), |code| code.to_string())
        ))
    }
}

const DEFAULT_ESP_IDF_VERSION: &str = "v5.5.1";
const ESP_IDF_REPO_URL: &str = "https://github.com/espressif/esp-idf.git";

// ── Persistent Config for custom paths ───────────────────────────────
// Stored in: %APPDATA%/vibeKidbright/config.json

fn esp_idf_config_path() -> std::path::PathBuf {
    let home = std::env::var("APPDATA")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    std::path::PathBuf::from(home)
        .join(".vibekidbright")
        .join("config.json")
}

pub(crate) fn invalidate_idf_environment() {
    *get_cached_config().lock().unwrap() = None;
    crate::ai_chat::invalidate_idf_path_cache();
}

fn read_esp_idf_config() -> serde_json::Value {
    let mut guard = get_cached_config().lock().unwrap();
    if let Some(config) = &*guard {
        return config.clone();
    }

    let path = esp_idf_config_path();
    let config = if path.exists() {
        let data = std::fs::read_to_string(&path).unwrap_or_default();
        serde_json::from_str(&data).unwrap_or(serde_json::json!({}))
    } else {
        serde_json::json!({})
    };

    *guard = Some(config.clone());
    config
}

fn write_esp_idf_config(config: &serde_json::Value) -> Result<(), String> {
    let path = esp_idf_config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| project_io_error(parent, e))?;
    }
    let bytes = serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?;
    std::fs::write(&path, bytes).map_err(|e| project_io_error(&path, e))?;
    invalidate_idf_environment();
    Ok(())
}

/// Check if the user has manually configured custom ESP-IDF paths in config
fn resolve_custom_config_paths() -> Option<(PathBuf, PathBuf)> {
    let config = read_esp_idf_config();
    let idf = config["custom_idf_path"].as_str()?;
    let tools = config["custom_tools_path"].as_str()?;
    if idf.is_empty() || tools.is_empty() {
        return None;
    }
    let idf_path = PathBuf::from(idf);
    let tools_path = PathBuf::from(tools);

    // Validate that paths actually exist on THIS machine.
    // If they don't exist (for example, after copying settings from another machine),
    // auto-clear the stale config so the installer toolchain is used instead.
    if !idf_path.exists() || !tools_path.exists() {
        eprintln!(
            "[ESP-IDF] Stale custom paths detected (not found on this machine): idf={} tools={} — clearing.",
            idf, tools
        );
        let mut stale = read_esp_idf_config();
        if let serde_json::Value::Object(ref mut map) = stale {
            map.remove("custom_idf_path");
            map.remove("custom_tools_path");
        }
        if let Err(error) = write_esp_idf_config(&stale) { eprintln!("{error}"); }
        return None;
    }

    if idf_path.join("tools/idf.py").exists() && tools_path.exists() {
        Some((idf_path, tools_path))
    } else {
        None
    }
}

fn runtime_root_dir(app_handle: &AppHandle) -> Result<PathBuf, String> {
    let app_data_dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data dir: {}", e))?;
    Ok(app_data_dir.join("esp-idf-runtime"))
}

fn runtime_default_paths(app_handle: &AppHandle) -> Result<(PathBuf, PathBuf), String> {
    let root = runtime_root_dir(app_handle)?;
    let idf_path = root.join(format!("esp-idf-{}", DEFAULT_ESP_IDF_VERSION));
    let tools_path = root.join(".espressif");
    Ok((idf_path, tools_path))
}

fn maybe_find_runtime_idf(app_handle: &AppHandle) -> Result<Option<PathBuf>, String> {
    let root = runtime_root_dir(app_handle)?;
    if !root.exists() {
        return Ok(None);
    }

    let mut idf_dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .map_err(|e| format!("Failed to read runtime dir {}: {}", root.display(), e))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("esp-idf-"))
                && path.join("tools/idf.py").exists()
        })
        .collect();

    idf_dirs.sort();
    Ok(idf_dirs.pop())
}

fn strip_unc_prefix(path: PathBuf) -> PathBuf {
    dunce::simplified(&path).to_path_buf()
}

fn canonical_idf_pair(idf_path: &Path, tools_path: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !idf_path.join("tools/idf.py").exists() {
        return Err(format!(
            "ESP-IDF not valid at {} (missing tools/idf.py)",
            idf_path.display()
        ));
    }
    if !tools_path.exists() {
        return Err(format!(
            "ESP-IDF tools path missing at {}",
            tools_path.display()
        ));
    }

    let idf_abs = strip_unc_prefix(
        idf_path
            .canonicalize()
            .map_err(|e| format!("Failed to canonicalize IDF path: {}", e))?,
    );
    let tools_abs = strip_unc_prefix(
        tools_path
            .canonicalize()
            .map_err(|e| format!("Failed to canonicalize tools path: {}", e))?,
    );
    Ok((idf_abs, tools_abs))
}

fn resolve_env_override() -> Option<(PathBuf, PathBuf)> {
    let idf = std::env::var_os("VIBEKIDBRIGHT_IDF_PATH")?;
    let tools = std::env::var_os("VIBEKIDBRIGHT_TOOLS_PATH")?;
    Some((PathBuf::from(idf), PathBuf::from(tools)))
}

fn venv_bin_dir(venv_path: &Path) -> PathBuf {
    if cfg!(target_os = "windows") {
        venv_path.join("Scripts")
    } else {
        venv_path.join("bin")
    }
}

fn venv_python_candidates(venv_path: &Path) -> Vec<PathBuf> {
    let bin_dir = venv_bin_dir(venv_path);
    if cfg!(target_os = "windows") {
        vec![bin_dir.join("python.exe")]
    } else {
        vec![bin_dir.join("python"), bin_dir.join("python3")]
    }
}

fn detect_host_python() -> Result<String, String> {
    for cmd in ["python3", "python"] {
        let Ok(status) = Command::new(cmd).arg("--version").status() else {
            continue;
        };
        if status.success() {
            return Ok(cmd.to_string());
        }
    }

    Err("Python was not found in PATH. Install Python 3 first.".to_string())
}

pub(crate) fn resolve_managed_idf_pair(toolchain_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    #[cfg(target_os = "macos")]
    if let Ok(sdk) = crate::macos_idf::paths(toolchain_dir, std::env::consts::ARCH) {
        if let Ok(pair) = canonical_idf_pair(&sdk.idf, &sdk.tools) { return Some(pair); }
    }
    let frameworks_dir = toolchain_dir.join("frameworks");
    let tools_dir = toolchain_dir.join("tools");

    if frameworks_dir.exists() && tools_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&frameworks_dir) {
            let mut idf_dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .map(|n| n.to_string_lossy().starts_with("esp-idf"))
                            .unwrap_or(false)
                        && p.join("tools/idf.py").exists()
                })
                .collect();
            idf_dirs.sort();
            if let Some(idf_dir) = idf_dirs.pop() {
                if let Ok(paths) = canonical_idf_pair(&idf_dir, &tools_dir) {
                    return Some(paths);
                }
            }
        }
    }
    // Single-archive installs made by older Windows releases.
    #[cfg(windows)]
    if let Ok(pair) = canonical_idf_pair(&toolchain_dir.join("esp-idf"), &toolchain_dir.join(".espressif")) {
        return Some(pair);
    }
    None
}

/// Resolve the ESP-IDF and tools paths (runtime, bundled, or dev fallback).
/// Priority: env override > user config > Happy Meal toolchain > runtime > bundled.
pub(crate) fn resolve_idf_paths(app_handle: &AppHandle) -> Result<(PathBuf, PathBuf), String> {
    // 1. Environment variable override
    if let Some((idf_path, tools_path)) = resolve_env_override() {
        if let Ok(paths) = canonical_idf_pair(&idf_path, &tools_path) {
            return Ok(paths);
        }
    }

    // 2. User-configured paths from GUI settings (highest user priority)
    if let Some((idf_path, tools_path)) = resolve_custom_config_paths() {
        if let Ok(paths) = canonical_idf_pair(&idf_path, &tools_path) {
            return Ok(paths);
        }
    }

    // 3. Happy Meal toolchain (ดาวน์โหลดจาก GitHub Release)
    //    โครงสร้างจริง: toolchain/frameworks/esp-idf-vX.X.X/  +  toolchain/tools/
    if let Ok(toolchain_dir) = crate::toolchain::get_toolchain_dir(app_handle) {
        if let Some(paths) = resolve_managed_idf_pair(&toolchain_dir) {
            return Ok(paths);
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(idf) = std::env::var_os("IDF_PATH") {
        let tools = std::env::var_os("IDF_TOOLS_PATH").map(PathBuf::from)
            .or_else(|| directories::BaseDirs::new().map(|base| base.home_dir().join(".espressif")));
        if let Some(tools) = tools {
            if let Ok(pair) = canonical_idf_pair(Path::new(&idf), &tools) { return Ok(pair); }
        }
    }

    // 4. Runtime ESP-IDF (ติดตั้งผ่าน setup_esp_idf command)
    if let Some(runtime_idf) = maybe_find_runtime_idf(app_handle)? {
        let tools = runtime_root_dir(app_handle)?.join(".espressif");
        if let Ok(paths) = canonical_idf_pair(&runtime_idf, &tools) {
            return Ok(paths);
        }
    }

    if let Ok((default_runtime_idf, default_runtime_tools)) = runtime_default_paths(app_handle) {
        if let Ok(paths) = canonical_idf_pair(&default_runtime_idf, &default_runtime_tools) {
            return Ok(paths);
        }
    }

    let resource_path = app_handle
        .path()
        .resource_dir()
        .map_err(|e| format!("Failed to get resource dir: {}", e))?;

    let idf_path = resource_path.join("esp-idf");
    let tools_path = resource_path.join(".espressif");

    if let Ok(paths) = canonical_idf_pair(&idf_path, &tools_path) {
        Ok(paths)
    } else {
        let dev_idf = PathBuf::from("../resources/esp-idf");
        let dev_tools = PathBuf::from("../resources/.espressif");
        if let Ok(paths) = canonical_idf_pair(&dev_idf, &dev_tools) {
            Ok(paths)
        } else {
            Err(
                "ESP-IDF not found. Run setup_esp_idf() on first launch to install platform-specific tools."
                    .to_string(),
            )
        }
    }
}

/// Find the Python binary and venv path inside the ESP-IDF virtual environment.
/// Returns (python_binary_path, venv_directory_path).
pub(crate) fn find_idf_python(tools_path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let python_env_dir = tools_path.join("python_env");
    if !python_env_dir.exists() {
        return Err(format!(
            "ESP-IDF python_env not found at {}",
            python_env_dir.display()
        ));
    }

    // Look for any idf*_py*_env directory
    let entries = std::fs::read_dir(&python_env_dir)
        .map_err(|e| format!("Cannot read Python environments at {}: {e}", python_env_dir.display()))?;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("idf") && name.contains("_py") && name.ends_with("_env") {
            let venv_path = entry.path();
            for python_bin in venv_python_candidates(&venv_path) {
                if python_bin.is_file() {
                    return Ok((python_bin, venv_path));
                }
            }
        }
    }

    Err(format!(
        "No ESP-IDF Python venv found in {}",
        python_env_dir.display()
    ))
}

/// Read the ESP-IDF version from version.txt to avoid git lookups.
fn read_idf_version(idf_path: &Path) -> String {
    let version_file = idf_path.join("version.txt");
    std::fs::read_to_string(&version_file)
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Scan an ESP-IDF tools directory and add all executable directories to `paths`.
/// Handles two common structures:
///   1. <tool>/<version>/bin/<exe>        → adds bin/
///   2. <tool>/<version>/<exe>            → adds version/ directly  (ninja, idf-python, ...)
///   3. <tool>/<variant>/<version>/bin/   → adds bin/  (xtensa-esp-elf variants)
fn scan_esp_tool_dirs(tools_dir: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(tools) = std::fs::read_dir(tools_dir) else {
        return;
    };
    for tool_entry in tools.flatten() {
        let tool_path = tool_entry.path();
        if !tool_path.is_dir() {
            continue;
        }
        // Each sub-directory is a "tool name" (e.g. ninja, cmake, xtensa-esp-elf)
        let Ok(versions) = std::fs::read_dir(&tool_path) else {
            continue;
        };
        for ver_entry in versions.flatten() {
            let ver_path = ver_entry.path();
            if !ver_path.is_dir() {
                continue;
            }
            // Does version dir have a bin/ subdir?
            let bin_dir = ver_path.join("bin");
            if bin_dir.is_dir() {
                paths.push(bin_dir);
            }
            // Does version dir itself contain executable files? (ninja, python, ...)
            if dir_has_executables(&ver_path) {
                paths.push(ver_path.clone());
            }
            // Some tools have one more level: <tool>/<variant>/<version>/bin/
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
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        if cfg!(windows) {
            if name.ends_with(".exe") {
                return true;
            }
        } else {
            // On Unix check execute bit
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

/// Build a PATH string that includes ESP-IDF toolchain directories.
pub(crate) fn build_idf_path(tools_path: &Path) -> OsString {
    let mut paths: Vec<PathBuf> = Vec::new();

    // 1. Scan .espressif/tools/ — handles ninja, cmake, compilers, idf-python
    scan_esp_tool_dirs(&tools_path.join("tools"), &mut paths);
    // Also scan the tools_path root in case structure is flat
    scan_esp_tool_dirs(tools_path, &mut paths);

    // 2. Also check config-saved tools dir for extra tools (Ninja/CMake from IDF manager)
    let config = read_esp_idf_config();
    if let Some(custom_tools) = config["custom_tools_path"].as_str() {
        let custom_tools_dir = PathBuf::from(custom_tools);
        if custom_tools_dir.join("tools") != tools_path.join("tools") {
            scan_esp_tool_dirs(&custom_tools_dir.join("tools"), &mut paths);
        }
        if custom_tools_dir != tools_path {
            scan_esp_tool_dirs(&custom_tools_dir, &mut paths);
        }
    }

    // 3. Add venv Scripts/bin dirs
    let python_env_dir = tools_path.join("python_env");
    if let Ok(entries) = std::fs::read_dir(&python_env_dir) {
        for entry in entries.flatten() {
            let bin = venv_bin_dir(&entry.path());
            if bin.exists() {
                paths.push(bin);
            }
        }
    }

    // 4. System PATH (fallback)
    if let Some(system_path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&system_path));
    }

    std::env::join_paths(paths).unwrap_or_else(|_| OsString::from(""))
}

pub fn find_esp_rom_elf_dir(tools_path: &Path) -> Option<String> {
    let elfs_dir = tools_path.join("esp-rom-elfs");
    if elfs_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&elfs_dir) {
            let mut subdirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort();
            if let Some(dir) = subdirs.pop() {
                let mut path_str = dir.to_string_lossy().into_owned();
                if !path_str.ends_with('/') && !path_str.ends_with('\\') {
                    path_str.push(std::path::MAIN_SEPARATOR);
                }
                return Some(path_str);
            }
        }
    }
    let elfs_dir_nested = tools_path.join("tools").join("esp-rom-elfs");
    if elfs_dir_nested.exists() {
        if let Ok(entries) = std::fs::read_dir(&elfs_dir_nested) {
            let mut subdirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort();
            if let Some(dir) = subdirs.pop() {
                let mut path_str = dir.to_string_lossy().into_owned();
                if !path_str.ends_with('/') && !path_str.ends_with('\\') {
                    path_str.push(std::path::MAIN_SEPARATOR);
                }
                return Some(path_str);
            }
        }
    }
    None
}

#[tauri::command]
pub async fn check_esp_idf(app_handle: AppHandle) -> Result<String, String> {
    #[cfg(windows)]
    {
        let report = crate::toolchain::check_toolchain(app_handle).await?;
        if report["status"] != "ready" {
            return Err(report["message"]
                .as_str()
                .unwrap_or("ESP-IDF is not installed. Open Setup / Repair ESP-IDF.")
                .into());
        }
        return Ok(format!(
            "Ready: ESP-IDF found at {}",
            report["idf_path"].as_str().unwrap_or_default()
        ));
    }
    #[cfg(not(windows))]
    {
        let (actual_idf_path, _tools) = resolve_idf_paths(&app_handle)?;
        #[cfg(target_os = "macos")]
        {
            let sdk = crate::macos_idf::Sdk {
                idf: actual_idf_path.clone(),
                tools: _tools,
            };
            tokio::task::spawn_blocking(move || {
                crate::macos_idf::validate(&sdk, &AtomicBool::new(false))
            })
            .await
            .map_err(|error| error.to_string())??;
        }
        Ok(format!(
            "Ready: ESP-IDF found at {}",
            actual_idf_path.display()
        ))
    }
}

// ── Custom Path Commands (called from Setup/Repair button) ──────────────────

#[tauri::command]
pub async fn get_idf_custom_paths() -> Result<serde_json::Value, String> {
    let config = read_esp_idf_config();
    Ok(serde_json::json!({
        "idf_path": config["custom_idf_path"].as_str().unwrap_or(""),
        "tools_path": config["custom_tools_path"].as_str().unwrap_or("")
    }))
}

#[tauri::command]
pub async fn set_idf_custom_paths(idf_path: String, tools_path: String) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        if idf_path.is_empty() || tools_path.is_empty() {
            return Err("เลือกทั้งโฟลเดอร์ ESP-IDF และ Tools เช่น ~/.espressif".into());
        }
        crate::macos_idf::check_path(Path::new(&idf_path), "ESP-IDF")?;
        crate::macos_idf::check_path(Path::new(&tools_path), "ESP-IDF Tools")?;
    }
    // Validate paths before saving
    let idf = PathBuf::from(&idf_path);
    let tools = PathBuf::from(&tools_path);

    if !idf_path.is_empty() && !idf.join("tools/idf.py").exists() {
        return Err(format!(
            "Invalid ESP-IDF path: 'tools/idf.py' not found in '{}'",
            idf_path
        ));
    }
    if !tools_path.is_empty() && !tools.exists() {
        return Err(format!("Tools path does not exist: '{}'", tools_path));
    }

    let mut config = read_esp_idf_config();
    if let serde_json::Value::Object(ref mut map) = config {
        map.insert("custom_idf_path".to_string(), serde_json::json!(idf_path));
        map.insert(
            "custom_tools_path".to_string(),
            serde_json::json!(tools_path),
        );
    }
    write_esp_idf_config(&config)?;
    Ok(format!(
        "ESP-IDF paths saved: {} | {}",
        idf_path, tools_path
    ))
}

#[tauri::command]
pub async fn clear_idf_custom_paths() -> Result<(), String> {
    let mut config = read_esp_idf_config();
    if let serde_json::Value::Object(ref mut map) = config {
        map.remove("custom_idf_path");
        map.remove("custom_tools_path");
    }
    write_esp_idf_config(&config)?;
    Ok(())
}

#[tauri::command]
pub async fn setup_esp_idf(
    app_handle: AppHandle,
    version: Option<String>,
    targets: Option<Vec<String>>,
) -> Result<String, String> {
    let mut requested_version = version
        .unwrap_or_else(|| DEFAULT_ESP_IDF_VERSION.to_string())
        .trim()
        .to_string();
    if requested_version.is_empty() {
        requested_version = DEFAULT_ESP_IDF_VERSION.to_string();
    }
    if !requested_version.starts_with('v') {
        requested_version = format!("v{}", requested_version);
    }

    let target_list = targets
        .unwrap_or_else(|| vec!["all".to_string()])
        .into_iter()
        .filter(|t| !t.trim().is_empty())
        .collect::<Vec<_>>();
    let targets_arg = if target_list.is_empty() {
        "all".to_string()
    } else {
        target_list.join(",")
    };

    let runtime_root = runtime_root_dir(&app_handle)?;
    std::fs::create_dir_all(&runtime_root)
        .map_err(|e| format!("Failed to create runtime directory: {}", e))?;

    let idf_path = runtime_root.join(format!("esp-idf-{}", requested_version));
    let tools_path = runtime_root.join(".espressif");

    if let Ok((idf_abs, tools_abs)) = canonical_idf_pair(&idf_path, &tools_path) {
        if find_idf_python(&tools_abs).is_ok() {
            return Ok(format!(
                "ESP-IDF already installed at {}",
                idf_abs.display()
            ));
        }
    }

    if !idf_path.exists() {
        let req_ver = requested_version.clone();
        let idf_p = idf_path.clone();
        let clone_output = tokio::task::spawn_blocking(move || {
            Command::new("git")
                .arg("clone")
                .arg("--depth")
                .arg("1")
                .arg("--branch")
                .arg(&req_ver)
                .arg(ESP_IDF_REPO_URL)
                .arg(&idf_p)
                .output()
                .map_err(|e| format!("Failed to run git clone: {}", e))
        })
        .await
        .map_err(|e| format!("Task panicked: {}", e))??;

        if !clone_output.status.success() {
            return Err(format!(
                "Failed to clone ESP-IDF {}: {}",
                requested_version,
                String::from_utf8_lossy(&clone_output.stderr)
            ));
        }
    }

    let python_cmd = detect_host_python()?;
    let idf_tools_py = idf_path.join("tools/idf_tools.py");
    if !idf_tools_py.exists() {
        return Err(format!(
            "Invalid ESP-IDF checkout at {} (missing tools/idf_tools.py)",
            idf_path.display()
        ));
    }

    let py_cmd = python_cmd.clone();
    let tools_py = idf_tools_py.clone();
    let targets = targets_arg.clone();
    let idf_p = idf_path.clone();
    let tools_p = tools_path.clone();

    let install_status = tokio::task::spawn_blocking(move || {
        Command::new(&py_cmd)
            .arg(&tools_py)
            .arg("install")
            .arg("--targets")
            .arg(&targets)
            .env("IDF_PATH", &idf_p)
            .env("IDF_TOOLS_PATH", &tools_p)
            .status()
            .map_err(|e| format!("Failed to run idf_tools.py install: {}", e))
    })
    .await
    .map_err(|e| format!("Task panicked: {}", e))??;
    if !install_status.success() {
        return Err(
            "idf_tools.py install failed. Check network/proxy and rerun setup_esp_idf()."
                .to_string(),
        );
    }

    let py_cmd = python_cmd.clone();
    let tools_py = idf_tools_py.clone();
    let idf_p = idf_path.clone();
    let tools_p = tools_path.clone();

    let pyenv_status = tokio::task::spawn_blocking(move || {
        Command::new(&py_cmd)
            .arg(&tools_py)
            .arg("install-python-env")
            .env("IDF_PATH", &idf_p)
            .env("IDF_TOOLS_PATH", &tools_p)
            .status()
            .map_err(|e| format!("Failed to run idf_tools.py install-python-env: {}", e))
    })
    .await
    .map_err(|e| format!("Task panicked: {}", e))??;
    if !pyenv_status.success() {
        return Err("idf_tools.py install-python-env failed. Check Python/pip access and rerun setup_esp_idf().".to_string());
    }

    let (idf_abs, tools_abs) = canonical_idf_pair(&idf_path, &tools_path)?;
    let _ = find_idf_python(&tools_abs)?;

    Ok(format!(
        "ESP-IDF {} installed at {} with targets {}",
        requested_version,
        idf_abs.display(),
        targets_arg
    ))
}

#[tauri::command]
pub async fn run_idf_command(
    app_handle: AppHandle,
    command: String,
    args: Vec<String>,
) -> Result<String, String> {
    let (actual_idf_path, actual_tools_path) = resolve_idf_paths(&app_handle)?;
    let (python_bin, python_env_path) = find_idf_python(&actual_tools_path)?;
    let path_env = build_idf_path(&actual_tools_path);
    let idf_version = read_idf_version(&actual_idf_path);

    let mut cmd = Command::new(&python_bin);
    cmd.arg(actual_idf_path.join("tools/idf.py"))
        .arg(&command)
        .args(&args)
        .env("IDF_PATH", &actual_idf_path)
        .env("IDF_TOOLS_PATH", &actual_tools_path)
        .env("IDF_PYTHON_ENV_PATH", &python_env_path)
        .env("ESP_IDF_VERSION", &idf_version)
        .env("PATH", &path_env)
        // Always set IDF_TARGET so cmake never has to guess from sdkconfig
        .env("IDF_TARGET", "esp32")
        // Force Python to use UTF-8 regardless of Windows system locale (cp874, cp932, etc.)
        // This fixes kconfgen UnicodeDecodeError on non-English Windows machines.
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONLEGACYWINDOWSSTDIO", "0");
    if let Some(rom_elf_dir) = find_esp_rom_elf_dir(&actual_tools_path) {
        cmd.env("ESP_ROM_ELF_DIR", rom_elf_dir);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("Failed to execute idf.py: {}", e))?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).to_string())
    }
}

#[tauri::command]
pub async fn create_idf_project(
    _app_handle: AppHandle,
    path: String,
    name: String,
) -> Result<String, String> {
    let project_path = PathBuf::from(&path).join(&name);
    println!(
        "DEBUG: Creating project at path: {}",
        project_path.display()
    );

    // Create project directory and main subdirectory
    std::fs::create_dir_all(project_path.join("main")).map_err(|e| {
        let err = format!("Failed to create project directory: {}", e);
        println!("DEBUG ERROR: {}", err);
        err
    })?;

    // 1. Root CMakeLists.txt
    let root_cmake = format!(
        "cmake_minimum_required(VERSION 3.16)

include($ENV{{IDF_PATH}}/tools/cmake/project.cmake)
project({})
",
        name
    );
    std::fs::write(project_path.join("CMakeLists.txt"), root_cmake).map_err(|e| {
        let err = format!("Failed to write Root CMakeLists.txt: {}", e);
        println!("DEBUG ERROR: {}", err);
        err
    })?;

    // 2. main/CMakeLists.txt
    let main_cmake = r#"idf_component_register(SRCS "main.c"
                       INCLUDE_DIRS ".")
"#;
    std::fs::write(project_path.join("main/CMakeLists.txt"), main_cmake).map_err(|e| {
        let err = format!("Failed to write main/CMakeLists.txt: {}", e);
        println!("DEBUG ERROR: {}", err);
        err
    })?;

    // 3. main/main.c
    let main_c = r#"#include <stdio.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

void app_main(void) {
    printf("Hello from vibeKidbright!\n");
    while (1) {
        printf("Heartbeat...\n");
        vTaskDelay(pdMS_TO_TICKS(1000));
    }
}
"#;
    std::fs::write(project_path.join("main/main.c"), main_c).map_err(|e| {
        let err = format!("Failed to write main/main.c: {}", e);
        println!("DEBUG ERROR: {}", err);
        err
    })?;

    println!(
        "DEBUG: Project created successfully at {}",
        project_path.display()
    );
    Ok(format!(
        "Project '{}' created successfully at {}",
        name,
        project_path.display()
    ))
}

#[derive(serde::Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub children: Option<Vec<FileEntry>>,
}

fn project_io_error(path: &Path, error: std::io::Error) -> String {
    if cfg!(target_os = "macos") && error.kind() == std::io::ErrorKind::PermissionDenied {
        format!("เข้าถึง {} ไม่ได้ ({error}) อนุญาตโฟลเดอร์ให้ VibeKidbright IDE ใน System Settings > Privacy & Security > Files and Folders หรือย้ายโปรเจกต์ไปยัง ~/esp แล้วเปิดใหม่", path.display())
    } else {
        format!("{}: {error}", path.display())
    }
}

#[tauri::command]
pub async fn list_project_files(path: String) -> Result<Vec<FileEntry>, String> {
    let root = PathBuf::from(&path);
    if !root.try_exists().map_err(|e| project_io_error(&root, e))? {
        return Err(format!("Path does not exist: {}", path));
    }

    fn read_dir_recursive(dir: &Path, depth: usize) -> Result<Vec<FileEntry>, String> {
        if depth > 8 {
            return Ok(vec![]);
        }
        let mut entries = Vec::new();
        {
            let read_entries = std::fs::read_dir(dir).map_err(|e| project_io_error(dir, e))?;
            for result in read_entries {
                let entry = result.map_err(|e| project_io_error(dir, e))?;
                let path = entry.path();
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                // Skip hidden files and build artifacts
                if name.starts_with('.')
                    || name == "build"
                    || name == "target"
                    || name == "node_modules"
                {
                    continue;
                }

                let is_dir = path.is_dir();
                let children = if is_dir {
                    Some(read_dir_recursive(&path, depth + 1)?)
                } else {
                    None
                };

                entries.push(FileEntry {
                    name,
                    path: path.to_string_lossy().to_string(),
                    is_dir,
                    children,
                });
            }
        }

        // Sort: directories first, then files alphabetically
        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                b.is_dir.cmp(&a.is_dir)
            } else {
                a.name.to_lowercase().cmp(&b.name.to_lowercase())
            }
        });

        Ok(entries)
    }

    read_dir_recursive(&root, 0)
}

#[tauri::command]
pub async fn read_project_file(path: String) -> Result<String, String> {
    std::fs::read_to_string(&path).map_err(|e| project_io_error(Path::new(&path), e))
}

#[tauri::command]
pub async fn write_project_file(path: String, content: String) -> Result<(), String> {
    std::fs::write(&path, content).map_err(|e| project_io_error(Path::new(&path), e))
}

#[tauri::command]
pub async fn safe_write_project_file(path: String, content: String) -> Result<(), String> {
    let path_buf = PathBuf::from(&path);
    if !path_buf.exists() {
        return Err(format!("File does not exist: {}", path));
    }
    if !path_buf.is_file() {
        return Err(format!("Path is not a file: {}", path));
    }

    std::fs::write(path, content).map_err(|e| format!("Failed to write file safely: {}", e))
}

#[tauri::command]
pub async fn create_directory(path: String) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("Failed to create directory: {}", e))
}

#[tauri::command]
pub async fn delete_file(path: String) -> Result<(), String> {
    let path_buf = PathBuf::from(&path);
    if path_buf.is_dir() {
        return Err("Target is a directory, not a file".to_string());
    }
    std::fs::remove_file(path).map_err(|e| format!("Failed to delete file: {}", e))
}

#[tauri::command]
pub async fn delete_directory(path: String) -> Result<(), String> {
    let path_buf = PathBuf::from(&path);
    if !path_buf.is_dir() {
        return Err("Target is not a directory".to_string());
    }
    std::fs::remove_dir_all(path).map_err(|e| format!("Failed to delete directory: {}", e))
}

#[tauri::command]
pub async fn rename_item(old_path: String, new_path: String) -> Result<(), String> {
    std::fs::rename(old_path, new_path).map_err(|e| format!("Failed to rename: {}", e))
}

#[tauri::command]
pub async fn validate_idf_project(path: String) -> Result<bool, String> {
    let root = PathBuf::from(&path);
    let cmake = root.join("CMakeLists.txt");
    cmake.try_exists().map_err(|e| project_io_error(&root, e))
}

/// Check if a project's `build/` directory has stale CMake cache that will cause
/// cmake to fail (e.g. paths from another machine, or incomplete configuration).
///
/// Returns `true` if the build directory should be deleted and cmake reconfigured.
pub(crate) fn is_build_dir_stale(
    build_dir: &Path,
    current_idf: &Path,
    _current_tools: &Path,
) -> bool {
    let cmake_cache = build_dir.join("CMakeCache.txt");

    // Case 1: build/ exists but CMakeCache.txt is missing → incomplete state, clean it
    if !cmake_cache.exists() {
        // If there are other artifacts but no cache, it's likely a partial/corrupt build
        let has_artifacts = build_dir.join("build.ninja").exists()
            || build_dir.join("compile_commands.json").exists();
        return has_artifacts;
    }

    // Case 2: CMakeCache exists — check if IDF_PATH inside it matches current toolchain
    if let Ok(cache_content) = std::fs::read_to_string(&cmake_cache) {
        // Look for IDF_PATH:PATH= in the cache and compare to current
        let current_idf_canon =
            dunce::canonicalize(current_idf).unwrap_or_else(|_| current_idf.to_path_buf());
        let current_idf_str = current_idf_canon
            .to_string_lossy()
            .to_lowercase()
            .replace('\\', "/");

        for line in cache_content.lines() {
            if line.starts_with("IDF_PATH:") || line.starts_with("IDF_PATH=") {
                if let Some(val) = line.split('=').nth(1) {
                    let cached_path = val.trim().to_lowercase().replace('\\', "/");
                    if !cached_path.is_empty() && cached_path != current_idf_str {
                        eprintln!(
                            "[Build] Stale CMakeCache: cached IDF_PATH={} ≠ current={}",
                            cached_path, current_idf_str
                        );
                        return true;
                    }
                }
            }
            // Also check Python path — most common mismatch between machines
            if line.starts_with("PYTHON:") || line.starts_with("PYTHON=") {
                if let Some(val) = line.split('=').nth(1) {
                    let cached_python = val.trim();
                    if !cached_python.is_empty() && !Path::new(cached_python).exists() {
                        eprintln!(
                            "[Build] Stale CMakeCache: cached Python={} does not exist on this machine",
                            cached_python
                        );
                        return true;
                    }
                }
            }
        }
    }

    // NOTE: Do NOT treat a missing `managed_components_list.temp.cmake` as stale.
    // ESP-IDF itself deletes that file at the end of every successful configure
    // (tools/cmake/build.cmake: `file(REMOVE ${managed_components_list_file})`),
    // so checking for it wiped build/ after every good build and forced a full
    // rebuild (~all of ESP-IDF recompiled) on every Build & Flash.
    // An interrupted configure is handled fine by CMake re-running on its own.

    false
}

/// An interrupted CMake run can leave a readable cache without the files idf.py
/// needs. In that state idf.py skips configuration and fails before Ninja starts.
/// Reconfigure in place so logs and compiled objects remain available.
pub(crate) fn recover_idf_build_args(project: &Path, args: &[String]) -> Vec<String> {
    let mut result = args.to_vec();
    if args.iter().any(|arg| arg == "reconfigure")
        || !args.iter().any(|arg| matches!(arg.as_str(), "build" | "all" | "flash"))
    {
        return result;
    }
    let build = project.join("build");
    if !build.join("CMakeCache.txt").is_file() {
        return result; // idf.py already configures a new directory itself.
    }
    let description_valid = std::fs::read_to_string(build.join("project_description.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|value| value.is_object());
    let generated = build.join("build.ninja").is_file() || build.join("Makefile").is_file();
    if !description_valid || !generated {
        result.insert(0, "reconfigure".into());
    }
    result
}

#[cfg(test)]
mod build_recovery_tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> { items.iter().map(|s| s.to_string()).collect() }
    fn cached_project() -> tempfile::TempDir {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("build")).unwrap();
        std::fs::write(project.path().join("build/CMakeCache.txt"), "CMAKE_GENERATOR:INTERNAL=Ninja\n").unwrap();
        project
    }

    #[test]
    fn missing_description_reconfigures_without_deleting_cache_or_sources() {
        let project = cached_project();
        std::fs::create_dir(project.path().join("main")).unwrap();
        std::fs::write(project.path().join("main/main.c"), "SW1 firmware").unwrap();
        let cache = std::fs::read(project.path().join("build/CMakeCache.txt")).unwrap();
        assert_eq!(recover_idf_build_args(project.path(), &args(&["build", "flash", "-p", "COM6"])), args(&["reconfigure", "build", "flash", "-p", "COM6"]));
        assert_eq!(std::fs::read(project.path().join("build/CMakeCache.txt")).unwrap(), cache);
        assert_eq!(std::fs::read_to_string(project.path().join("main/main.c")).unwrap(), "SW1 firmware");
    }

    #[test]
    fn malformed_description_reconfigures_instead_of_repeating_json_errors() {
        let project = cached_project();
        std::fs::write(project.path().join("build/build.ninja"), "fixture").unwrap();
        for content in ["", "{", "null", "[]"] {
            std::fs::write(project.path().join("build/project_description.json"), content).unwrap();
            assert_eq!(recover_idf_build_args(project.path(), &args(&["build"])), args(&["reconfigure", "build"]));
        }
    }

    #[test]
    fn description_without_generated_build_files_reconfigures() {
        let project = cached_project();
        std::fs::write(project.path().join("build/project_description.json"), "{}").unwrap();
        assert_eq!(recover_idf_build_args(project.path(), &args(&["flash"])), args(&["reconfigure", "flash"]));
    }

    #[test]
    fn healthy_ninja_and_make_builds_keep_the_incremental_command() {
        for generator in ["build.ninja", "Makefile"] {
            let project = cached_project();
            std::fs::write(project.path().join("build/project_description.json"), "{}").unwrap();
            std::fs::write(project.path().join("build").join(generator), "fixture").unwrap();
            let original = args(&["build", "flash", "-p", "COM6"]);
            assert_eq!(recover_idf_build_args(project.path(), &original), original);
            assert!(project.path().join("build").join(generator).is_file());
        }
    }

    #[test]
    fn fresh_project_and_explicit_reconfigure_do_not_duplicate_actions() {
        let fresh = tempfile::tempdir().unwrap();
        assert_eq!(recover_idf_build_args(fresh.path(), &args(&["build"])), args(&["build"]));
        let project = cached_project();
        for original in [args(&["reconfigure", "build"]), args(&["build", "reconfigure"]), args(&["fullclean"]), args(&["size"]), vec![]] {
            assert_eq!(recover_idf_build_args(project.path(), &original), original);
        }
    }
}

#[tauri::command]
pub async fn run_shell_command(
    app_handle: AppHandle,
    cmd: String,
    args: Vec<String>,
    cwd: Option<String>,
) -> Result<CommandOutcome, String> {
    let (actual_idf_path, actual_tools_path) = resolve_idf_paths(&app_handle)?;
    #[cfg(target_os = "macos")]
    let (sdk, native) = {
        let sdk = crate::macos_idf::Sdk { idf: actual_idf_path.clone(), tools: actual_tools_path.clone() };
        if let Some(project) = cwd.as_deref().filter(|p| !p.is_empty() && *p != ".") {
            crate::macos_idf::check_path(Path::new(project), "Project path")?;
        }
        let probe = sdk.clone();
        let native = tokio::task::spawn_blocking(move || crate::macos_idf::environment(&probe, &AtomicBool::new(false)))
            .await.map_err(|error| error.to_string())??;
        (sdk, native)
    };
    #[cfg(not(target_os = "macos"))]
    let (python_bin, python_env_path) = find_idf_python(&actual_tools_path)?;

    // ── Auto-clean stale build directory ────────────────────────────────
    // When a project is opened on a different machine or after a partial build,
    // the build/ directory may contain a CMakeCache.txt with paths that don't
    // exist on this machine, or managed_components_list.temp.cmake may be missing.
    // This causes cryptic CMake errors. We detect and auto-clean this situation.
    if cmd == "idf.py"
        && args
            .iter()
            .any(|a| a == "build" || a == "flash" || a == "reconfigure")
    {
        if let Some(ref c_dir) = cwd {
            if !c_dir.is_empty() && c_dir != "." {
                let build_dir = Path::new(c_dir).join("build");
                if build_dir.exists() {
                    let needs_clean =
                        is_build_dir_stale(&build_dir, &actual_idf_path, &actual_tools_path);
                    if needs_clean {
                        let _ = app_handle.emit("terminal-output",
                            "⚠️ Detected stale build directory (paths from another machine or incomplete build). Auto-cleaning...".to_string());
                        match std::fs::remove_dir_all(&build_dir) {
                            Ok(_) => {
                                let _ = app_handle.emit("terminal-output",
                                    "✅ Build directory cleaned. CMake will reconfigure from scratch.".to_string());
                            }
                            Err(e) => {
                                let _ = app_handle.emit("terminal-output",
                                    format!("⚠️ Failed to clean build directory: {}. Build may fail — try deleting the 'build' folder manually.", e));
                            }
                        }
                    }
                }
            }
        }
    }

    let command_args = match (cmd.as_str(), cwd.as_deref()) {
        ("idf.py", Some(project)) if !project.is_empty() && project != "." =>
            recover_idf_build_args(Path::new(project), &args),
        _ => args.clone(),
    };
    if command_args != args {
        let _ = app_handle.emit("terminal-output",
            "⚠️ Build configuration is incomplete. Running reconfigure before build; keeping existing logs and objects.".to_string());
    }

    #[cfg(target_os = "macos")]
    let mut command = if cmd == "idf.py" {
        let project = cwd.as_deref().filter(|p| !p.is_empty() && *p != ".")
            .ok_or("เปิดโปรเจกต์ก่อนเรียก idf.py")?;
        crate::macos_idf::build_command(&sdk, &native, Path::new(project), &command_args)?
    } else {
        let mut other = Command::new(&cmd);
        other.args(&command_args).envs(&native.env).env_remove("PYTHONHOME").env_remove("PYTHONPATH")
            .env("VIRTUAL_ENV", &native.env["IDF_PYTHON_ENV_PATH"]);
        if let Some(dir) = cwd.as_deref().filter(|p| !p.is_empty()) { other.current_dir(dir); }
        other
    };

    #[cfg(not(target_os = "macos"))]
    let mut command = {
        let path_env = build_idf_path(&actual_tools_path);
        let idf_version = read_idf_version(&actual_idf_path);
        let mut command = if cmd == "idf.py" {
            let mut c = Command::new(&python_bin);
            c.arg(actual_idf_path.join("tools/idf.py"));
            c
        } else {
            Command::new(&cmd)
        };

        if let Some(c_dir) = cwd {
            if !c_dir.is_empty() && c_dir != "." {
                command.current_dir(c_dir);
            }
        }

        command
            .args(&command_args)
            .env("IDF_PATH", &actual_idf_path)
            .env("IDF_TOOLS_PATH", &actual_tools_path)
            .env("IDF_PYTHON_ENV_PATH", &python_env_path)
            .env("ESP_IDF_VERSION", &idf_version)
            .env("PATH", &path_env)
            // Always set IDF_TARGET so cmake never has to guess from sdkconfig
            .env("IDF_TARGET", "esp32")
            // Force Python to use UTF-8 regardless of Windows system locale (cp874, cp932, etc.)
            // This fixes kconfgen UnicodeDecodeError on non-English Windows machines.
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONLEGACYWINDOWSSTDIO", "0");

        if let Some(rom_elf_dir) = find_esp_rom_elf_dir(&actual_tools_path) {
            command.env("ESP_ROM_ELF_DIR", rom_elf_dir);
        }
        command
    };

    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    apply_no_window(&mut command);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("Failed to open stdout")?;
    let stderr = child.stderr.take().ok_or("Failed to open stderr")?;

    let app_handle_clone = app_handle.clone();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for l in reader.lines().map_while(Result::ok) {
            let _ = app_handle_clone.emit("terminal-output", l);
        }
    });

    let app_handle_clone_err = app_handle;
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for l in reader.lines().map_while(Result::ok) {
            let _ = app_handle_clone_err.emit("terminal-output", format!("\x1b[31m{}\x1b[0m", l));
        }
    });

    tauri::async_runtime::spawn_blocking(move || wait_for_child(child))
        .await
        .map_err(|e| format!("Command wait task failed: {}", e))?
}

#[tauri::command]
pub async fn pick_directory() -> Result<String, String> {
    use rfd::FileDialog;
    let path = FileDialog::new()
        .pick_folder()
        .ok_or("No directory selected")?;
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn save_project_as(source_dir: String) -> Result<String, String> {
    use rfd::FileDialog;

    let source = PathBuf::from(&source_dir);
    if !source.exists() || !source.is_dir() {
        return Err(format!(
            "Source project directory does not exist: {}",
            source_dir
        ));
    }

    // Open folder picker for the destination parent directory
    let dest_parent = FileDialog::new()
        .set_title("Save Project As — Choose Destination Folder")
        .pick_folder()
        .ok_or("No destination directory selected")?;

    // Use the same project folder name at the destination
    let project_name = source
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "project_copy".to_string());

    let dest = dest_parent.join(&project_name);

    if dest.exists() {
        return Err(format!(
            "A folder named '{}' already exists at '{}'. Please choose a different location or rename it first.",
            project_name,
            dest_parent.display()
        ));
    }

    // Recursively copy the project directory, skipping build artifacts
    fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<u64, String> {
        std::fs::create_dir_all(dst)
            .map_err(|e| format!("Failed to create directory {}: {}", dst.display(), e))?;

        let mut file_count: u64 = 0;

        let entries = std::fs::read_dir(src)
            .map_err(|e| format!("Failed to read directory {}: {}", src.display(), e))?;

        for entry in entries {
            let entry = entry.map_err(|e| format!("Failed to read entry: {}", e))?;
            let src_path = entry.path();
            let name = src_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();

            // Skip build artifacts and hidden directories
            if name == "build"
                || name == "target"
                || name == "node_modules"
                || name == ".git"
                || name == "__pycache__"
            {
                continue;
            }

            let dst_path = dst.join(&name);

            if src_path.is_dir() {
                file_count += copy_dir_recursive(&src_path, &dst_path)?;
            } else {
                std::fs::copy(&src_path, &dst_path).map_err(|e| {
                    format!(
                        "Failed to copy {} -> {}: {}",
                        src_path.display(),
                        dst_path.display(),
                        e
                    )
                })?;
                file_count += 1;
            }
        }

        Ok(file_count)
    }

    let src = source.clone();
    let dst = dest.clone();
    let file_count = tokio::task::spawn_blocking(move || copy_dir_recursive(&src, &dst))
        .await
        .map_err(|e| format!("Copy task panicked: {}", e))??;

    Ok(format!("{}|{}", dest.to_string_lossy(), file_count))
}

struct SerialMonitorState {
    stop: Arc<AtomicBool>,
    tx: Sender<String>,
}

fn get_cached_config() -> &'static Mutex<Option<serde_json::Value>> {
    CACHED_ESP_IDF_CONFIG.get_or_init(|| Mutex::new(None))
}

fn serial_monitor_store() -> &'static Mutex<Option<SerialMonitorState>> {
    static SERIAL_MONITOR: OnceLock<Mutex<Option<SerialMonitorState>>> = OnceLock::new();
    SERIAL_MONITOR.get_or_init(|| Mutex::new(None))
}

fn stop_serial_monitor_internal() {
    if let Ok(mut guard) = serial_monitor_store().lock() {
        if let Some(state) = guard.take() {
            state.stop.store(true, Ordering::SeqCst);
        }
    }
}

#[tauri::command]
pub async fn list_serial_ports() -> Result<Vec<String>, String> {
    let ports: Vec<String> = serialport::available_ports()
        .map_err(|e| format!("Failed to list serial ports: {}", e))?
        .into_iter()
        .map(|p| p.port_name)
        .collect();
    Ok(if cfg!(target_os = "macos") { mac_ports(ports) } else { ports })
}

#[tauri::command]
pub async fn start_serial_monitor(
    app_handle: AppHandle,
    port: String,
    baud_rate: Option<u32>,
) -> Result<String, String> {
    stop_serial_monitor_internal();

    let baud = baud_rate.unwrap_or(115_200);
    let mut serial = serialport::new(&port, baud)
        .timeout(Duration::from_millis(100))
        .open()
        .map_err(|e| if cfg!(target_os = "macos") {
            format!("เปิด {port} ไม่สำเร็จ ({e}) ปิดโปรแกรมอื่นที่ใช้พอร์ตนี้ ถอดเสียบสาย USB ที่ส่งข้อมูลได้ แล้วกด Refresh Ports")
        } else { format!("Failed to open serial port {}: {}", port, e) })?;

    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<String>();

    {
        let mut guard = serial_monitor_store()
            .lock()
            .map_err(|_| "Serial monitor lock poisoned".to_string())?;
        *guard = Some(SerialMonitorState {
            stop: Arc::clone(&stop),
            tx: tx.clone(),
        });
    }

    let app = app_handle;
    let port_name = port.clone();
    std::thread::spawn(move || {
        let mut buf = [0_u8; 1024];
        while !stop.load(Ordering::SeqCst) {
            loop {
                match rx.try_recv() {
                    Ok(out) => {
                        if let Err(e) = std::io::Write::write_all(&mut *serial, out.as_bytes()) {
                            let _ = app.emit(
                                "terminal-output",
                                format!("\x1b[31m[SERIAL {} TX ERROR] {}\x1b[0m", port_name, e),
                            );
                            break;
                        }
                        let _ = std::io::Write::flush(&mut *serial);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }

            match serial.read(&mut buf) {
                Ok(n) if n > 0 => {
                    let chunk = String::from_utf8_lossy(&buf[..n]).to_string();
                    let _ = app.emit(
                        "terminal-output",
                        format!("[SERIAL {}] {}", port_name, chunk),
                    );
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => {
                    let _ = app.emit(
                        "terminal-output",
                        format!("\x1b[31m[SERIAL {} ERROR] {}\x1b[0m", port_name, e),
                    );
                    break;
                }
            }
        }
    });

    Ok(format!("Serial monitor connected: {} @ {}", port, baud))
}

#[tauri::command]
pub async fn send_serial_input(input: String) -> Result<(), String> {
    let tx = {
        let guard = serial_monitor_store()
            .lock()
            .map_err(|_| "Serial monitor lock poisoned".to_string())?;
        let Some(state) = guard.as_ref() else {
            return Err("Serial monitor is not connected".to_string());
        };
        state.tx.clone()
    };

    tx.send(input)
        .map_err(|e| format!("Failed to queue serial output: {}", e))?;
    Ok(())
}

#[tauri::command]
pub async fn stop_serial_monitor() -> Result<String, String> {
    stop_serial_monitor_internal();
    Ok("Serial monitor disconnected".to_string())
}

// ── Unit Tests ────────────────────────────────────────────────────────────────
// Pure-logic / filesystem tests — no Tauri AppHandle or network required.

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn shell_exit(code: i32) -> Command {
        if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", &format!("exit {}", code)]);
            command
        } else {
            let mut command = Command::new("sh");
            command.args(["-c", &format!("exit {}", code)]);
            command
        }
    }

    #[test]
    fn command_exit_zero_returns_success_outcome() {
        let child = shell_exit(0).spawn().unwrap();
        assert_eq!(
            wait_for_child(child).unwrap(),
            CommandOutcome {
                success: true,
                code: Some(0)
            }
        );
    }

    #[test]
    fn command_nonzero_exit_reports_code() {
        let child = shell_exit(2).spawn().unwrap();
        let error = wait_for_child(child).unwrap_err();
        assert!(error.contains("exit code 2"), "unexpected error: {}", error);
    }

    #[test]
    fn missing_command_returns_spawn_error_immediately() {
        let error = Command::new("vibekidbright-command-that-does-not-exist")
            .spawn()
            .unwrap_err();
        assert_ne!(error.kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn venv_bin_dir_platform_layout() {
        let venv = Path::new("/venv");
        let bin = venv_bin_dir(venv);
        if cfg!(target_os = "windows") {
            assert_eq!(bin, PathBuf::from("/venv/Scripts"));
        } else {
            assert_eq!(bin, PathBuf::from("/venv/bin"));
        }
    }

    #[test]
    fn venv_python_candidates_are_python_named() {
        let cands = venv_python_candidates(Path::new("/venv"));
        assert!(!cands.is_empty(), "must produce at least one candidate");
        for c in &cands {
            assert!(
                c.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("python"),
                "unexpected candidate: {}",
                c.display()
            );
        }
    }

    #[test]
    fn read_idf_version_trims_and_missing_ok() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            read_idf_version(tmp.path()),
            "",
            "missing version.txt → empty string"
        );
        fs::write(tmp.path().join("version.txt"), "v5.2.1\n").unwrap();
        assert_eq!(read_idf_version(tmp.path()), "v5.2.1");
    }

    #[test]
    fn dir_has_executables_empty_dir_is_false() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!dir_has_executables(tmp.path()));
    }

    #[test]
    fn scan_esp_tool_dirs_finds_bin_dirs() {
        // Structure: <root>/ninja/1.11/bin/ninja(.exe)
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("ninja").join("1.11").join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let exe_name = if cfg!(windows) { "ninja.exe" } else { "ninja" };
        fs::write(bin_dir.join(exe_name), b"x").unwrap();

        // Non-existent directory → nothing added, no panic
        let mut paths = Vec::new();
        scan_esp_tool_dirs(&tmp.path().join("does-not-exist"), &mut paths);
        assert!(paths.is_empty());

        // Existing structure → bin dir discovered
        scan_esp_tool_dirs(tmp.path(), &mut paths);
        assert!(
            paths.iter().any(|p| p.ends_with("bin")),
            "bin dir must be discovered, got: {:?}",
            paths
        );
    }

    #[test]
    fn managed_sdk_resolver_uses_saved_location_with_thai_and_spaces() {
        let temp = tempfile::tempdir().unwrap();
        let app_data = temp.path().join("app-data");
        let sdk = crate::toolchain_storage::alternative_dir(&app_data, &temp.path().join("ไดรฟ์ อื่น"));
        let idf = sdk.join("frameworks/esp-idf-test");
        std::fs::create_dir_all(idf.join("tools")).unwrap();
        std::fs::create_dir_all(sdk.join("tools")).unwrap();
        std::fs::write(idf.join("tools/idf.py"), "# test fixture").unwrap();
        crate::toolchain_storage::save_location(&app_data, &sdk).unwrap();
        let restored = crate::toolchain_storage::resolve_location(&app_data).unwrap();
        let (resolved_idf, resolved_tools) = resolve_managed_idf_pair(&restored).unwrap();
        assert_eq!(resolved_idf, strip_unc_prefix(idf.canonicalize().unwrap()));
        assert_eq!(resolved_tools, strip_unc_prefix(sdk.join("tools").canonicalize().unwrap()));
        assert!(!app_data.join("toolchain").exists());
    }

    #[test]
    fn canonical_idf_pair_validates_idf_py_presence() {
        let tmp = tempfile::tempdir().unwrap();
        let idf = tmp.path().join("esp-idf");
        fs::create_dir_all(idf.join("tools")).unwrap();
        let tools = tmp.path().join(".espressif");
        fs::create_dir_all(&tools).unwrap();

        // Missing tools/idf.py → descriptive error
        let err = canonical_idf_pair(&idf, &tools).unwrap_err();
        assert!(err.contains("idf.py"), "unexpected error: {}", err);

        // With idf.py present → canonicalized pair returned
        fs::write(idf.join("tools").join("idf.py"), "# python entry point").unwrap();
        let (got_idf, got_tools) = canonical_idf_pair(&idf, &tools).unwrap();
        assert_eq!(got_idf.file_name(), Some(std::ffi::OsStr::new("esp-idf")));
        assert!(got_tools.exists());
    }
}

// Persist a verified native installation without losing unrelated config values.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn save_native_idf_paths(sdk: &crate::macos_idf::Sdk) -> Result<(), String> {
    let path = esp_idf_config_path();
    let parent = path.parent().ok_or("Invalid ESP-IDF config path")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut config = read_esp_idf_config();
    config["custom_idf_path"] = serde_json::json!(sdk.idf);
    config["custom_tools_path"] = serde_json::json!(sdk.tools);
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    use std::io::Write;
    file.write_all(&serde_json::to_vec_pretty(&config).map_err(|e| e.to_string())?)
        .and_then(|_| file.as_file().sync_all()).map_err(|e| e.to_string())?;
    file.persist(&path).map_err(|e| format!("Native SDK installed, but cannot save {}: {e}. Retry Installation to save it again.", path.display()))?;
    invalidate_idf_environment();
    Ok(())
}

fn mac_ports(mut ports: Vec<String>) -> Vec<String> {
    ports.retain(|name| mac_board_port(name));
    ports.sort();
    ports.dedup();
    let callouts: std::collections::HashSet<String> = ports.iter()
        .filter_map(|p| p.strip_prefix("/dev/cu.").map(str::to_owned)).collect();
    ports.retain(|p| !p.strip_prefix("/dev/tty.").is_some_and(|s| callouts.contains(s)));
    ports.sort_by_key(|p| {
        let lower = p.to_ascii_lowercase();
        let usb = ["usb", "wch", "slab", "cp210", "ch34"].iter().any(|s| lower.contains(s));
        (!usb, !p.starts_with("/dev/cu."))
    });
    ports
}

fn mac_board_port(name: &str) -> bool {
    !name.contains("debug-console") && !name.contains("Bluetooth-Incoming-Port")
}
#[cfg(test)]
mod mac_port_tests {
    #[test]
    fn prefers_usb_callout_and_retains_unpaired_tty() {
        let names = ["/dev/tty.usbserial", "/dev/cu.custom", "/dev/cu.usbserial",
            "/dev/cu.usbserial", "/dev/tty.other", "/dev/cu.debug-console"];
        assert_eq!(super::mac_ports(names.map(String::from).to_vec()),
            ["/dev/cu.usbserial", "/dev/cu.custom", "/dev/tty.other"]);
    }
    #[test] fn excludes_system_debug_ports_but_keeps_usb_and_unknown_hardware_ports() {
        for name in ["/dev/cu.debug-console","/dev/tty.debug-console","/dev/cu.Bluetooth-Incoming-Port"] {assert!(!super::mac_board_port(name));}
        for name in ["/dev/cu.usbserial-110","/dev/cu.usbmodem101","/dev/cu.custom-board"] {assert!(super::mac_board_port(name));}
    }
}
