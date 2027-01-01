# IdeaDig

[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](https://github.com/the-shop/mitnc/blob/v1.1/LICENSE)
![Platform: macOS ARM64](https://img.shields.io/badge/platform-macOS%20ARM64-informational)
![Stack: Rust + Tauri v2 + React 19](https://img.shields.io/badge/stack-Rust%20%7C%20Tauri%20v2%20%7C%20React%2019-blue)

**IdeaDig** is a local-first AI research, personalized reading, Git-backed knowledge base, and grounded writing desktop application built with **Rust**, **Tauri v2**, and **React 19**.

It ingests multi-source feeds (RSS/OPML, social search, arXiv, YouTube, external bookmarks, and local documents), runs a **CPU-first hybrid recommendation pipeline** before spending LLM tokens, synthesizes findings into a **four-layer Git-versioned LLM Wiki**, and lets you interrogate or draft articles, reports, and `.pptx` decks grounded in your own evidence.

---

## Core Design & Key Capabilities

| Area | What Is Implemented |
| :--- | :--- |
| **CPU-First Hybrid Ranking** | Local bilingual BM25F (`jieba-rs`) + bundled static embeddings (`blink-multilingual-64M-int8` via `model2vec-rs`) + Rocchio feedback prototypes filter candidates on CPU before any LLM understanding or reranking call. |
| **Zero-Key Out-of-the-Box** | In-process `free-translate` (21 web engines + optional self-hosted DeepLX + `free-llm` tail) and `free-llm` (keyless provider pool with health tracking) enable immediate translation and inference with an acyclic fallback topology. |
| **Multi-Source Ingestion** | RSS/OPML (`feed-rs`), 6-platform active search (`twitter`, `zhihu`, `reddit`, `hn`, `arxiv`, `youtube`), 4-platform bookmark sync (`twitter`, `zhihu`, `weibo`, `reddit`), arXiv HTML-to-Markdown, pure-Rust YouTube subtitle/audio extraction (`vidcli`), and local corpus parsing (`.md`, `.txt`, `.docx`, `.pdf`). |
| **Four-Layer Git-Backed Wiki** | Powered by `llm-wiki-engine` + embedded `libgit2` (`git2`). Every page separates `[FACT]`, `[EXT_VIEW]`, `[MY_STANCE]`, and `[AI_INFERENCE]` with full commit history, BM25 search, 1–2 hop concept graphs, and priority-preemptible evolution. |
| **Embedded Pi Agent & Skills** | In-process `pi_agent_rust` runtime with read-only Wiki/corpus/feed/social tools, interactive article follow-up sessions, `@` page/doc references, and 5 customizable `/skill:*` workflows (`methodology-deep-dive`, `contradiction-audit`, `topic-research`, `writing-coach`, `pptx`). |
| **Grounded Writing & Export** | Blueprint → draft → native Rust export to `.md` and `.docx` (`ideadig-export`), plus OS-sandboxed Python `.pptx` generation (`sandbox-exec` on macOS, cleared environment, no network). |
| **Local-First Security** | All state lives on disk (SQLite + Git + TOML/YAML). Secrets are encrypted at rest in `config/secrets.enc` (AES-256-GCM + HKDF-SHA256, `0600`). Private corpus/Wiki/agent traffic is never routed to dynamically discovered public endpoints. |

---

## Architecture

### System Overview

```mermaid
flowchart LR
    subgraph UI["Desktop UI (React 19 + Vite + Tailwind CSS v4)"]
        V1["Feed Reader"]
        V2["Personal Wiki"]
        V3["Knowledge Chat"]
        V4["Writing Studio"]
        V5["Profile & Settings"]
    end

    subgraph Shell["Tauri v2 Shell (apps/desktop/src-tauri)"]
        IPC["Typed IPC (tauri-specta)"]
        Coord["TaskCoordinator & Scheduler"]
        Tray["Tray / Watcher / macOS Menu"]
    end

    subgraph Core["Rust Core (crates/ideadig-core)"]
        Rank["Hybrid Ranker\n(BM25F + Model2Vec + LLM Rerank)"]
        Wiki["Git-Backed Wiki Engine\n(llm-wiki-engine + git2)"]
        Studio["Studio Pipeline\n(Blueprint / Draft / Export)"]
        TQueue["Priority Translation Queue"]
        LLM["Priority LLM Client\n(Local -> Cloud -> free-llm)"]
    end

    subgraph Agent["Embedded Agent (crates/ideadig-agent)"]
        Pi["pi_agent_rust Runtime"]
        Tools["18 Domain & Sandbox Tools"]
        PyBox["OS-Sandboxed Python\n(PPTX Builder)"]
    end

    subgraph Ingest["Connectors & Ingest"]
        Conn["ideadig-connectors\n(RSS / arXiv / Social / Media)"]
        Web["webcli + diting sidecar"]
        Vid["vidcli (Pure-Rust Audio/Subs)"]
        Doc["ideadig-ingest\n(MD / TXT / DOCX / PDF)"]
    end

    subgraph Free["In-Process Free Services"]
        FT["free-translate\n(DeepLX -> 21 Web Engines -> Tier 3)"]
        FL["free-llm\n(Keyless Pool + Health/Cooldown)"]
    end

    subgraph Storage["Local Data Directory"]
        DB[("SQLite\nideadig.db")]
        Git[("Git Repo\nwiki/")]
        Cfg["settings.toml\nsecrets.enc (AES-256-GCM)"]
    end

    UI <--> IPC
    IPC --> Coord
    Coord --> Core
    Coord --> Agent
    Conn --> Web
    Conn --> Vid
    Conn --> Rank
    Doc --> Rank
    Rank --> LLM
    TQueue --> FT
    FT --> FL
    LLM --> FL
    Pi --> Tools
    Tools --> Wiki
    Tools --> PyBox
    Core --> Storage
    Agent --> Storage
```

### Recommendation & Daily Collection Pipeline

Non-bookmark candidates from RSS and active search flow through a strict five-stage pipeline (`crates/ideadig-core/src/daily_sync/pipeline.rs`):

```mermaid
flowchart LR
    A["1. Collect & 3-Layer Dedupe\n(URL / Fingerprint / 72h Cluster)"] --> B["2. CPU Vector & BM25F Prefilter\n(blink-multilingual-64M-int8\nBudget K = daily_max * 5)"]
    B --> C["3. Batched Understand & Score\n(Single LLM call per batch:\nFeatures + Content Profile + Quality)"]
    C --> D["4. Coarse Rank\n(Quality + Local Interest +\nInfo Gain + Exploration + Freshness)"]
    D --> E["5. LLM Semantic Rerank\n(Top M = 60 with Interest Persona\n-> Selected Pool + Deep Analysis)"]
```

- **External bookmarks** (`twitter`, `zhihu`, `weibo`, `reddit`) are ingested strictly as strong positive feedback samples and Wiki inputs; they do not enter the daily recommendation pool.
- **12 built-in Content Profiles** (`docs/profile/`) define domain-specific matching, quality scoring criteria, quotas, and structured analysis templates: `tech-news`, `tech-blog`, `finance-news`, `ai-creator`, `ai-research`, `open-source`, `content-industry`, `hardware`, `biomed-life-sciences`, `politics-economy`, `world-news`, and `flightsim-news`.
- **Real-time feedback**: `like`, `favorite`, `effective_read` (focus-verified reading time or >= 60% scroll), `click`, `disagree` (routed to Wiki, weak positive for interest), `dislike`, `not_interested`, and hard source/topic `block_rules` update pool ordering immediately without mutating pool membership.

### Acyclic Fallback Topology (LLM & Translation)

Defined in [`docs/adr/0001-free-translate-and-free-llm-fallback.md`](docs/adr/0001-free-translate-and-free-llm-fallback.md):

| Workload | Routing Order | Isolation Rules |
| :--- | :--- | :--- |
| **General Reasoning / Agent / Wiki** | Configured Local LLM → Configured Cloud LLM → In-process `free-llm` (verified static keyless providers only) | Dynamically discovered public endpoints are **never** used for private corpus, profile, Wiki, Studio, or Agent prompts. |
| **Background Content Translation** | Optional Self-Hosted DeepLX (`SelfHostedOnly` default, 0ms skip if unconfigured) → 21 Web Translation Engines → In-process `free-llm` | Background `TranslationQueue` never bills the primary paid LLM. |
| **On-Demand Reader Translation** | Same free waterfall → Primary configured LLM (direct contract, free fallback disabled to prevent cycles) | Used only when the user manually triggers translation and free tiers fail or cannot preserve Markdown structure. |

### Workspace Layout

| Crate / App | Role |
| :--- | :--- |
| `apps/desktop/src-tauri` | Tauri v2 host (`ideadig-desktop`): typed `tauri-specta` IPC, tray icon, filesystem watcher, macOS menu/window integration, and `TaskCoordinator`. |
| `apps/desktop/ui` | React 19 + TypeScript + Vite 6 + Tailwind CSS v4 frontend. |
| `crates/ideadig-core` | Core domain engine: SQLite schema & queries, `LocalInterestModel` (BM25F + `model2vec-rs`), `RecommenderPipeline`, `DailySyncService`, `WikiStore` (`llm-wiki-engine` + `git2`), `TranslationQueue`, `StudioService`, priority `LlmClient`, and AES-256-GCM `SecretStore`. |
| `crates/ideadig-agent` | Embedded `pi_agent_rust` host, 18 domain/sandbox tools, 5 built-in skills, and OS-sandboxed Python executor (`sandbox-exec` on macOS). |
| `crates/ideadig-connectors` | RSS/Atom/OPML (`feed-rs`), arXiv HTML parser, social search & bookmark sync via `webcli`, YouTube subtitle/ASR enrichment via `vidcli`, and media localization. |
| `crates/ideadig-ingest` | Local personal corpus scanner and parser for `.md`/`.markdown`, `.txt`, `.docx` (`docx-rs`), and `.pdf` (`pdf_oxide`). |
| `crates/ideadig-export` | Native Rust document exporters for Markdown and `.docx` (`docx-rs` + `pulldown-cmark`). |
| `crates/webcli` | In-process Rust + QuickJS (`rquickjs`) web adapter runtime with managed `diting` sidecar and Chrome CDP/cookie bridge (`webcli-sync` CLI behind `--features sync-tool`). |
| `crates/free-translate` | Multi-tier waterfall translation engine with in-flight deduplication, hedged scheduling, cooldowns, and JSON health persistence. |
| `crates/free-llm` | Keyless OpenAI-compatible LLM pool with synthetic probe discovery, public-IP-only DNS/SSRF guard, and shared health tracking. |
| `crates/last30days-core` | Auxiliary crate for CJK/English text normalization, deduplication, clustering, and signal scoring (used by `ideadig-core`). |
| `crates/vidcli` | Auxiliary pure-Rust media/subtitle/audio extractor (no external `ffmpeg` binary required; excluded from root default workspace members, linked via path by `ideadig-connectors`). |
| `crates/pi_agent_rust` | Embedded Pi agent runtime (excluded from root default workspace members, linked via path by `ideadig-agent`). |

---

## Installation

### Option 1: Prebuilt macOS ARM64 Release

GitHub Actions builds Apple Silicon (`aarch64-apple-darwin`) bundles on tagged releases (`.github/workflows/release-macos-arm64.yml`):

1. Download `IdeaDig_<version>_aarch64.dmg` (or `IdeaDig_<version>_aarch64.app.tar.gz`) and `SHA256SUMS.txt` from [GitHub Releases](https://github.com/dfbb/ideadig/releases).
2. Verify checksum and install `IdeaDig.app` into `/Applications`:

```bash
shasum -a 256 -c SHA256SUMS.txt --ignore-missing
```

> **Note:** CI release bundles are built with `--no-sign`. On first launch on macOS, clear the quarantine attribute if Gatekeeper blocks the unsigned bundle:
>
> ```bash
> xattr -dr com.apple.quarantine /Applications/IdeaDig.app
> ```

### Option 2: Build from Source

#### Prerequisites

| Dependency | Requirement | Notes |
| :--- | :--- | :--- |
| **Rust** | `1.85+` (Edition 2024) | `rustup target add aarch64-apple-darwin` on Apple Silicon |
| **Node.js & pnpm** | Node `22+`, pnpm `10+` | Used to build `apps/desktop/ui` |
| **Tauri CLI** | `tauri-cli` v2 | `cargo install tauri-cli --locked` |
| **Python 3** *(optional)* | Python `3.10+` with `python-pptx`, `matplotlib` | Required only for Studio `.pptx` deck generation |

#### Fetch Runtime Assets & Build

`tauri.conf.json` automatically invokes both asset fetch scripts during `cargo tauri dev` and `cargo tauri build`, or you can run them explicitly first (both verify pinned SHA-256 digests):

```bash
git clone https://github.com/dfbb/ideadig.git
cd ideadig

# 1. Fetch bundled local embedding model (~64M int8 Model2Vec), diting sidecar, and built-in OPML
bash scripts/fetch-local-model.sh
bash scripts/fetch-diting.sh
bash scripts/fetch-builtin-opml.sh

# 2. Install frontend dependencies and build UI assets
pnpm --dir apps/desktop/ui install --frozen-lockfile
pnpm --dir apps/desktop/ui build

# 3. Run in development mode
cd apps/desktop/src-tauri
cargo tauri dev

# Or build a release bundle (.app / .dmg on macOS)
cargo tauri build --bundles app,dmg
```

> `scripts/fetch-diting.sh` supports `aarch64-apple-darwin` and `x86_64-unknown-linux-gnu` out of the box (pass a target triple explicitly or set `TAURI_ENV_TARGET_TRIPLE`).

---

## Configuration

### Data Directory Layout

IdeaDig stores all user data under a single root directory (overridable via `IDEADIG_DATA_DIR` or `<bootstrap_dir>/storage.json`):

| Platform | Default Data Directory |
| :--- | :--- |
| **macOS** | `~/Library/Application Support/IdeaDig` |
| **Linux** | `$XDG_DATA_HOME/ideadig` (fallback: `~/.local/share/ideadig`) |
| **Windows** | `%APPDATA%\IdeaDig` |

```text
<data_dir>/
├── config/
│   ├── settings.toml            # Non-secret runtime settings (LLM URLs, schedules, weights)
│   ├── secrets.enc              # AES-256-GCM + HKDF-SHA256 encrypted API keys (chmod 0600)
│   ├── profile.yaml             # Personal worldview, stances, criteria, writing style
│   ├── interests.yaml           # Two-level interest directions & custom keywords
│   ├── methodology.md           # Editable thinking methodologies (8 defaults)
│   ├── content_profiles.toml    # Enabled/disabled Content Profiles & quota overrides
│   └── profiles/                # User overrides for Content Profile specs
├── db/ideadig.db                # SQLite database (articles, feedback, embeddings, jobs)
├── wiki/                        # Git-versioned LLM Wiki (pages/*.md + commit history)
├── skills/                      # Installed & user-customizable Pi Agent skills
├── sessions/                    # Chat & follow-up session histories
├── exports/                     # Studio outputs (.md, .docx, studio-<id>/deck.pptx)
├── media/                       # Localized article images
├── rss/                         # RSS / OPML cache
├── filter-logs/                 # Per-run recommendation funnel diagnostics
└── cache/                       # Free-service health tables & Wiki engine config
```

### Example `config/settings.toml`

Settings can be edited in the **Collection & Settings** (`Cmd/Ctrl+,`) view or directly in `<data_dir>/config/settings.toml` (no secrets are ever written here):

```toml
# OpenAI-compatible primary cloud LLM (defaults to OpenRouter; `:floor` appended on openrouter.ai)
llm_base_url = "https://openrouter.ai/api/v1"
llm_model = "qwen/qwen4-35b-a3b:floor"

# Optional local OpenAI-compatible LLM (e.g. Ollama / llama.cpp / LM Studio / vLLM)
local_llm_base_url = "http://127.0.0.1:11434/v1"
local_llm_model = "qwen3:14b"

# Optional ASR endpoint for YouTube audio transcription fallback
asr_base_url = "https://openrouter.ai/api/v1"
asr_model = "cohere/transcribe-2-nano:floor"

# Collection schedules (allowed intervals in mins: 0, 30, 60, 120, 240, 360, 720, 1440)
daily_time = "07:00"
rss_interval_mins = 60
bookmark_interval_mins = 240
active_search_schedule_mins = 720
enabled_search_platforms = ["twitter", "zhihu", "reddit", "hn", "arxiv", "youtube"]
enabled_bookmark_platforms = ["twitter", "zhihu", "weibo", "reddit"]

# Free-service fallback & optional self-hosted DeepLX endpoints
free_llm_fallback_enabled = true
free_llm_auto_discover = true
deeplx_urls = []

# Ranking budgets & global weights
[recommendation]
rerank_budget_m = 60

[recommendation.rank_weights]
quality = 0.25
local_interest = 0.30
llm_semantic = 0.25
info_gain = 0.10
exploration = 0.10
```

### Environment Variables

Secrets configured in the UI are stored in `config/secrets.enc` and take precedence; environment variables act as fallbacks and runtime overrides:

| Variable | Purpose |
| :--- | :--- |
| `IDEADIG_DATA_DIR` | Override the root data directory. |
| `IDEADIG_EMBEDDING_MODEL_DIR` | Override the local `blink-multilingual-64M-int8` model directory. |
| `OPENROUTER_TOKEN` | API key fallback for the primary cloud LLM endpoint. |
| `OPENROUTER_BASE_URL` | Default base URL fallback when `llm_base_url` is unset. |
| `OPENROUTER_ASR_API_KEY` | API key fallback for cloud ASR transcription. |
| `LOCAL_LLM_API_KEY` | Optional API key fallback for `local_llm_base_url`. |
| `LOCAL_ASR_API_KEY` | Optional API key fallback for `local_asr_base_url`. |
| `DEEPLX_TOKEN` | Optional bearer token for self-hosted `deeplx_urls`. |
| `IDEADIG_PYTHON` | Explicit Python 3 binary path for sandboxed Studio PPTX execution. |
| `WEBCLI_DITING_BIN` | Explicit path to the `diting` sidecar binary. |
| `WEBCLI_DISABLE_EXTENSION_PROMPT` | Set to `1` to disable browser extension setup prompts in `webcli`. |

---

## Typical Workflows

### 1. Cold Start & Interest Bootstrapping

1. Open **Profile & Interests** (`Cmd/Ctrl+5`) or **Collection & Settings** (`Cmd/Ctrl+,`).
2. Point IdeaDig at one or more local writing/notes directories (`.md`, `.txt`, `.docx`, `.pdf`), upload sample writings, or sync social bookmarks (`twitter`, `zhihu`, `weibo`, `reddit`).
3. IdeaDig parses your corpus via `ideadig-ingest`, extracts your initial `profile.yaml` (worldview, stances, criteria, writing style) and two-level `interests.yaml`, and seeds the local CPU ranker.

### 2. Daily Reading & Feedback Loop (`Cmd/Ctrl+1`)

- Import OPML subscriptions or add RSS feeds; optionally enable 6-platform active search (`twitter`, `zhihu`, `reddit`, `hn`, `arxiv`, `youtube`).
- Read curated articles in the split-pane reader (press `Z` for distraction-free focus mode, `T` to toggle bilingual translation, `I` to inspect the full recommendation filter log for any article).
- Give rapid feedback (`1` Like, `2` Low Quality, `3` Less Like This, `4` Disagree, `S` Favorite) to train the local model and evolve your interest persona.
- Press `A` on any article to launch a dedicated **Knowledge Chat** follow-up session with the full article metadata, summary, and body injected as isolated context (`<attached_article>`), or press `W` to send it straight to the **Writing Studio**.

### 3. Personal Knowledge Base & Knowledge Chat (`Cmd/Ctrl+2`, `Cmd/Ctrl+3`)

- Inspect Wiki pages by type (`direction`, `concept`, `claim`, `digest`, `contradiction`, `opportunity`), browse the concept graph, and audit Git commit diffs for every change.
- In **Knowledge Chat**, use `@` to reference Wiki pages or personal corpus docs and `/` to invoke built-in Pi skills:
  - `/skill:methodology-deep-dive` — Structured analysis using your `config/methodology.md` frameworks.
  - `/skill:contradiction-audit` — Surface tensions and falsification criteria across stances and Wiki claims.
  - `/skill:topic-research` — Cross-source research grounded in Wiki, feeds, and social search.
  - `/skill:writing-coach` — Argument critique and structural feedback aligned with your writing style.
  - `/skill:pptx` — Sandbox-verified slide deck builder (used in Studio PPTX mode).
- Confirm proposed insights from any conversation to commit incremental, schema-validated updates to your Git-backed Wiki.

### 4. Grounded Writing Studio (`Cmd/Ctrl+4`)

- Generate a structured blueprint (`article`, `report`, or `speech`) anchored to Wiki `[W:<slug>]` and personal source `[S:<id>]` citations.
- Draft and iterate in Markdown, then export natively to `.md` or `.docx` (`<data_dir>/exports/`), or run the two-stage **Studio PPTX** workflow (Outline approval → OS-sandboxed Python build + automated OOXML/layout verification → `deck.pptx`).

### Keyboard Shortcuts

| Context | Shortcut | Action |
| :--- | :--- | :--- |
| **Global** | `Cmd/Ctrl+K` | Open Command Palette & quick search |
| **Global** | `Cmd/Ctrl+1` .. `Cmd/Ctrl+5` | Switch between Feed, Wiki, Chat, Studio, and Profile |
| **Global** | `Cmd/Ctrl+,` / `Cmd/Ctrl+\` | Open Settings / Toggle sidebar |
| **Global** | `Cmd/Ctrl+[` / `Cmd/Ctrl+]` | Navigate workspace history back / forward |
| **Global** | `?` | Show full shortcut reference |
| **Feed Reader** | `J` / `K` or `↓` / `↑` | Next / previous article (`N` for next unread, `U` toggle unread-only) |
| **Feed Reader** | `Z` / `T` / `I` | Focus mode / Toggle translation / Open filter funnel log |
| **Feed Reader** | `1` / `2` / `3` / `4` / `S` | Like / Dislike / Less like this / Disagree / Favorite |
| **Feed Reader** | `A` / `W` / `O` | Follow-up in Knowledge Chat / Open in Studio / Open original URL |
| **Chat / Studio** | `/` / `@` / `Cmd/Ctrl+N` / `Esc` | Invoke skill / Cite Wiki or corpus / New session / Stop stream |

---

## Development & Testing

### Run Tests & Type Checks

```bash
# Rust workspace tests (all 9 workspace crates)
cargo test --workspace

# Fetch bundled runtime assets before running desktop tests on a fresh checkout
bash scripts/fetch-local-model.sh
bash scripts/fetch-builtin-opml.sh

# Targeted crate tests
cargo test -p ideadig-core
cargo test -p ideadig-agent
cargo test -p ideadig-desktop --test wiring_tests

# Frontend TypeScript check and unit tests
pnpm --dir apps/desktop/ui exec tsc --noEmit
node --test \
  apps/desktop/ui/src/components/__tests__/feed-rerank.test.mjs \
  apps/desktop/ui/src/lib/__tests__/ipc-contract.test.mjs \
  apps/desktop/ui/src/views/__tests__/chat-session-state.test.mjs \
  apps/desktop/ui/src/views/settings/__tests__/settings-state.test.mjs
```

### Cutting a Release

`scripts/release.sh` synchronizes versions across `apps/desktop/src-tauri/tauri.conf.json`, `apps/desktop/src-tauri/Cargo.toml`, `apps/desktop/ui/package.json`, and `Cargo.lock`, creates an annotated tag `vX.Y.Z`, and pushes to trigger `.github/workflows/release-macos-arm64.yml`:

```bash
# Preview version bump and git operations without mutating the repo
bash scripts/release.sh patch --dry-run

# Cut and push a release, optionally watching the GitHub Actions run
bash scripts/release.sh patch --watch
```

---

## License

Licensed under the **MIT + No Capture License (MITNC-1.1)** (`SPDX-License-Identifier: LicenseRef-MITNC-1.1`), a source-available license. See [`LICENSE`](LICENSE) for full terms and conditions.
