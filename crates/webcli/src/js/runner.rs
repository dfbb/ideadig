use crate::catalog::manifest::{CommandAccess, ManifestEntry};
use crate::catalog::overlay::CatalogSnapshot;
use crate::config::ExecMode;
use crate::error::{is_unknown_outcome_code, AuthRecovery, BrowserConnectKind, WebCliError};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::sync::OnceLock;

/// Matches `3rd/OpenCLI/src/build-manifest.ts` `CLI_MODULE_PATTERN`.
pub fn looks_like_cli_module(source: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"\bcli\s*\(|\bregisterSiteAuthCommands\s*\(|\bmake[A-Z]\w*Command\s*\(")
            .expect("valid regex")
    });
    re.is_match(source)
}

pub fn exec_mode_str(mode: ExecMode) -> &'static str {
    match mode {
        ExecMode::Normal => "normal",
        ExecMode::AuthQuickCheck => "auth_quick_check",
        ExecMode::AuthRefresh => "auth_refresh",
    }
}

pub fn access_str(access: CommandAccess) -> &'static str {
    match access {
        CommandAccess::Read => "read",
        CommandAccess::Write => "write",
    }
}

/// Embedded ESM runner module loaded once per fresh `AsyncContext`.
/// Maintains per-Context persistent `(moduleKey -> Map<cmdKey, cmd>)` registry cache
/// so multi-command ESM modules (e.g. `auth.js`, `spotify.js`) work across repeated calls.
pub const JS_RUNNER_MODULE_SRC: &str = r#"
import { collectRegistrations, fullName } from 'sdk:registry.js';
import { Page } from 'sdk:browser/page.js';
import { executePipeline } from 'sdk:pipeline/index.js';
import { withBrowserCommand, browserCommandScope } from 'sdk:browser/command-scope.js';
import {
  setDaemonRunContext,
  clearDaemonRunContext,
  setDaemonCommandTimeoutSeconds,
  releaseSiteSessionLease,
} from 'sdk:browser/daemon-client.js';
import {
  AuthRequiredError,
  LoginWallError,
  EmptyResultError,
  ArgumentError,
  SessionBusyError,
  TimeoutError,
  BrowserConnectError,
  CommandExecutionError,
  CliError,
  getErrorMessage,
} from 'sdk:errors.js';
import {
  isUnknownOutcomeError,
  recoverProbe,
  shouldPreservePage,
} from 'sdk:browser/errors.js';
import { isRecord } from 'sdk:utils.js';

const BROWSER_ONLY_STEPS = new Set([
  'navigate', 'click', 'type', 'fill', 'wait', 'press',
  'snapshot', 'evaluate', 'intercept', 'tap',
]);

function pipelineNeedsBrowserSession(pipeline) {
  return pipeline.some((step) => {
    if (!step || typeof step !== 'object') return false;
    return Object.keys(step).some((op) => BROWSER_ONLY_STEPS.has(op));
  });
}

function shouldUseBrowserSession(cmd) {
  if (!cmd.browser) return false;
  if (cmd.func) return true;
  if (!cmd.pipeline || cmd.pipeline.length === 0) return true;
  if (cmd.navigateBefore) return true;
  return pipelineNeedsBrowserSession(cmd.pipeline);
}

function isCliCommandValue(value, site) {
  return isRecord(value)
    && typeof value.site === 'string'
    && value.site === site
    && typeof value.name === 'string'
    && (value.access === 'read' || value.access === 'write')
    && Array.isArray(value.args);
}

function toManifestArgs(args) {
  return (args || []).map((arg) => {
    const out = {
      name: arg.name,
      type: arg.type ?? 'str',
      required: !!arg.required,
      help: arg.help ?? '',
    };
    if (arg.short !== undefined) out.short = arg.short;
    if (arg.default !== undefined) out.default = arg.default;
    if (arg.valueRequired) out.valueRequired = true;
    if (arg.positional) out.positional = true;
    if (arg.choices !== undefined) out.choices = arg.choices;
    return out;
  });
}

function toManifestEntry(cmd, modulePath, sourceFile) {
  const out = {
    site: cmd.site,
    name: cmd.name,
    description: cmd.description ?? '',
    access: cmd.access,
    strategy: (cmd.strategy ?? 'public').toString().toLowerCase(),
    browser: cmd.browser ?? true,
    args: toManifestArgs(cmd.args),
    type: 'js',
    modulePath,
  };
  if (cmd.aliases !== undefined) out.aliases = cmd.aliases;
  if (cmd.example !== undefined) out.example = cmd.example;
  if (cmd.domain !== undefined) out.domain = cmd.domain;
  if (cmd.columns !== undefined) out.columns = cmd.columns;
  if (cmd.defaultFormat !== undefined) out.defaultFormat = cmd.defaultFormat;
  if (sourceFile !== undefined) out.sourceFile = sourceFile;
  if (cmd.navigateBefore !== undefined) out.navigateBefore = cmd.navigateBefore;
  if (cmd.siteSession !== undefined) out.siteSession = cmd.siteSession;
  if (cmd.defaultWindowMode !== undefined) out.defaultWindowMode = cmd.defaultWindowMode;
  return out;
}

function resolvePreNav(cmd) {
  if (cmd.navigateBefore === false) return null;
  if (typeof cmd.navigateBefore === 'string') return cmd.navigateBefore;
  return null;
}

function urlMatchesDomain(url, domain) {
  if (!url || !domain) return false;
  try {
    const hostname = new URL(url).hostname;
    return hostname === domain || hostname.endsWith(`.${domain}`);
  } catch {
    return false;
  }
}

function isDomainRootPreNav(preNavUrl, domain) {
  if (!domain) return false;
  try {
    const parsed = new URL(preNavUrl);
    const hostnameMatches = parsed.hostname === domain || parsed.hostname.endsWith(`.${domain}`);
    const rootPath = parsed.pathname === '' || parsed.pathname === '/';
    return hostnameMatches && rootPath && parsed.search === '' && parsed.hash === '';
  } catch {
    return false;
  }
}

async function shouldRunPreNav(cmd, page, siteSession, preNavUrl) {
  if (siteSession !== 'persistent' || !cmd.domain) return true;
  if (!isDomainRootPreNav(preNavUrl, cmd.domain)) return true;
  const currentUrl = await page.getCurrentUrl?.().catch(recoverProbe);
  return !urlMatchesDomain(currentUrl, cmd.domain);
}

async function activateSlotTab(page) {
  const tabs = await page.tabs();
  if (Array.isArray(tabs) && tabs.length === 1 && tabs[0]?.page && !tabs[0]?.active) {
    await page.selectTab(tabs[0].page);
  }
}

function normalizeQuickResult(result) {
  if (typeof result === 'boolean') return result;
  if (result && typeof result === 'object' && !Array.isArray(result)) {
    const v = result.logged_in;
    if (typeof v === 'boolean') return v;
  }
  return null;
}

// Persistent per-Context caches:
// 1. moduleKey -> { modValues, commands }
// 2. fullName(cmd) / alias -> cmd (handles transitive same-site imports like 1688/download -> 1688/assets)
const _moduleRegistryCache = new Map();
const _globalCommandCache = new Map();

async function loadModuleCached(moduleKey) {
  const cached = _moduleRegistryCache.get(moduleKey);
  if (cached) return cached;
  const { result: mod, commands } = await collectRegistrations(() => import(moduleKey));
  const modValues = isRecord(mod) ? Object.values(mod) : [];
  for (const [k, c] of commands.entries()) {
    _globalCommandCache.set(k, c);
  }
  const entry = { modValues, commands };
  _moduleRegistryCache.set(moduleKey, entry);
  return entry;
}

function serializeError(err, site, command) {
  if (err && err.__webcliDiskDenied) {
    return {
      ok: false,
      errorKind: 'DiskAccessDenied',
      path: err.deniedPath || '',
      op: err.deniedOp || 'io',
      message: getErrorMessage(err),
    };
  }
  if (err && err.__webcliUnsupportedCapability) {
    return {
      ok: false,
      errorKind: 'UnsupportedCapability',
      site: err.site || site,
      command: err.command || command,
      reason: err.reason || getErrorMessage(err),
      message: getErrorMessage(err),
    };
  }
  if (err instanceof AuthRequiredError || err?.code === 'AUTH_REQUIRED') {
    return {
      ok: false,
      errorKind: 'AuthRequired',
      domain: err.domain || site,
      message: getErrorMessage(err),
      hint: err.hint,
    };
  }
  if (err instanceof LoginWallError || err?.code === 'LOGIN_WALL') {
    return {
      ok: false,
      errorKind: 'LoginWall',
      status: Number(err.status || 403),
      url: String(err.url || ''),
      bodyPreview: String(err.bodyPreview || ''),
      message: getErrorMessage(err),
    };
  }
  if (err instanceof EmptyResultError || err?.code === 'EMPTY_RESULT') {
    return {
      ok: false,
      errorKind: 'EmptyResult',
      command: `${site}/${command}`,
      hint: err.hint,
      message: getErrorMessage(err),
    };
  }
  if (err instanceof ArgumentError || err?.code === 'ARGUMENT') {
    return {
      ok: false,
      errorKind: 'Argument',
      message: getErrorMessage(err),
      hint: err.hint,
    };
  }
  if (err instanceof SessionBusyError || err?.code === 'SESSION_BUSY' || err?.code === 'session_busy') {
    return {
      ok: false,
      errorKind: 'SessionBusy',
      session: err.session || `site:${site}`,
      holderCommand: err.holderCommand,
      hint: err.hint,
      message: getErrorMessage(err),
    };
  }
  if (err instanceof BrowserConnectError || err?.code === 'BROWSER_CONNECT') {
    return {
      ok: false,
      errorKind: 'BrowserConnect',
      connectKind: err.kind || 'unknown',
      message: getErrorMessage(err),
      hint: err.hint,
    };
  }
  if (err instanceof TimeoutError || err?.code === 'TIMEOUT') {
    return {
      ok: false,
      errorKind: 'Timeout',
      label: `${site}/${command}`,
      seconds: Number(err.seconds || 60),
      outcomeUnknown: err.outcome === 'unknown' || isUnknownOutcomeError(err),
      message: getErrorMessage(err),
    };
  }
  if (isUnknownOutcomeError(err)) {
    return {
      ok: false,
      errorKind: 'UnknownOutcome',
      code: String(err?.code || 'outcome_unknown'),
      message: getErrorMessage(err),
    };
  }
  if (err instanceof CliError || (err && typeof err === 'object' && typeof err.code === 'string')) {
    return {
      ok: false,
      errorKind: 'CommandExecution',
      code: String(err.code || 'COMMAND_EXEC'),
      message: getErrorMessage(err),
      hint: typeof err.hint === 'string' ? err.hint : undefined,
    };
  }
  return {
    ok: false,
    errorKind: 'CommandExecution',
    code: 'COMMAND_EXEC',
    message: getErrorMessage(err),
  };
}

export async function discoverModule(moduleKey, site, modulePath, sourceFile) {
  const { modValues, commands } = await loadModuleCached(moduleKey);
  const exported = modValues.filter((v) => isCliCommandValue(v, site));
  const runtimeCommands = exported.length
    ? exported
    : [...commands.values()].filter((cmd) => cmd.site === site);
  const seen = new Set();
  const unique = [];
  for (const cmd of runtimeCommands) {
    const key = fullName(cmd);
    if (seen.has(key)) continue;
    seen.add(key);
    unique.push(cmd);
  }
  unique.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  const entries = unique.map((cmd) => toManifestEntry(cmd, modulePath, sourceFile));
  return jsonSafeStringify(entries);
}

function sanitizeWellFormedString(str) {
  if (typeof str.toWellFormed === 'function') {
    return str.toWellFormed();
  }
  let out = '';
  for (let i = 0; i < str.length; i++) {
    const code = str.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = i + 1 < str.length ? str.charCodeAt(i + 1) : 0;
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += str[i] + str[i + 1];
        i++;
      } else {
        out += '\uFFFD';
      }
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      out += '\uFFFD';
    } else {
      out += str[i];
    }
  }
  return out;
}

function jsonSafeStringify(value) {
  return JSON.stringify(value, (_k, v) => {
    if (typeof v === 'bigint') return v.toString();
    if (typeof v === 'string') return sanitizeWellFormedString(v);
    return v;
  });
}

function isDetachedMidCommandError(err) {
  let cur = err;
  const seen = new Set();
  while (cur && typeof cur === 'object' && !seen.has(cur)) {
    seen.add(cur);
    if (cur.code === 'detached_mid_command') return true;
    const msg = typeof cur.message === 'string' ? cur.message : '';
    if (/detached_mid_command|Detached while handling command/i.test(msg)) return true;
    cur = cur.cause;
  }
  return false;
}

export async function executeCommandJson(specJson) {
  const spec = JSON.parse(specJson);
  const {
    moduleKey,
    site,
    command,
    expectedAccess,
    expectedBrowser,
    kwargs,
    mode,
    timeoutSeconds,
    windowMode,
    siteSession,
    profileKind,
    profileContextId,
    keepTab,
    runId,
    sessionOverride,
    isPooledSlot,
  } = spec;

  try {
    const { commands } = await loadModuleCached(moduleKey);
    const cmdKey = `${site}/${command}`;
    const cmd = commands.get(cmdKey) ?? _globalCommandCache.get(cmdKey);
    if (!cmd) {
      throw new CommandExecutionError(
        `Adapter module '${moduleKey}' did not register command '${cmdKey}'`,
      );
    }

    // Post-load manifest parity check for access and browser flags
    if (expectedAccess && cmd.access !== expectedAccess) {
      const err = new CommandExecutionError(
        `Manifest mismatch for ${cmdKey}: manifest declares access='${expectedAccess}' but runtime registered access='${cmd.access}'`,
      );
      err.code = 'MANIFEST_MISMATCH';
      throw err;
    }
    if (typeof expectedBrowser === 'boolean' && Boolean(cmd.browser) !== expectedBrowser) {
      const err = new CommandExecutionError(
        `Manifest mismatch for ${cmdKey}: manifest declares browser=${expectedBrowser} but runtime registered browser=${Boolean(cmd.browser)}`,
      );
      err.code = 'MANIFEST_MISMATCH';
      throw err;
    }

    // Run adapter-specific validateArgs hook if defined
    if (typeof cmd.validateArgs === 'function') {
      cmd.validateArgs(kwargs);
    }

    // Resolve ExecMode overrides
    let effectiveCmd = cmd;
    let modeSiteSession = siteSession;
    let modeWindowMode = windowMode;

    if (mode === 'auth_quick_check') {
      if (cmd.browser !== true || typeof cmd.authStatus?.quickCheck !== 'function') {
        const err = new Error(`quickCheck not implemented for ${site}; use full mode to run whoami`);
        err.__webcliUnsupportedCapability = true;
        err.site = site;
        err.command = command;
        err.reason = err.message;
        throw err;
      }
      effectiveCmd = {
        ...cmd,
        func: cmd.authStatus.quickCheck,
        navigateBefore: false,
        siteSession: 'ephemeral',
        defaultWindowMode: 'background',
      };
      modeSiteSession = 'ephemeral';
      modeWindowMode = 'background';
    } else if (mode === 'auth_refresh') {
      if (cmd.browser !== true) {
        const err = new Error(`auth refresh requires a browser command for ${site}`);
        err.__webcliUnsupportedCapability = true;
        err.site = site;
        err.command = command;
        err.reason = err.message;
        throw err;
      }
      let refreshFunc = cmd.authStatus?.refresh;
      if (typeof refreshFunc !== 'function') {
        const quickCheck = cmd.authStatus?.quickCheck;
        if (typeof quickCheck !== 'function' || !cmd.domain) {
          const err = new Error(`auth refresh not supported for ${site}`);
          err.__webcliUnsupportedCapability = true;
          err.site = site;
          err.command = command;
          err.reason = err.message;
          throw err;
        }
        const refreshUrl =
          cmd.domain.startsWith('http://') || cmd.domain.startsWith('https://')
            ? cmd.domain
            : `https://${cmd.domain}`;
        refreshFunc = async (page, kw, debug) => {
          await page.goto(refreshUrl);
          await page.wait(1);
          const loggedIn = normalizeQuickResult(await quickCheck(page, kw, debug));
          if (loggedIn === false) {
            throw new AuthRequiredError(cmd.domain ?? cmd.site, `Auth refresh quickCheck failed for ${cmd.site}`);
          }
          if (loggedIn === null) {
            throw new CommandExecutionError(`Auth refresh could not determine login status for ${cmd.site}; run whoami`);
          }
          return { status: 'touched' };
        };
      }
      effectiveCmd = {
        ...cmd,
        func: refreshFunc,
        navigateBefore: false,
        siteSession: 'persistent',
        defaultWindowMode: 'background',
      };
      modeSiteSession = 'persistent';
      modeWindowMode = 'background';
    }

    const useBrowser = shouldUseBrowserSession(effectiveCmd);
    const canRetryDetachedRead = useBrowser && effectiveCmd.access === 'read' && !sessionOverride;

    let data;
    for (let readAttempt = 0; ; readAttempt++) {
      try {
        data = await withBrowserCommand(async () => {
          setDaemonCommandTimeoutSeconds(timeoutSeconds);

          if (!useBrowser) {
            if (effectiveCmd.func) return await effectiveCmd.func(kwargs, false);
            if (effectiveCmd.pipeline) {
              return await executePipeline(null, effectiveCmd.pipeline, { args: kwargs, debug: false });
            }
            throw new CommandExecutionError(`Command ${cmdKey} has no func or pipeline`);
          }

          const effectiveSiteSession = isPooledSlot
            ? 'persistent'
            : (modeSiteSession || effectiveCmd.siteSession || 'ephemeral');
          const session = sessionOverride || (
            effectiveSiteSession === 'persistent'
              ? `site:${site}`
              : `site:${site}:${globalThis.crypto.randomUUID()}`
          );
          const effectiveWindowMode = modeWindowMode || effectiveCmd.defaultWindowMode || 'background';
          const effectiveKeepTab = effectiveSiteSession === 'persistent' ? true : !!keepTab;
          const contextId = profileKind === 'required' ? profileContextId : undefined;
          const preferredContextId = profileKind === 'preferred' ? profileContextId : undefined;

          const needsLease = !!isPooledSlot || (effectiveSiteSession === 'persistent' && effectiveCmd.access === 'write');
          if (needsLease) {
            setDaemonRunContext({ runId, command: cmdKey, access: effectiveCmd.access });
          }

          const page = new Page(
            session,
            undefined,
            contextId,
            effectiveWindowMode,
            'adapter',
            effectiveSiteSession,
            preferredContextId,
          );

          let preservePage = false;
          let runErr;
          try {
            if (isPooledSlot) {
              await activateSlotTab(page);
            }
            const preNavUrl = resolvePreNav(effectiveCmd);
            if (preNavUrl && (await shouldRunPreNav(effectiveCmd, page, effectiveSiteSession, preNavUrl))) {
              try {
                await page.goto(preNavUrl);
              } catch (err) {
                if (err instanceof SessionBusyError) throw err;
                const wrapped = new CommandExecutionError(
                  `Pre-navigation to ${preNavUrl} failed: ${getErrorMessage(err)}`,
                  'Check that the site is reachable and the browser extension is running.',
                );
                wrapped.cause = err;
                throw wrapped;
              }
            }

            if (effectiveCmd.func) {
              return await effectiveCmd.func(page, kwargs, false);
            }
            if (effectiveCmd.pipeline) {
              return await executePipeline(page, effectiveCmd.pipeline, { args: kwargs, debug: false });
            }
            throw new CommandExecutionError(`Command ${cmdKey} has no func or pipeline`);
          } catch (err) {
            runErr = err;
            preservePage = err instanceof SessionBusyError || shouldPreservePage(err);
            throw err;
          } finally {
            if (!effectiveKeepTab && !preservePage) {
              await page.closeWindow?.().catch(() => {});
            }
            if (needsLease) {
              clearDaemonRunContext(runId);
              if (!isPooledSlot && !isUnknownOutcomeError(runErr)) {
                await releaseSiteSessionLease({ runId, session, surface: 'adapter' });
              }
            }
          }
        });
        break;
      } catch (err) {
        if (canRetryDetachedRead && readAttempt === 0 && isDetachedMidCommandError(err)) {
          await new Promise((resolve) => setTimeout(resolve, 600));
          continue;
        }
        throw err;
      }
    }

    return jsonSafeStringify({
      ok: true,
      data: data === undefined ? null : data,
      columns: effectiveCmd.columns ?? null,
    });
  } catch (err) {
    return jsonSafeStringify(serializeError(err, site, command));
  }
}

globalThis.__webcli_runner = { discoverModule, executeCommandJson };
"#;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JsExecEnvelope {
    pub ok: bool,
    pub data: Option<Value>,
    pub columns: Option<Vec<String>>,
    pub error_kind: Option<String>,
    pub code: Option<String>,
    pub message: Option<String>,
    pub hint: Option<String>,
    pub domain: Option<String>,
    pub status: Option<u16>,
    pub url: Option<String>,
    pub body_preview: Option<String>,
    pub session: Option<String>,
    pub holder_command: Option<String>,
    pub connect_kind: Option<String>,
    pub path: Option<String>,
    pub op: Option<String>,
    pub label: Option<String>,
    pub seconds: Option<u64>,
    pub outcome_unknown: Option<bool>,
    pub site: Option<String>,
    pub command: Option<String>,
    pub reason: Option<String>,
}

pub fn map_js_error_envelope(
    env: JsExecEnvelope,
    snapshot: &CatalogSnapshot,
    site: &str,
    command: &str,
) -> WebCliError {
    let message = env
        .message
        .unwrap_or_else(|| format!("command '{site}/{command}' failed"));

    match env.error_kind.as_deref().unwrap_or("CommandExecution") {
        "DiskAccessDenied" => WebCliError::DiskAccessDenied {
            path: env.path.unwrap_or_default(),
            op: env.op.unwrap_or_else(|| "io".to_string()),
        },
        "UnsupportedCapability" => WebCliError::UnsupportedCapability {
            site: env.site.unwrap_or_else(|| site.to_string()),
            command: env.command.unwrap_or_else(|| command.to_string()),
            reason: env.reason.unwrap_or(message),
        },
        "AuthRequired" => {
            let domain = env.domain.unwrap_or_else(|| site.to_string());
            let login_url = snapshot
                .site_login_urls
                .get(site)
                .cloned()
                .unwrap_or_else(|| {
                    if domain.starts_with("http://") || domain.starts_with("https://") {
                        domain.clone()
                    } else {
                        format!("https://{domain}")
                    }
                });
            let has_login_command = snapshot.resolve_command(site, "login").is_some();
            WebCliError::AuthRequired {
                domain,
                message,
                recovery: Some(AuthRecovery {
                    site: site.to_string(),
                    login_url,
                    has_login_command,
                }),
            }
        }
        "LoginWall" => WebCliError::LoginWall {
            status: env.status.unwrap_or(403),
            url: env.url.unwrap_or_default(),
            body_preview: env.body_preview.unwrap_or_default(),
        },
        "EmptyResult" => WebCliError::EmptyResult {
            command: env
                .command
                .unwrap_or_else(|| format!("{site}/{command}")),
            hint: env.hint,
        },
        "Argument" => WebCliError::Argument(message),
        "SessionBusy" => WebCliError::SessionBusy {
            session: env.session.unwrap_or_else(|| format!("site:{site}")),
            holder_command: env.holder_command,
            hint: env.hint,
        },
        "BrowserConnect" => {
            let kind = match env.connect_kind.as_deref().unwrap_or("unknown") {
                "daemon-unavailable" | "daemon_unavailable" => BrowserConnectKind::DaemonUnavailable,
                "extension-not-connected" | "extension_not_connected" => {
                    BrowserConnectKind::ExtensionNotConnected
                }
                "profile-required" | "profile_required" => BrowserConnectKind::ProfileRequired,
                "profile-disconnected" | "profile_disconnected" => {
                    BrowserConnectKind::ProfileDisconnected
                }
                "command-failed" | "command_failed" => BrowserConnectKind::CommandFailed,
                _ => BrowserConnectKind::Unknown,
            };
            WebCliError::BrowserConnect {
                kind,
                message,
                hint: env.hint,
            }
        }
        "Timeout" => WebCliError::Timeout {
            label: env.label.unwrap_or_else(|| format!("{site}/{command}")),
            seconds: env.seconds.unwrap_or(60),
            outcome_unknown: env.outcome_unknown.unwrap_or(false),
        },
        "UnknownOutcome" => WebCliError::UnknownOutcome {
            code: env.code.unwrap_or_else(|| "outcome_unknown".to_string()),
            message,
        },
        _ => {
            let code = env.code.unwrap_or_else(|| "COMMAND_EXEC".to_string());
            if is_unknown_outcome_code(&code) {
                WebCliError::UnknownOutcome { code, message }
            } else {
                WebCliError::CommandExecution {
                    code,
                    message,
                    hint: env.hint,
                }
            }
        }
    }
}

pub fn parse_manifest_entries_json(json_str: &str) -> Result<Vec<ManifestEntry>, WebCliError> {
    serde_json::from_str::<Vec<ManifestEntry>>(json_str)
        .map_err(|e| WebCliError::Other(format!("failed to parse discovered manifest entries: {e}")))
}
