//! Windows uses the same SDK and virtual environment for Setup and Build/Flash.
use crate::esp_idf;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::Manager;

/// Keep failures available after the setup widget closes, even in GUI releases.
pub fn log_failure(app: &tauri::AppHandle, stage: &str, error: &str) {
    let Ok(dir) = app.path().app_log_dir() else {
        return;
    };
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("esp-idf.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
        let _ = fs::rename(&path, dir.join("esp-idf.previous.log"));
    }
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let timestamp = std::time::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_secs();
        let message = error.replace(['\r', '\n'], " ");
        let _ = writeln!(
            file,
            "{timestamp} v{} [{stage}] {message}",
            env!("CARGO_PKG_VERSION")
        );
    }
}

pub struct Sdk {
    pub idf: PathBuf,
    pub tools: PathBuf,
    pub python: PathBuf,
    pub venv: PathBuf,
}

impl Sdk {
    pub fn from_paths((idf, tools): (PathBuf, PathBuf)) -> Result<Self, String> {
        let script = idf.join("tools/idf.py");
        if !script.is_file() {
            return Err(format!("Missing ESP-IDF entry point: {}", script.display()));
        }
        let (python, venv) = esp_idf::find_idf_python(&tools)?;
        Ok(Self {
            idf,
            tools,
            python,
            venv,
        })
    }

    pub fn managed(root: &Path) -> Result<Self, String> {
        let paths = esp_idf::resolve_managed_idf_pair(root).ok_or_else(|| {
            format!(
                "Missing ESP-IDF tools/idf.py or tools directory under {}",
                root.display()
            )
        })?;
        Self::from_paths(paths)
    }

    // Only the venv selected for Build/Flash belongs here. Framework archives
    // also contain inactive examples and even empty pyvenv.cfg files.
    fn repair_home(&self) -> Result<(), String> {
        let config = self.venv.join("pyvenv.cfg");
        let content = fs::read_to_string(&config)
            .map_err(|e| format!("Cannot read {}: {e}", config.display()))?;
        let home = setting(&content, "home")
            .ok_or_else(|| format!("Missing home in {}", config.display()))?;
        let version = setting(&content, "version");
        let mut candidates = Vec::new();
        for dir in [
            self.tools.join("idf-python"),
            self.tools.join("tools/idf-python"),
        ] {
            if !dir.is_dir() {
                continue;
            }
            for entry in
                fs::read_dir(&dir).map_err(|e| format!("Cannot read {}: {e}", dir.display()))?
            {
                let base = entry.map_err(|e| e.to_string())?.path();
                for bin in [base.clone(), base.join("bin")] {
                    if bin.join("python.exe").is_file() {
                        if version.is_some_and(|v| base.ends_with(v)) {
                            return replace_home(&config, &content, home, &bin);
                        }
                        candidates.push(bin);
                    }
                }
            }
        }
        match candidates.as_slice() {
            [bin] => replace_home(&config, &content, home, bin),
            [] => Err(format!(
                "No bundled idf-python/python.exe under {}",
                self.tools.display()
            )),
            _ => Err(format!(
                "Cannot identify the matching idf-python for {}",
                config.display()
            )),
        }
    }

    pub async fn check(&self) -> Result<(), String> {
        // Import a required package, confirm this is the selected venv and
        // parse the SDK entry point without running IDF's full dependency scan.
        let script = self.idf.join("tools/idf.py");
        let mut cmd = self.command();
        cmd.arg("-c")
            .arg(concat!(
            "import os, sys, click\n",
            "if sys.prefix == sys.base_prefix or not os.path.samefile(sys.prefix, sys.argv[1]):\n",
            "    raise RuntimeError('Python did not activate the selected ESP-IDF venv')\n",
            "with open(sys.argv[2], 'rb') as f: source = f.read()\n",
            "if not source.strip(): raise RuntimeError('Empty idf.py')\n",
            "compile(source, sys.argv[2], 'exec')\n",
            "print('venv OK')"
        ))
            .arg(&self.venv)
            .arg(script);
        self.run(cmd, "Python check", "venv OK", 15).await
    }

    pub async fn repair_and_verify(&self) -> Result<(), String> {
        self.repair_home()?;
        self.check().await?;
        let tools = self.tools.clone();
        let path = tokio::task::spawn_blocking(move || esp_idf::build_idf_path(&tools))
            .await
            .map_err(|e| e.to_string())?;
        let mut cmd = self.command();
        cmd.arg(self.idf.join("tools/idf.py"))
            .arg("--version")
            .env("PATH", path);
        self.run(cmd, "idf.py --version", "ESP-IDF", 90).await
    }

    fn command(&self) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(&self.python);
        cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .kill_on_drop(true)
            .current_dir(&self.idf)
            .arg("-B")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("IDF_PATH", &self.idf)
            .env("IDF_TOOLS_PATH", &self.tools)
            .env("IDF_PYTHON_ENV_PATH", &self.venv)
            .env("IDF_TARGET", "esp32");
        cmd
    }

    async fn run(
        &self,
        mut cmd: tokio::process::Command,
        stage: &str,
        expected: &str,
        seconds: u64,
    ) -> Result<(), String> {
        let context = format!("{stage} ({})", self.python.display());
        let output = tokio::time::timeout(Duration::from_secs(seconds), cmd.output())
            .await
            .map_err(|_| format!("{context} timed out after {seconds}s"))?
            .map_err(|e| format!("Cannot start {context}: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if output.status.success() && stdout.contains(expected) {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = if stderr.trim().is_empty() {
            &stdout
        } else {
            &stderr
        };
        let last = detail
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("unexpected output");
        Err(format!(
            "{context} failed ({}): {}",
            output.status,
            last.chars().take(500).collect::<String>()
        ))
    }
}

fn setting<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    content.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        name.trim().eq_ignore_ascii_case(key).then(|| value.trim())
    })
}

fn replace_home(config: &Path, content: &str, home: &str, new_home: &Path) -> Result<(), String> {
    if Path::new(home) == new_home {
        return Ok(());
    }
    let mut patched = String::new();
    for line in content.split_inclusive('\n') {
        if setting(line, "home").is_some() {
            patched.push_str(&format!("home = {}", new_home.display()));
            patched.push_str(&line[line.trim_end_matches(['\r', '\n']).len()..]);
        } else {
            patched.push_str(line);
        }
    }
    // Leave the original config intact on write, disk-full or replace errors.
    let write_error = |e: std::io::Error| format!("Cannot write {}: {e}", config.display());
    let mut file =
        tempfile::NamedTempFile::new_in(config.parent().unwrap()).map_err(write_error)?;
    file.write_all(patched.as_bytes()).map_err(write_error)?;
    file.as_file().sync_all().map_err(write_error)?;
    file.persist(config).map_err(|e| write_error(e.error))?;
    Ok(())
}
