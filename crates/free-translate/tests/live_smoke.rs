use std::sync::Arc;
use std::time::Duration;

use free_llm::{FreeLlmClient, FreeLlmConfig};
use free_translate::{
    BatchMode, FreeTranslator, LangCode, Priority, TranslateBatchRequest, TranslateRequest,
    WaterfallConfig,
};

#[tokio::test]
#[ignore = "live network"]
async fn live_smoke_single_translation_through_waterfall() {
    let free_llm = Arc::new(FreeLlmClient::new(FreeLlmConfig::default()).expect("free_llm"));
    let translator = FreeTranslator::builder()
        .config(WaterfallConfig::default())
        .free_llm(free_llm)
        .build()
        .expect("translator");

    let resp = translator
        .translate(TranslateRequest {
            text: "Hello world, this is a free translation smoke test.".to_string(),
            source_lang: LangCode::En,
            target_lang: LangCode::ZhHans,
            priority: Priority::Interactive,
            timeout: Some(Duration::from_secs(30)),
            accept_unchanged: false,
            protected_tokens: Vec::new(),
            cancel: None,
        })
        .await
        .expect("live translation ok");
    assert!(!resp.data.trim().is_empty());
}

#[tokio::test]
#[ignore = "live network"]
async fn live_smoke_batch_slots_translation() {
    let free_llm = Arc::new(FreeLlmClient::new(FreeLlmConfig::default()).expect("free_llm"));
    let translator = FreeTranslator::builder()
        .config(WaterfallConfig::default())
        .free_llm(free_llm)
        .build()
        .expect("translator");

    let outcome = translator
        .translate_batch_slots(TranslateBatchRequest {
            texts: vec![
                "Good morning everyone.".to_string(),
                "Thank you for your help.".to_string(),
            ],
            source_lang: LangCode::En,
            target_lang: LangCode::ZhHans,
            priority: Priority::Batch,
            batch_mode: BatchMode::Standard,
            timeout: Some(Duration::from_secs(35)),
            accept_unchanged: false,
            cancel: None,
        })
        .await
        .expect("live batch slots ok");
    assert_eq!(outcome.slots.len(), 2);
    assert!(outcome.slots.iter().any(|s| s.is_ok()));
}
