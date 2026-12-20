#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ideadig_core::AppPaths;

fn main() {
    let paths = AppPaths::new(AppPaths::default_user_dir());
    let _ = paths.ensure_dirs();

    // Configure Pi Agent process env strictly single-threaded BEFORE spawning Tokio/Tauri.
    ideadig_agent::configure_pi_process_env(&paths.pi_agent_dir(), &paths.sessions_dir());

    ideadig_desktop_lib::run(paths);
}
