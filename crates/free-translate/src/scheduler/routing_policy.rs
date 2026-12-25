use std::collections::HashMap;
use std::time::Duration;

use crate::types::{
    FailureCategory, HealthSnapshot, PersistedMetrics, ProviderId, ProviderWeightSnapshot,
};

pub const MAX_COOLDOWN_MS: u64 = 7 * 86_400_000;
pub const DECAY_WINDOW_MS: u64 = 86_400_000;
pub const DEFAULT_TRANSIENT_COOLDOWN_MS: u64 = 60_000;
pub const MAX_HEALTH_ENTRIES: usize = 128;
pub const MAX_FAILURES: u32 = 100;

const RATE_LIMIT_BASE_MS: u64 = 5 * 60_000;
const RATE_LIMIT_MAX_MS: u64 = 6 * 3_600_000;
const QUOTA_MS: u64 = 86_400_000;
const BLOCKED_BASE_MS: u64 = 6 * 3_600_000;
const BLOCKED_MAX_MS: u64 = 86_400_000;
const UNAVAILABLE_MAX_MS: u64 = 30 * 60_000;
const MIN_RETRY_AFTER_MS: u64 = 1_000;
const DEFAULT_LATENCY_MS: f64 = 1_000.0;
const MIN_OBSERVED_LATENCY_MS: f64 = 1.0;
const MAX_OBSERVED_LATENCY_MS: f64 = 60_000.0;
const MIN_WEIGHT: f64 = 0.05;
const MAX_EFFECTIVE_WEIGHT: f64 = 100.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProviderPerf {
    pub reliability: f64,
    pub latency_ms: f64,
    pub observed_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CooldownResult {
    pub category: FailureCategory,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeightedCandidate<'a> {
    pub id: &'a str,
    pub weight: f64,
}

#[derive(Debug, Clone)]
pub struct FreeRoutingPolicy {
    transient_cooldown_base: Duration,
}

impl Default for FreeRoutingPolicy {
    fn default() -> Self {
        Self {
            transient_cooldown_base: Duration::from_millis(DEFAULT_TRANSIENT_COOLDOWN_MS),
        }
    }
}

impl FreeRoutingPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_transient_cooldown_base(transient_cooldown_base: Duration) -> Self {
        Self {
            transient_cooldown_base,
        }
    }

    pub fn transient_cooldown_base(&self) -> Duration {
        self.transient_cooldown_base
    }

    /// Computes bounded exponential backoff with positive-only jitter `[1.0, 1.2]`.
    pub fn failure_cooldown(
        &self,
        category: FailureCategory,
        retry_after: Option<Duration>,
        consecutive_failures: u32,
        rng_0_1: f64,
    ) -> CooldownResult {
        if category == FailureCategory::Request {
            return CooldownResult {
                category,
                duration_ms: 0,
            };
        }

        if let Some(ra) = retry_after {
            let ms = ra.as_millis();
            if ms > 0 {
                let clamped = ms
                    .min(u128::from(MAX_COOLDOWN_MS))
                    .max(u128::from(MIN_RETRY_AFTER_MS)) as u64;
                return CooldownResult {
                    category,
                    duration_ms: clamped,
                };
            }
        }

        let exponent = consecutive_failures.saturating_sub(1).min(8);
        let transient_base =
            (self.transient_cooldown_base.as_millis() as u64).max(MIN_RETRY_AFTER_MS);
        let (base, max) = match category {
            FailureCategory::Request => (0, 0),
            FailureCategory::RateLimit => (RATE_LIMIT_BASE_MS, RATE_LIMIT_MAX_MS),
            FailureCategory::Quota => (QUOTA_MS, QUOTA_MS),
            FailureCategory::Blocked => (BLOCKED_BASE_MS, BLOCKED_MAX_MS),
            FailureCategory::Unavailable => (transient_base, UNAVAILABLE_MAX_MS),
        };

        let unit = if rng_0_1.is_finite() {
            rng_0_1.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let jitter = 1.0 + unit * 0.2;
        let scaled = base.saturating_mul(1u64 << exponent).min(max) as f64 * jitter;
        let duration_ms = (scaled.round() as u64).min(MAX_COOLDOWN_MS);
        CooldownResult {
            category,
            duration_ms,
        }
    }

    /// Builds a monitoring snapshot whose active provider weights sum to `1000` (`100.0%`).
    pub fn weight_snapshot(
        &self,
        providers: &[(ProviderId, f64)],
        health: &HashMap<String, PersistedMetrics>,
        now_ms: u64,
    ) -> HealthSnapshot {
        let raw_weights: Vec<f64> = providers
            .iter()
            .map(|(id, base_weight)| {
                let entry = health.get(id.as_ref());
                raw_snapshot_weight(*base_weight, entry, now_ms)
            })
            .collect();
        let tenths = largest_remainder_tenths(&raw_weights);

        let items = providers
            .iter()
            .zip(tenths)
            .map(|((id, _), weight_tenths_percent)| {
                let entry = health.get(id.as_ref());
                ProviderWeightSnapshot {
                    provider_id: id.clone(),
                    weight_tenths_percent,
                    failures: entry.map(|m| m.failures).unwrap_or(0),
                    retry_at_ms: entry
                        .map(|m| {
                            if m.retry_at_ms > now_ms {
                                m.retry_at_ms
                            } else {
                                0
                            }
                        })
                        .unwrap_or(0),
                }
            })
            .collect();

        HealthSnapshot {
            captured_at_ms: now_ms,
            providers: items,
        }
    }
}

/// EMA `0.75 / 0.25` reliability update and asymmetric latency update:
/// slowdowns reflect immediately, speedups recover smoothly.
pub fn observe_performance(
    previous: Option<ProviderPerf>,
    success: bool,
    latency_ms: f64,
    now_ms: u64,
) -> ProviderPerf {
    let obs = if latency_ms.is_finite() {
        latency_ms.clamp(MIN_OBSERVED_LATENCY_MS, MAX_OBSERVED_LATENCY_MS)
    } else {
        DEFAULT_LATENCY_MS
    };
    let prev_rel = previous.map(|p| p.reliability).unwrap_or(1.0);
    let reliability = prev_rel * 0.75 + if success { 0.25 } else { 0.0 };
    let next_latency = if success {
        let prev_lat = previous.map(|p| p.latency_ms).unwrap_or(obs);
        obs.max(prev_lat * 0.75 + obs * 0.25)
    } else {
        previous.map(|p| p.latency_ms).unwrap_or(DEFAULT_LATENCY_MS)
    };
    ProviderPerf {
        reliability,
        latency_ms: next_latency,
        observed_at_ms: now_ms,
    }
}

/// Decays stale observations linearly back toward the prior (`rel=1.0`, `lat=1000ms`) over 24h.
pub fn dynamic_weight(base_weight: f64, perf: Option<ProviderPerf>, now_ms: u64) -> f64 {
    let base = if base_weight.is_finite() && base_weight > 0.0 {
        base_weight
    } else {
        MIN_WEIGHT
    };
    let Some(perf) = perf else {
        return base;
    };
    let age = (now_ms.saturating_sub(perf.observed_at_ms) as f64 / DECAY_WINDOW_MS as f64)
        .clamp(0.0, 1.0);
    let rel = perf.reliability + (1.0 - perf.reliability) * age;
    let lat = perf.latency_ms + (DEFAULT_LATENCY_MS - perf.latency_ms) * age;
    (base * rel.powi(2) * (DEFAULT_LATENCY_MS / lat.max(MIN_OBSERVED_LATENCY_MS)).min(4.0))
        .max(MIN_WEIGHT)
}

/// Applies in-flight load balancing divisor `(active + 1)` and clamps to `[0.05, 100.0]`.
pub fn effective_weight(dynamic: f64, active: usize) -> f64 {
    if !dynamic.is_finite() {
        return 1.0;
    }
    (dynamic / (active as f64 + 1.0)).clamp(MIN_WEIGHT, MAX_EFFECTIVE_WEIGHT)
}

/// Computes backup hedge trigger delay: `(lat * 1.5).clamp(800, 2000)`, cold start `1500ms`.
pub fn hedge_delay_ms(perf: Option<ProviderPerf>) -> u64 {
    let lat = perf.map(|p| p.latency_ms).unwrap_or(DEFAULT_LATENCY_MS);
    let safe_lat = if lat.is_finite() {
        lat
    } else {
        DEFAULT_LATENCY_MS
    };
    (safe_lat * 1.5).clamp(800.0, 2_000.0).round() as u64
}

/// Roulette-wheel weighted selection; does not exclude the previously successful provider.
pub fn select_weighted<'a>(candidates: &[WeightedCandidate<'a>], rng_0_1: f64) -> Option<&'a str> {
    let last = candidates.last()?;
    let weights: Vec<f64> = candidates
        .iter()
        .map(|c| {
            if c.weight.is_finite() {
                c.weight.clamp(MIN_WEIGHT, MAX_EFFECTIVE_WEIGHT)
            } else {
                1.0
            }
        })
        .collect();
    let total: f64 = weights.iter().sum();
    let unit = if rng_0_1.is_finite() {
        rng_0_1.clamp(0.0, 1.0 - f64::EPSILON)
    } else {
        0.0
    };
    let mut position = unit * total;
    for (candidate, weight) in candidates.iter().zip(weights) {
        position -= weight;
        if position < 0.0 {
            return Some(candidate.id);
        }
    }
    Some(last.id)
}

/// Largest-remainder rounding into tenths of a percent (`1000 == 100.0%`).
pub fn largest_remainder_tenths(values: &[f64]) -> Vec<u16> {
    let sanitized: Vec<f64> = values
        .iter()
        .map(|&v| if v.is_finite() && v > 0.0 { v } else { 0.0 })
        .collect();
    let total: f64 = sanitized.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        return vec![0; values.len()];
    }

    let mut rounded = Vec::with_capacity(sanitized.len());
    let mut remainders = Vec::with_capacity(sanitized.len());
    let mut sum_floor: u16 = 0;

    for (index, value) in sanitized.into_iter().enumerate() {
        let exact = (value / total * 1_000.0).min(1_000.0);
        let floor = exact.floor();
        let floor_u16 = floor as u16;
        rounded.push(floor_u16);
        sum_floor = sum_floor.saturating_add(floor_u16);
        remainders.push((index, exact - floor));
    }

    let mut remaining = 1_000u16.saturating_sub(sum_floor) as usize;
    remainders.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    for (index, _) in remainders.into_iter() {
        if remaining == 0 {
            break;
        }
        rounded[index] = rounded[index].saturating_add(1);
        remaining -= 1;
    }
    rounded
}

fn raw_snapshot_weight(base_weight: f64, entry: Option<&PersistedMetrics>, now_ms: u64) -> f64 {
    let Some(entry) = entry else {
        return base_weight;
    };
    if entry.retry_at_ms > now_ms {
        return 0.0;
    }
    let perf = match (entry.reliability, entry.latency_ms) {
        (Some(reliability), Some(latency_ms)) => Some(ProviderPerf {
            reliability,
            latency_ms,
            observed_at_ms: entry.observed_at_ms,
        }),
        _ => None,
    };
    if entry.failures > 0 && perf.is_none() {
        let capped = entry.failures.min(4) as i32;
        return base_weight * 0.5_f64.powi(capped).max(0.1);
    }
    dynamic_weight(base_weight, perf, now_ms)
}
