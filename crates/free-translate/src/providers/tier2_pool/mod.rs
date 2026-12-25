pub mod group_a;
pub mod group_b;

use std::sync::Arc;

use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::scheduler::hedge_runner::HedgeCandidate;

/// Constructs all Tier 2 Group A engines (9 engines).
pub fn build_group_a_engines(deps: &Tier2EngineDeps) -> Vec<Arc<dyn TranslationEngine>> {
    group_a::build_engines(deps)
}

/// Constructs all Tier 2 Group B engines (12 engines).
pub fn build_group_b_engines(deps: &Tier2EngineDeps) -> Vec<Arc<dyn TranslationEngine>> {
    group_b::build_engines(deps)
}

/// Constructs all Tier 2 engines (Group A + Group B = 21 engines).
pub fn build_all_engines(deps: &Tier2EngineDeps) -> Vec<Arc<dyn TranslationEngine>> {
    let mut engines = build_group_a_engines(deps);
    engines.extend(build_group_b_engines(deps));
    engines
}

/// Finds a registered Tier 2 engine by its canonical ID.
pub fn find_engine(
    engines: &[Arc<dyn TranslationEngine>],
    id: &str,
) -> Option<Arc<dyn TranslationEngine>> {
    engines.iter().find(|e| e.id() == id).cloned()
}

/// Builds a `HedgeCandidate` descriptor from a registered Tier 2 engine.
pub fn candidate_for_engine(engine: &dyn TranslationEngine) -> HedgeCandidate {
    HedgeCandidate {
        id: engine.id(),
        label: engine.label(),
        base_weight: engine.default_weight(),
        max_concurrency: engine.max_concurrency().max(1),
        min_interval: engine.min_interval(),
    }
}
