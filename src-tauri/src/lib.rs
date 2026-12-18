use tauri::{Emitter, Manager};

mod ai_http;
pub mod agent_guide;
pub mod assistant_store;
pub mod audio_check;
pub mod audio_profile;
pub mod aurawrite;
pub mod base_plugin;
pub mod book_registry;
pub mod book_loop;
pub mod book_run;
pub mod book_synthesis;
pub mod chunker;
mod commands;
pub mod config;
pub mod direction;
mod epub;
pub mod gpu_guard;
pub mod history;
pub mod input;
pub mod job_verdict;
pub mod loudness;
pub mod job_object;
pub mod merger;
mod model_manager;
pub mod plugin_manager;
pub mod plugins;
pub mod recovery;
mod secrets;
pub mod sidecars;
pub mod utils;
pub mod voice_archive;
pub mod voice_audition;
pub mod web_tools;
mod wizard;

use std::sync::Arc;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    job_object::init();
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // A second instance was launched (AuraWrite opened the app): tell
            // the frontend to re-read the proposal.
            let _ = app.emit("aurawrite:proposal-arrived", ());
        }))
        .setup(|app| {
            let path_resolver = app.path();
            let app_data_dir = match path_resolver.app_data_dir() {
                Ok(p) => {
                    eprintln!("[setup] app_data_dir (from tauri): {}", p.display());
                    p
                }
                Err(e) => {
                    eprintln!("[setup] tauri app_data_dir failed: {e}; falling back");
                    let fallback = std::env::var("LOCALAPPDATA")
                        .map(|p| std::path::PathBuf::from(p).join("com.patata.audiobookgenerator"))
                        .or_else(|_| {
                            std::env::var("HOME").map(|p| {
                                std::path::PathBuf::from(p)
                                    .join(".local/share/com.patata.audiobookgenerator")
                            })
                        })
                        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| ".".into()));
                    eprintln!("[setup] fallback app_data_dir: {}", fallback.display());
                    fallback
                }
            };
            if let Err(e) = std::fs::create_dir_all(&app_data_dir) {
                eprintln!(
                    "[setup] could not create app data dir {}: {e}",
                    app_data_dir.display()
                );
            }
            config::paths::set_app_data_dir(app_data_dir.clone());
            config::paths::load_storage_override();

            // Initialise tracing so that info!/warn!/debug! calls in the
            // engine plugins are captured to <app_data>/audiobook-generator.log.
            // The WorkerGuard is leaked because it must live for the entire
            // process lifetime (the non-blocking writer needs it to flush).
            let log_path = app_data_dir.join("audiobook-generator.log");
            if let Ok(log_file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                let (non_blocking, guard) = tracing_appender::non_blocking(log_file);
                tracing_subscriber::fmt()
                    .with_env_filter(
                        tracing_subscriber::EnvFilter::try_from_default_env()
                            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                    )
                    .with_ansi(false)
                    .with_writer(non_blocking)
                    .init();
                tracing::info!("=== Audiobook Generator starting (log: {}) ===", log_path.display());
                Box::leak(Box::new(guard));
            }

            let pm = Arc::new(plugin_manager::PluginManager::new(app_data_dir));
            eprintln!(
                "[setup] plugin manager ready: {} engine(s) registered",
                pm.catalogue().len()
            );
            app.manage(pm);
            app.manage(secrets::SecretsState {
                store: std::sync::Mutex::new(secrets::load_secrets()),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::engine_status,
            commands::engine_defaults,
            commands::load_engine,
            commands::unload_engine,
            commands::stop_generation,
            commands::load_epub,
            commands::inspect_reference_audio,
            commands::check_recovery,
            commands::scan_recovery_books,
            commands::scan_recovery_all,
            commands::get_failed_chunks,
            commands::retry_failed_chunks,
            commands::split_and_retry_chunk,
            commands::merge_chapter_chunks,
            commands::synthesize_demo,
            commands::start_generation,
            commands::get_test_epub,
            commands::list_mp3s_in_dir,
            commands::get_default_output_dir,
            commands::zonos_steer_installed,
            commands::zonos_voice_controls,
            commands::get_cli_exe_path,
            commands::cast_for_book,
            commands::cast_save_character,
            commands::agent_guide,
            commands::assistant_tools,
            commands::assistant_call_tool,
            commands::assistant_chat_load,
            commands::assistant_chat_save,
            commands::assistant_release_model,
            commands::get_library_dir,
            commands::set_library_dir,
            commands::open_library_folder,
            commands::assistant_sessions_list,
            commands::assistant_session_load,
            commands::assistant_session_save,
            commands::assistant_session_delete,
            commands::assistant_debug_append,
            commands::assistant_register_load,
            commands::assistant_register_save,
            commands::cast_use_candidate,
            commands::cast_remove_candidate,
            commands::cast_move_candidate,
            commands::cast_keep_candidate,
            commands::voice_archive_list,
            commands::voice_archive_remove,
            web_tools::web_search,
            web_tools::web_wikipedia,
            web_tools::web_fetch,
            commands::list_models,
            commands::is_model_installed,
            commands::download_model,
            commands::remove_model,
            commands::get_models_path,
            commands::get_storage_dir,
            commands::set_storage_dir,
            commands::get_gpu_memory,
            aurawrite::aurawrite_check,
            aurawrite::aurawrite_take_proposal,
            aurawrite::aurawrite_catalog,
            history::history_list,
            history::history_open,
            history::history_continue,
            history::history_restart,
            wizard::detect_hardware,
            wizard::check_dependencies,
            wizard::get_wizard_steps,
            wizard::is_wizard_done,
            wizard::mark_wizard_done,
            ai_http::ai_http_request,
            ai_http::ai_http_cancel,
            secrets::secrets_set,
            secrets::secrets_get,
            secrets::secrets_delete,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                tracing::info!("App exiting, Job Object will clean up child processes");
            }
        });
}