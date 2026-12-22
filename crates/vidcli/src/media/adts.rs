use rff_codec_aac::{is_adts, parse_adts};
use rff_format::aac::audio_specific_config;

/// One complete ADTS frame split out of an MPEG-TS PES stream or raw `.aac` bitstream.
#[derive(Debug, Clone)]
pub(crate) struct AdtsFrame {
    /// Complete ADTS frame bytes (7- or 9-byte ADTS header + raw AAC payload),
    /// ready to pass to `AacDecoder::send_packet`.
    pub full_frame: Vec<u8>,
    /// Byte offset inside `full_frame` where the raw AAC payload begins.
    pub raw_payload_offset: usize,
    pub sample_rate: u32,
    pub channels: u16,
    /// Monotonic presentation timestamp in `1 / sample_rate` sample units.
    pub pts: i64,
    /// Duration in `1 / sample_rate` sample units (1024 for AAC-LC).
    pub duration: i64,
}

impl AdtsFrame {
    /// Raw AAC access unit bytes (ADTS header stripped), ready for MP4 stream-copy.
    pub fn raw_payload(&self) -> &[u8] {
        &self.full_frame[self.raw_payload_offset..]
    }
}

/// Streaming ADTS frame splitter shared by Path A (`extract_original`),
/// Path B (`transcode_audio`), and `probe_audio`.
///
/// Carries residual bytes across PES/chunk boundaries, locates `0xFFF` syncwords,
/// parses headers via `rff_codec_aac::parse_adts`, computes the 2-byte
/// `AudioSpecificConfig` extradata, and tracks monotonic `+1024`-sample PTS in
/// `1 / sample_rate` from PES 90 kHz timestamps.
#[derive(Debug, Default)]
pub(crate) struct AdtsSplitter {
    buf: Vec<u8>,
    sample_rate: u32,
    channels: u16,
    asc: Vec<u8>,
    next_pts: Option<i64>,
    /// Starting PES 90 kHz PTS of an incomplete ADTS frame buffered across PES packets.
    pending_pts_90k: Option<i64>,
}

/// If `buf` begins with a valid 10-byte ID3v2 header, returns the total tag byte length
/// (header + synchsafe body + optional 10-byte footer).
pub(crate) fn id3v2_tag_len(buf: &[u8]) -> Option<usize> {
    if buf.len() < 10 || &buf[0..3] != b"ID3" || buf[3] == 0xFF || buf[4] == 0xFF {
        return None;
    }
    if buf[6..10].iter().any(|&b| b >= 0x80) {
        return None;
    }
    let body_len = ((buf[6] as usize) << 21)
        | ((buf[7] as usize) << 14)
        | ((buf[8] as usize) << 7)
        | (buf[9] as usize);
    let footer_len = if buf[5] & 0x10 != 0 { 10 } else { 0 };
    10usize.checked_add(body_len)?.checked_add(footer_len)
}

impl AdtsSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn asc_extradata(&self) -> &[u8] {
        &self.asc
    }

    /// Feed one PES payload (or raw ADTS chunk) with its optional 90 kHz PES PTS.
    /// Returns every complete ADTS frame parsed from `residual + data`.
    pub fn push_pes(&mut self, data: &[u8], pes_pts_90k: Option<i64>) -> Vec<AdtsFrame> {
        let prev_len = self.buf.len();
        self.buf.extend_from_slice(data);

        let mut out = Vec::new();
        let mut pos = 0usize;
        let mut used_pes_pts = false;

        while pos < self.buf.len() {
            // Skip HLS Packed Audio ID3v2 PRIV timestamp tags between/before ADTS segments.
            if self.buf.len() - pos >= 3 && &self.buf[pos..pos + 3] == b"ID3" {
                if self.buf.len() - pos < 10 {
                    break;
                }
                if let Some(tag_len) = id3v2_tag_len(&self.buf[pos..]) {
                    if pos + tag_len > self.buf.len() {
                        break;
                    }
                    pos += tag_len;
                    continue;
                }
            }

            // Scan for ADTS syncword (0xFFFx with layer == 00).
            if self.buf.len() - pos < 2 {
                // Keep a trailing 0xFF in case the second sync byte arrives in the next PES.
                if self.buf[pos] != 0xFF {
                    pos = self.buf.len();
                }
                break;
            }
            if !is_adts(&self.buf[pos..]) {
                pos += 1;
                continue;
            }
            if self.buf.len() - pos < 7 {
                // Need more bytes to read the 7-byte fixed ADTS header.
                break;
            }
            let Ok(hdr) = parse_adts(&self.buf[pos..]) else {
                pos += 1;
                continue;
            };
            if hdr.frame_length < hdr.header_len {
                pos += 1;
                continue;
            }
            if pos + hdr.frame_length > self.buf.len() {
                // Frame spans into the next PES/chunk; keep from `pos` onward.
                break;
            }

            let channels = hdr.channels.max(1);
            if self.sample_rate == 0 {
                self.sample_rate = hdr.sample_rate;
                self.channels = channels;
                self.asc = audio_specific_config(hdr.sample_rate, channels);
            }

            let frame_pes_pts = if pos >= prev_len {
                self.pending_pts_90k = None;
                if !used_pes_pts {
                    used_pes_pts = true;
                    pes_pts_90k
                } else {
                    None
                }
            } else {
                self.pending_pts_90k.take()
            };
            let pts = self.assign_pts(frame_pes_pts);
            let full_frame = self.buf[pos..pos + hdr.frame_length].to_vec();
            out.push(AdtsFrame {
                full_frame,
                raw_payload_offset: hdr.header_len,
                sample_rate: hdr.sample_rate,
                channels,
                pts,
                duration: 1024,
            });
            pos += hdr.frame_length;
        }

        if pos > 0 {
            self.buf.drain(..pos);
        }
        if self.buf.is_empty() {
            self.pending_pts_90k = None;
        } else if pos >= prev_len {
            // Residual bytes begin inside the newly appended PES.
            self.pending_pts_90k = if !used_pes_pts { pes_pts_90k } else { None };
        }
        out
    }

    fn assign_pts(&mut self, pes_pts_90k: Option<i64>) -> i64 {
        let pes_sample_pts = pes_pts_90k.map(|p90| scale_90k_to_samples(p90, self.sample_rate));

        let pts = match (self.next_pts, pes_sample_pts) {
            (None, Some(s)) => s,
            (None, None) => 0,
            (Some(expected), Some(s)) if s > expected + 1024 => s,
            (Some(expected), _) => expected,
        };
        self.next_pts = Some(pts + 1024);
        pts
    }
}

fn scale_90k_to_samples(pts_90k: i64, sample_rate: u32) -> i64 {
    ((i128::from(pts_90k) * i128::from(sample_rate) + 45_000) / 90_000) as i64
}
