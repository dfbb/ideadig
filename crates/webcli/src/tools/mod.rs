use crate::config::{CallRequest, ProfileSelection};
use crate::error::WebCliError;
use crate::facade::{
    comments as facade_comments, read as facade_read, search as facade_search, CommentsQuery,
    CommentsTarget, ContentKind, FacadeCaller, ReadTarget, SearchQuery,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Returns the exact 6 compact LLM meta-tool definitions.
pub fn tool_schemas() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "social_discover".to_string(),
            description: "Discover available sites, facade capabilities, or underlying adapter commands and argument schemas.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "site": { "type": "string", "description": "Optional site name to inspect capabilities and commands." },
                    "command": { "type": "string", "description": "Optional command name (requires site) to inspect full argument schema." },
                    "query": { "type": "string", "description": "Optional search keyword across sites, commands, and descriptions." }
                }
            }),
        },
        ToolDefinition {
            name: "social_search".to_string(),
            description: "Search a social platform using the unified read-only facade; returns normalized items with reusable locators.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["site", "keyword"],
                "properties": {
                    "site": { "type": "string", "description": "Target site (e.g. xiaohongshu, zhihu, bilibili, twitter, reddit, weibo, douyin, youtube, hackernews, bluesky, douban, weixin, instagram, tiktok)." },
                    "keyword": { "type": "string", "description": "Search keyword or query." },
                    "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of items to return." },
                    "sort": { "type": "string", "description": "Optional site-supported sort order." },
                    "profile": { "type": "string", "description": "Optional preferred browser profile context_id." },
                    "extra": { "type": "object", "description": "Optional extra site-specific adapter arguments." }
                }
            }),
        },
        ToolDefinition {
            name: "social_read".to_string(),
            description: "Read a social post, note, article, video, or generic web page by URL/locator or site + id.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Full URL or opaque locator (e.g. SearchItem.locator with signed query params)." },
                    "site": { "type": "string", "description": "Site name when reading by id instead of url." },
                    "id": { "type": "string", "description": "Content ID or opaque locator when reading by site + id." },
                    "kind": { "type": "string", "enum": ["post", "note", "video", "article", "question", "answer", "thread", "topic", "subject", "web"] },
                    "profile": { "type": "string", "description": "Optional preferred browser profile context_id." },
                    "extra": { "type": "object", "description": "Optional extra site-specific adapter arguments." }
                }
            }),
        },
        ToolDefinition {
            name: "social_comments".to_string(),
            description: "Fetch comments/replies for a post, note, video, or answer by URL/locator or site + id.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Full URL or opaque locator (e.g. SearchItem.locator)." },
                    "site": { "type": "string", "description": "Site name when querying by id." },
                    "id": { "type": "string", "description": "Content ID or mblogid when querying by site + id." },
                    "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of comments to return." },
                    "with_replies": { "type": "boolean", "description": "Include nested replies when supported." },
                    "profile": { "type": "string", "description": "Optional preferred browser profile context_id." },
                    "extra": { "type": "object", "description": "Optional extra site-specific adapter arguments." }
                }
            }),
        },
        ToolDefinition {
            name: "social_call".to_string(),
            description: "Invoke any underlying adapter command by site and command name (subject to AccessPolicy and FsPolicy).".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["site", "command"],
                "properties": {
                    "site": { "type": "string" },
                    "command": { "type": "string" },
                    "args": { "description": "Command arguments (JSON object, positional array, or null)." },
                    "profile": { "type": "string", "description": "Optional preferred browser profile context_id." },
                    "timeout_secs": { "type": "integer", "minimum": 1, "description": "Optional per-call timeout in seconds." }
                }
            }),
        },
        ToolDefinition {
            name: "social_auth_status".to_string(),
            description: "Check browser login status for one or more sites.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sites": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of site names to check (omit for all supported sites)."
                    },
                    "quick": {
                        "type": "boolean",
                        "default": true,
                        "description": "Use quick cookie/DOM checks when true, or full whoami probes when false."
                    }
                }
            }),
        },
    ]
}

pub async fn dispatch_tool(
    caller: &dyn FacadeCaller,
    name: &str,
    arguments: Value,
) -> Result<Value, WebCliError> {
    let args_obj = match arguments {
        Value::Null => Map::new(),
        Value::Object(m) => m,
        _ => {
            return Err(WebCliError::Argument(format!(
                "arguments for tool '{name}' must be a JSON object"
            )));
        }
    };

    match name {
        "social_discover" => handle_discover(caller, &args_obj),
        "social_search" => handle_search(caller, &args_obj).await,
        "social_read" => handle_read(caller, &args_obj).await,
        "social_comments" => handle_comments(caller, &args_obj).await,
        "social_call" => handle_call(caller, &args_obj).await,
        "social_auth_status" => handle_auth_status(caller, &args_obj).await,
        other => Err(WebCliError::Argument(format!("unknown tool '{other}'"))),
    }
}

fn handle_discover(
    caller: &dyn FacadeCaller,
    args: &Map<String, Value>,
) -> Result<Value, WebCliError> {
    let catalog = caller.catalog();
    let site = opt_string(args, "site")?;
    let command = opt_string(args, "command")?;
    let query = opt_string(args, "query")?;

    if let (Some(s), Some(c)) = (site.as_deref(), command.as_deref()) {
        let spec = catalog.resolve_command(s, c).ok_or_else(|| {
            WebCliError::Argument(format!("command '{s}/{c}' not found in catalog"))
        })?;
        return serde_json::to_value(spec).map_err(|e| WebCliError::Other(e.to_string()));
    }

    if let Some(s) = site.as_deref() {
        let cap = catalog
            .site_capabilities(s)
            .ok_or_else(|| WebCliError::Argument(format!("site '{s}' not found in catalog")))?;
        return serde_json::to_value(cap).map_err(|e| WebCliError::Other(e.to_string()));
    }

    if let Some(q) = query.as_deref() {
        let matches = catalog.search_commands(q);
        return serde_json::to_value(matches).map_err(|e| WebCliError::Other(e.to_string()));
    }

    Ok(json!({
        "stats": catalog.stats(),
        "sites": catalog.sites_summary(),
    }))
}

async fn handle_search(
    caller: &dyn FacadeCaller,
    args: &Map<String, Value>,
) -> Result<Value, WebCliError> {
    let site = req_string(args, "site", "social_search")?;
    let keyword = req_string(args, "keyword", "social_search")?;
    let limit = opt_u32(args, "limit")?;
    let sort = opt_string(args, "sort")?;
    let profile = opt_profile(args)?;
    let extra = opt_map(args, "extra")?;

    let result = facade_search(
        caller,
        SearchQuery {
            site,
            keyword,
            limit,
            sort,
            profile,
            extra,
        },
    )
    .await?;
    serde_json::to_value(result).map_err(|e| WebCliError::Other(e.to_string()))
}

async fn handle_read(
    caller: &dyn FacadeCaller,
    args: &Map<String, Value>,
) -> Result<Value, WebCliError> {
    let profile = opt_profile(args)?;
    let target = if let Some(url) = opt_string(args, "url")? {
        ReadTarget::Url { url, profile }
    } else {
        let site = req_string(args, "site", "social_read")?;
        let id = req_string(args, "id", "social_read")?;
        let kind = match args.get("kind") {
            Some(Value::Null) | None => None,
            Some(v) => Some(serde_json::from_value::<ContentKind>(v.clone()).map_err(|e| {
                WebCliError::Argument(format!("invalid 'kind' for social_read: {e}"))
            })?),
        };
        let extra = opt_map(args, "extra")?;
        ReadTarget::Id {
            site,
            id,
            kind,
            profile,
            extra,
        }
    };

    let detail = facade_read(caller, target).await?;
    serde_json::to_value(detail).map_err(|e| WebCliError::Other(e.to_string()))
}

async fn handle_comments(
    caller: &dyn FacadeCaller,
    args: &Map<String, Value>,
) -> Result<Value, WebCliError> {
    let target = if let Some(url) = opt_string(args, "url")? {
        CommentsTarget::Url { url }
    } else {
        let site = req_string(args, "site", "social_comments")?;
        let id = req_string(args, "id", "social_comments")?;
        CommentsTarget::Id { site, id }
    };
    let limit = opt_u32(args, "limit")?;
    let with_replies = opt_bool(args, "with_replies")?;
    let profile = opt_profile(args)?;
    let extra = opt_map(args, "extra")?;

    let result = facade_comments(
        caller,
        CommentsQuery {
            target,
            limit,
            with_replies,
            profile,
            extra,
        },
    )
    .await?;
    serde_json::to_value(result).map_err(|e| WebCliError::Other(e.to_string()))
}

async fn handle_call(
    caller: &dyn FacadeCaller,
    args: &Map<String, Value>,
) -> Result<Value, WebCliError> {
    let site = req_string(args, "site", "social_call")?;
    let command = req_string(args, "command", "social_call")?;
    let call_args = args.get("args").cloned().unwrap_or(Value::Null);
    let mut req = CallRequest::new(site, command, call_args);
    req.profile = opt_profile(args)?;
    if let Some(secs) = opt_u32(args, "timeout_secs")? {
        req.timeout = Some(Duration::from_secs(u64::from(secs)));
    }
    let result = caller.call_adapter(req).await?;
    serde_json::to_value(result).map_err(|e| WebCliError::Other(e.to_string()))
}

async fn handle_auth_status(
    caller: &dyn FacadeCaller,
    args: &Map<String, Value>,
) -> Result<Value, WebCliError> {
    let sites = match args.get("sites") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    WebCliError::Argument(
                        "social_auth_status 'sites' must be an array of strings".to_string(),
                    )
                })?;
                if !s.trim().is_empty() {
                    out.push(s.trim().to_string());
                }
            }
            Some(out)
        }
        Some(_) => {
            return Err(WebCliError::Argument(
                "social_auth_status 'sites' must be an array of strings".to_string(),
            ));
        }
    };
    let quick = opt_bool(args, "quick")?.unwrap_or(true);
    caller.auth_status_summary(sites, quick).await
}

fn req_string(args: &Map<String, Value>, key: &str, tool: &str) -> Result<String, WebCliError> {
    opt_string(args, key)?.ok_or_else(|| {
        WebCliError::Argument(format!("missing required string argument '{key}' for {tool}"))
    })
}

fn opt_string(args: &Map<String, Value>, key: &str) -> Result<Option<String>, WebCliError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                Ok(Some(t.to_string()))
            }
        }
        Some(_) => Err(WebCliError::Argument(format!(
            "argument '{key}' must be a string"
        ))),
    }
}

fn opt_u32(args: &Map<String, Value>, key: &str) -> Result<Option<u32>, WebCliError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| WebCliError::Argument(format!("argument '{key}' must be a positive integer"))),
        Some(_) => Err(WebCliError::Argument(format!(
            "argument '{key}' must be an integer"
        ))),
    }
}

fn opt_bool(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, WebCliError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(WebCliError::Argument(format!(
            "argument '{key}' must be a boolean"
        ))),
    }
}

fn opt_map(args: &Map<String, Value>, key: &str) -> Result<Map<String, Value>, WebCliError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(_) => Err(WebCliError::Argument(format!(
            "argument '{key}' must be an object"
        ))),
    }
}

fn opt_profile(args: &Map<String, Value>) -> Result<Option<ProfileSelection>, WebCliError> {
    match args.get("profile") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            Ok(Some(ProfileSelection::Preferred(s.trim().to_string())))
        }
        Some(Value::Object(_)) => {
            let p: ProfileSelection = serde_json::from_value(args["profile"].clone())
                .map_err(|e| WebCliError::Argument(format!("invalid 'profile': {e}")))?;
            Ok(Some(p))
        }
        Some(_) => Err(WebCliError::Argument(
            "argument 'profile' must be a string or ProfileSelection object".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{CatalogSnapshot, EmbeddedBundle};
    use crate::config::{AdapterOrigin, CallResult, WebCliConfig};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    struct StubCaller {
        catalog: Arc<CatalogSnapshot>,
        last_call: Mutex<Option<CallRequest>>,
    }

    impl StubCaller {
        fn new() -> Self {
            let cfg = WebCliConfig::default();
            let catalog =
                Arc::new(CatalogSnapshot::build(&cfg, EmbeddedBundle::load(), None, vec![]).unwrap());
            Self {
                catalog,
                last_call: Mutex::new(None),
            }
        }
    }

    impl FacadeCaller for StubCaller {
        fn call_adapter(
            &self,
            req: CallRequest,
        ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>> {
            let site = req.site.clone();
            let command = req.command.clone();
            *self.last_call.lock().unwrap() = Some(req);
            Box::pin(async move {
                let data = match (site.as_str(), command.as_str()) {
                    ("hackernews", "search") => {
                        json!([{ "id": "42", "title": "HN Post", "score": 99, "url": "https://news.ycombinator.com/item?id=42" }])
                    }
                    ("v2ex", "topic") => {
                        json!({ "id": "999", "title": "V2EX Topic", "content": "Hello V2EX" })
                    }
                    ("v2ex", "replies") => {
                        json!([{ "floor": 1, "author": "dev", "content": "Nice topic" }])
                    }
                    _ => json!({ "ok": true }),
                };
                Ok(CallResult {
                    site,
                    command,
                    data,
                    columns: None,
                    origin: AdapterOrigin::Embedded,
                    warnings: vec![],
                    elapsed_ms: 5,
                })
            })
        }

        fn catalog(&self) -> Arc<CatalogSnapshot> {
            Arc::clone(&self.catalog)
        }

        fn auth_status_summary(
            &self,
            sites: Option<Vec<String>>,
            quick: bool,
        ) -> Pin<Box<dyn Future<Output = Result<Value, WebCliError>> + Send + '_>> {
            Box::pin(async move {
                Ok(json!({
                    "sites": sites,
                    "quick": quick,
                    "rows": []
                }))
            })
        }
    }

    #[test]
    fn tool_schemas_returns_exact_six_valid_tools() {
        let schemas = tool_schemas();
        assert_eq!(schemas.len(), 6);
        let names: Vec<&str> = schemas.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "social_discover",
                "social_search",
                "social_read",
                "social_comments",
                "social_call",
                "social_auth_status",
            ]
        );
        for def in &schemas {
            assert_eq!(def.input_schema["type"], json!("object"));
            assert!(def.input_schema["properties"].is_object());
        }
    }

    #[tokio::test]
    async fn dispatch_tool_routes_all_six_tools_and_rejects_unknown() {
        let caller = StubCaller::new();

        // 1. social_discover
        let disc = dispatch_tool(&caller, "social_discover", json!({ "site": "xiaohongshu" }))
            .await
            .unwrap();
        assert_eq!(disc["site"], json!("xiaohongshu"));
        assert_eq!(disc["has_facade_search"], json!(true));

        // 2. social_search
        let sr = dispatch_tool(
            &caller,
            "social_search",
            json!({ "site": "hackernews", "keyword": "rust", "limit": 5 }),
        )
        .await
        .unwrap();
        assert_eq!(sr["items"][0]["title"], json!("HN Post"));

        // 3. social_read
        let rd = dispatch_tool(
            &caller,
            "social_read",
            json!({ "url": "https://www.v2ex.com/t/999" }),
        )
        .await
        .unwrap();
        assert_eq!(rd["title"], json!("V2EX Topic"));

        // 4. social_comments
        let cm = dispatch_tool(
            &caller,
            "social_comments",
            json!({ "site": "v2ex", "id": "999", "limit": 10 }),
        )
        .await
        .unwrap();
        assert_eq!(cm["comments"][0]["content"], json!("Nice topic"));

        // 5. social_call
        let cl = dispatch_tool(
            &caller,
            "social_call",
            json!({ "site": "hackernews", "command": "top", "args": { "limit": 3 } }),
        )
        .await
        .unwrap();
        assert_eq!(cl["data"]["ok"], json!(true));

        // 6. social_auth_status
        let auth = dispatch_tool(
            &caller,
            "social_auth_status",
            json!({ "sites": ["bilibili"], "quick": false }),
        )
        .await
        .unwrap();
        assert_eq!(auth["quick"], json!(false));
        assert_eq!(auth["sites"], json!(["bilibili"]));

        // Unknown tool rejected with WebCliError::Argument
        let err = dispatch_tool(&caller, "social_delete_everything", json!({}))
            .await
            .unwrap_err();
        assert!(matches!(err, WebCliError::Argument(_)));
    }
}
