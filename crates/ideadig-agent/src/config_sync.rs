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

pub const OPENROUTER_PROVIDER_ID: &str = "openrouter";
pub const LOCAL_PROVIDER_ID: &str = "ideadig-local";
pub const FREE_PROVIDER_ID_PREFIX: &str = "ideadig-free-";
pub const OPENAI_COMPLETIONS_API: &str = "openai-completions";

/// Static custom provider entry written into `<pi_agent_dir>/models.json`.
///
/// Security invariant: NEVER contains API keys or secret tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiStaticProviderEntry {
    pub provider_id: String,
    pub base_url: String,
    pub api: String,
    pub auth_header: bool,
    pub models: Vec<String>,
}

/// Returns the static `models.json` provider ID for a built-in free LLM provider.
pub fn free_provider_id(provider: &str) -> String {
    format!("{FREE_PROVIDER_ID_PREFIX}{}", provider.trim())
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
    sync_pi_models_manifest(pi_agent_dir, base_url, model_id, &[])
}

/// Atomically writes `<pi_agent_dir>/models.json` with the `"openrouter"` cloud slot
/// (`baseUrl` + `modelOverrides`) plus optional custom static providers (such as
/// `"ideadig-local"` and `"ideadig-free-<provider>"`).
///
/// Security invariant: NEVER writes `apiKey` or any secret token to disk.
pub fn sync_pi_models_manifest(
    pi_agent_dir: &Path,
    openrouter_base_url: &str,
    openrouter_model_id: &str,
    custom_providers: &[PiStaticProviderEntry],
) -> Result<PathBuf, AgentError> {
    let base_url = openrouter_base_url.trim();
    let model_id = openrouter_model_id.trim();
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

    let mut overrides = serde_json::Map::new();
    overrides.insert(model_id.to_string(), json!({}));

    let mut providers = serde_json::Map::new();
    providers.insert(
        OPENROUTER_PROVIDER_ID.to_string(),
        json!({
            "baseUrl": base_url,
            "modelOverrides": overrides,
        }),
    );

    for entry in custom_providers {
        let provider_id = entry.provider_id.trim();
        let entry_base_url = entry.base_url.trim();
        let api = entry.api.trim();
        if provider_id.is_empty() {
            return Err(AgentError::Config(
                "Custom provider_id must not be empty".to_string(),
            ));
        }
        if provider_id == OPENROUTER_PROVIDER_ID {
            return Err(AgentError::Config(
                "Custom provider_id must not override reserved 'openrouter' slot".to_string(),
            ));
        }
        if providers.contains_key(provider_id) {
            return Err(AgentError::Config(format!(
                "Duplicate provider_id in models.json manifest: {provider_id}"
            )));
        }
        if entry_base_url.is_empty() {
            return Err(AgentError::Config(format!(
                "Provider base_url must not be empty for {provider_id}"
            )));
        }
        if api.is_empty() {
            return Err(AgentError::Config(format!(
                "Provider api must not be empty for {provider_id}"
            )));
        }

        let mut models = Vec::new();
        for raw_model in &entry.models {
            let trimmed = raw_model.trim();
            if !trimmed.is_empty() && !models.iter().any(|m: &String| m == trimmed) {
                models.push(trimmed.to_string());
            }
        }
        if models.is_empty() {
            return Err(AgentError::Config(format!(
                "Provider models must not be empty for {provider_id}"
            )));
        }

        let model_objects: Vec<_> = models.into_iter().map(|id| json!({ "id": id })).collect();
        providers.insert(
            provider_id.to_string(),
            json!({
                "baseUrl": entry_base_url,
                "api": api,
                "authHeader": entry.auth_header,
                "models": model_objects,
            }),
        );
    }

    fs::create_dir_all(pi_agent_dir)?;

    let payload = json!({
        "providers": providers,
    });

    let serialized = serde_json::to_string_pretty(&payload)?;
    let models_path = pi_agent_dir.join("models.json");
    let tmp_path = pi_agent_dir.join(format!(".models.json.tmp.{}", uuid::Uuid::new_v4()));
    fs::write(&tmp_path, serialized)?;
    fs::rename(&tmp_path, &models_path)?;
    Ok(models_path)
}
