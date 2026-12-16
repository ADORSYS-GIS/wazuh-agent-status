mod agent;
mod ai;
mod commands;
mod config;
mod tray;

use agent::AgentManager;
use anyhow::Context;
use config::AppConfig;
use tauri::{Emitter, Manager};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let result = tauri::Builder::default()
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .level_for("tao", log::LevelFilter::Off)
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .setup(|app| {
            // Setup positioner only on non-linux
            #[cfg(not(target_os = "linux"))]
            {
                app.handle().plugin(tauri_plugin_positioner::init())?;
            }

            // Hide dock icon on macOS
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            // Initialize Managers
            let config = AppConfig::load(app.handle())
                .map_err(|e| anyhow::anyhow!(e))
                .context("Failed to load application configuration. Ensure app_config.json is valid and accessible.")?;

            let agent_manager = AgentManager::new(config.server_addr.clone());

            // Manage state
            app.manage(config);
            app.manage(agent_manager);

            tray::setup_tray(app.handle())
                .context("Failed to initialize system tray")?;

            // Clicking a notification toast focuses the app and deep-links to the
            // Compliance tab targeting the specific OS update/restart check it
            // was about (ADR-0009). The frontend listens for `compliance-focus`.
            #[cfg(not(target_os = "macos"))]
            {
                use tauri_plugin_notification::NotificationExt;

                let app_handle = app.handle().clone();
                let click_handle = app_handle.clone();
                let notification = app_handle.notification();
                let _ = notification.on_action(move |action| {
                    if action.action_id() == "tap" {
                        let app_handle = click_handle.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Some(window) = app_handle.get_webview_window("main") {
                                let _ = window.show();
                                let _ = window.unminimize();
                                let _ = window.set_focus();
                            }
                            let _ = app_handle.emit("compliance-focus", ());
                        });
                    }
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();

                // Sync tray menu text
                let app_handle = window.app_handle();
                if let Some(tray_state) = app_handle.try_state::<tray::TrayMenuState<tauri::Wry>>() {
                    let _ = tray_state.show_item.set_text("Show Dashboard");
                }

                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_agent_status,
            commands::get_config,
            commands::notify_update_available,
            commands::notify_os_reminder,
            commands::get_system_metrics,
            commands::check_for_updates,
            commands::start_update,
            commands::start_log_stream,
            commands::download_logs,
            commands::fetch_compliance,
            commands::ai_commands::save_ai_config,
            commands::ai_commands::get_ai_status,
            commands::ai_commands::get_ai_config,
            commands::ai_commands::test_ai_connection,
            commands::ai_commands::clear_ai_config,
            commands::ai_commands::list_ai_models,
            commands::ai_commands::ai_fix_check,
            commands::ai_commands::ai_fix_batch,
            commands::ai_commands::ai_chat,
            commands::ai_commands::execute_fix_command,
            commands::ai_commands::execute_fix_command_sudo,
            commands::ai_commands::trigger_sca_rescan,
        ])
        .run(tauri::generate_context!());

    if let Err(e) = result {
        eprintln!("Fatal error while running tauri application: {:?}", e);
        std::process::exit(1);
    }
}
