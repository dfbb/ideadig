use crate::config::{SubtitleCue, SubtitleFileFormat};

/// Strip WebVTT/HTML `<...>` tags, decode common HTML entities, and normalize line whitespace.
pub fn strip_tags(input: &str) -> String {
    let mut no_tags = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            let mut look = chars.clone();
            let mut closed = false;
            for nc in look.by_ref() {
                if nc == '>' {
                    closed = true;
                    break;
                }
                if nc == '<' || nc == '\n' {
                    break;
                }
            }
            if closed {
                for nc in chars.by_ref() {
                    if nc == '>' {
                        break;
                    }
                }
                continue;
            }
        }
        no_tags.push(c);
    }

    let decoded = decode_html_entities(&no_tags);
    let normalized = decoded.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Convert subtitle cues into clean plain text with line-level suffix/prefix
/// rolling-caption deduplication across consecutive cues.
pub fn cues_to_plain_text(cues: &[SubtitleCue]) -> String {
    let mut emitted: Vec<String> = Vec::new();

    for cue in cues {
        let raw = if cue.text.contains("{\\") {
            rff_subtitle::clean_ass_text(&cue.text)
        } else {
            cue.text.clone()
        };
        let cleaned = strip_tags(&raw);
        if cleaned.is_empty() {
            continue;
        }
        let lines: Vec<String> = cleaned
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        if lines.is_empty() {
            continue;
        }

        let max_overlap = emitted.len().min(lines.len());
        let mut overlap = 0;
        for k in (1..=max_overlap).rev() {
            if emitted[emitted.len() - k..] == lines[..k] {
                overlap = k;
                break;
            }
        }

        emitted.extend(lines.into_iter().skip(overlap));
    }

    emitted.join("\n")
}

/// Export subtitle cues in SRT, WebVTT, or deduplicated PlainText format.
pub fn format_cues(cues: &[SubtitleCue], fmt: SubtitleFileFormat) -> String {
    match fmt {
        SubtitleFileFormat::PlainText => cues_to_plain_text(cues),
        SubtitleFileFormat::Srt => {
            let mut out = String::new();
            for (idx, cue) in cues.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                let start = rff_subtitle::format_timestamp(cue.start_ms as i64, ',');
                let end = rff_subtitle::format_timestamp(cue.end_ms as i64, ',');
                out.push_str(&format!("{}\n{} --> {}\n{}\n", idx + 1, start, end, cue.text));
            }
            out
        }
        SubtitleFileFormat::WebVtt => {
            let mut out = String::from("WEBVTT\n");
            for cue in cues {
                let start = rff_subtitle::format_timestamp(cue.start_ms as i64, '.');
                let end = rff_subtitle::format_timestamp(cue.end_ms as i64, '.');
                out.push_str(&format!("\n{} --> {}\n{}\n", start, end, cue.text));
            }
            out
        }
    }
}
