pub(crate) mod adts;
mod extract;
mod transcode;

#[cfg(test)]
mod tests;

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rff_codec::{CodecParams, CodecRegistry};
use rff_core::{CodecId, Error as RffError, Frame, MediaType};
use rff_format::{FormatRegistry, Stream};

use crate::config::{AudioFormatSpec, AudioProbeInfo, AudioTranscodeReport};
use crate::error::{Result, VidCliError};
use crate::media::adts::AdtsSplitter;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Pure-Rust audio probing, stream extraction, and transcoding engine built
/// on the 21 audio/container/subtitle `rff-*` crates.
pub struct MediaEngine {
    pub(crate) codecs: CodecRegistry,
    pub(crate) formats: FormatRegistry,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MediaEngine>();
};

impl Default for MediaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaEngine {
    pub fn new() -> Self {
        let mut codecs = CodecRegistry::new();
        rff_codec_aac::register(&mut codecs);
        rff_codec_opus::register(&mut codecs);
        rff_codec_mp3::register(&mut codecs);
        rff_codec_pcm::register(&mut codecs);
        #[cfg(feature = "codec-flac")]
        rff_codec_flac::register(&mut codecs);
        #[cfg(feature = "codec-vorbis")]
        rff_codec_vorbis::register(&mut codecs);

        let mut formats = FormatRegistry::new();
        rff_format_mp4::register(&mut formats);
        rff_format_mkv::register(&mut formats);
        rff_format_ts::register(&mut formats);
        rff_format_wav::register(&mut formats);
        rff_format_ogg::register(&mut formats);
        rff_format_mp3::register(&mut formats);
        #[cfg(feature = "codec-flac")]
        rff_format_flac::register(&mut formats);
        rff_format_srt::register(&mut formats);
        rff_format_webvtt::register(&mut formats);
        rff_format_ass::register(&mut formats);

        Self { codecs, formats }
    }

    /// Probe an audio or muxed media file and return container, codec, sample rate,
    /// channel count, stream counts, and duration.
    pub fn probe_audio(&self, path: &Path) -> Result<AudioProbeInfo> {
        match self.detect_format(path)? {
            DetectedFormat::RawAdts => probe_raw_adts(path),
            DetectedFormat::Container(fmt_name) => self.probe_container(path, fmt_name),
        }
    }

    /// Path A (`AudioFormatSpec::Original`): zero-reencode passthrough or stream-copy
    /// audio extraction.
    #[allow(dead_code)]
    pub fn extract_original(
        &self,
        input: &Path,
        output: &Path,
        is_ts: bool,
    ) -> Result<AudioTranscodeReport> {
        self.extract_original_with_overwrite(input, output, is_ts, true)
    }

    pub(crate) fn extract_original_with_overwrite(
        &self,
        input: &Path,
        output: &Path,
        is_ts: bool,
        overwrite: bool,
    ) -> Result<AudioTranscodeReport> {
        extract::extract_original(self, input, output, is_ts, overwrite)
    }

    /// Path B (`AsrWav16kMono` / `Custom`), with `Original` delegating to
    /// [`extract_original`](Self::extract_original).
    pub fn transcode_audio(
        &self,
        input: &Path,
        output: &Path,
        target: &AudioFormatSpec,
    ) -> Result<AudioTranscodeReport> {
        self.transcode_audio_with_overwrite(input, output, target, true)
    }

    pub(crate) fn transcode_audio_with_overwrite(
        &self,
        input: &Path,
        output: &Path,
        target: &AudioFormatSpec,
        overwrite: bool,
    ) -> Result<AudioTranscodeReport> {
        transcode::transcode_audio(self, input, output, target, overwrite)
    }

    /// Choose the default output file extension for a requested format and probed input.
    pub fn default_extension(spec: &AudioFormatSpec, probe: &AudioProbeInfo) -> &'static str {
        match spec {
            AudioFormatSpec::AsrWav16kMono => "wav",
            AudioFormatSpec::Custom { container, .. } => container.extension(),
            AudioFormatSpec::Original => {
                if probe.video_streams > 0
                    || probe.container == "mpegts"
                    || probe.container == "aac"
                {
                    return "m4a";
                }
                match probe.container.as_str() {
                    "mp4" | "mov" => "m4a",
                    "matroska" | "webm" => match probe.codec.as_str() {
                        "opus" | "vorbis" => "webm",
                        _ => "mka",
                    },
                    "ogg" => "ogg",
                    "mp3" => "mp3",
                    "flac" => "flac",
                    "wav" => "wav",
                    _ => "m4a",
                }
            }
        }
    }

    pub(crate) fn detect_format(&self, path: &Path) -> Result<DetectedFormat> {
        let mut file = File::open(path)?;
        let mut head = [0u8; 4096];
        let n = file.read(&mut head)?;
        let head = &head[..n];

        // Check HLS Packed Audio (leading ID3v2 PRIV tag + ADTS) before `formats.probe`,
        // because `rff-format-mp3`'s probe matches any leading `ID3` header with score 90.
        if has_id3_then_adts(&mut file, head)? {
            return Ok(DetectedFormat::RawAdts);
        }

        if let Some(fmt) = self.formats.probe(head) {
            return Ok(DetectedFormat::Container(fmt.name));
        }

        // Check bare ADTS before filename extension so HLS `.m4a` packed-audio downloads
        // are not misclassified as MP4.
        if rff_codec_aac::is_adts(head) && rff_codec_aac::parse_adts(head).is_ok() {
            return Ok(DetectedFormat::RawAdts);
        }

        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if let Some(fmt) = self.formats.by_extension(ext) {
                return Ok(DetectedFormat::Container(fmt.name));
            }
        }
        Err(VidCliError::Media(format!(
            "unrecognized audio/container format: {}",
            path.display()
        )))
    }

    fn probe_container(&self, path: &Path, fmt_name: &'static str) -> Result<AudioProbeInfo> {
        let file = File::open(path)?;
        let mut demuxer = self
            .formats
            .open_demuxer_seekable(fmt_name, Box::new(BufReader::new(file)))
            .map_err(rff_err)?;
        let streams = demuxer.read_header().map_err(rff_err)?;

        let audio_streams = streams
            .iter()
            .filter(|s| s.media_type == MediaType::Audio)
            .count();
        let video_streams = streams
            .iter()
            .filter(|s| s.media_type == MediaType::Video)
            .count();
        let Some(audio_stream) = streams.iter().find(|s| s.media_type == MediaType::Audio) else {
            return Err(VidCliError::NoAudioStream(format!(
                "no audio stream in {}",
                path.display()
            )));
        };
        let audio_idx = audio_stream.index;
        let codec_id = audio_stream.codec_id;
        let mut sample_rate = audio_stream.sample_rate;
        let mut channels = audio_stream.channels;
        let time_base = audio_stream.time_base;

        let mut duration_secs = audio_stream
            .duration
            .filter(|&d| d > 0 && time_base.den > 0)
            .map(|d| d as f64 * time_base.as_f64());

        if duration_secs.is_none() && codec_id == CodecId::Flac {
            if let Some((sr, ch, total_samples)) = parse_flac_streaminfo(&audio_stream.extradata) {
                if sample_rate == 0 {
                    sample_rate = sr;
                }
                if channels == 0 {
                    channels = ch;
                }
                if total_samples > 0 && sample_rate > 0 {
                    duration_secs = Some(total_samples as f64 / sample_rate as f64);
                }
            }
        }

        let need_scan = sample_rate == 0 || channels == 0 || duration_secs.is_none();
        if need_scan {
            let discard: Vec<bool> = streams.iter().map(|s| s.index != audio_idx).collect();
            demuxer.set_discard(&discard);

            if fmt_name == "mpegts" && codec_id == CodecId::Aac {
                let mut splitter = AdtsSplitter::new();
                let mut adts_frames: u64 = 0;
                loop {
                    match demuxer.read_packet() {
                        Ok(pkt) => {
                            if pkt.stream_index != audio_idx {
                                continue;
                            }
                            let frames = splitter.push_pes(&pkt.data, pkt.pts);
                            adts_frames += frames.len() as u64;
                        }
                        Err(RffError::Eof) => break,
                        Err(e) => return Err(rff_err(e)),
                    }
                }
                if sample_rate == 0 {
                    sample_rate = splitter.sample_rate();
                }
                if channels == 0 {
                    channels = splitter.channels();
                }
                if duration_secs.is_none() && sample_rate > 0 && adts_frames > 0 {
                    duration_secs = Some(adts_frames as f64 * 1024.0 / sample_rate as f64);
                }
            } else {
                let mut total_pkt_dur: i64 = 0;
                let mut first_pts: Option<i64> = None;
                let mut prev_pts: Option<i64> = None;
                let mut last_pts: Option<i64> = None;
                let mut last_delta: i64 = 0;
                let mut max_end_pos: Option<i64> = None;
                let mut flac_samples: u64 = 0;
                let mut probed_dec = None;

                loop {
                    match demuxer.read_packet() {
                        Ok(pkt) => {
                            if pkt.stream_index != audio_idx {
                                continue;
                            }
                            if sample_rate == 0 || channels == 0 {
                                if codec_id == CodecId::Aac && rff_codec_aac::is_adts(&pkt.data) {
                                    if let Ok(hdr) = rff_codec_aac::parse_adts(&pkt.data) {
                                        sample_rate = hdr.sample_rate;
                                        channels = hdr.channels.max(1);
                                    }
                                } else {
                                    if probed_dec.is_none() {
                                        if let Ok(mut d) = self.codecs.find_decoder(codec_id) {
                                            let _ = d.configure(&codec_params_from_stream(
                                                audio_stream,
                                            ));
                                            probed_dec = Some(d);
                                        }
                                    }
                                    if let Some(dec) = probed_dec.as_mut() {
                                        if dec.send_packet(&pkt).is_ok() {
                                            if let Ok(Frame::Audio(af)) = dec.receive_frame() {
                                                if sample_rate == 0 {
                                                    sample_rate = af.sample_rate;
                                                }
                                                if channels == 0 {
                                                    channels = af.channels;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if pkt.duration > 0 {
                                total_pkt_dur = total_pkt_dur.saturating_add(pkt.duration);
                            }
                            if let Some(pts) = pkt.pts {
                                if first_pts.is_none() {
                                    first_pts = Some(pts);
                                }
                                if let Some(prev) = prev_pts {
                                    if pts > prev {
                                        last_delta = pts - prev;
                                    }
                                }
                                prev_pts = Some(pts);
                                last_pts = Some(last_pts.map_or(pts, |cur| cur.max(pts)));
                            }
                            if let Some(ep) = pkt.end_position {
                                max_end_pos = Some(max_end_pos.map_or(ep, |cur| cur.max(ep)));
                            }
                            if codec_id == CodecId::Flac {
                                if let Some(bs) = rff_format::flac::frame_block_size(&pkt.data) {
                                    flac_samples += u64::from(bs);
                                }
                            }
                            if duration_secs.is_some() && sample_rate > 0 && channels > 0 {
                                break;
                            }
                        }
                        Err(RffError::Eof) => break,
                        Err(e) => return Err(rff_err(e)),
                    }
                }

                if duration_secs.is_none() {
                    duration_secs = compute_scanned_duration(
                        codec_id,
                        &audio_stream.extradata,
                        sample_rate,
                        time_base,
                        total_pkt_dur,
                        first_pts,
                        last_pts,
                        last_delta,
                        max_end_pos,
                        flac_samples,
                    );
                }
            }
        }

        Ok(AudioProbeInfo {
            container: fmt_name.to_string(),
            codec: codec_id.name().to_string(),
            sample_rate,
            channels,
            duration_secs,
            audio_streams,
            video_streams,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetectedFormat {
    Container(&'static str),
    RawAdts,
}

fn probe_raw_adts(path: &Path) -> Result<AudioProbeInfo> {
    let mut file = File::open(path)?;
    let mut splitter = AdtsSplitter::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total_frames: u64 = 0;

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let frames = splitter.push_pes(&buf[..n], None);
        total_frames += frames.len() as u64;
    }

    let sample_rate = splitter.sample_rate();
    let channels = splitter.channels();
    if total_frames == 0 || sample_rate == 0 {
        return Err(VidCliError::NoAudioStream(format!(
            "no valid ADTS frames in {}",
            path.display()
        )));
    }

    Ok(AudioProbeInfo {
        container: "aac".to_string(),
        codec: "aac".to_string(),
        sample_rate,
        channels,
        duration_secs: Some(total_frames as f64 * 1024.0 / sample_rate as f64),
        audio_streams: 1,
        video_streams: 0,
    })
}

#[allow(clippy::too_many_arguments)]
fn compute_scanned_duration(
    codec_id: CodecId,
    extradata: &[u8],
    sample_rate: u32,
    time_base: rff_core::Rational,
    total_pkt_dur: i64,
    first_pts: Option<i64>,
    last_pts: Option<i64>,
    last_delta: i64,
    max_end_pos: Option<i64>,
    flac_samples: u64,
) -> Option<f64> {
    if total_pkt_dur > 0 && time_base.den > 0 {
        return Some(total_pkt_dur as f64 * time_base.as_f64());
    }
    if let (Some(first), Some(last)) = (first_pts, last_pts) {
        let span = (last - first).saturating_add(last_delta.max(0));
        if span > 0 && time_base.den > 0 {
            return Some(span as f64 * time_base.as_f64());
        }
    }
    if let Some(end_pos) = max_end_pos.filter(|&e| e > 0) {
        if codec_id == CodecId::Opus {
            let pre_skip = if extradata.len() >= 12 && &extradata[0..8] == b"OpusHead" {
                i64::from(u16::from_le_bytes([extradata[10], extradata[11]]))
            } else {
                0
            };
            return Some((end_pos - pre_skip).max(0) as f64 / 48_000.0);
        }
        if sample_rate > 0 {
            return Some(end_pos as f64 / sample_rate as f64);
        }
    }
    if flac_samples > 0 && sample_rate > 0 {
        return Some(flac_samples as f64 / sample_rate as f64);
    }
    None
}

/// Extract `(sample_rate, channels, total_samples)` from FLAC `STREAMINFO`
/// (either a bare 34-byte block or `fLaC` + metadata block chain).
pub(crate) fn parse_flac_streaminfo(extradata: &[u8]) -> Option<(u32, u16, u64)> {
    let si = if extradata.len() == 34 {
        extradata
    } else {
        let mut rest = extradata.strip_prefix(b"fLaC")?;
        let mut found = None;
        while rest.len() >= 4 {
            let (hdr, body) = rest.split_at(4);
            let len = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | hdr[3] as usize;
            if hdr[0] & 0x7F == 0 && len >= 34 && body.len() >= 34 {
                found = Some(&body[..34]);
                break;
            }
            if hdr[0] & 0x80 != 0 || body.len() < len {
                break;
            }
            rest = &body[len..];
        }
        found?
    };

    let sample_rate = ((si[10] as u32) << 12) | ((si[11] as u32) << 4) | ((si[12] as u32) >> 4);
    let channels = ((si[12] >> 1) & 0x07) as u16 + 1;
    let total_samples = u64::from_be_bytes([0, 0, 0, si[13] & 0x0F, si[14], si[15], si[16], si[17]]);
    Some((sample_rate, channels, total_samples))
}

pub(crate) fn codec_params_from_stream(stream: &Stream) -> CodecParams {
    CodecParams {
        codec_id: stream.codec_id,
        width: stream.width,
        height: stream.height,
        pixel_format: stream.pixel_format,
        sample_rate: stream.sample_rate,
        channels: stream.channels,
        sample_format: stream.sample_format,
        extradata: stream.extradata.clone(),
    }
}

pub(crate) fn rff_err(e: RffError) -> VidCliError {
    VidCliError::Media(e.to_string())
}

/// Generates a unique sibling temporary path in the same directory as `output`
/// so `std::fs::rename` is always atomic and never crosses filesystems (`EXDEV`).
pub(crate) fn sibling_temp_path(output: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stem = output
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output");
    let file_name = format!(".{stem}.{pid}.{seq}.tmp");
    match output.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

/// Ensures sibling `.tmp` files are always deleted on error or early return.
pub(crate) struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    pub fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub fn path(&self) -> &Path {
        self.path.as_deref().expect("TempFileGuard already defused")
    }

    pub fn defuse(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub(crate) fn ensure_parent_dir(output: &Path) -> Result<()> {
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

/// Atomically commits sibling temp file `tmp` into `dst`.
/// When `overwrite` is `false`, uses `hard_link` + unlink so concurrent callers never clobber an
/// existing destination file, returning `io::ErrorKind::AlreadyExists` on collision.
pub(crate) fn commit_temp_file(tmp: &Path, dst: &Path, overwrite: bool) -> Result<()> {
    if overwrite {
        std::fs::rename(tmp, dst)?;
    } else {
        std::fs::hard_link(tmp, dst)?;
        let _ = std::fs::remove_file(tmp);
    }
    Ok(())
}

/// Checks if a file starting with one or more ID3v2 tags is immediately followed by a valid ADTS frame.
fn has_id3_then_adts(file: &mut File, head: &[u8]) -> Result<bool> {
    if !head.starts_with(b"ID3") {
        return Ok(false);
    }
    let mut offset = 0u64;
    let mut buf = [0u8; 16];
    let mut skipped = false;
    loop {
        let slice = if (offset as usize) < head.len() && head.len() - (offset as usize) >= 10 {
            &head[offset as usize..]
        } else {
            file.seek(SeekFrom::Start(offset))?;
            let n = file.read(&mut buf)?;
            &buf[..n]
        };
        if let Some(tag_len) = adts::id3v2_tag_len(slice) {
            offset = offset.saturating_add(tag_len as u64);
            skipped = true;
            continue;
        }
        return Ok(skipped && rff_codec_aac::is_adts(slice) && rff_codec_aac::parse_adts(slice).is_ok());
    }
}
