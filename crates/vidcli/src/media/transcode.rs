use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use rff_codec::{Decoder, Encoder};
use rff_core::{
    AudioFrame, CodecId, Dictionary, Error as RffError, Frame, MediaType, Packet, Rational,
    SampleFormat,
};
use rff_format::{Demuxer, Muxer, Stream};
use rff_resample::Resampler;

use crate::config::{AudioCodec, AudioContainer, AudioFormatSpec, AudioTranscodeReport};
use crate::error::{Result, VidCliError};
use crate::media::adts::AdtsSplitter;
use crate::media::extract::build_report;
use crate::media::{
    codec_params_from_stream, commit_temp_file, ensure_parent_dir, rff_err, sibling_temp_path,
    DetectedFormat, MediaEngine, TempFileGuard,
};

struct TargetSpec {
    codec: CodecId,
    container: AudioContainer,
    sample_rate: Option<u32>,
    channels: Option<u16>,
    bitrate_kbps: Option<u32>,
    pcm_s16: bool,
}

impl TargetSpec {
    fn from_format(spec: &AudioFormatSpec) -> Option<Self> {
        match spec {
            AudioFormatSpec::Original => None,
            AudioFormatSpec::AsrWav16kMono => Some(Self {
                codec: CodecId::Pcm,
                container: AudioContainer::Wav,
                sample_rate: Some(16_000),
                channels: Some(1),
                bitrate_kbps: None,
                pcm_s16: true,
            }),
            AudioFormatSpec::Custom {
                codec,
                container,
                sample_rate,
                channels,
                bitrate_kbps,
            } => Some(Self {
                codec: map_audio_codec(*codec),
                container: *container,
                sample_rate: *sample_rate,
                channels: *channels,
                bitrate_kbps: *bitrate_kbps,
                pcm_s16: *codec == AudioCodec::PcmS16Le,
            }),
        }
    }
}

fn map_audio_codec(codec: AudioCodec) -> CodecId {
    match codec {
        AudioCodec::PcmS16Le => CodecId::Pcm,
        AudioCodec::Aac => CodecId::Aac,
        AudioCodec::Opus => CodecId::Opus,
        AudioCodec::Mp3 => CodecId::Mp3,
        AudioCodec::Vorbis => CodecId::Vorbis,
        AudioCodec::Flac => CodecId::Flac,
    }
}

pub(crate) fn transcode_audio(
    engine: &MediaEngine,
    input: &Path,
    output: &Path,
    target: &AudioFormatSpec,
    overwrite: bool,
) -> Result<AudioTranscodeReport> {
    let Some(spec) = TargetSpec::from_format(target) else {
        return engine.extract_original_with_overwrite(input, output, false, overwrite);
    };

    // Validate target encoder & muxer up front before touching the output directory.
    let mut encoder = engine.codecs.find_encoder(spec.codec).map_err(rff_err)?;
    if let Some(kbps) = spec.bitrate_kbps {
        let mut opts = Dictionary::new();
        opts.set("b", (u64::from(kbps) * 1000).to_string());
        encoder.configure(&opts).map_err(rff_err)?;
    }

    let muxer_name = spec.container.muxer_name();
    let fmt = engine.formats.by_name(muxer_name).ok_or_else(|| {
        VidCliError::Media(format!("output muxer `{muxer_name}` is not registered"))
    })?;
    if !fmt.can_mux() {
        return Err(VidCliError::Media(format!(
            "format `{muxer_name}` cannot mux"
        )));
    }
    if !fmt.mux_caps.accepts(spec.codec) {
        return Err(VidCliError::Media(format!(
            "container `{muxer_name}` does not support codec `{}`",
            spec.codec.name()
        )));
    }
    if spec.codec == CodecId::Flac && muxer_name != "flac" {
        return Err(VidCliError::Media(format!(
            "FLAC encoding into `{muxer_name}` container is unsupported; use AudioContainer::Flac"
        )));
    }

    let detected = engine.detect_format(input)?;
    let (mut source, mut decoder) = open_audio_source(engine, input, detected)?;

    // Lazily initialize resampler + sibling temp file + muxer on the first decoded AudioFrame
    // (or immediately if header already gave valid rate/channels, wait until first frame so
    // header sample_rate == 0 / HE-AAC SBR / TS ADTS always use true decoded geometry).
    let mut pipeline = TranscodePipeline {
        engine,
        output,
        overwrite,
        muxer_name,
        spec,
        encoder,
        state: None,
    };

    while let Some(pkt) = source.next_packet()? {
        decoder.send_packet(&pkt).map_err(rff_err)?;
        drain_decoder(&mut *decoder, &mut pipeline)?;
    }
    decoder.flush();
    drain_decoder(&mut *decoder, &mut pipeline)?;

    pipeline.finish()?;
    build_report(engine, output, false)
}

enum PacketSource {
    Demuxer {
        demuxer: Box<dyn Demuxer>,
        audio_idx: usize,
        adts: Option<AdtsSplitter>,
        queued: std::collections::VecDeque<Packet>,
    },
    RawAdts {
        file: File,
        splitter: AdtsSplitter,
        queued: std::collections::VecDeque<Packet>,
        eof: bool,
    },
}

impl PacketSource {
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        match self {
            PacketSource::Demuxer {
                demuxer,
                audio_idx,
                adts,
                queued,
            } => loop {
                if let Some(pkt) = queued.pop_front() {
                    return Ok(Some(pkt));
                }
                match demuxer.read_packet() {
                    Ok(pkt) => {
                        if pkt.stream_index != *audio_idx {
                            continue;
                        }
                        if let Some(splitter) = adts.as_mut() {
                            for frame in splitter.push_pes(&pkt.data, pkt.pts) {
                                let mut p = Packet::from_data(0, frame.full_frame);
                                p.pts = Some(frame.pts);
                                p.duration = frame.duration;
                                queued.push_back(p);
                            }
                        } else {
                            return Ok(Some(pkt));
                        }
                    }
                    Err(RffError::Eof) => return Ok(None),
                    Err(e) => return Err(rff_err(e)),
                }
            },
            PacketSource::RawAdts {
                file,
                splitter,
                queued,
                eof,
            } => {
                let mut buf = [0u8; 64 * 1024];
                loop {
                    if let Some(pkt) = queued.pop_front() {
                        return Ok(Some(pkt));
                    }
                    if *eof {
                        return Ok(None);
                    }
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        *eof = true;
                        return Ok(None);
                    }
                    for frame in splitter.push_pes(&buf[..n], None) {
                        let mut p = Packet::from_data(0, frame.full_frame);
                        p.pts = Some(frame.pts);
                        p.duration = frame.duration;
                        queued.push_back(p);
                    }
                }
            }
        }
    }
}

fn open_audio_source(
    engine: &MediaEngine,
    input: &Path,
    detected: DetectedFormat,
) -> Result<(PacketSource, Box<dyn Decoder>)> {
    match detected {
        DetectedFormat::RawAdts => {
            let file = File::open(input)?;
            let decoder = engine.codecs.find_decoder(CodecId::Aac).map_err(rff_err)?;
            Ok((
                PacketSource::RawAdts {
                    file,
                    splitter: AdtsSplitter::new(),
                    queued: std::collections::VecDeque::new(),
                    eof: false,
                },
                decoder,
            ))
        }
        DetectedFormat::Container(fmt_name) => {
            let file = File::open(input)?;
            let mut demuxer = engine
                .formats
                .open_demuxer_seekable(fmt_name, Box::new(BufReader::new(file)))
                .map_err(rff_err)?;
            let streams = demuxer.read_header().map_err(rff_err)?;
            let Some(audio_stream) = streams.iter().find(|s| s.media_type == MediaType::Audio)
            else {
                return Err(VidCliError::NoAudioStream(format!(
                    "no audio stream in {}",
                    input.display()
                )));
            };
            let audio_idx = audio_stream.index;
            let discard: Vec<bool> = streams.iter().map(|s| s.index != audio_idx).collect();
            demuxer.set_discard(&discard);

            let mut decoder = engine
                .codecs
                .find_decoder(audio_stream.codec_id)
                .map_err(rff_err)?;
            let use_adts = fmt_name == "mpegts" && audio_stream.codec_id == CodecId::Aac;
            if !use_adts {
                decoder
                    .configure(&codec_params_from_stream(audio_stream))
                    .map_err(rff_err)?;
            }

            Ok((
                PacketSource::Demuxer {
                    demuxer,
                    audio_idx,
                    adts: use_adts.then(AdtsSplitter::new),
                    queued: std::collections::VecDeque::new(),
                },
                decoder,
            ))
        }
    }
}

struct ActiveState {
    in_sr: u32,
    out_sr: u32,
    out_ch: u16,
    chunk_samples: usize,
    resampler: Option<Resampler>,
    pending_f32: Vec<f32>,
    out_pts: i64,
    encoded_pts: i64,
    muxer: Box<dyn Muxer>,
    guard: TempFileGuard,
}

struct TranscodePipeline<'a> {
    engine: &'a MediaEngine,
    output: &'a Path,
    overwrite: bool,
    muxer_name: &'static str,
    spec: TargetSpec,
    encoder: Box<dyn Encoder>,
    state: Option<ActiveState>,
}

impl TranscodePipeline<'_> {
    fn init_if_needed(&mut self, in_sr: u32, in_ch: u16) -> Result<()> {
        if self.state.is_some() {
            return Ok(());
        }
        let in_sr = in_sr.max(1);
        let in_ch = in_ch.max(1);
        let desired_sr = self.spec.sample_rate.unwrap_or(in_sr);
        let out_sr = align_sample_rate(desired_sr, self.encoder.accepted_sample_rates().as_deref());
        let out_ch = self.spec.channels.unwrap_or(in_ch).max(1);

        let resampler = (in_sr != out_sr).then(|| Resampler::new(in_sr, out_sr, out_ch));
        let chunk_samples = chunk_samples_for(self.spec.codec, out_sr);

        ensure_parent_dir(self.output)?;
        let guard = TempFileGuard::new(sibling_temp_path(self.output));
        let out_file = File::create(guard.path())?;
        let mut muxer = self
            .engine
            .formats
            .open_muxer_seekable(self.muxer_name, Box::new(out_file))
            .map_err(rff_err)?;
        if self.muxer_name == "mp4" {
            muxer.set_option("movflags", "+faststart");
        }

        let mut out_stream = Stream::new(0, self.spec.codec);
        out_stream.sample_rate = out_sr;
        out_stream.channels = out_ch;
        out_stream.time_base = Rational::new(1, out_sr as i32);
        if self.spec.codec == CodecId::Pcm {
            out_stream.sample_format = Some(SampleFormat::S16);
        } else if self.spec.codec == CodecId::Aac {
            out_stream.extradata = rff_format::aac::audio_specific_config(out_sr, out_ch);
        }
        muxer.write_header(&[out_stream]).map_err(rff_err)?;

        self.state = Some(ActiveState {
            in_sr,
            out_sr,
            out_ch,
            chunk_samples,
            resampler,
            pending_f32: Vec::new(),
            out_pts: 0,
            encoded_pts: 0,
            muxer,
            guard,
        });
        Ok(())
    }

    fn push_frame(&mut self, af: &AudioFrame) -> Result<()> {
        if af.samples == 0 || af.sample_rate == 0 {
            return Ok(());
        }
        self.init_if_needed(af.sample_rate, af.channels)?;

        let f32_interleaved = normalize_to_interleaved_f32(af)?;
        let st = self.state.as_mut().expect("state initialized above");
        if af.sample_rate != st.in_sr {
            st.in_sr = af.sample_rate;
            st.resampler = (st.in_sr != st.out_sr)
                .then(|| Resampler::new(st.in_sr, st.out_sr, st.out_ch));
        }
        let mixed = mix_channels(&f32_interleaved, af.channels.max(1), st.out_ch);
        if let Some(rs) = st.resampler.as_mut() {
            let resampled = rs.process(&mixed);
            st.pending_f32.extend_from_slice(&resampled);
        } else {
            st.pending_f32.extend_from_slice(&mixed);
        }

        self.encode_full_chunks()
    }

    fn encode_full_chunks(&mut self) -> Result<()> {
        let st = self.state.as_mut().expect("state initialized");
        let ch = st.out_ch as usize;
        let chunk_elems = st.chunk_samples * ch;
        while st.pending_f32.len() >= chunk_elems {
            let chunk: Vec<f32> = st.pending_f32.drain(..chunk_elems).collect();
            let frame = build_audio_frame(
                &chunk,
                st.out_sr,
                st.out_ch,
                st.out_pts,
                self.spec.pcm_s16,
            );
            st.out_pts += st.chunk_samples as i64;
            self.encoder.send_frame(&frame).map_err(rff_err)?;
            drain_encoder(
                &mut *self.encoder,
                &mut *st.muxer,
                self.muxer_name,
                self.spec.codec,
                st.out_sr,
                st.chunk_samples as i64,
                &mut st.encoded_pts,
            )?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        let Some(mut st) = self.state.take() else {
            return Err(VidCliError::NoAudioStream(
                "decoded audio stream produced zero samples".to_string(),
            ));
        };

        if let Some(rs) = st.resampler.as_mut() {
            let tail = rs.finish();
            st.pending_f32.extend_from_slice(&tail);
        }

        let ch = st.out_ch as usize;
        let chunk_elems = st.chunk_samples * ch;
        while st.pending_f32.len() >= chunk_elems {
            let chunk: Vec<f32> = st.pending_f32.drain(..chunk_elems).collect();
            let frame = build_audio_frame(
                &chunk,
                st.out_sr,
                st.out_ch,
                st.out_pts,
                self.spec.pcm_s16,
            );
            st.out_pts += st.chunk_samples as i64;
            self.encoder.send_frame(&frame).map_err(rff_err)?;
            drain_encoder(
                &mut *self.encoder,
                &mut *st.muxer,
                self.muxer_name,
                self.spec.codec,
                st.out_sr,
                st.chunk_samples as i64,
                &mut st.encoded_pts,
            )?;
        }

        if !st.pending_f32.is_empty() {
            let rem_samples = st.pending_f32.len() / ch;
            if rem_samples > 0 {
                let tail = &st.pending_f32[..rem_samples * ch];
                let frame = build_audio_frame(
                    tail,
                    st.out_sr,
                    st.out_ch,
                    st.out_pts,
                    self.spec.pcm_s16,
                );
                st.out_pts += rem_samples as i64;
                self.encoder.send_frame(&frame).map_err(rff_err)?;
                drain_encoder(
                    &mut *self.encoder,
                    &mut *st.muxer,
                    self.muxer_name,
                    self.spec.codec,
                    st.out_sr,
                    rem_samples as i64,
                    &mut st.encoded_pts,
                )?;
            }
        }

        self.encoder.flush();
        drain_encoder(
            &mut *self.encoder,
            &mut *st.muxer,
            self.muxer_name,
            self.spec.codec,
            st.out_sr,
            st.chunk_samples as i64,
            &mut st.encoded_pts,
        )?;
        st.muxer.write_trailer().map_err(rff_err)?;
        drop(st.muxer);

        commit_temp_file(st.guard.path(), self.output, self.overwrite)?;
        st.guard.defuse();
        Ok(())
    }
}

fn drain_decoder(decoder: &mut dyn Decoder, pipeline: &mut TranscodePipeline<'_>) -> Result<()> {
    loop {
        match decoder.receive_frame() {
            Ok(Frame::Audio(af)) => pipeline.push_frame(&af)?,
            Ok(Frame::Video(_)) => {}
            Err(RffError::Again | RffError::Eof) => break,
            Err(e) => return Err(rff_err(e)),
        }
    }
    Ok(())
}

fn drain_encoder(
    encoder: &mut dyn Encoder,
    muxer: &mut dyn Muxer,
    muxer_name: &str,
    codec: CodecId,
    sample_rate: u32,
    default_duration: i64,
    encoded_pts: &mut i64,
) -> Result<()> {
    loop {
        match encoder.receive_packet() {
            Ok(mut pkt) => {
                if codec == CodecId::Mp3 && muxer_name != "mp3" {
                    if is_mp3_info_tag_frame(&pkt.data) {
                        continue;
                    }
                    let dur = mp3_frame_samples(&pkt.data, default_duration);
                    pkt.pts = Some(*encoded_pts);
                    pkt.dts = Some(*encoded_pts);
                    pkt.duration = dur;
                    *encoded_pts += dur;
                }
                pkt.stream_index = 0;
                pkt.time_base = Rational::new(1, sample_rate.max(1) as i32);
                if pkt.dts.is_none() {
                    pkt.dts = pkt.pts;
                }
                if pkt.duration == 0
                    && matches!(codec, CodecId::Aac | CodecId::Opus | CodecId::Pcm)
                {
                    pkt.duration = default_duration;
                }
                muxer.write_packet(&pkt).map_err(rff_err)?;
            }
            Err(RffError::Again | RffError::Eof) => break,
            Err(e) => return Err(rff_err(e)),
        }
    }
    Ok(())
}

fn is_mp3_info_tag_frame(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || (data[1] & 0xE0) != 0xE0 {
        return false;
    }
    let mpeg1 = ((data[1] >> 3) & 0x03) == 0b11;
    let crc_len = if (data[1] & 0x01) == 0 { 2 } else { 0 };
    let mono = (data[3] >> 6) == 0b11;
    let side_info = match (mpeg1, mono) {
        (true, false) => 32,
        (true, true) | (false, false) => 17,
        (false, true) => 9,
    };
    let tag_off = 4 + crc_len + side_info;
    data.get(tag_off..tag_off + 4)
        .is_some_and(|t| t == b"Xing" || t == b"Info")
}

fn mp3_frame_samples(data: &[u8], fallback: i64) -> i64 {
    if data.len() >= 4 && data[0] == 0xFF && (data[1] & 0xE0) == 0xE0 {
        if ((data[1] >> 3) & 0x03) == 0b11 {
            1152
        } else {
            576
        }
    } else {
        fallback
    }
}

fn align_sample_rate(desired: u32, accepted: Option<&[u32]>) -> u32 {
    let Some(rates) = accepted.filter(|r| !r.is_empty()) else {
        return desired;
    };
    if rates.contains(&desired) {
        return desired;
    }
    rates
        .iter()
        .copied()
        .min_by_key(|&r| r.abs_diff(desired))
        .unwrap_or(desired)
}

fn chunk_samples_for(codec: CodecId, sample_rate: u32) -> usize {
    match codec {
        CodecId::Aac => 1024,
        CodecId::Opus => ((sample_rate as usize) / 1000 * 20).max(1),
        CodecId::Mp3 => {
            if sample_rate >= 32_000 {
                1152
            } else {
                576
            }
        }
        _ => 4096,
    }
}

fn normalize_to_interleaved_f32(af: &AudioFrame) -> Result<Vec<f32>> {
    let ch = af.channels.max(1) as usize;
    let total = af.samples * ch;

    match af.format {
        SampleFormat::F32 => {
            let plane = af
                .planes
                .first()
                .ok_or_else(|| VidCliError::Media("missing F32 audio plane".into()))?;
            let count = total.min(plane.len() / 4);
            Ok(plane[..count * 4]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect())
        }
        SampleFormat::F32Planar => {
            if af.planes.len() < ch {
                return Err(VidCliError::Media(
                    "planar F32 frame has fewer planes than channels".into(),
                ));
            }
            let frames = af.planes[..ch]
                .iter()
                .map(|p| p.len() / 4)
                .min()
                .unwrap_or(0)
                .min(af.samples);
            let mut out = Vec::with_capacity(frames * ch);
            for i in 0..frames {
                let off = i * 4;
                for plane in &af.planes[..ch] {
                    out.push(f32::from_le_bytes([
                        plane[off],
                        plane[off + 1],
                        plane[off + 2],
                        plane[off + 3],
                    ]));
                }
            }
            Ok(out)
        }
        SampleFormat::S16 => {
            let plane = af
                .planes
                .first()
                .ok_or_else(|| VidCliError::Media("missing S16 audio plane".into()))?;
            let count = total.min(plane.len() / 2);
            Ok(plane[..count * 2]
                .chunks_exact(2)
                .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
                .collect())
        }
        SampleFormat::U8 => {
            let plane = af
                .planes
                .first()
                .ok_or_else(|| VidCliError::Media("missing U8 audio plane".into()))?;
            let count = total.min(plane.len());
            Ok(plane[..count]
                .iter()
                .map(|&b| (f32::from(b) - 128.0) / 128.0)
                .collect())
        }
        SampleFormat::S24 => {
            let plane = af
                .planes
                .first()
                .ok_or_else(|| VidCliError::Media("missing S24 audio plane".into()))?;
            let count = total.min(plane.len() / 3);
            Ok(plane[..count * 3]
                .chunks_exact(3)
                .map(|b| {
                    let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                    v as f32 / 8_388_608.0
                })
                .collect())
        }
        SampleFormat::S32 => {
            let plane = af
                .planes
                .first()
                .ok_or_else(|| VidCliError::Media("missing S32 audio plane".into()))?;
            let count = total.min(plane.len() / 4);
            Ok(plane[..count * 4]
                .chunks_exact(4)
                .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0)
                .collect())
        }
        SampleFormat::F64 => {
            let plane = af
                .planes
                .first()
                .ok_or_else(|| VidCliError::Media("missing F64 audio plane".into()))?;
            let count = total.min(plane.len() / 8);
            Ok(plane[..count * 8]
                .chunks_exact(8)
                .map(|b| {
                    f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32
                })
                .collect())
        }
        other => Err(VidCliError::Media(format!(
            "unsupported audio sample format: {}",
            other.name()
        ))),
    }
}

fn mix_channels(input: &[f32], in_ch: u16, out_ch: u16) -> Vec<f32> {
    if in_ch == out_ch {
        return input.to_vec();
    }
    let ic = in_ch as usize;
    let oc = out_ch as usize;
    let frames = input.len() / ic;
    let mut out = Vec::with_capacity(frames * oc);

    if oc == 1 {
        let inv = 1.0 / ic as f32;
        for frame in input.chunks_exact(ic) {
            let sum: f32 = frame.iter().copied().sum();
            out.push(sum * inv);
        }
    } else if ic == 1 && oc == 2 {
        for &s in input {
            out.push(s);
            out.push(s);
        }
    } else {
        for frame in input.chunks_exact(ic) {
            for c in 0..oc {
                out.push(if c < ic { frame[c] } else { 0.0 });
            }
        }
    }
    out
}

fn build_audio_frame(
    interleaved: &[f32],
    sample_rate: u32,
    channels: u16,
    pts: i64,
    quantize_s16: bool,
) -> Frame {
    let ch = channels.max(1) as usize;
    let samples = interleaved.len() / ch;
    if quantize_s16 {
        let mut bytes = Vec::with_capacity(interleaved.len() * 2);
        for &s in interleaved {
            let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            bytes.extend_from_slice(&q.to_le_bytes());
        }
        Frame::Audio(AudioFrame {
            sample_rate,
            channels,
            format: SampleFormat::S16,
            planes: vec![bytes],
            samples,
            pts: Some(pts),
        })
    } else {
        let mut bytes = Vec::with_capacity(interleaved.len() * 4);
        for &s in interleaved {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Frame::Audio(AudioFrame {
            sample_rate,
            channels,
            format: SampleFormat::F32,
            planes: vec![bytes],
            samples,
            pts: Some(pts),
        })
    }
}
