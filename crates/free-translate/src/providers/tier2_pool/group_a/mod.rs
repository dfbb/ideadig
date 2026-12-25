//! Tier 2 Group A engines (Ticket 06):
//! `microsoft`, `google`, `volcengineFree`, `alibabaFree`, `youdaoFree`,
//! `icibaFree`, `laraFree`, `yandexFree`, `myMemory`.

pub mod chinese_web;
mod common;
pub mod free_web;
pub mod google;
pub mod microsoft;
pub mod mymemory;
pub mod official_web;

use std::sync::Arc;

use crate::providers::{Tier2EngineDeps, TranslationEngine};

pub fn build_engines(deps: &Tier2EngineDeps) -> Vec<Arc<dyn TranslationEngine>> {
    vec![
        Arc::new(microsoft::MicrosoftEngine::new(deps)),
        Arc::new(google::GoogleEngine::new(deps)),
        Arc::new(free_web::VolcengineFreeEngine::new(deps)),
        Arc::new(free_web::YandexFreeEngine::new(deps)),
        Arc::new(official_web::AlibabaFreeEngine::new(deps)),
        Arc::new(official_web::LaraFreeEngine::new(deps)),
        Arc::new(chinese_web::YoudaoFreeEngine::new(deps)),
        Arc::new(chinese_web::IcibaFreeEngine::new(deps)),
        Arc::new(mymemory::MyMemoryEngine::new(deps)),
    ]
}
