use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

pub use rdlp::download::{Event, EventFn, Progress, ProgressFn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    YouTube,
    Bilibili,
    Douyin,
    XiaoHongShu,
    Twitter,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::YouTube => "youtube",
            Platform::Bilibili => "bilibili",
            Platform::Douyin => "douyin",
            Platform::XiaoHongShu => "xiaohongshu",
            Platform::Twitter => "twitter",
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BrowserCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// Unix timestamp in seconds; `<= 0.0` (e.g. `-1.0`) indicates a session cookie.
    pub expires: f64,
    pub http_only: bool,
    pub secure: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpConfig {
    pub endpoint: Option<String>,
    pub timeout: Duration,
    pub cookie_cache_ttl: Duration,
    pub allow_anonymous_fallback: bool,
}

impl CdpConfig {
    pub fn auto() -> Self {
        Self {
            endpoint: None,
            timeout: Duration::from_secs(10),
            cookie_cache_ttl: Duration::from_secs(300),
            allow_anonymous_fallback: true,
        }
    }
}

impl Default for CdpConfig {
    fn default() -> Self {
        Self::auto()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CookieSource {
    Cdp(CdpConfig),
    Manual(Vec<BrowserCookie>),
    None,
}

impl Default for CookieSource {
    fn default() -> Self {
        Self::Cdp(CdpConfig::auto())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdpStatus {
    pub endpoint: String,
    pub browser: Option<String>,
    pub websocket_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    PcmS16Le,
    Aac,
    Opus,
    Mp3,
    Vorbis,
    Flac,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioContainer {
    Wav,
    M4a,
    Ogg,
    Mp3,
    Flac,
    Mkv,
}

impl AudioContainer {
    pub fn extension(self) -> &'static str {
        match self {
            AudioContainer::Wav => "wav",
            AudioContainer::M4a => "m4a",
            AudioContainer::Ogg => "ogg",
            AudioContainer::Mp3 => "mp3",
            AudioContainer::Flac => "flac",
            AudioContainer::Mkv => "mkv",
        }
    }

    pub fn muxer_name(self) -> &'static str {
        match self {
            AudioContainer::Wav => "wav",
            AudioContainer::M4a => "mp4",
            AudioContainer::Ogg => "ogg",
            AudioContainer::Mp3 => "mp3",
            AudioContainer::Flac => "flac",
            AudioContainer::Mkv => "matroska",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AudioFormatSpec {
    #[default]
    AsrWav16kMono,
    Original,
    Custom {
        codec: AudioCodec,
        container: AudioContainer,
        sample_rate: Option<u32>,
        channels: Option<u16>,
        bitrate_kbps: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProbeInfo {
    pub container: String,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_secs: Option<f64>,
    pub audio_streams: usize,
    pub video_streams: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTranscodeReport {
    pub output_path: PathBuf,
    pub container: String,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_secs: Option<f64>,
    pub file_size: u64,
    pub stream_copied: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioOutput {
    pub path: PathBuf,
    pub format_id: String,
    pub probe: AudioProbeInfo,
    pub file_size: u64,
    pub stream_copied: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AudioRequest {
    pub output_dir: PathBuf,
    pub output_path: Option<PathBuf>,
    pub format: AudioFormatSpec,
    pub item_index: Option<usize>,
    pub overwrite: bool,
    #[serde(skip)]
    pub on_progress: Option<ProgressFn>,
    #[serde(skip)]
    pub on_event: Option<EventFn>,
}

impl Default for AudioRequest {
    fn default() -> Self {
        Self {
            output_dir: PathBuf::from("."),
            output_path: None,
            format: AudioFormatSpec::AsrWav16kMono,
            item_index: None,
            overwrite: false,
            on_progress: None,
            on_event: None,
        }
    }
}

impl fmt::Debug for AudioRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioRequest")
            .field("output_dir", &self.output_dir)
            .field("output_path", &self.output_path)
            .field("format", &self.format)
            .field("item_index", &self.item_index)
            .field("overwrite", &self.overwrite)
            .field("on_progress", &self.on_progress.is_some())
            .field("on_event", &self.on_event.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleKind {
    Manual,
    AutoGenerated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleFileFormat {
    Srt,
    WebVtt,
    PlainText,
}

impl SubtitleFileFormat {
    pub fn extension(self) -> &'static str {
        match self {
            SubtitleFileFormat::Srt => "srt",
            SubtitleFileFormat::WebVtt => "vtt",
            SubtitleFileFormat::PlainText => "txt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleOptions {
    pub languages: Vec<String>,
    pub include_auto_captions: bool,
    pub prefer_manual: bool,
    pub all_matching_tracks: bool,
    #[serde(default)]
    pub fallback_any_language: bool,
    pub save_format: Option<SubtitleFileFormat>,
    pub output_dir: Option<PathBuf>,
}

impl Default for SubtitleOptions {
    fn default() -> Self {
        Self {
            languages: Vec::new(),
            include_auto_captions: true,
            prefer_manual: true,
            all_matching_tracks: false,
            fallback_any_language: false,
            save_format: None,
            output_dir: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub language: String,
    pub name: Option<String>,
    pub kind: SubtitleKind,
    pub cues: Vec<SubtitleCue>,
    pub plain_text: String,
    pub saved_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsrAudioPolicy {
    #[default]
    Always,
    SkipIfSubtitlesFound,
    SkipIfManualSubtitlesFound,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct AsrRequest {
    pub audio: AudioRequest,
    pub subtitles: SubtitleOptions,
    pub audio_policy: AsrAudioPolicy,
}

impl fmt::Debug for AsrRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsrRequest")
            .field("audio", &self.audio)
            .field("subtitles", &self.subtitles)
            .field("audio_policy", &self.audio_policy)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamSummary {
    pub format_id: String,
    pub ext: String,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub abr: Option<f64>,
    pub tbr: Option<f64>,
    pub filesize: Option<u64>,
    pub format_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleSummary {
    pub language: String,
    pub name: Option<String>,
    pub kind: SubtitleKind,
    pub formats: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub platform: Platform,
    pub id: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration_secs: Option<f64>,
    pub webpage_url: String,
    pub total_entries: usize,
    pub entry_index: usize,
    pub is_live: bool,
    pub audio_streams: Vec<StreamSummary>,
    pub subtitles: Vec<SubtitleSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AsrBundle {
    pub info: MediaInfo,
    pub audio: Option<AudioOutput>,
    pub subtitles: Vec<SubtitleTrack>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct VidCliBuilder {
    pub cookie_source: CookieSource,
    pub proxy: Option<String>,
    pub user_agent: Option<String>,
    pub timeout: Duration,
    pub concurrency: usize,
    pub max_concurrency: usize,
    pub retries: u32,
    pub temp_dir: Option<PathBuf>,
    pub js_timeout: Duration,
    pub js_memory_limit: usize,
    pub(crate) bilibili_api_base: Option<String>,
    pub(crate) host_overrides: Vec<(String, SocketAddr)>,
}

impl Default for VidCliBuilder {
    fn default() -> Self {
        Self {
            cookie_source: CookieSource::default(),
            proxy: None,
            user_agent: None,
            timeout: Duration::from_secs(30),
            concurrency: 8,
            max_concurrency: 16,
            retries: 5,
            temp_dir: None,
            js_timeout: Duration::from_secs(20),
            js_memory_limit: 128 * 1024 * 1024,
            bilibili_api_base: None,
            host_overrides: Vec::new(),
        }
    }
}

impl VidCliBuilder {
    pub fn cookie_source(mut self, source: CookieSource) -> Self {
        self.cookie_source = source;
        self
    }

    pub fn proxy(mut self, proxy: impl Into<String>) -> Self {
        self.proxy = Some(proxy.into());
        self
    }

    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = Some(ua.into());
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn concurrency(mut self, concurrency: usize, max_concurrency: usize) -> Self {
        self.concurrency = concurrency;
        self.max_concurrency = max_concurrency;
        self
    }

    pub fn retries(mut self, retries: u32) -> Self {
        self.retries = retries;
        self
    }

    pub fn temp_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.temp_dir = Some(dir.into());
        self
    }

    pub fn js_limits(mut self, timeout: Duration, memory_limit: usize) -> Self {
        self.js_timeout = timeout;
        self.js_memory_limit = memory_limit;
        self
    }

    #[doc(hidden)]
    pub fn bilibili_api_base(mut self, base: impl Into<String>) -> Self {
        self.bilibili_api_base = Some(base.into());
        self
    }

    #[doc(hidden)]
    pub fn host_override(mut self, host: impl Into<String>, addr: SocketAddr) -> Self {
        self.host_overrides.push((host.into(), addr));
        self
    }
}
