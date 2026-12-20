use crate::config::{AdapterOrigin, SiteSessionMode, WindowMode};
use crate::error::WebCliError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandAccess {
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArgSpec {
    pub name: String,
    #[serde(default)]
    pub short: Option<String>,
    #[serde(default, rename = "type")]
    pub arg_type: Option<String>,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub required: bool,
    #[serde(default, rename = "valueRequired")]
    pub value_required: bool,
    #[serde(default)]
    pub positional: bool,
    #[serde(default)]
    pub help: Option<String>,
    #[serde(default)]
    pub choices: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NavigateBefore {
    Bool(bool),
    Url(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub site: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub description: String,
    pub access: CommandAccess,
    #[serde(default)]
    pub example: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub strategy: String,
    #[serde(default)]
    pub browser: bool,
    #[serde(default)]
    pub args: Vec<ArgSpec>,
    #[serde(default)]
    pub columns: Option<Vec<String>>,
    #[serde(default)]
    pub pipeline: Option<Vec<serde_json::Value>>,
    #[serde(default, rename = "defaultFormat")]
    pub default_format: Option<String>,
    #[serde(default, rename = "type")]
    pub entry_type: Option<String>,
    #[serde(default, rename = "modulePath")]
    pub module_path: Option<String>,
    #[serde(default, rename = "sourceFile")]
    pub source_file: Option<String>,
    #[serde(default, rename = "navigateBefore")]
    pub navigate_before: Option<NavigateBefore>,
    #[serde(default, rename = "siteSession")]
    pub site_session: Option<SiteSessionMode>,
    #[serde(default, rename = "defaultWindowMode")]
    pub default_window_mode: Option<WindowMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandSpec {
    pub site: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub description: String,
    pub access: CommandAccess,
    pub example: Option<String>,
    pub domain: Option<String>,
    pub strategy: String,
    pub browser: bool,
    pub args: Vec<ArgSpec>,
    pub columns: Option<Vec<String>>,
    pub pipeline: Option<Vec<serde_json::Value>>,
    pub default_format: Option<String>,
    pub module_path: String,
    pub source_file: Option<String>,
    pub navigate_before: Option<NavigateBefore>,
    pub site_session: Option<SiteSessionMode>,
    pub default_window_mode: Option<WindowMode>,
    pub origin: AdapterOrigin,
}

impl CommandSpec {
    pub fn from_manifest(entry: ManifestEntry, origin: AdapterOrigin) -> Result<Self, WebCliError> {
        let module_path = entry
            .module_path
            .clone()
            .or_else(|| entry.source_file.clone())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                WebCliError::Other(format!(
                    "manifest entry {}/{} missing modulePath",
                    entry.site, entry.name
                ))
            })?;
        Ok(Self {
            site: entry.site,
            name: entry.name,
            aliases: entry.aliases,
            description: entry.description,
            access: entry.access,
            example: entry.example,
            domain: entry.domain,
            strategy: entry.strategy,
            browser: entry.browser,
            args: entry.args,
            columns: entry.columns,
            pipeline: entry.pipeline,
            default_format: entry.default_format,
            module_path,
            source_file: entry.source_file,
            navigate_before: entry.navigate_before,
            site_session: entry.site_session,
            default_window_mode: entry.default_window_mode,
            origin,
        })
    }

    pub fn canonical_key(&self) -> String {
        format!("{}/{}", self.site, self.name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteSummary {
    pub site: String,
    pub domain: Option<String>,
    pub command_count: usize,
    pub has_facade_search: bool,
    pub has_facade_read: bool,
    pub has_facade_comments: bool,
    pub has_auth_whoami: bool,
    pub has_auth_login: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteCapabilities {
    pub site: String,
    pub domain: Option<String>,
    pub commands: Vec<String>,
    pub has_facade_search: bool,
    pub has_facade_read: bool,
    pub has_facade_comments: bool,
    pub has_auth_whoami: bool,
    pub has_auth_login: bool,
    pub login_url: Option<String>,
}

pub const FACADE_SEARCH_SITES: &[&str] = &[
    "xiaohongshu",
    "rednote",
    "zhihu",
    "bilibili",
    "twitter",
    "reddit",
    "weibo",
    "douyin",
    "youtube",
    "hackernews",
    "bluesky",
    "douban",
    "weixin",
    "instagram",
    "tiktok",
];

pub const FACADE_READ_SITES: &[&str] = &[
    "xiaohongshu",
    "rednote",
    "zhihu",
    "bilibili",
    "twitter",
    "reddit",
    "weibo",
    "douyin",
    "youtube",
    "hackernews",
    "v2ex",
    "bluesky",
    "douban",
    "weixin",
];

pub const FACADE_COMMENTS_SITES: &[&str] = &[
    "xiaohongshu",
    "rednote",
    "zhihu",
    "bilibili",
    "twitter",
    "reddit",
    "weibo",
    "youtube",
    "hackernews",
    "v2ex",
];

pub fn parse_manifest(bytes: &[u8]) -> Result<Vec<ManifestEntry>, WebCliError> {
    let entries: Vec<ManifestEntry> = serde_json::from_slice(bytes)
        .map_err(|e| WebCliError::Other(format!("failed to parse cli-manifest.json: {e}")))?;

    for entry in &entries {
        if entry.site.trim().is_empty() || entry.name.trim().is_empty() {
            return Err(WebCliError::Other(
                "invalid cli-manifest.json entry: missing site or name".to_string(),
            ));
        }
        if entry
            .module_path
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            return Err(WebCliError::Other(format!(
                "invalid cli-manifest.json entry for {}/{}: missing modulePath",
                entry.site, entry.name
            )));
        }
    }
    Ok(entries)
}
