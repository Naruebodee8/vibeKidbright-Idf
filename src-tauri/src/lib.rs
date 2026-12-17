mod esp_idf;
#[cfg(any(target_os = "macos", test))]
mod macos_idf;
mod simulator;
mod simulation_paths;
mod simulation_project;
mod simulation_compiler;
mod fan_recipe;
mod device_program;
mod hardware_contract;
mod simulation_validation;
mod ai_chat;
mod pending_diff;
mod toolchain;
mod toolchain_download_progress;
mod toolchain_storage;
#[cfg(windows)]
mod windows_idf;
mod kb_store;   // SQLite vector store for RAG
mod kb_embed;   // Local ONNX embedding (fastembed, offline)
mod ai;         // Modular AI subsystem structure (refactoring roadmap)


#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    use tauri::Manager;
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .on_window_event(simulator::window_event)
        .setup(|app| {
            app.manage(simulator::SimulatorState::default());
            app.manage(ai_chat::AiAbortState(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))));
            app.manage(ai_chat::AiBackupState::default());
            // Sanitize config.json on startup (moves legacy plaintext keys to OS Keychain)
            ai::config::migrate_plaintext_keys_on_startup();
            // Seed bundled knowledge_base files into AppData on first launch
            ai_chat::seed_knowledge_base(app.handle());
            // Pre-initialize local embedding model in background so it's ready when user
            // first searches the KB. Downloads ~45 MB on first run, then cached.
            let app_data = app.handle().path().app_data_dir().ok();
            std::thread::spawn(move || {
                if let Some(dir) = app_data {
                    let cache = dir.join("fastembed-cache");
                    let _ = std::fs::create_dir_all(&cache);
                    if let Err(e) = kb_embed::init_local_embedder(Some(&cache)) {
                        eprintln!("[Startup] Local embedder init: {e}");
                    }
                } else {
                    let _ = kb_embed::init_local_embedder(None);
                }
            });
            // Windows checks only the active venv asynchronously in check_toolchain.
            #[cfg(not(windows))]
            if let Ok(toolchain_dir) = toolchain::get_toolchain_dir(app.handle()) {
                toolchain::auto_repair_on_startup(&toolchain_dir);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            simulator::open_simulator_window,
            simulator::take_simulator_launch,
            simulator::start_simulator_host,
            simulator::stop_simulator_host,
            simulator::export_simulator_source,
            simulation_project::load_project_simulation,
            hardware_contract::get_hardware_target,
            esp_idf::check_esp_idf,
            esp_idf::setup_esp_idf,
            esp_idf::run_idf_command,
            esp_idf::run_shell_command,
            esp_idf::create_directory,
            esp_idf::delete_file,
            esp_idf::delete_directory,
            esp_idf::rename_item,
            esp_idf::create_idf_project,
            esp_idf::pick_directory,
            esp_idf::save_project_as,
            esp_idf::list_project_files,
            esp_idf::read_project_file,
            esp_idf::write_project_file,
            esp_idf::safe_write_project_file,
            esp_idf::validate_idf_project,
            esp_idf::list_serial_ports,
            esp_idf::start_serial_monitor,
            esp_idf::send_serial_input,
            esp_idf::stop_serial_monitor,
            esp_idf::get_idf_custom_paths,
            esp_idf::set_idf_custom_paths,
            esp_idf::clear_idf_custom_paths,
            ai::config::get_api_key,
            ai::config::set_api_key,
            ai::config::get_model,
            ai::config::set_model,
            ai::config::get_base_url,
            ai::config::set_base_url,
            ai::config::get_provider,
            ai::config::set_provider,
            ai::config::get_search_api_key,
            ai::config::set_search_api_key,
            ai::config::get_openrouter_api_key,
            ai::config::set_openrouter_api_key,
            ai::config::get_openrouter_model,
            ai::config::set_openrouter_model,
            ai::config::get_google_api_key,
            ai::config::set_google_api_key,
            ai::config::get_google_model,
            ai::config::set_google_model,
            ai::config::clear_all_api_keys,
            ai_chat::get_knowledge_base_files,
            ai_chat::open_knowledge_base_folder,
            ai_chat::add_knowledge_base_files,
            ai_chat::refresh_knowledge_base,
            ai_chat::toggle_knowledge_base_file,
            ai_chat::send_ai_message,
            ai_chat::stop_ai_generation,
            ai_chat::undo_ai_changes,
            ai_chat::check_pending_diff,
            ai_chat::list_pending_diffs,
            ai_chat::restore_pending_diff_backup,
            ai_chat::accept_diff,
            ai_chat::reject_diff,
            toolchain::get_toolchain_storage,
            toolchain::check_toolchain,
            toolchain::download_toolchain,
            toolchain::cancel_toolchain_download,
            toolchain::remove_toolchain,
            toolchain::repair_toolchain_paths,
            toolchain::get_toolchain_paths,
            toolchain::build_firmware_with_toolchain,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
