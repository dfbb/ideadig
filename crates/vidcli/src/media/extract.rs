use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use rff_core::{CodecId, Error as RffError, MediaType, Packet, Rational};
use rff_format::{Muxer, Stream};

use crate::config::AudioTranscodeReport;
use crate::error::{Result, VidCliError};
use crate::media::adts::{AdtsFrame, AdtsSplitter};
use crate::media::{
    commit_temp_file, ensure_parent_dir, rff_err, sibling_temp_path, DetectedFormat, MediaEngine,
    TempFileGuard,
};

pub(crate) fn extract_original(
    engine: &MediaEngine,
    input: &Path,
    output: &Path,
    is_ts: bool,
    overwrite: bool,
) -> Result<AudioTranscodeReport> {
    let detected = match engine.detect_format(input) {
        Ok(fmt) => fmt,
        Err(_) if is_ts => DetectedFormat::Container("mpegts"),
        Err(err) => return Err(err),
    };

    match detected {
        DetectedFormat::RawAdts => remux_raw_adts_to_m4a(engine, input, output, overwrite),
        DetectedFormat::Container("mpegts") => remux_ts_to_m4a(engine, input, output, overwrite),
        DetectedFormat::Container(fmt_name) => {
            extract_container_original(engine, input, output, fmt_name, overwrite)
        }
    }
}

fn extract_container_original(
    engine: &MediaEngine,
    input: &Path,
    output: &Path,
    fmt_name: &'static str,
    overwrite: bool,
) -> Result<AudioTranscodeReport> {
    let file = File::open(input)?;
    let mut demuxer = engine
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
            input.display()
        )));
    };

    // Single-audio-stream non-TS/non-raw-ADTS passthrough: copy to sibling .tmp + atomic rename.
    // Copying (rather than renaming `input`) avoids EXDEV across filesystems and preserves caller input.
    if streams.len() == 1 && audio_streams == 1 && video_streams == 0 {
        drop(demuxer);
        ensure_parent_dir(output)?;
        let mut guard = TempFileGuard::new(sibling_temp_path(output));
        std::fs::copy(input, guard.path())?;
        commit_temp_file(guard.path(), output, overwrite)?;
        guard.defuse();
        return build_report(engine, output, true);
    }

    // Muxed container (MP4/MKV/etc.): discard non-audio tracks and stream-copy audio track to M4A.
    let audio_idx = audio_stream.index;
    let discard: Vec<bool> = streams.iter().map(|s| s.index != audio_idx).collect();
    demuxer.set_discard(&discard);

    let muxer_name = if engine
        .formats
        .by_name("mp4")
        .is_some_and(|f| f.mux_caps.accepts(audio_stream.codec_id))
    {
        "mp4"
    } else {
        "matroska"
    };

    let mut out_stream = audio_stream.clone();
    out_stream.index = 0;
    if out_stream.codec_id == CodecId::Aac
        && out_stream.extradata.is_empty()
        && out_stream.sample_rate > 0
    {
        out_stream.extradata = rff_format::aac::audio_specific_config(
            out_stream.sample_rate,
            out_stream.channels.max(1),
        );
    }

    ensure_parent_dir(output)?;
    let mut guard = TempFileGuard::new(sibling_temp_path(output));
    {
        let out_file = File::create(guard.path())?;
        let mut muxer = engine
            .formats
            .open_muxer_seekable(muxer_name, Box::new(out_file))
            .map_err(rff_err)?;
        if muxer_name == "mp4" {
            muxer.set_option("movflags", "+faststart");
        }
        muxer.write_header(&[out_stream]).map_err(rff_err)?;

        let mut packets_written: u64 = 0;
        loop {
            match demuxer.read_packet() {
                Ok(mut pkt) => {
                    if pkt.stream_index != audio_idx {
                        continue;
                    }
                    pkt.stream_index = 0;
                    muxer.write_packet(&pkt).map_err(rff_err)?;
                    packets_written += 1;
                }
                Err(RffError::Eof) => break,
                Err(e) => return Err(rff_err(e)),
            }
        }
        if packets_written == 0 {
            return Err(VidCliError::NoAudioStream(format!(
                "audio stream in {} contained no packets",
                input.display()
            )));
        }
        muxer.write_trailer().map_err(rff_err)?;
    }

    commit_temp_file(guard.path(), output, overwrite)?;
    guard.defuse();
    build_report(engine, output, true)
}

fn remux_ts_to_m4a(
    engine: &MediaEngine,
    input: &Path,
    output: &Path,
    overwrite: bool,
) -> Result<AudioTranscodeReport> {
    let file = File::open(input)?;
    let mut demuxer = engine
        .formats
        .open_demuxer_seekable("mpegts", Box::new(BufReader::new(file)))
        .map_err(rff_err)?;
    let streams = demuxer.read_header().map_err(rff_err)?;
    let Some(audio_stream) = streams.iter().find(|s| s.media_type == MediaType::Audio) else {
        return Err(VidCliError::NoAudioStream(format!(
            "no audio stream in MPEG-TS {}",
            input.display()
        )));
    };
    let audio_idx = audio_stream.index;
    let codec_id = audio_stream.codec_id;
    let discard: Vec<bool> = streams.iter().map(|s| s.index != audio_idx).collect();
    demuxer.set_discard(&discard);

    ensure_parent_dir(output)?;
    let mut guard = TempFileGuard::new(sibling_temp_path(output));

    if codec_id == CodecId::Aac {
        let mut splitter = AdtsSplitter::new();
        let mut muxer: Option<Box<dyn Muxer>> = None;
        let mut frames_written: u64 = 0;

        loop {
            match demuxer.read_packet() {
                Ok(pkt) => {
                    if pkt.stream_index != audio_idx {
                        continue;
                    }
                    let frames = splitter.push_pes(&pkt.data, pkt.pts);
                    write_adts_frames_to_mp4(
                        engine,
                        guard.path(),
                        &mut muxer,
                        &splitter,
                        &frames,
                        &mut frames_written,
                    )?;
                }
                Err(RffError::Eof) => break,
                Err(e) => return Err(rff_err(e)),
            }
        }

        let Some(mut m) = muxer else {
            return Err(VidCliError::NoAudioStream(format!(
                "no ADTS audio frames in MPEG-TS {}",
                input.display()
            )));
        };
        m.write_trailer().map_err(rff_err)?;
        drop(m);
    } else {
        // Non-AAC audio in TS (e.g., MP3): stream-copy directly into MP4 +faststart.
        let mut out_stream = audio_stream.clone();
        out_stream.index = 0;
        let out_file = File::create(guard.path())?;
        let mut muxer = engine
            .formats
            .open_muxer_seekable("mp4", Box::new(out_file))
            .map_err(rff_err)?;
        muxer.set_option("movflags", "+faststart");
        muxer.write_header(&[out_stream]).map_err(rff_err)?;

        let mut packets_written: u64 = 0;
        loop {
            match demuxer.read_packet() {
                Ok(mut pkt) => {
                    if pkt.stream_index != audio_idx {
                        continue;
                    }
                    pkt.stream_index = 0;
                    muxer.write_packet(&pkt).map_err(rff_err)?;
                    packets_written += 1;
                }
                Err(RffError::Eof) => break,
                Err(e) => return Err(rff_err(e)),
            }
        }
        if packets_written == 0 {
            return Err(VidCliError::NoAudioStream(format!(
                "audio stream in MPEG-TS {} contained no packets",
                input.display()
            )));
        }
        muxer.write_trailer().map_err(rff_err)?;
    }

    commit_temp_file(guard.path(), output, overwrite)?;
    guard.defuse();
    build_report(engine, output, true)
}

fn remux_raw_adts_to_m4a(
    engine: &MediaEngine,
    input: &Path,
    output: &Path,
    overwrite: bool,
) -> Result<AudioTranscodeReport> {
    let mut file = File::open(input)?;
    let mut splitter = AdtsSplitter::new();
    let mut buf = [0u8; 64 * 1024];

    ensure_parent_dir(output)?;
    let mut guard = TempFileGuard::new(sibling_temp_path(output));
    let mut muxer: Option<Box<dyn Muxer>> = None;
    let mut frames_written: u64 = 0;

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let frames = splitter.push_pes(&buf[..n], None);
        write_adts_frames_to_mp4(
            engine,
            guard.path(),
            &mut muxer,
            &splitter,
            &frames,
            &mut frames_written,
        )?;
    }

    let Some(mut m) = muxer else {
        return Err(VidCliError::NoAudioStream(format!(
            "no ADTS frames found in {}",
            input.display()
        )));
    };
    m.write_trailer().map_err(rff_err)?;
    drop(m);

    commit_temp_file(guard.path(), output, overwrite)?;
    guard.defuse();
    build_report(engine, output, true)
}

fn write_adts_frames_to_mp4(
    engine: &MediaEngine,
    tmp_path: &Path,
    muxer: &mut Option<Box<dyn Muxer>>,
    splitter: &AdtsSplitter,
    frames: &[AdtsFrame],
    frames_written: &mut u64,
) -> Result<()> {
    for frame in frames {
        if muxer.is_none() {
            let out_file = File::create(tmp_path)?;
            let mut m = engine
                .formats
                .open_muxer_seekable("mp4", Box::new(out_file))
                .map_err(rff_err)?;
            m.set_option("movflags", "+faststart");
            let mut stream = Stream::new(0, CodecId::Aac);
            stream.sample_rate = frame.sample_rate;
            stream.channels = frame.channels;
            stream.time_base = Rational::new(1, frame.sample_rate.max(1) as i32);
            stream.extradata = splitter.asc_extradata().to_vec();
            m.write_header(&[stream]).map_err(rff_err)?;
            *muxer = Some(m);
        }
        let mut pkt = Packet::from_data(0, frame.raw_payload().to_vec());
        pkt.pts = Some(frame.pts);
        pkt.dts = Some(frame.pts);
        pkt.duration = frame.duration;
        pkt.time_base = Rational::new(1, frame.sample_rate.max(1) as i32);
        pkt.flags.keyframe = true;
        muxer
            .as_mut()
            .expect("muxer initialized above")
            .write_packet(&pkt)
            .map_err(rff_err)?;
        *frames_written += 1;
    }
    Ok(())
}

pub(crate) fn build_report(
    engine: &MediaEngine,
    output: &Path,
    stream_copied: bool,
) -> Result<AudioTranscodeReport> {
    let probe = engine.probe_audio(output)?;
    let file_size = std::fs::metadata(output)?.len();
    Ok(AudioTranscodeReport {
        output_path: output.to_path_buf(),
        container: probe.container,
        codec: probe.codec,
        sample_rate: probe.sample_rate,
        channels: probe.channels,
        duration_secs: probe.duration_secs,
        file_size,
        stream_copied,
    })
}
