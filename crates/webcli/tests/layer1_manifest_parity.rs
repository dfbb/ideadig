use serde_json::Value;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use webcli::catalog::bundle::EmbeddedBundle;
use webcli::catalog::manifest::ManifestEntry;
use webcli::catalog::overlay::{CatalogSnapshot, Layer};
use webcli::config::{
    BridgeCommandRequest, BridgeCommandResponse, BrowserCommandBridge, WebCliBuilder,
};
use webcli::error::WebCliError;
use webcli::js::JsRuntimePool;

struct NoopBridge;

impl BrowserCommandBridge for NoopBridge {
    fn send_command(
        &self,
        _req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        Box::pin(async {
            Ok(BridgeCommandResponse {
                data: Value::Null,
                page: None,
            })
        })
    }
}

/// Normalizes a ManifestEntry into a canonical JSON value matching `3rd/OpenCLI/cli-manifest.json`
/// (stripping undefined/empty optional fields identically to `JSON.stringify` in `build-manifest.ts`).
fn normalize_manifest_json(val: &Value) -> Value {
    let Some(obj) = val.as_object() else {
        return val.clone();
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if v.is_null() {
            continue;
        }
        if k == "aliases" {
            if let Some(arr) = v.as_array() {
                if arr.is_empty() {
                    continue;
                }
            }
        }
        if k == "args" {
            if let Some(arr) = v.as_array() {
                let norm_args: Vec<Value> = arr
                    .iter()
                    .map(|a| {
                        let mut m = serde_json::Map::new();
                        if let Some(ao) = a.as_object() {
                            for (ak, av) in ao {
                                if av.is_null() {
                                    continue;
                                }
                                if (ak == "positional" || ak == "valueRequired")
                                    && av == &Value::Bool(false)
                                {
                                    continue;
                                }
                                m.insert(ak.clone(), av.clone());
                            }
                        }
                        Value::Object(m)
                    })
                    .collect();
                out.insert(k.clone(), Value::Array(norm_args));
                continue;
            }
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

#[tokio::test]
async fn layer1_manifest_parity_all_1232_commands_zero_diff() {
    let baseline_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../3rd/OpenCLI/cli-manifest.json");
    let baseline_bytes = std::fs::read(&baseline_path).unwrap_or_else(|e| {
        panic!(
            "failed to read baseline manifest at {}: {e}",
            baseline_path.display()
        )
    });
    let baseline_values: Vec<Value> =
        serde_json::from_slice(&baseline_bytes).expect("parse baseline cli-manifest.json");
    assert_eq!(
        baseline_values.len(),
        1232,
        "expected 1,232 entries in baseline 3rd/OpenCLI/cli-manifest.json"
    );

    let mut expected_map: BTreeMap<String, Value> = BTreeMap::new();
    for entry in baseline_values {
        let site = entry["site"].as_str().unwrap();
        let name = entry["name"].as_str().unwrap();
        expected_map.insert(format!("{site}/{name}"), normalize_manifest_json(&entry));
    }

    let bundle = EmbeddedBundle::load();
    let cfg = Arc::new(WebCliBuilder::new().js_pool_size(1).into_config());
    let snap = Arc::new(CatalogSnapshot::build(&cfg, bundle, None, vec![]).unwrap());
    let pool = JsRuntimePool::new(cfg, snap, Arc::new(NoopBridge)).unwrap();

    // Collect all top-level `<site>/<file>.js` paths matching `build-manifest.ts` `scanClisDir`
    let mut module_targets: Vec<(String, String)> = Vec::new();
    for full_rel in bundle.cli_js_paths() {
        let Some(rel) = full_rel.strip_prefix("clis/") else {
            continue;
        };
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.len() != 2 {
            continue;
        }
        let site = parts[0];
        let file = parts[1];
        if !file.ends_with(".js")
            || file.ends_with(".d.js")
            || file.ends_with(".test.js")
            || file == "index.js"
        {
            continue;
        }
        module_targets.push((site.to_string(), rel.to_string()));
    }

    module_targets.sort();

    let mut discovered_map: BTreeMap<String, Value> = BTreeMap::new();
    let mut failures: Vec<String> = Vec::new();

    for (site, rel) in module_targets {
        match pool.discover_module_commands(Layer::Embedded, &rel, &site).await {
            Ok(entries) => {
                for entry in entries {
                    let key = format!("{}/{}", entry.site, entry.name);
                    let val = serde_json::to_value(&entry).unwrap();
                    discovered_map.insert(key, normalize_manifest_json(&val));
                }
            }
            Err(e) => {
                failures.push(format!("{site} ({rel}): {e}"));
            }
        }
    }

    pool.shutdown();

    assert!(
        failures.is_empty(),
        "{} adapter(s) failed to load in QuickJS:\n{}",
        failures.len(),
        failures.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );

    let mut missing = Vec::new();
    let mut extra = Vec::new();
    let mut diffs = Vec::new();

    for (key, exp_val) in &expected_map {
        match discovered_map.get(key) {
            None => missing.push(key.clone()),
            Some(act_val) => {
                if act_val != exp_val {
                    diffs.push(format!(
                        "DIFF {key}:\n  expected: {exp_val}\n  actual:   {act_val}"
                    ));
                }
            }
        }
    }
    for key in discovered_map.keys() {
        if !expected_map.contains_key(key) {
            extra.push(key.clone());
        }
    }

    assert!(
        missing.is_empty() && extra.is_empty() && diffs.is_empty(),
        "Manifest parity mismatch! discovered={}, expected={}, missing={}, extra={}, diffs={}\nMissing (first 10): {:?}\nExtra (first 10): {:?}\nDiffs (first 10):\n{}",
        discovered_map.len(),
        expected_map.len(),
        missing.len(),
        extra.len(),
        diffs.len(),
        &missing[..missing.len().min(10)],
        &extra[..extra.len().min(10)],
        diffs.iter().take(10).cloned().collect::<Vec<_>>().join("\n"),
    );

    // Sanity check ManifestEntry roundtrip count
    assert_eq!(discovered_map.len(), 1232);
    let _check_type: Vec<ManifestEntry> = discovered_map
        .values()
        .map(|v| serde_json::from_value(v.clone()).unwrap())
        .collect();
    println!(
        "Layer 1 manifest parity PASSED: {}/1232 commands, 0 failures, 0 diffs",
        discovered_map.len()
    );
}
