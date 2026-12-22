use super::*;
use crate::config::{SubtitleCue, SubtitleFileFormat, SubtitleKind, SubtitleOptions};
use rdlp::info::{Info, Subtitle};
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn test_parse_vtt_srt_ass() {
    let vtt = "\u{feff}WEBVTT\n\n00:00:01.000 --> 00:00:03.500 align:start position:0%\nHello <00:00:01.500><c>world</c> &amp; <i>friends</i>\n";
    let vtt_cues = parse_subtitle_content(vtt, Some("vtt")).unwrap();
    assert_eq!(
        vtt_cues,
        vec![SubtitleCue {
            start_ms: 1_000,
            end_ms: 3_500,
            text: "Hello world & friends".into(),
        }]
    );

    let srt = "1\r\n00:00:00,500 --> 00:00:02,000\r\n<b>Line one</b>\r\nLine two\r\n";
    let srt_cues = parse_subtitle_content(srt, Some("srt")).unwrap();
    assert_eq!(
        srt_cues,
        vec![SubtitleCue {
            start_ms: 500,
            end_ms: 2_000,
            text: "Line one\nLine two".into(),
        }]
    );

    let ass = "\
[Script Info]
Title: Sample

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:01.50,0:00:04.25,Default,,0,0,0,,{\\an8\\i1}Top{\\i0} line, ok\\Nsecond line
";
    let ass_cues = parse_subtitle_content(ass, Some("ass")).unwrap();
    assert_eq!(
        ass_cues,
        vec![SubtitleCue {
            start_ms: 1_500,
            end_ms: 4_250,
            text: "Top line, ok\nsecond line".into(),
        }]
    );
}

#[test]
fn test_parse_youtube_json3_bilibili_and_douyin_json() {
    let yt_json3 = r#"{
        "events": [
            { "tStartMs": 1200, "dDurationMs": 2300, "segs": [{"utf8": "Hello "}, {"utf8": "YouTube"}] },
            { "tStartMs": 4000, "dDurationMs": 500, "segs": [{"utf8": "\n"}] }
        ]
    }"#;
    let yt_cues = parse_subtitle_content(yt_json3, Some("json3")).unwrap();
    assert_eq!(
        yt_cues,
        vec![SubtitleCue {
            start_ms: 1_200,
            end_ms: 3_500,
            text: "Hello YouTube".into(),
        }]
    );

    let bili_json = r#"{
        "body": [
            { "from": 1.5, "to": 3.25, "content": "你好" },
            { "from": 5.0, "to": 2.0, "content": "invalid reversed range" }
        ]
    }"#;
    let bili_cues = parse_subtitle_content(bili_json, Some("json")).unwrap();
    assert_eq!(
        bili_cues,
        vec![SubtitleCue {
            start_ms: 1_500,
            end_ms: 3_250,
            text: "你好".into(),
        }]
    );

    let douyin_json = r#"{
        "utterances": [
            { "start_time": 500, "end_time": 1800, "text": "大家好" },
            { "start_time": 3000, "end_time": 2000, "text": "bad" }
        ]
    }"#;
    let douyin_cues = parse_subtitle_content(douyin_json, Some("json")).unwrap();
    assert_eq!(
        douyin_cues,
        vec![SubtitleCue {
            start_ms: 500,
            end_ms: 1_800,
            text: "大家好".into(),
        }]
    );
}

#[test]
fn test_rolling_caption_dedup_plain_text() {
    let cues = vec![
        SubtitleCue {
            start_ms: 0,
            end_ms: 1_000,
            text: "hello <c>world</c>".into(),
        },
        SubtitleCue {
            start_ms: 1_000,
            end_ms: 2_000,
            text: "hello world\nhow are you".into(),
        },
        SubtitleCue {
            start_ms: 2_000,
            end_ms: 3_000,
            text: "how are you\ntoday".into(),
        },
    ];
    assert_eq!(cues_to_plain_text(&cues), "hello world\nhow are you\ntoday");
    assert_eq!(normalize::strip_tags("  <c>a &lt; b</c>  "), "a < b");
    assert_eq!(normalize::strip_tags("x < y"), "x < y");
}

#[test]
fn test_language_selection_manual_vs_auto_and_format_export() {
    let mut info = Info::default();
    info.subtitles.insert(
        "zh-Hans".into(),
        vec![
            Subtitle {
                url: "https://example.com/zh.srt".into(),
                ext: Some("srt".into()),
                name: Some("Chinese (Simplified)".into()),
            },
            Subtitle {
                url: "https://example.com/zh.json3".into(),
                ext: Some("json3".into()),
                name: Some("Chinese (Simplified)".into()),
            },
        ],
    );
    info.automatic_captions.insert(
        "ai-zh".into(),
        vec![Subtitle {
            url: "https://example.com/ai-zh.vtt".into(),
            ext: Some("vtt".into()),
            name: Some("AI Chinese".into()),
        }],
    );

    // prefer_manual = true picks manual zh-Hans and prefers json3 over srt
    let opts_manual = SubtitleOptions {
        languages: vec!["zh".into()],
        include_auto_captions: true,
        prefer_manual: true,
        all_matching_tracks: false,
        fallback_any_language: false,
        save_format: None,
        output_dir: None,
    };
    let sel = select_subtitle_candidates(&info, &opts_manual);
    assert_eq!(sel.len(), 1);
    assert_eq!(sel[0].language, "zh-Hans");
    assert_eq!(sel[0].kind, SubtitleKind::Manual);
    assert_eq!(sel[0].ext.as_deref(), Some("json3"));

    // all_matching_tracks = true returns both manual zh-Hans and auto ai-zh
    let opts_all = SubtitleOptions {
        all_matching_tracks: true,
        ..opts_manual.clone()
    };
    let sel_all = select_subtitle_candidates(&info, &opts_all);
    assert_eq!(sel_all.len(), 2);
    assert_eq!(sel_all[0].language, "zh-Hans");
    assert_eq!(sel_all[1].language, "ai-zh");
    assert_eq!(sel_all[1].kind, SubtitleKind::AutoGenerated);

    // include_auto_captions = false excludes auto-generated captions
    let mut auto_only_info = Info::default();
    auto_only_info.automatic_captions = info.automatic_captions.clone();
    let opts_no_auto = SubtitleOptions {
        languages: vec!["zh".into()],
        include_auto_captions: false,
        prefer_manual: true,
        all_matching_tracks: true,
        fallback_any_language: false,
        save_format: None,
        output_dir: None,
    };
    assert!(select_subtitle_candidates(&auto_only_info, &opts_no_auto).is_empty());

    // SRT & WebVTT export format verification
    let cues = vec![SubtitleCue {
        start_ms: 1_500,
        end_ms: 3_250,
        text: "你好".into(),
    }];
    let srt = format_cues(&cues, SubtitleFileFormat::Srt);
    assert!(srt.starts_with("1\n00:00:01,500 --> 00:00:03,250\n你好\n"));

    let vtt = format_cues(&cues, SubtitleFileFormat::WebVtt);
    assert!(vtt.starts_with("WEBVTT\n\n00:00:01.500 --> 00:00:03.250\n你好\n"));
}

#[tokio::test]
async fn test_hls_subtitle_playlist_fetches_vtt_segments() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req.to_ascii_lowercase().contains("x-test-header: vidcli"),
                "expected info.http_headers to be forwarded, got: {req}"
            );
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");

            let (status, ctype, body) = match path {
                "/subs/playlist.m3u8" => (
                    "200 OK",
                    "application/vnd.apple.mpegurl",
                    "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:2.0,\nseg1.vtt\n#EXTINF:2.0,\nseg2.vtt\n#EXT-X-ENDLIST\n",
                ),
                "/subs/seg1.vtt" => (
                    "200 OK",
                    "text/vtt",
                    "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nFirst segment\n",
                ),
                "/subs/seg2.vtt" => (
                    "200 OK",
                    "text/vtt",
                    "WEBVTT\n\n00:00:02.000 --> 00:00:04.000\nSecond segment\n",
                ),
                _ => ("404 Not Found", "text/plain", "not found"),
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let mut info = Info::default();
    info.http_headers = BTreeMap::from([("X-Test-Header".into(), "vidcli".into())]);
    info.subtitles.insert(
        "en".into(),
        vec![Subtitle {
            url: format!("http://{addr}/subs/playlist.m3u8"),
            ext: Some("m3u8".into()),
            name: Some("English".into()),
        }],
    );

    let client = rdlp::Client::new(rdlp::Options {
        ytdlp_fallback: false,
        quiet: true,
        ..Default::default()
    })
    .unwrap();

    let tmp_dir = tempfile::tempdir().unwrap();
    let opts = SubtitleOptions {
        languages: vec!["en".into()],
        include_auto_captions: true,
        prefer_manual: true,
        all_matching_tracks: false,
        fallback_any_language: false,
        save_format: Some(SubtitleFileFormat::Srt),
        output_dir: None,
    };

    let tracks = fetch_subtitles_from_info(&client, &info, &opts, Some(tmp_dir.path()), "clip")
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(tracks.len(), 1);
    let track = &tracks[0];
    assert_eq!(track.language, "en");
    assert_eq!(track.kind, SubtitleKind::Manual);
    assert_eq!(track.cues.len(), 2);
    assert_eq!(track.cues[0].text, "First segment");
    assert_eq!(track.cues[1].text, "Second segment");
    assert_eq!(track.plain_text, "First segment\nSecond segment");

    let saved = track.saved_path.as_ref().expect("expected saved_path");
    assert_eq!(saved, &tmp_dir.path().join("clip.en.srt"));
    let saved_text = std::fs::read_to_string(saved).unwrap();
    assert!(saved_text.contains("00:00:00,000 --> 00:00:02,000\nFirst segment"));
    assert!(saved_text.contains("00:00:02,000 --> 00:00:04,000\nSecond segment"));

    // Verify no leftover .tmp files
    let entries: Vec<_> = std::fs::read_dir(tmp_dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["clip.en.srt"]);
}

#[tokio::test]
async fn test_same_lang_disambiguation_empty_filter_and_hls_timestamp_map() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        for _ in 0..6 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");

            let (status, ctype, body) = match path {
                "/manual.vtt" => (
                    "200 OK",
                    "text/vtt",
                    "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nManual line\n",
                ),
                "/auto.vtt" => (
                    "200 OK",
                    "text/vtt",
                    "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nAuto line\n",
                ),
                "/empty.vtt" => ("200 OK", "text/vtt", "WEBVTT\n\n"),
                "/hls/pl.m3u8" => (
                    "200 OK",
                    "application/vnd.apple.mpegurl",
                    "#EXTM3U\n#EXTINF:4.0,\ns1.vtt\n#EXTINF:4.0,\ns2.vtt\n#EXT-X-ENDLIST\n",
                ),
                "/hls/s1.vtt" => (
                    "200 OK",
                    "text/vtt",
                    "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:90000\n\n00:00:00.000 --> 00:00:02.000\nPart one\n",
                ),
                "/hls/s2.vtt" => (
                    "200 OK",
                    "text/vtt",
                    "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:450000,LOCAL:00:00:00.000\n\n00:00:00.000 --> 00:00:02.000\nPart two\n",
                ),
                _ => ("404 Not Found", "text/plain", "not found"),
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let client = rdlp::Client::new(rdlp::Options {
        ytdlp_fallback: false,
        quiet: true,
        ..Default::default()
    })
    .unwrap();

    // (a) Same-language manual + auto tracks get distinct filenames
    let mut info = Info::default();
    info.subtitles.insert(
        "en".into(),
        vec![Subtitle {
            url: format!("http://{addr}/manual.vtt"),
            ext: Some("vtt".into()),
            name: None,
        }],
    );
    info.automatic_captions.insert(
        "en".into(),
        vec![Subtitle {
            url: format!("http://{addr}/auto.vtt"),
            ext: Some("vtt".into()),
            name: None,
        }],
    );
    let tmp_dir = tempfile::tempdir().unwrap();
    let opts = SubtitleOptions {
        languages: vec!["en".into()],
        include_auto_captions: true,
        prefer_manual: true,
        all_matching_tracks: true,
        fallback_any_language: false,
        save_format: Some(SubtitleFileFormat::Srt),
        output_dir: None,
    };
    let tracks = fetch_subtitles_from_info(&client, &info, &opts, Some(tmp_dir.path()), "clip")
        .await
        .unwrap();
    assert_eq!(tracks.len(), 2);
    let p0 = tracks[0].saved_path.as_ref().unwrap();
    let p1 = tracks[1].saved_path.as_ref().unwrap();
    assert_eq!(p0, &tmp_dir.path().join("clip.en.manual.srt"));
    assert_eq!(p1, &tmp_dir.path().join("clip.en.auto.srt"));
    assert!(std::fs::read_to_string(p0).unwrap().contains("Manual line"));
    assert!(std::fs::read_to_string(p1).unwrap().contains("Auto line"));

    // (b) Empty subtitle track is dropped (never saved or returned)
    let mut empty_info = Info::default();
    empty_info.subtitles.insert(
        "en".into(),
        vec![Subtitle {
            url: format!("http://{addr}/empty.vtt"),
            ext: Some("vtt".into()),
            name: None,
        }],
    );
    let empty_dir = tempfile::tempdir().unwrap();
    let empty_tracks =
        fetch_subtitles_from_info(&client, &empty_info, &opts, Some(empty_dir.path()), "empty")
            .await
            .unwrap();
    assert!(empty_tracks.is_empty());
    assert_eq!(std::fs::read_dir(empty_dir.path()).unwrap().count(), 0);

    // (c) HLS WebVTT segments with distinct X-TIMESTAMP-MAP shift monotonically
    let mut hls_info = Info::default();
    hls_info.subtitles.insert(
        "en".into(),
        vec![Subtitle {
            url: format!("http://{addr}/hls/pl.m3u8"),
            ext: Some("m3u8".into()),
            name: None,
        }],
    );
    let hls_tracks = fetch_subtitles_from_info(
        &client,
        &hls_info,
        &SubtitleOptions::default(),
        None,
        "hls",
    )
    .await
    .unwrap();
    server.await.unwrap();
    assert_eq!(hls_tracks.len(), 1);
    assert_eq!(hls_tracks[0].cues.len(), 2);
    assert_eq!(hls_tracks[0].cues[0].start_ms, 1_000);
    assert_eq!(hls_tracks[0].cues[0].end_ms, 3_000);
    assert_eq!(hls_tracks[0].cues[1].start_ms, 5_000);
    assert_eq!(hls_tracks[0].cues[1].end_ms, 7_000);
}

#[test]
fn test_select_subtitle_candidates_five_tier_priority() {
    let sub = |url: &str| {
        vec![Subtitle {
            url: url.into(),
            ext: Some("vtt".into()),
            name: None,
        }]
    };

    // Case 1: Foreign manual fan subtitles (`fr`) vs English auto-captions (`a.en`).
    // Auto English (tier 3) MUST beat manual French fallback (tier 4).
    let mut fr_vs_auto_en = Info::default();
    fr_vs_auto_en
        .subtitles
        .insert("fr".into(), sub("https://example.com/fr.vtt"));
    fr_vs_auto_en
        .automatic_captions
        .insert("a.en".into(), sub("https://example.com/a.en.vtt"));

    let opts = SubtitleOptions {
        languages: vec!["zh".into(), "en".into()],
        include_auto_captions: true,
        prefer_manual: true,
        all_matching_tracks: false,
        fallback_any_language: true,
        save_format: None,
        output_dir: None,
    };
    let best = select_subtitle_candidates(&fr_vs_auto_en, &opts);
    assert_eq!(best.len(), 1);
    assert_eq!(best[0].language, "a.en");
    assert_eq!(best[0].kind, SubtitleKind::AutoGenerated);

    // Case 2: Full 6-slot ranking across all 5 tiers:
    // manual zh* > manual en* > auto zh* > auto en* > manual fallback > auto fallback.
    let mut full_info = Info::default();
    full_info
        .subtitles
        .insert("fr".into(), sub("https://example.com/fr.vtt"));
    full_info
        .subtitles
        .insert("en".into(), sub("https://example.com/en.vtt"));
    full_info
        .subtitles
        .insert("zh-Hans".into(), sub("https://example.com/zh-hans.vtt"));
    full_info
        .automatic_captions
        .insert("ja".into(), sub("https://example.com/ja.vtt"));
    full_info
        .automatic_captions
        .insert("a.en".into(), sub("https://example.com/a.en.vtt"));
    full_info
        .automatic_captions
        .insert("ai-zh".into(), sub("https://example.com/ai-zh.vtt"));

    let opts_all = SubtitleOptions {
        all_matching_tracks: true,
        ..opts.clone()
    };
    let ranked = select_subtitle_candidates(&full_info, &opts_all);
    let summary: Vec<(&str, SubtitleKind)> = ranked
        .iter()
        .map(|s| (s.language.as_str(), s.kind))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("zh-Hans", SubtitleKind::Manual),
            ("en", SubtitleKind::Manual),
            ("ai-zh", SubtitleKind::AutoGenerated),
            ("a.en", SubtitleKind::AutoGenerated),
            ("fr", SubtitleKind::Manual),
            ("ja", SubtitleKind::AutoGenerated),
        ]
    );

    // Case 3: Neither zh nor en exists -> ja returned at fallback tier when enabled, empty when disabled.
    let mut ja_only = Info::default();
    ja_only
        .subtitles
        .insert("ja".into(), sub("https://example.com/ja-manual.vtt"));
    ja_only
        .automatic_captions
        .insert("ko".into(), sub("https://example.com/ko-auto.vtt"));

    let fallback_sel = select_subtitle_candidates(&ja_only, &opts);
    assert_eq!(fallback_sel.len(), 1);
    assert_eq!(fallback_sel[0].language, "ja");
    assert_eq!(fallback_sel[0].kind, SubtitleKind::Manual);

    let strict_opts = SubtitleOptions {
        fallback_any_language: false,
        ..opts
    };
    assert!(select_subtitle_candidates(&ja_only, &strict_opts).is_empty());
}
