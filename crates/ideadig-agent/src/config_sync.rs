use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use serde_json::json;

use crate::error::AgentError;

static PI_ENV_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

/// Process-wide lock for tests that mutate `PI_CODING_AGENT_DIR` / `PI_SESSIONS_DIR`.
pub fn pi_env_test_lock() -> MutexGuard<'static, ()> {
    PI_ENV_MUTEX
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Configures `PI_CODING_AGENT_DIR` and `PI_SESSIONS_DIR` for the embedded Pi runtime.
///
/// Call once during single-threaded process startup (`main()`) before spawning Tokio/Tauri
/// worker threads. In multi-test binaries, guard calls with [`pi_env_test_lock`].
pub fn configure_pi_process_env(pi_agent_dir: &Path, sessions_dir: &Path) {
    // SAFETY: Callers are required to invoke this during single-threaded startup or under
    // `pi_env_test_lock()` in tests.
    unsafe {
        std::env::set_var("PI_CODING_AGENT_DIR", pi_agent_dir);
        std::env::set_var("PI_SESSIONS_DIR", sessions_dir);
    }
}

/// Writes `<pi_agent_dir>/models.json` with `providers.openrouter.baseUrl` and
/// `modelOverrides: { "<model_id>": {} }`.
///
/// Security invariant: NEVER writes `apiKey` or any secret token to disk.
pub fn sync_pi_models_json(
    pi_agent_dir: &Path,
    base_url: &str,
    model_id: &str,
) -> Result<PathBuf, AgentError> {
    let base_url = base_url.trim();
    let model_id = model_id.trim();
    if base_url.is_empty() {
        return Err(AgentError::Config(
            "Provider base_url must not be empty".to_string(),
        ));
    }
    if model_id.is_empty() {
        return Err(AgentError::Config(
            "Provider model_id must not be empty".to_string(),
        ));
    }

    fs::create_dir_all(pi_agent_dir)?;

    let mut overrides = serde_json::Map::new();
    overrides.insert(model_id.to_string(), json!({}));

    let payload = json!({
        "providers": {
            "openrouter": {
                "baseUrl": base_url,
                "modelOverrides": overrides,
            }
        }
    });

    let serialized = serde_json::to_string_pretty(&payload)?;
    let models_path = pi_agent_dir.join("models.json");
    let tmp_path = pi_agent_dir.join(format!(".models.json.tmp.{}", uuid::Uuid::new_v4()));
    fs::write(&tmp_path, serialized)?;
    fs::rename(&tmp_path, &models_path)?;
    Ok(models_path)
}
