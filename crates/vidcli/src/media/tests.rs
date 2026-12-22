use std::f64::consts::TAU;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::Path;

use rff_codec_aac::{write_adts_header, AdtsHeader};
use rff_core::{AudioFrame, CodecId, Error as RffError, Frame, Packet, Rational, SampleFormat};
use rff_format::Stream;
use tempfile::tempdir;

use crate::config::{AudioCodec, AudioContainer, AudioFormatSpec};
use crate::error::VidCliError;
use crate::media::adts::AdtsSplitter;
use crate::media::MediaEngine;

/// Generate interleaved `f32` sine wave samples at `freq_hz`.
fn sine_f32(freq_hz: f64, sample_rate: u32, channels: u16, num_samples: usize) -> Vec<f32> {
    let ch = channels as usize;
    let mut out = Vec::with_capacity(num_samples * ch);
    for i in 0..num_samples {
        let s = (TAU * freq_hz * i as f64 / f64::from(sample_rate)).sin() as f32 * 0.5;
        for _ in 0..ch {
            out.push(s);
        }
    }
    out
}

/// Encode PCM into raw AAC access units `(pts, raw_bytes)`.
fn encode_aac_raw(
    engine: &MediaEngine,
    pcm: &[f32],
    sample_rate: u32,
    channels: u16,
) -> Vec<(i64, Vec<u8>)> {
    let mut enc = engine.codecs.find_encoder(CodecId::Aac).unwrap();
    let mut bytes = Vec::with_capacity(pcm.len() * 4);
    for &s in pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    let frame = Frame::Audio(AudioFrame {
        sample_rate,
        channels,
        format: SampleFormat::F32,
        planes: vec![bytes],
        samples: pcm.len() / channels as usize,
        pts: Some(0),
    });
    enc.send_frame(&frame).unwrap();
    enc.flush();

    let mut out = Vec::new();
    let mut fallback_pts = 0i64;
    loop {
        match enc.receive_packet() {
            Ok(pkt) => {
                let pts = pkt.pts.unwrap_or(fallback_pts);
                fallback_pts = pts + 1024;
                out.push((pts, pkt.data));
            }
            Err(RffError::Eof | RffError::Again) => break,
            Err(e) => panic!("aac encode error: {e}"),
        }
    }
    assert!(!out.is_empty(), "aac encoder produced zero packets");
    out
}

/// Wrap raw AAC access units with 7-byte ADTS headers.
fn wrap_adts(raw_frames: &[(i64, Vec<u8>)], sample_rate: u32, channels: u16) -> Vec<Vec<u8>> {
    raw_frames
        .iter()
        .map(|(_, raw)| {
            let hdr = AdtsHeader {
                object_type: 2,
                sample_rate,
                channels,
                frame_length: raw.len() + 7,
                header_len: 7,
            };
            let mut full = write_adts_header(&hdr);
            full.extend_from_slice(raw);
            full
        })
        .collect()
}

/// Minimal H.264 Annex-B keyframe + P-frame with in-band SPS/PPS for dummy video tracks.
fn dummy_h264_packets(stream_index: usize) -> Vec<Packet> {
    let sps: &[u8] = &[0x67, 0x42, 0x00, 0x1E, 0xAB];
    let pps: &[u8] = &[0x68, 0xCE, 0x38, 0x80];
    let slice: &[u8] = &[0x65, 0x88, 0x84, 0x21];
    let mut key = Vec::new();
    for nal in [sps, pps, slice] {
        key.extend_from_slice(&[0, 0, 0, 1]);
        key.extend_from_slice(nal);
    }
    let p = vec![0, 0, 0, 1, 0x41, 0x9A, 0x00, 0x10];
    [key, p]
        .into_iter()
        .enumerate()
        .map(|(i, data)| {
            let mut pkt = Packet::from_data(stream_index, data);
            pkt.pts = Some(i as i64);
            pkt.dts = pkt.pts;
            pkt.duration = 1;
            pkt.time_base = Rational::new(1, 25);
            pkt.flags.keyframe = i == 0;
            pkt
        })
        .collect()
}

/// Read all mono S16 samples from a WAV file.
fn read_wav_s16(engine: &MediaEngine, path: &Path) -> (u32, u16, Vec<i16>) {
    let file = File::open(path).unwrap();
    let mut demuxer = engine
        .formats
        .open_demuxer_seekable("wav", Box::new(BufReader::new(file)))
        .unwrap();
    let streams = demuxer.read_header().unwrap();
    let s = &streams[0];
    let mut samples = Vec::new();
    loop {
        match demuxer.read_packet() {
            Ok(pkt) => {
                for b in pkt.data.chunks_exact(2) {
                    samples.push(i16::from_le_bytes([b[0], b[1]]));
                }
            }
            Err(RffError::Eof) => break,
            Err(e) => panic!("wav read error: {e}"),
        }
    }
    (s.sample_rate, s.channels, samples)
}

/// Compute RMS and dominant frequency (Hz) via coarse DFT over a middle slice of mono S16 PCM.
fn analyze_tone(samples: &[i16], sample_rate: u32) -> (f64, f64) {
    // Skip leading/trailing encoder/filter warmup edges.
    let skip = (samples.len() / 6).min(samples.len().saturating_sub(1));
    let end = samples.len().saturating_sub(skip);
    let body = &samples[skip..end];
    assert!(body.len() >= 1024, "too few WAV samples to analyze");

    let floats: Vec<f64> = body.iter().map(|&s| f64::from(s) / 32768.0).collect();
    let rms = (floats.iter().map(|x| x * x).sum::<f64>() / floats.len() as f64).sqrt();

    let n = floats.len().min(4096);
    let window = &floats[..n];
    let mut best_freq = 0.0f64;
    let mut best_mag = -1.0f64;
    // Sweep 100..2000 Hz in 5 Hz steps to locate the dominant tone cleanly.
    for freq in (100..=2000).step_by(5) {
        let f = f64::from(freq);
        let omega = TAU * f / f64::from(sample_rate);
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, &x) in window.iter().enumerate() {
            let phase = omega * i as f64;
            re += x * phase.cos();
            im -= x * phase.sin();
        }
        let mag = re * re + im * im;
        if mag > best_mag {
            best_mag = mag;
            best_freq = f;
        }
    }
    (rms, best_freq)
}

/// Write a PCM S16 WAV file using `rff-format-wav`.
fn write_wav_s16(engine: &MediaEngine, path: &Path, pcm: &[f32], sample_rate: u32, channels: u16) {
    let file = File::create(path).unwrap();
    let mut muxer = engine
        .formats
        .open_muxer_seekable("wav", Box::new(file))
        .unwrap();
    let mut stream = Stream::new(0, CodecId::Pcm);
    stream.sample_rate = sample_rate;
    stream.channels = channels;
    stream.sample_format = Some(SampleFormat::S16);
    stream.time_base = Rational::new(1, sample_rate as i32);
    muxer.write_header(&[stream]).unwrap();

    let mut bytes = Vec::with_capacity(pcm.len() * 2);
    for &s in pcm {
        let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        bytes.extend_from_slice(&q.to_le_bytes());
    }
    let mut pkt = Packet::from_data(0, bytes);
    pkt.pts = Some(0);
    muxer.write_packet(&pkt).unwrap();
    muxer.write_trailer().unwrap();
}

#[test]
fn test_adts_splitter_multiframe_and_cross_pes() {
    let engine = MediaEngine::new();
    let sr = 48_000u32;
    let ch = 2u16;
    let pcm = sine_f32(440.0, sr, ch, 8192);
    let raw = encode_aac_raw(&engine, &pcm, sr, ch);
    assert!(raw.len() >= 4, "need at least 4 AAC frames");
    let adts = wrap_adts(&raw, sr, ch);

    let mut splitter = AdtsSplitter::new();

    // PES 1: frame 0 + frame 1 + first half of frame 2 (multi-frame + cross-PES start).
    let split_at = adts[2].len() / 2;
    let mut pes1 = Vec::new();
    pes1.extend_from_slice(&adts[0]);
    pes1.extend_from_slice(&adts[1]);
    pes1.extend_from_slice(&adts[2][..split_at]);
    let f1 = splitter.push_pes(&pes1, Some(90_000)); // 1.0s => 48000 samples
    assert_eq!(f1.len(), 2);

    // PES 2: second half of frame 2 + frame 3.
    let mut pes2 = Vec::new();
    pes2.extend_from_slice(&adts[2][split_at..]);
    pes2.extend_from_slice(&adts[3]);
    let f2 = splitter.push_pes(&pes2, Some(90_000 + 3 * 1920));
    assert_eq!(f2.len(), 2);

    let all: Vec<_> = f1.into_iter().chain(f2).collect();
    assert_eq!(all.len(), 4);
    assert_eq!(splitter.sample_rate(), sr);
    assert_eq!(splitter.channels(), ch);
    assert_eq!(
        splitter.asc_extradata(),
        rff_format::aac::audio_specific_config(sr, ch).as_slice()
    );
    assert_eq!(splitter.asc_extradata().len(), 2);

    for (i, frame) in all.iter().enumerate() {
        assert_eq!(frame.pts, 48_000 + (i as i64) * 1024);
        assert_eq!(frame.duration, 1024);
        assert_eq!(frame.full_frame, adts[i]);
        assert_eq!(frame.raw_payload(), raw[i].1.as_slice());
    }
}

#[test]
fn test_mp4_with_dummy_video_extract_original_and_asr_wav() {
    let engine = MediaEngine::new();
    let dir = tempdir().unwrap();
    let mp4_path = dir.path().join("muxed.mp4");
    let m4a_path = dir.path().join("extracted.m4a");
    let wav_path = dir.path().join("asr.wav");

    let sr = 48_000u32;
    let ch = 2u16;
    let duration_samples = sr as usize; // 1.0s
    let pcm = sine_f32(440.0, sr, ch, duration_samples);
    let raw_aac = encode_aac_raw(&engine, &pcm, sr, ch);
    let expected_dur = raw_aac.len() as f64 * 1024.0 / f64::from(sr);

    {
        let file = File::create(&mp4_path).unwrap();
        let mut muxer = engine
            .formats
            .open_muxer_seekable("mp4", Box::new(file))
            .unwrap();
        let mut v = Stream::new(0, CodecId::H264);
        v.width = 16;
        v.height = 16;
        v.time_base = Rational::new(1, 25);

        let mut a = Stream::new(1, CodecId::Aac);
        a.sample_rate = sr;
        a.channels = ch;
        a.time_base = Rational::new(1, sr as i32);
        a.extradata = rff_format::aac::audio_specific_config(sr, ch);

        muxer.write_header(&[v, a]).unwrap();
        for pkt in dummy_h264_packets(0) {
            muxer.write_packet(&pkt).unwrap();
        }
        for (pts, data) in &raw_aac {
            let mut pkt = Packet::from_data(1, data.clone());
            pkt.pts = Some(*pts);
            pkt.dts = Some(*pts);
            pkt.duration = 1024;
            pkt.time_base = Rational::new(1, sr as i32);
            pkt.flags.keyframe = true;
            muxer.write_packet(&pkt).unwrap();
        }
        muxer.write_trailer().unwrap();
    }

    let mp4_probe = engine.probe_audio(&mp4_path).unwrap();
    assert_eq!(mp4_probe.audio_streams, 1);
    assert_eq!(mp4_probe.video_streams, 1);
    assert_eq!(mp4_probe.codec, "aac");
    assert_eq!(
        MediaEngine::default_extension(&AudioFormatSpec::Original, &mp4_probe),
        "m4a"
    );

    let orig_report = engine.extract_original(&mp4_path, &m4a_path, false).unwrap();
    assert!(orig_report.stream_copied);
    let m4a_probe = engine.probe_audio(&m4a_path).unwrap();
    assert_eq!(m4a_probe.audio_streams, 1);
    assert_eq!(m4a_probe.video_streams, 0);
    assert_eq!(m4a_probe.codec, "aac");

    let wav_report = engine
        .transcode_audio(&mp4_path, &wav_path, &AudioFormatSpec::AsrWav16kMono)
        .unwrap();
    assert!(!wav_report.stream_copied);
    assert_eq!(wav_report.sample_rate, 16_000);
    assert_eq!(wav_report.channels, 1);
    assert_eq!(wav_report.codec, "pcm");

    let wav_probe = engine.probe_audio(&wav_path).unwrap();
    assert_eq!(wav_probe.sample_rate, 16_000);
    assert_eq!(wav_probe.channels, 1);
    assert_eq!(wav_probe.codec, "pcm");
    let wav_dur = wav_probe.duration_secs.expect("wav duration");
    assert!(
        (wav_dur - expected_dur).abs() < 0.05,
        "wav duration {wav_dur:.4}s vs expected {expected_dur:.4}s"
    );

    let (wsr, wch, samples) = read_wav_s16(&engine, &wav_path);
    assert_eq!((wsr, wch), (16_000, 1));
    let (rms, dom_freq) = analyze_tone(&samples, wsr);
    assert!(rms > 0.1, "expected non-silent audio, got rms={rms:.4}");
    assert!(
        (dom_freq - 440.0).abs() <= 20.0,
        "expected dominant tone near 440 Hz, got {dom_freq:.1} Hz"
    );
}

#[test]
fn test_webm_opus_to_asr_wav_16k_mono() {
    let engine = MediaEngine::new();
    let dir = tempdir().unwrap();
    let webm_path = dir.path().join("source.webm");
    let wav_path = dir.path().join("asr.wav");

    let sr = 48_000u32;
    let ch = 2u16;
    let duration_secs = 0.8;
    let pcm = sine_f32(440.0, sr, ch, (f64::from(sr) * duration_secs) as usize);

    // Encode PCM -> Opus -> WebM via rff-codec-opus + rff-format-mkv.
    let mut enc = engine.codecs.find_encoder(CodecId::Opus).unwrap();
    let mut bytes = Vec::with_capacity(pcm.len() * 4);
    for &s in &pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    enc.send_frame(&Frame::Audio(AudioFrame {
        sample_rate: sr,
        channels: ch,
        format: SampleFormat::F32,
        planes: vec![bytes],
        samples: pcm.len() / ch as usize,
        pts: Some(0),
    }))
    .unwrap();
    enc.flush();

    {
        let file = File::create(&webm_path).unwrap();
        let mut muxer = engine
            .formats
            .open_muxer_seekable("webm", Box::new(file))
            .unwrap();
        let mut stream = Stream::new(0, CodecId::Opus);
        stream.sample_rate = sr;
        stream.channels = ch;
        stream.time_base = Rational::new(1, sr as i32);
        muxer.write_header(&[stream]).unwrap();
        loop {
            match enc.receive_packet() {
                Ok(mut pkt) => {
                    pkt.stream_index = 0;
                    pkt.time_base = Rational::new(1, sr as i32);
                    pkt.duration = 960;
                    muxer.write_packet(&pkt).unwrap();
                }
                Err(RffError::Eof | RffError::Again) => break,
                Err(e) => panic!("opus encode error: {e}"),
            }
        }
        muxer.write_trailer().unwrap();
    }

    let report = engine
        .transcode_audio(&webm_path, &wav_path, &AudioFormatSpec::AsrWav16kMono)
        .unwrap();
    assert_eq!(report.sample_rate, 16_000);
    assert_eq!(report.channels, 1);

    let probe = engine.probe_audio(&wav_path).unwrap();
    assert_eq!(probe.sample_rate, 16_000);
    assert_eq!(probe.channels, 1);
    let dur = probe.duration_secs.expect("wav duration");
    assert!(
        (dur - duration_secs).abs() < 0.05,
        "wav duration {dur:.4}s vs expected {duration_secs:.4}s"
    );

    let (wsr, _, samples) = read_wav_s16(&engine, &wav_path);
    let (rms, dom_freq) = analyze_tone(&samples, wsr);
    assert!(rms > 0.1, "expected non-silent Opus->WAV, got rms={rms:.4}");
    assert!(
        (dom_freq - 440.0).abs() <= 20.0,
        "expected ~440 Hz tone, got {dom_freq:.1} Hz"
    );
}

#[test]
fn test_ts_multiframe_and_cross_pes_adts_probe_extract_and_asr() {
    let engine = MediaEngine::new();
    let dir = tempdir().unwrap();
    let ts_path = dir.path().join("hls_audio.ts");
    let m4a_path = dir.path().join("extracted.m4a");
    let wav_path = dir.path().join("asr.wav");
    let m4a_wav_path = dir.path().join("m4a_decoded.wav");

    let sr = 48_000u32;
    let ch = 2u16;
    let pcm = sine_f32(440.0, sr, ch, sr as usize); // ~1.0s
    let raw_aac = encode_aac_raw(&engine, &pcm, sr, ch);
    let adts_frames = wrap_adts(&raw_aac, sr, ch);
    let total_frames = adts_frames.len();
    assert!(total_frames >= 10, "expected >=10 ADTS frames");
    let expected_dur = total_frames as f64 * 1024.0 / f64::from(sr);

    // Pack ADTS frames into PES packets such that:
    // - Multiple ADTS frames live in single PES packets, AND
    // - At least one ADTS frame is split mid-frame across two consecutive PES packets.
    let mut all_bytes = Vec::new();
    for f in &adts_frames {
        all_bytes.extend_from_slice(f);
    }
    // Choose a PES chunk size that is deliberately NOT aligned to ADTS frame boundaries
    // (~3.5 frames per PES) so every PES holds multiple frames and splits frames across boundaries.
    let avg_frame_len = all_bytes.len() / total_frames;
    let pes_chunk_size = (avg_frame_len * 3 + avg_frame_len / 2).max(128);

    {
        let file = File::create(&ts_path).unwrap();
        let mut muxer = engine
            .formats
            .open_muxer("mpegts", Box::new(file))
            .unwrap();
        let mut stream = Stream::new(0, CodecId::Aac);
        stream.time_base = Rational::new(1, 90_000);
        muxer.write_header(&[stream]).unwrap();

        let mut pes_idx = 0i64;
        for chunk in all_bytes.chunks(pes_chunk_size) {
            let mut pkt = Packet::from_data(0, chunk.to_vec());
            // Approximate 90 kHz PTS advancing by ~3 frames per PES; splitter must keep
            // cross-PES frames intact and maintain monotonic +1024 sample timestamps.
            pkt.pts = Some(pes_idx * 3 * 1920);
            pkt.dts = pkt.pts;
            pkt.time_base = Rational::new(1, 90_000);
            muxer.write_packet(&pkt).unwrap();
            pes_idx += 1;
        }
        muxer.write_trailer().unwrap();
    }

    // (a) probe_audio returns non-zero sample_rate/channels and accurate duration.
    let ts_probe = engine.probe_audio(&ts_path).unwrap();
    assert_eq!(ts_probe.container, "mpegts");
    assert_eq!(ts_probe.codec, "aac");
    assert_eq!(ts_probe.sample_rate, sr);
    assert_eq!(ts_probe.channels, ch);
    let ts_dur = ts_probe.duration_secs.expect("ts duration");
    assert!(
        (ts_dur - expected_dur).abs() < 0.06,
        "ts probe duration {ts_dur:.4}s vs expected {expected_dur:.4}s"
    );

    // (b) extract_original(is_ts=true) produces a valid .m4a with full duration both probed & decoded.
    let m4a_report = engine.extract_original(&ts_path, &m4a_path, true).unwrap();
    assert!(m4a_report.stream_copied);
    let m4a_probe = engine.probe_audio(&m4a_path).unwrap();
    assert_eq!(m4a_probe.container, "mp4");
    assert_eq!(m4a_probe.codec, "aac");
    assert_eq!(m4a_probe.sample_rate, sr);
    assert_eq!(m4a_probe.channels, ch);
    let m4a_dur = m4a_probe.duration_secs.expect("m4a duration");
    assert!(
        (m4a_dur - expected_dur).abs() < 0.06,
        "m4a probed duration {m4a_dur:.4}s vs expected {expected_dur:.4}s"
    );
    // Decode the extracted M4A to WAV to prove every frame is intact and decodable.
    engine
        .transcode_audio(&m4a_path, &m4a_wav_path, &AudioFormatSpec::AsrWav16kMono)
        .unwrap();
    let m4a_dec_dur = engine
        .probe_audio(&m4a_wav_path)
        .unwrap()
        .duration_secs
        .expect("m4a decoded wav duration");
    assert!(
        (m4a_dec_dur - expected_dur).abs() < 0.06,
        "m4a decoded duration {m4a_dec_dur:.4}s vs expected {expected_dur:.4}s"
    );

    // (c) transcode_audio(AsrWav16kMono) directly from TS produces full-duration 16kHz mono WAV.
    let wav_report = engine
        .transcode_audio(&ts_path, &wav_path, &AudioFormatSpec::AsrWav16kMono)
        .unwrap();
    assert_eq!(wav_report.sample_rate, 16_000);
    assert_eq!(wav_report.channels, 1);
    let wav_dur = wav_report.duration_secs.expect("ts->wav duration");
    assert!(
        (wav_dur - expected_dur).abs() < 0.06,
        "ts->wav duration {wav_dur:.4}s vs expected {expected_dur:.4}s"
    );
    let (wsr, _, samples) = read_wav_s16(&engine, &wav_path);
    let (rms, dom_freq) = analyze_tone(&samples, wsr);
    assert!(rms > 0.1, "ts->wav silent: rms={rms:.4}");
    assert!(
        (dom_freq - 440.0).abs() <= 20.0,
        "ts->wav tone expected ~440 Hz, got {dom_freq:.1} Hz"
    );
}

#[test]
fn test_raw_adts_file_probe_extract_and_asr() {
    let engine = MediaEngine::new();
    let dir = tempdir().unwrap();
    let aac_path = dir.path().join("raw.aac");
    let m4a_path = dir.path().join("from_raw.m4a");
    let wav_path = dir.path().join("from_raw.wav");

    let sr = 44_100u32;
    let ch = 1u16;
    let pcm = sine_f32(440.0, sr, ch, (sr as f64 * 0.75) as usize);
    let raw_aac = encode_aac_raw(&engine, &pcm, sr, ch);
    let adts_frames = wrap_adts(&raw_aac, sr, ch);
    let expected_dur = adts_frames.len() as f64 * 1024.0 / f64::from(sr);

    {
        let mut f = File::create(&aac_path).unwrap();
        for frame in &adts_frames {
            f.write_all(frame).unwrap();
        }
    }

    let probe = engine.probe_audio(&aac_path).unwrap();
    assert_eq!(probe.container, "aac");
    assert_eq!(probe.codec, "aac");
    assert_eq!(probe.sample_rate, sr);
    assert_eq!(probe.channels, ch);
    let p_dur = probe.duration_secs.expect("raw adts duration");
    assert!(
        (p_dur - expected_dur).abs() < 0.06,
        "raw adts probe duration {p_dur:.4}s vs expected {expected_dur:.4}s"
    );

    let orig_report = engine.extract_original(&aac_path, &m4a_path, false).unwrap();
    assert!(orig_report.stream_copied);
    let m4a_dur = orig_report.duration_secs.expect("m4a duration");
    assert!(
        (m4a_dur - expected_dur).abs() < 0.06,
        "raw adts -> m4a duration {m4a_dur:.4}s vs expected {expected_dur:.4}s"
    );

    let wav_report = engine
        .transcode_audio(&aac_path, &wav_path, &AudioFormatSpec::AsrWav16kMono)
        .unwrap();
    assert_eq!(wav_report.sample_rate, 16_000);
    assert_eq!(wav_report.channels, 1);
    let wav_dur = wav_report.duration_secs.expect("raw adts -> wav duration");
    assert!(
        (wav_dur - expected_dur).abs() < 0.06,
        "raw adts -> wav duration {wav_dur:.4}s vs expected {expected_dur:.4}s"
    );
}

#[test]
fn test_custom_mp3_and_flac_and_no_audio_error() {
    let engine = MediaEngine::new();
    let dir = tempdir().unwrap();
    let wav_path = dir.path().join("src.wav");
    let mp3_path = dir.path().join("out.mp3");
    let passthrough_path = dir.path().join("copy.wav");
    let video_only_path = dir.path().join("video_only.mp4");

    let sr = 44_100u32;
    let ch = 2u16;
    let pcm = sine_f32(440.0, sr, ch, (sr as f64 * 0.6) as usize);
    write_wav_s16(&engine, &wav_path, &pcm, sr, ch);

    // Single-audio-stream passthrough copies without deleting caller's input.
    let copy_report = engine
        .extract_original(&wav_path, &passthrough_path, false)
        .unwrap();
    assert!(copy_report.stream_copied);
    assert!(wav_path.exists(), "caller input must not be deleted");
    assert!(passthrough_path.exists());

    // Custom MP3 transcode.
    let mp3_spec = AudioFormatSpec::Custom {
        codec: AudioCodec::Mp3,
        container: AudioContainer::Mp3,
        sample_rate: Some(44_100),
        channels: Some(2),
        bitrate_kbps: Some(128),
    };
    let mp3_report = engine.transcode_audio(&wav_path, &mp3_path, &mp3_spec).unwrap();
    assert!(!mp3_report.stream_copied);
    assert_eq!(mp3_report.container, "mp3");
    assert_eq!(mp3_report.codec, "mp3");
    assert_eq!(mp3_report.sample_rate, 44_100);
    assert!(mp3_report.duration_secs.unwrap_or(0.0) > 0.4);

    // Custom FLAC transcode (feature-gated).
    #[cfg(feature = "codec-flac")]
    {
        let flac_path = dir.path().join("out.flac");
        let flac_spec = AudioFormatSpec::Custom {
            codec: AudioCodec::Flac,
            container: AudioContainer::Flac,
            sample_rate: Some(44_100),
            channels: Some(2),
            bitrate_kbps: None,
        };
        let flac_report = engine
            .transcode_audio(&wav_path, &flac_path, &flac_spec)
            .unwrap();
        assert!(!flac_report.stream_copied);
        assert_eq!(flac_report.container, "flac");
        assert_eq!(flac_report.codec, "flac");
        assert_eq!(flac_report.sample_rate, 44_100);
        assert_eq!(flac_report.channels, 2);
        let dur = flac_report.duration_secs.expect("flac duration");
        assert!((dur - 0.6).abs() < 0.05, "flac duration {dur:.4}s vs 0.6s");
    }

    // Video-only MP4 -> NoAudioStream and zero leftover .tmp files.
    {
        let file = File::create(&video_only_path).unwrap();
        let mut muxer = engine
            .formats
            .open_muxer_seekable("mp4", Box::new(file))
            .unwrap();
        let mut v = Stream::new(0, CodecId::H264);
        v.width = 16;
        v.height = 16;
        v.time_base = Rational::new(1, 25);
        muxer.write_header(&[v]).unwrap();
        for pkt in dummy_h264_packets(0) {
            muxer.write_packet(&pkt).unwrap();
        }
        muxer.write_trailer().unwrap();
    }

    let out_dir = dir.path().join("no_audio_out");
    std::fs::create_dir_all(&out_dir).unwrap();
    assert!(matches!(
        engine.probe_audio(&video_only_path),
        Err(VidCliError::NoAudioStream(_))
    ));
    assert!(matches!(
        engine.extract_original(&video_only_path, &out_dir.join("a.m4a"), false),
        Err(VidCliError::NoAudioStream(_))
    ));
    assert!(matches!(
        engine.transcode_audio(
            &video_only_path,
            &out_dir.join("a.wav"),
            &AudioFormatSpec::AsrWav16kMono
        ),
        Err(VidCliError::NoAudioStream(_))
    ));

    let leftover: Vec<_> = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(
        leftover.is_empty(),
        "expected zero leftover files/tmps, found: {leftover:?}"
    );
}

#[test]
fn test_packed_audio_id3_adts_m4a_and_cross_pes_first_frame_pts() {
    let engine = MediaEngine::new();
    let dir = tempdir().unwrap();

    let sr = 48_000u32;
    let ch = 2u16;
    let pcm = sine_f32(440.0, sr, ch, sr as usize / 2); // 0.5s
    let raw_aac = encode_aac_raw(&engine, &pcm, sr, ch);
    let adts_frames = wrap_adts(&raw_aac, sr, ch);
    assert!(adts_frames.len() >= 4);
    let expected_dur = adts_frames.len() as f64 * 1024.0 / f64::from(sr);

    // (a) ID3v2 PRIV header + ADTS frames saved with misleading `.m4a` extension (HLS Packed Audio)
    let id3_body = b"PRIV\x00\x00\x00\x08\x00\x00ts\x00\x00\x00\x00\x00\x00";
    let body_len = id3_body.len();
    let mut packed = vec![
        b'I',
        b'D',
        b'3',
        4,
        0,
        0,
        ((body_len >> 21) & 0x7F) as u8,
        ((body_len >> 14) & 0x7F) as u8,
        ((body_len >> 7) & 0x7F) as u8,
        (body_len & 0x7F) as u8,
    ];
    packed.extend_from_slice(id3_body);
    for f in &adts_frames {
        packed.extend_from_slice(f);
    }
    let packed_path = dir.path().join("hls_packed.m4a");
    std::fs::write(&packed_path, &packed).unwrap();

    let probe = engine.probe_audio(&packed_path).unwrap();
    assert_eq!(probe.container, "aac");
    assert_eq!(probe.codec, "aac");
    assert_eq!(probe.sample_rate, sr);

    let out_m4a = dir.path().join("packed_out.m4a");
    let report = engine
        .extract_original_with_overwrite(&packed_path, &out_m4a, true, false)
        .unwrap();
    assert!(report.stream_copied);
    assert_eq!(report.container, "mp4");
    let dur = report.duration_secs.expect("packed m4a duration");
    assert!(
        (dur - expected_dur).abs() < 0.05,
        "packed m4a duration {dur:.4}s vs {expected_dur:.4}s"
    );

    // (b) overwrite=false must atomically fail with AlreadyExists without clobbering
    let orig_bytes = std::fs::read(&out_m4a).unwrap();
    let err = engine
        .extract_original_with_overwrite(&packed_path, &out_m4a, true, false)
        .unwrap_err();
    assert!(
        matches!(&err, VidCliError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists),
        "expected AlreadyExists, got {err:?}"
    );
    assert_eq!(std::fs::read(&out_m4a).unwrap(), orig_bytes);

    // (c) First ADTS frame split across two PES packets must preserve starting PES PTS (90000 -> 48000)
    let f0 = &adts_frames[0];
    let f1 = &adts_frames[1];
    let split = f0.len() / 2;
    let mut splitter = crate::media::adts::AdtsSplitter::new();
    let out1 = splitter.push_pes(&f0[..split], Some(90_000));
    assert!(out1.is_empty());
    let mut pes2 = f0[split..].to_vec();
    pes2.extend_from_slice(f1);
    let out2 = splitter.push_pes(&pes2, Some(91_920));
    assert_eq!(out2.len(), 2);
    assert_eq!(out2[0].pts, 48_000);
    assert_eq!(out2[1].pts, 49_024);
}

#[test]
fn test_mp3_to_m4a_duration_and_flac_to_m4a_rejected() {
    let engine = MediaEngine::new();
    let dir = tempdir().unwrap();

    let sr = 44_100u32;
    let ch = 2u16;
    let duration_secs = 1.0f64;
    let pcm = sine_f32(440.0, sr, ch, sr as usize);
    let wav_path = dir.path().join("src.wav");
    write_wav_s16(&engine, &wav_path, &pcm, sr, ch);

    // MP3 -> M4A must strip Xing/Info tag frame and write accurate sample PTS (~1.0s, not ~0.77s)
    let m4a_mp3_path = dir.path().join("out_mp3.m4a");
    let mp3_m4a_spec = AudioFormatSpec::Custom {
        codec: AudioCodec::Mp3,
        container: AudioContainer::M4a,
        sample_rate: Some(sr),
        channels: Some(ch),
        bitrate_kbps: Some(128),
    };
    let report = engine
        .transcode_audio(&wav_path, &m4a_mp3_path, &mp3_m4a_spec)
        .unwrap();
    assert_eq!(report.container, "mp4");
    assert_eq!(report.codec, "mp3");
    let dur = report.duration_secs.expect("mp3-in-m4a duration");
    assert!(
        (dur - duration_secs).abs() < 0.08,
        "mp3-in-m4a duration {dur:.4}s vs expected {duration_secs:.4}s"
    );

    // Decode back to WAV to verify playable MP3 frames inside M4A
    let dec_wav = dir.path().join("dec_mp3.wav");
    engine
        .transcode_audio(&m4a_mp3_path, &dec_wav, &AudioFormatSpec::AsrWav16kMono)
        .unwrap();
    let dec_dur = engine
        .probe_audio(&dec_wav)
        .unwrap()
        .duration_secs
        .expect("decoded duration");
    assert!(
        (dec_dur - duration_secs).abs() < 0.08,
        "decoded mp3-in-m4a duration {dec_dur:.4}s vs {duration_secs:.4}s"
    );

    // FLAC -> M4A must be rejected cleanly up-front before creating any output file
    #[cfg(feature = "codec-flac")]
    {
        let flac_m4a = dir.path().join("bad_flac.m4a");
        let bad_spec = AudioFormatSpec::Custom {
            codec: AudioCodec::Flac,
            container: AudioContainer::M4a,
            sample_rate: Some(sr),
            channels: Some(ch),
            bitrate_kbps: None,
        };
        assert!(matches!(
            engine.transcode_audio(&wav_path, &flac_m4a, &bad_spec),
            Err(VidCliError::Media(_))
        ));
        assert!(!flac_m4a.exists());
    }
}
