//! Pure in-memory `ADR-0001` LLM routing plan separating endpoint normalization,
//! usability checks, client assembly, cloud probe isolation, and Agent tier selection.

use std::sync::Arc;

use free_llm::FreeLlmClient;
use ideadig_connectors::is_loopback_url;

use super::client::LlmClient;
use super::health::LocalHealthSlot;
use crate::config::{SecretStore, Settings, ensure_openrouter_floor_model, same_url_origin};
use crate::error::Result;

/// Normalized OpenAI-compatible LLM endpoint metadata ready for client or manifest adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLlmEndpoint {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub auth_header: bool,
}

/// Host-agnostic representation of a healthy free tool-capable Agent route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFreeRoute {
    pub provider_id: String,
    pub base_url: String,
    pub model_id: String,
}

/// Selected endpoint tier returned by [`LlmRoutingPlan::resolve_agent_tiers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentTierEndpoint {
    Local(ResolvedLlmEndpoint),
    Cloud(ResolvedLlmEndpoint),
    Free(AgentFreeRoute),
}

/// Primary/fallback routing outcome for an embedded Agent turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRoutingDecision {
    pub primary: AgentTierEndpoint,
    pub fallback: Option<AgentTierEndpoint>,
    pub primary_is_local: bool,
}

/// Single source of truth for `ADR-0001` local/cloud/free LLM routing.
///
/// Construction performs zero disk I/O and allocates no HTTP clients.
#[derive(Debug, Clone)]
pub struct LlmRoutingPlan {
    cloud: ResolvedLlmEndpoint,
    cloud_configured: bool,
    local: Option<ResolvedLlmEndpoint>,
    local_health: LocalHealthSlot,
    free_fallback_enabled: bool,
}

impl LlmRoutingPlan {
    /// Normalizes cloud and optional local LLM endpoints from in-memory settings and secrets.
    pub fn resolve(
        settings: &Settings,
        secrets: &SecretStore,
        local_health: LocalHealthSlot,
    ) -> Self {
        let ext_api_key = secrets.get_openrouter_token().unwrap_or_default();
        let ext_model = ensure_openrouter_floor_model(&settings.llm_base_url, &settings.llm_model);
        let cloud_configured =
            !ext_api_key.trim().is_empty() || is_loopback_url(&settings.llm_base_url);
        let cloud = ResolvedLlmEndpoint {
            base_url: settings.llm_base_url.clone(),
            api_key: ext_api_key,
            model: ext_model,
            auth_header: true,
        };

        let local = settings.has_local_llm().then(|| {
            let local_api_key = secrets.get_local_llm_api_key().unwrap_or_default();
            let local_model = ensure_openrouter_floor_model(
                &settings.local_llm_base_url,
                &settings.local_llm_model,
            );
            ResolvedLlmEndpoint {
                base_url: settings.local_llm_base_url.clone(),
                auth_header: !local_api_key.trim().is_empty(),
                api_key: local_api_key,
                model: local_model,
            }
        });

        Self {
            cloud,
            cloud_configured,
            local,
            local_health,
            free_fallback_enabled: settings.free_llm_fallback_enabled,
        }
    }

    /// Builds an isolated cloud connectivity probe client with `same_url_origin` secret scoping.
    ///
    /// Never attaches a local primary endpoint, never attaches `FreeLlmClient`, and always
    /// disables global total-failure anomaly reporting.
    pub fn build_cloud_probe_client(
        settings: &Settings,
        secrets: &SecretStore,
        base_url: Option<&str>,
        model: Option<&str>,
        api_key_input: Option<&str>,
    ) -> Result<LlmClient> {
        let saved_base_url = &settings.llm_base_url;
        let base_url_override = base_url.map(str::trim).filter(|s| !s.is_empty());
        let resolved_base_url = base_url_override.unwrap_or(saved_base_url);
        let resolved_model = model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&settings.llm_model);
        let allow_saved_secret =
            base_url_override.is_none() || same_url_origin(resolved_base_url, saved_base_url);
        let resolved_api_key = api_key_input
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                allow_saved_secret
                    .then(|| secrets.get_openrouter_token())
                    .flatten()
            })
            .unwrap_or_default();
        Ok(LlmClient::new(resolved_base_url, resolved_api_key, resolved_model)?
            .without_free_fallback()
            .without_total_failure_reporting())
    }

    /// Returns `true` when a local endpoint is configured and currently healthy.
    pub fn is_local_active(&self) -> bool {
        self.local.is_some() && self.local_health.is_available()
    }

    /// O(1) pure usability check replacing throwaway `LlmClient` construction.
    pub fn is_usable(&self, free_llm_enabled: bool) -> bool {
        self.is_local_active()
            || self.cloud_configured
            || (self.free_fallback_enabled && free_llm_enabled)
    }

    /// Builds the general-purpose `local -> cloud -> free-llm` client (`ADR-0001`).
    pub fn build_general_client(&self, free_llm: Arc<FreeLlmClient>) -> Result<LlmClient> {
        let mut client = LlmClient::new(
            self.cloud.base_url.clone(),
            self.cloud.api_key.clone(),
            self.cloud.model.clone(),
        )?;
        if self.free_fallback_enabled {
            client = client.with_free_llm(free_llm);
        }
        self.attach_local_primary(client)
    }

    /// Builds a `local -> cloud` client with no free LLM fallback (for content translation).
    pub fn build_primary_only_client(&self) -> Result<LlmClient> {
        let client = LlmClient::new(
            self.cloud.base_url.clone(),
            self.cloud.api_key.clone(),
            self.cloud.model.clone(),
        )?;
        self.attach_local_primary(client)
    }

    /// Resolves the 4-row `(local_active, cloud_configured)` primary/fallback Agent tier table.
    pub fn resolve_agent_tiers(&self, free_routes: &[AgentFreeRoute]) -> AgentRoutingDecision {
        let active_free = if self.free_fallback_enabled {
            free_routes
        } else {
            &[]
        };
        let free_primary = active_free.first().cloned().map(AgentTierEndpoint::Free);
        let free_secondary = active_free.first().and_then(|first| {
            active_free
                .iter()
                .skip(1)
                .find(|r| r.provider_id != first.provider_id)
                .or_else(|| active_free.get(1))
                .cloned()
                .map(AgentTierEndpoint::Free)
        });

        let local_active = self.local_health.is_available().then(|| self.local.clone()).flatten();
        match (local_active, self.cloud_configured) {
            (Some(local), true) => AgentRoutingDecision {
                primary: AgentTierEndpoint::Local(local),
                fallback: Some(AgentTierEndpoint::Cloud(self.cloud.clone())),
                primary_is_local: true,
            },
            (Some(local), false) => AgentRoutingDecision {
                primary: AgentTierEndpoint::Local(local),
                fallback: free_primary,
                primary_is_local: true,
            },
            (None, true) => AgentRoutingDecision {
                primary: AgentTierEndpoint::Cloud(self.cloud.clone()),
                fallback: free_primary,
                primary_is_local: false,
            },
            (None, false) => {
                if self.free_fallback_enabled
                    && let Some(primary) = free_primary
                {
                    AgentRoutingDecision {
                        primary,
                        fallback: self.local.clone().map(AgentTierEndpoint::Local).or(free_secondary),
                        primary_is_local: false,
                    }
                } else {
                    AgentRoutingDecision {
                        primary: AgentTierEndpoint::Cloud(self.cloud.clone()),
                        fallback: None,
                        primary_is_local: false,
                    }
                }
            }
        }
    }

    pub fn cloud_endpoint(&self) -> &ResolvedLlmEndpoint {
        &self.cloud
    }

    pub fn local_endpoint(&self) -> Option<&ResolvedLlmEndpoint> {
        self.local.as_ref()
    }

    pub fn free_fallback_enabled(&self) -> bool {
        self.free_fallback_enabled
    }

    fn attach_local_primary(&self, client: LlmClient) -> Result<LlmClient> {
        if let Some(local) = &self.local {
            return client.with_local_primary(
                &local.base_url,
                local.api_key.clone(),
                &local.model,
                self.local_health.clone(),
            );
        }
        Ok(client)
    }
}
