use super::*;
use crate::config::{Platform, SubtitleKind};
use crate::error::VidCliError;
use rdlp::download::DownloadOptions;
use rdlp::info::{Extracted, Format, Info};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn fmt(id: &str, url: &str, ext: &str, vcodec: &str, acodec: &str) -> Format {
    Format {
        format_id: id.into(),
        url: url.into(),
        ext: Some(ext.into()),
        vcodec: Some(vcodec.into()),
        acodec: Some(acodec.into()),
        ..Default::default()
    }
}

async fn spawn_mock_http<F>(handler: F) -> SocketAddr
where
    F: Fn(&str) -> (u16, Vec<(String, String)>, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let target = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, headers, body) = h(target);
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    404 => "Not Found",
                    _ => "Error",
                };
                let mut resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
            });
        }
    });
    addr
}

#[test]
fn test_platform_routing_5_sites_and_rejects_others() {
    let cases = [
        ("https://www.youtube.com/watch?v=dQw4w9WgXcQ", Platform::YouTube),
        ("https://youtu.be/dQw4w9WgXcQ", Platform::YouTube),
        ("https://www.youtube.com/shorts/abc12345678", Platform::YouTube),
        ("https://www.bilibili.com/video/BV1xx411c7mD?p=2", Platform::Bilibili),
        ("https://b23.tv/abcXYZ", Platform::Bilibili),
        ("https://www.douyin.com/video/7123456789012345678", Platform::Douyin),
        ("https://v.douyin.com/iRNBho6u/", Platform::Douyin),
        ("https://www.xiaohongshu.com/explore/6411cf99000000001300b6d9", Platform::XiaoHongShu),
        ("https://xhslink.com/a/AbCdEf", Platform::XiaoHongShu),
        ("https://x.com/user/status/1234567890", Platform::Twitter),
        ("https://twitter.com/user/status/1234567890", Platform::Twitter),
    ];
    for (url, expected) in cases {
        assert_eq!(detect_platform(url).unwrap(), expected, "url: {url}");
    }

    assert!(matches!(
        detect_platform("https://vimeo.com/123456"),
        Err(VidCliError::UnsupportedSite(_))
    ));
    assert!(matches!(
        detect_platform("https://www.tiktok.com/@user/video/123456"),
        Err(VidCliError::UnsupportedSite(_))
    ));
    assert!(matches!(
        detect_platform("not a url at all"),
        Err(VidCliError::InvalidUrl(_))
    ));
    assert!(matches!(
        detect_platform("ftp://youtube.com/watch?v=dQw4w9WgXcQ"),
        Err(VidCliError::InvalidUrl(_))
    ));

    assert!(!supports_cookie_retry(Platform::YouTube));
    for p in [
        Platform::Bilibili,
        Platform::Douyin,
        Platform::XiaoHongShu,
        Platform::Twitter,
    ] {
        assert!(supports_cookie_retry(p));
        assert!(!cookie_domains(p).is_empty());
    }
    assert_eq!(cookie_domains(Platform::YouTube), &["youtube.com", "google.com"]);
}

#[test]
fn test_douyin_candidate_ordering_and_exclusions() {
    let mut music = fmt("bgm", "https://cdn.example/track-music-1.mp3", "mp3", "none", "mp3");
    music.format_note = Some("Music track".into());
    music.filesize = Some(1_000_000);

    let mut bytevc2 = fmt("vvc", "https://cdn.example/vvc.mp4", "mp4", "bytevc2", "aac");
    bytevc2.filesize = Some(2_000_000);

    let mut video_only_url = fmt(
        "hvc1_vo",
        "https://cdn.example/path/media-video-hvc1/stream.mp4",
        "mp4",
        "h265",
        "aac",
    );
    video_only_url.filesize = Some(3_000_000);

    let mut mp4_1080 = fmt("1080p", "https://cdn.example/1080p.mp4", "mp4", "h264", "aac");
    mp4_1080.filesize = Some(20_000_000);
    mp4_1080.height = Some(1080);

    let mut mp4_540 = fmt("540p", "https://cdn.example/540p.mp4", "mp4", "h264", "aac");
    mp4_540.filesize = Some(5_000_000);
    mp4_540.height = Some(540);

    let info = Info {
        id: "712345".into(),
        title: "Douyin clip".into(),
        formats: vec![music, bytevc2, video_only_url, mp4_1080, mp4_540],
        ..Default::default()
    };

    let selected = select_audio_candidates(Platform::Douyin, &info).unwrap();
    let ids: Vec<&str> = selected.iter().map(|f| f.format_id.as_str()).collect();
    assert_eq!(ids, vec!["540p", "1080p"]);
}

#[test]
fn test_youtube_twitter_xhs_audio_first_selection() {
    // YouTube: skip DAMAGED, prefer best audio-only, fallback smallest muxed
    let mut yt_damaged = fmt("251", "https://yt/251", "webm", "none", "opus");
    yt_damaged.abr = Some(160.0);
    yt_damaged.tbr = Some(160.0);
    yt_damaged.format_note = Some("medium, DAMAGED".into());

    let mut yt_audio_good = fmt("140", "https://yt/140", "m4a", "none", "mp4a.40.2");
    yt_audio_good.abr = Some(128.0);
    yt_audio_good.tbr = Some(128.0);

    let mut yt_mux_720 = fmt("22", "https://yt/22", "mp4", "avc1", "mp4a");
    yt_mux_720.filesize = Some(30_000_000);

    let mut yt_mux_360 = fmt("18", "https://yt/18", "mp4", "avc1", "mp4a");
    yt_mux_360.filesize = Some(8_000_000);

    let yt_info = Info {
        id: "yt1".into(),
        formats: vec![yt_damaged, yt_audio_good, yt_mux_720.clone(), yt_mux_360.clone()],
        ..Default::default()
    };
    let yt_ids: Vec<String> = select_audio_candidates(Platform::YouTube, &yt_info)
        .unwrap()
        .into_iter()
        .map(|f| f.format_id)
        .collect();
    assert_eq!(yt_ids, vec!["140", "18", "22"]);

    // YouTube fallback when only muxed formats exist
    let yt_mux_only = Info {
        id: "yt2".into(),
        formats: vec![yt_mux_720, yt_mux_360],
        ..Default::default()
    };
    let yt_mux_ids: Vec<String> = select_audio_candidates(Platform::YouTube, &yt_mux_only)
        .unwrap()
        .into_iter()
        .map(|f| f.format_id)
        .collect();
    assert_eq!(yt_mux_ids, vec!["18", "22"]);

    // Twitter: prefer HLS audio-only, fallback smallest MP4
    let mut tw_hls_audio = fmt("hls-audio-128000-Audio", "https://tw/a.m3u8", "mp4", "none", "mp4a");
    tw_hls_audio.protocol = Some("m3u8_native".into());
    tw_hls_audio.tbr = Some(128.0);

    let mut tw_mp4_hi = fmt("http-2176", "https://tw/hi.mp4", "mp4", "avc1", "mp4a");
    tw_mp4_hi.tbr = Some(2176.0);

    let mut tw_mp4_lo = fmt("http-832", "https://tw/lo.mp4", "mp4", "avc1", "mp4a");
    tw_mp4_lo.tbr = Some(832.0);

    let tw_info = Info {
        id: "tw1".into(),
        formats: vec![tw_mp4_hi, tw_mp4_lo, tw_hls_audio],
        ..Default::default()
    };
    let tw_ids: Vec<String> = select_audio_candidates(Platform::Twitter, &tw_info)
        .unwrap()
        .into_iter()
        .map(|f| f.format_id)
        .collect();
    assert_eq!(tw_ids, vec!["hls-audio-128000-Audio", "http-832", "http-2176"]);

    // XHS: smallest MP4 master first, followed by its backup, then larger MP4
    let mut xhs_sd_backup = fmt("h264-SD-backup0", "https://xhs/sd_bak.mp4", "mp4", "h264", "aac");
    xhs_sd_backup.filesize = Some(4_000_000);

    let mut xhs_sd_master = fmt("h264-SD", "https://xhs/sd.mp4", "mp4", "h264", "aac");
    xhs_sd_master.filesize = Some(4_000_000);

    let mut xhs_hd_master = fmt("h264-HD", "https://xhs/hd.mp4", "mp4", "h264", "aac");
    xhs_hd_master.filesize = Some(12_000_000);

    let xhs_info = Info {
        id: "xhs1".into(),
        formats: vec![xhs_hd_master, xhs_sd_backup, xhs_sd_master],
        ..Default::default()
    };
    let xhs_ids: Vec<String> = select_audio_candidates(Platform::XiaoHongShu, &xhs_info)
        .unwrap()
        .into_iter()
        .map(|f| f.format_id)
        .collect();
    assert_eq!(xhs_ids, vec!["h264-SD", "h264-SD-backup0", "h264-HD"]);
}

#[test]
fn test_bilibili_url_and_wbi_signing_vector() {
    // Prefix-only BV normalization preserving Base58 case (12-char standard & 13-char vector)
    assert_eq!(
        BilibiliExtractor::parse_bilibili_url("https://www.bilibili.com/video/bv1xx411c7mD").unwrap(),
        BilibiliTarget::Bvid {
            bvid: "BV1xx411c7mD".into(),
            page: None,
        }
    );
    assert_eq!(
        BilibiliExtractor::parse_bilibili_url("https://www.bilibili.com/video/bv1AbCdEfGhIj").unwrap(),
        BilibiliTarget::Bvid {
            bvid: "BV1AbCdEfGhIj".into(),
            page: None,
        }
    );
    assert_eq!(
        BilibiliExtractor::parse_bilibili_url("bV1AbCdEfGhIj?p=3").unwrap(),
        BilibiliTarget::Bvid {
            bvid: "BV1AbCdEfGhIj".into(),
            page: Some(3),
        }
    );
    assert_eq!(
        BilibiliExtractor::parse_bilibili_url("https://m.bilibili.com/video/av170001?p=2").unwrap(),
        BilibiliTarget::Aid {
            aid: 170001,
            page: Some(2),
        }
    );
    assert_eq!(
        BilibiliExtractor::parse_bilibili_url("https://b23.tv/XYzsqGa").unwrap(),
        BilibiliTarget::ShortLink("https://b23.tv/XYzsqGa".into())
    );
    assert!(matches!(
        BilibiliExtractor::parse_bilibili_url("https://www.bilibili.com/video/BV1AbCdEfGhIj?p=0"),
        Err(VidCliError::InvalidUrl(_))
    ));

    // Official Bilibili WBI reference vector
    let img_url = "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png";
    let sub_url = "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png";
    let mixin = BilibiliExtractor::compute_mixin_key(img_url, sub_url).unwrap();
    assert_eq!(mixin, "ea1db124af3c7062474693fa704f4ff8");

    // Strip [!'()*], encode spaces as %20 (never '+'), deterministic MD5 w_rid
    let signed = BilibiliExtractor::sign_wbi_params(
        &[
            ("foo", "hello world!'()*".into()),
            ("bar", "514".into()),
            ("baz", "1919810".into()),
        ],
        &mixin,
        1702204169,
    );
    assert!(signed.contains("foo=hello%20world"));
    assert!(!signed.contains('+'));
    assert!(!signed.contains('!'));
    assert!(signed.starts_with("bar=514&baz=1919810&foo=hello%20world&wts=1702204169&w_rid="));
    // Known MD5 of "bar=514&baz=1919810&foo=hello%20world&wts=1702204169ea1db124af3c7062474693fa704f4ff8"
    let expected_rid = {
        use md5::{Digest, Md5};
        let mut h = Md5::new();
        h.update(b"bar=514&baz=1919810&foo=hello%20world&wts=1702204169ea1db124af3c7062474693fa704f4ff8");
        h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    assert_eq!(
        signed,
        format!("bar=514&baz=1919810&foo=hello%20world&wts=1702204169&w_rid={expected_rid}")
    );
}

#[tokio::test]
async fn test_bilibili_playurl_selection_and_durl_guard() {
    let addr = spawn_mock_http(|target| {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let get_q = |name: &str| -> Option<String> {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.into_owned())
        };

        let json_body: Value = match path {
            "/x/web-interface/nav" => json!({
                "code": -101,
                "data": {
                    "wbi_img": {
                        "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                        "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                    }
                }
            }),
            "/x/web-interface/view" => match get_q("bvid").as_deref() {
                Some("BV1dash12345") => json!({
                    "code": 0,
                    "data": {
                        "bvid": "BV1dash12345",
                        "title": "Dash Video",
                        "owner": { "name": "UP" },
                        "duration": 120,
                        "cid": 1001,
                        "pages": [{ "cid": 1001, "page": 1, "part": "P1", "duration": 120 }]
                    }
                }),
                Some("BV1flac12345") => json!({
                    "code": 0,
                    "data": {
                        "bvid": "BV1flac12345",
                        "title": "Flac Video",
                        "duration": 90,
                        "cid": 1002,
                        "pages": [{ "cid": 1002, "page": 1, "part": "P1", "duration": 90 }]
                    }
                }),
                Some("BV1durl12345") => json!({
                    "code": 0,
                    "data": {
                        "bvid": "BV1durl12345",
                        "title": "Multi Durl",
                        "duration": 60,
                        "cid": 1003,
                        "pages": [{ "cid": 1003, "page": 1, "part": "P1", "duration": 60 }]
                    }
                }),
                Some("BV1paid12345") => json!({
                    "code": 0,
                    "data": {
                        "bvid": "BV1paid12345",
                        "title": "Paid Video",
                        "duration": 300,
                        "cid": 1004,
                        "rights": { "ugc_pay": 1 },
                        "pages": [{ "cid": 1004, "page": 1, "part": "P1", "duration": 300 }]
                    }
                }),
                Some("BV1mult12345") => json!({
                    "code": 0,
                    "data": {
                        "bvid": "BV1mult12345",
                        "title": "Multi Part",
                        "duration": 200,
                        "cid": 2001,
                        "pages": [
                            { "cid": 2001, "page": 1, "part": "Intro", "duration": 80 },
                            { "cid": 2002, "page": 2, "part": "Main", "duration": 120 }
                        ]
                    }
                }),
                _ => json!({ "code": -404, "message": "not found" }),
            },
            "/x/player/wbi/playurl" => match get_q("cid").as_deref() {
                Some("1001") => json!({
                    "code": 0,
                    "data": {
                        "dash": {
                            "audio": [
                                {
                                    "id": 30216,
                                    "bandwidth": 64000,
                                    "codecs": "mp4a.40.2",
                                    "baseUrl": "https://cdn.bili/low.m4s"
                                },
                                {
                                    "id": 30280,
                                    "bandwidth": 192000,
                                    "codecs": "mp4a.40.2",
                                    "baseUrl": "https://cdn.bili/hi.m4s",
                                    "backupUrl": ["https://cdn2.bili/hi.m4s"]
                                }
                            ],
                            "flac": {
                                "audio": {
                                    "id": 30251,
                                    "bandwidth": 900000,
                                    "codecs": "fLaC",
                                    "baseUrl": "https://cdn.bili/hires.m4s"
                                }
                            }
                        }
                    }
                }),
                Some("1002") => json!({
                    "code": 0,
                    "data": {
                        "dash": {
                            "audio": [],
                            "flac": {
                                "audio": {
                                    "id": 30251,
                                    "bandwidth": 900000,
                                    "codecs": "fLaC",
                                    "baseUrl": "https://cdn.bili/hires.m4s",
                                    "backupUrl": ["https://cdn2.bili/hires.m4s"]
                                }
                            }
                        }
                    }
                }),
                Some("1003") => json!({
                    "code": 0,
                    "data": {
                        "durl": [
                            { "url": "https://cdn.bili/part1.flv", "size": 1000 },
                            { "url": "https://cdn.bili/part2.flv", "size": 1000 }
                        ]
                    }
                }),
                Some("1004") => json!({
                    "code": 0,
                    "data": {
                        "is_preview": 1,
                        "dash": {
                            "audio": [{ "id": 30216, "bandwidth": 64000, "baseUrl": "https://cdn.bili/preview.m4s" }]
                        }
                    }
                }),
                Some("2001") => json!({
                    "code": 0,
                    "data": {
                        "dash": {
                            "audio": [{ "id": 30280, "bandwidth": 192000, "baseUrl": "https://cdn.bili/p1.m4s" }]
                        }
                    }
                }),
                Some("2002") => json!({
                    "code": 0,
                    "data": {
                        "dash": {
                            "audio": [{ "id": 30280, "bandwidth": 192000, "baseUrl": "https://cdn.bili/p2.m4s" }]
                        }
                    }
                }),
                _ => json!({ "code": -404, "message": "cid not found" }),
            },
            "/x/player/wbi/v2" => match get_q("cid").as_deref() {
                Some("1001") => json!({
                    "code": 0,
                    "data": {
                        "need_login_subtitle": false,
                        "subtitle": {
                            "subtitles": [
                                {
                                    "lan": "zh-CN",
                                    "lan_doc": "中文",
                                    "ai_type": 0,
                                    "subtitle_url": "//aisubtitle.hdslb.com/bfs/subtitle/cc.json"
                                },
                                {
                                    "lan": "ai-zh",
                                    "lan_doc": "中文（自动生成）",
                                    "ai_type": 1,
                                    "subtitle_url": "//aisubtitle.hdslb.com/bfs/subtitle/ai.json"
                                }
                            ]
                        }
                    }
                }),
                Some("1002") => json!({
                    "code": 0,
                    "data": {
                        "need_login_subtitle": true,
                        "subtitle": { "subtitles": [] }
                    }
                }),
                _ => json!({
                    "code": 0,
                    "data": { "need_login_subtitle": false, "subtitle": { "subtitles": [] } }
                }),
            },
            _ => json!({ "code": -404, "message": "unknown path" }),
        };
        (
            200,
            vec![("Content-Type".into(), "application/json".into())],
            json_body.to_string(),
        )
    })
    .await;

    let client = RdlpBridge::build_client(
        &RdlpClientParams::default(),
        Platform::Bilibili,
        &[],
        None,
    )
    .unwrap();
    let bili = BilibiliExtractor::with_api_base(format!("http://{addr}"));

    // 1. dash.audio preferred over dash.flac.audio, highest bitrate first, backup expanded, Referer set, CC + AI subs parsed
    let Extracted::Video(info1) = bili
        .extract(&client, "https://www.bilibili.com/video/BV1dash12345", None, false)
        .await
        .unwrap()
    else {
        panic!("expected Video");
    };
    let cands1 = select_audio_candidates(Platform::Bilibili, &info1).unwrap();
    let urls1: Vec<&str> = cands1.iter().map(|f| f.url.as_str()).collect();
    assert_eq!(
        urls1,
        vec![
            "https://cdn.bili/hi.m4s",
            "https://cdn2.bili/hi.m4s",
            "https://cdn.bili/low.m4s"
        ]
    );
    assert!(
        cands1
            .iter()
            .all(|f| f.http_headers.get("Referer").map(String::as_str) == Some("https://www.bilibili.com/"))
    );
    assert_eq!(
        info1.subtitles["zh-CN"][0].url,
        "https://aisubtitle.hdslb.com/bfs/subtitle/cc.json"
    );
    assert_eq!(
        info1.automatic_captions["ai-zh"][0].url,
        "https://aisubtitle.hdslb.com/bfs/subtitle/ai.json"
    );
    let media_info1 = info_to_media_info(Platform::Bilibili, &info1, 1);
    assert!(media_info1.subtitles.iter().any(|s| s.kind == SubtitleKind::Manual && s.language == "zh-CN"));
    assert!(media_info1.subtitles.iter().any(|s| s.kind == SubtitleKind::AutoGenerated && s.language == "ai-zh"));

    // 2. dash.audio empty -> fallback dash.flac.audio keeping ext = "m4a" + need_login_subtitle recorded
    let Extracted::Video(info2) = bili
        .extract(&client, "https://www.bilibili.com/video/BV1flac12345", None, false)
        .await
        .unwrap()
    else {
        panic!("expected Video");
    };
    let cands2 = select_audio_candidates(Platform::Bilibili, &info2).unwrap();
    assert_eq!(cands2.len(), 2);
    assert_eq!(cands2[0].url, "https://cdn.bili/hires.m4s");
    assert_eq!(cands2[0].ext.as_deref(), Some("m4a"));
    assert_eq!(info2.extra.get("need_login_subtitle"), Some(&Value::Bool(true)));

    // 3. multi-segment durl.len() > 1 -> explicit Download error
    let err3 = bili
        .extract(&client, "https://www.bilibili.com/video/BV1durl12345", None, false)
        .await
        .unwrap_err();
    assert!(matches!(err3, VidCliError::Download(_)), "got: {err3:?}");

    // 4. is_preview == 1 + paid rights -> PaidContent
    let err4 = bili
        .extract(&client, "https://www.bilibili.com/video/BV1paid12345", None, false)
        .await
        .unwrap_err();
    assert!(
        matches!(err4, VidCliError::PaidContent { platform: Platform::Bilibili, ref kind, .. } if kind == "ugc_pay"),
        "got: {err4:?}"
    );

    // 5. Multi-P: all_pages == true returns 2 entries; item_index == Some(1) resolves P2
    let Extracted::Playlist(pl) = bili
        .extract(&client, "https://www.bilibili.com/video/BV1mult12345", None, true)
        .await
        .unwrap()
    else {
        panic!("expected Playlist");
    };
    assert_eq!(pl.entries.len(), 2);
    assert_eq!(pl.entries[0].extra.get("total_entries"), Some(&Value::from(2)));
    assert_eq!(pl.entries[1].formats[0].url, "https://cdn.bili/p2.m4s");

    let Extracted::Video(p2) = bili
        .extract(&client, "https://www.bilibili.com/video/BV1mult12345", Some(1), false)
        .await
        .unwrap()
    else {
        panic!("expected Video for item_index=1");
    };
    assert_eq!(p2.formats[0].url, "https://cdn.bili/p2.m4s");
    assert_eq!(p2.extra.get("total_entries"), Some(&Value::from(2)));
    assert_eq!(p2.extra.get("entry_index"), Some(&Value::from(1)));
}

#[tokio::test]
async fn test_bilibili_b23_redirect_hop_validation() {
    let evil_hits = Arc::new(AtomicUsize::new(0));
    let evil_hits_clone = evil_hits.clone();
    let evil_addr = spawn_mock_http(move |_target| {
        evil_hits_clone.fetch_add(1, Ordering::SeqCst);
        (200, vec![], "should never be fetched".into())
    })
    .await;

    let b23_addr = spawn_mock_http(move |target| match target {
        "/evil" => (
            302,
            vec![("Location".into(), format!("http://evil.example:{}/video", evil_addr.port()))],
            String::new(),
        ),
        "/good" => (
            302,
            vec![(
                "Location".into(),
                "https://www.bilibili.com/video/BV1AbCdEfGhIj?p=2".into(),
            )],
            String::new(),
        ),
        _ => (404, vec![], String::new()),
    })
    .await;

    let params = RdlpClientParams {
        host_overrides: vec![
            ("b23.tv".into(), b23_addr),
            ("evil.example".into(), evil_addr),
        ],
        ..Default::default()
    };
    let client = RdlpBridge::build_client(&params, Platform::Bilibili, &[], None).unwrap();
    let bili = BilibiliExtractor::new();

    // Disallowed hop host must be rejected BEFORE issuing any request to evil.example
    let err = bili
        .resolve_short_link(&client, &format!("http://b23.tv:{}/evil", b23_addr.port()))
        .await
        .unwrap_err();
    assert!(matches!(err, VidCliError::InvalidUrl(_)), "got: {err:?}");
    assert_eq!(evil_hits.load(Ordering::SeqCst), 0);

    // Valid hop host resolves cleanly without needing to fetch the final watch page
    let resolved = bili
        .resolve_short_link(&client, &format!("http://b23.tv:{}/good", b23_addr.port()))
        .await
        .unwrap();
    assert_eq!(resolved, "https://www.bilibili.com/video/BV1AbCdEfGhIj?p=2");
}

#[test]
fn test_download_temp_guard_removes_file_and_ctrl() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("cand.m4a");
    let ctrl_path = dir.path().join("cand.m4a.ctrl");
    std::fs::write(&file_path, b"audio").unwrap();
    std::fs::write(&ctrl_path, b"v2 5 0-4").unwrap();

    {
        let guard = DownloadTempGuard::new(&file_path);
        assert_eq!(guard.path(), file_path.as_path());
        assert_eq!(guard.ctrl_path(), ctrl_path.as_path());
    }
    assert!(!file_path.exists());
    assert!(!ctrl_path.exists());

    // Disarming keeps main file while still cleaning up .ctrl
    std::fs::write(&file_path, b"audio2").unwrap();
    std::fs::write(&ctrl_path, b"v2 6 0-5").unwrap();
    {
        let mut guard = DownloadTempGuard::new(&file_path);
        guard.disarm();
    }
    assert!(file_path.exists());
    assert!(!ctrl_path.exists());
}

#[tokio::test]
async fn test_bilibili_wbi_key_refresh_on_403() {
    let nav_calls = Arc::new(AtomicUsize::new(0));
    let playurl_calls = Arc::new(AtomicUsize::new(0));
    let nav_c = nav_calls.clone();
    let play_c = playurl_calls.clone();

    let addr = spawn_mock_http(move |target| {
        let (path, _) = target.split_once('?').unwrap_or((target, ""));
        let body: Value = match path {
            "/x/web-interface/nav" => {
                nav_c.fetch_add(1, Ordering::SeqCst);
                json!({
                    "code": 0,
                    "data": {
                        "wbi_img": {
                            "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                            "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                        }
                    }
                })
            }
            "/x/web-interface/view" => json!({
                "code": 0,
                "data": {
                    "bvid": "BV1rfrsh1234",
                    "title": "WBI Refresh",
                    "duration": 30,
                    "cid": 3001,
                    "pages": [{ "cid": 3001, "page": 1, "part": "P1", "duration": 30 }]
                }
            }),
            "/x/player/wbi/playurl" => {
                let n = play_c.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    json!({ "code": -403, "message": "wbi expired" })
                } else {
                    json!({
                        "code": 0,
                        "data": {
                            "dash": {
                                "audio": [{
                                    "id": 30280,
                                    "bandwidth": 128000,
                                    "baseUrl": "https://cdn.bili/ok.m4s"
                                }]
                            }
                        }
                    })
                }
            }
            "/x/player/wbi/v2" => json!({
                "code": 0,
                "data": { "need_login_subtitle": false, "subtitle": { "subtitles": [] } }
            }),
            _ => json!({ "code": -404, "message": "not found" }),
        };
        (
            200,
            vec![("Content-Type".into(), "application/json".into())],
            body.to_string(),
        )
    })
    .await;

    let client = RdlpBridge::build_client(
        &RdlpClientParams::default(),
        Platform::Bilibili,
        &[],
        None,
    )
    .unwrap();
    let bili = BilibiliExtractor::with_api_base(format!("http://{addr}"));

    let entries = RdlpBridge::extract_entries(
        &client,
        Platform::Bilibili,
        "https://www.bilibili.com/video/BV1rfrsh1234",
        &bili,
        None,
        false,
        None,
    )
    .await
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].formats[0].url, "https://cdn.bili/ok.m4s");
    assert_eq!(nav_calls.load(Ordering::SeqCst), 2, "expected 1-shot WBI nav refresh on -403");
    assert_eq!(playurl_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_rdlp_bridge_download_candidate() {
    let addr = spawn_mock_http(|target| match target {
        "/audio.m4a" => (
            200,
            vec![("Content-Type".into(), "audio/mp4".into())],
            "mock-audio-payload".into(),
        ),
        _ => (404, vec![], String::new()),
    })
    .await;

    let client = RdlpBridge::build_client(
        &RdlpClientParams::default(),
        Platform::Bilibili,
        &[],
        None,
    )
    .unwrap();
    let cand = fmt(
        "dash-audio-30280",
        &format!("http://{addr}/audio.m4a"),
        "m4a",
        "none",
        "aac",
    );
    let dir = tempfile::tempdir().unwrap();
    let guard = DownloadTempGuard::new(dir.path().join("cand.m4a"));
    let is_ts = RdlpBridge::download_candidate(
        &client,
        &cand,
        guard.path(),
        &DownloadOptions::default(),
    )
    .await
    .unwrap();
    assert!(!is_ts);
    assert_eq!(std::fs::read(guard.path()).unwrap(), b"mock-audio-payload");
}

#[tokio::test]
async fn test_reject_live_entries_and_bilibili_v2_error_recorded() {
    // (a) Live stream rejection gate
    let live_info = Info {
        id: "live1".into(),
        title: "Live Stream".into(),
        is_live: Some(true),
        ..Default::default()
    };
    let err = rdlp_bridge::reject_live_entries(&[live_info], "https://www.youtube.com/live/live1")
        .unwrap_err();
    assert!(matches!(err, VidCliError::LiveStreamUnsupported(ref t) if t == "Live Stream"));

    let vod_info = Info {
        id: "vod1".into(),
        title: "VOD".into(),
        is_live: Some(false),
        ..Default::default()
    };
    rdlp_bridge::reject_live_entries(&[vod_info], "https://www.youtube.com/watch?v=vod1").unwrap();

    // (b) Bilibili /x/player/wbi/v2 failure is recorded instead of silently swallowed
    let addr = spawn_mock_http(|target| {
        let (path, _) = target.split_once('?').unwrap_or((target, ""));
        let body = match path {
            "/x/web-interface/nav" => json!({
                "code": 0,
                "data": {
                    "wbi_img": {
                        "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                        "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                    }
                }
            }),
            "/x/web-interface/view" => json!({
                "code": 0,
                "data": {
                    "bvid": "BV1errv21234",
                    "title": "V2 Error Test",
                    "duration": 60,
                    "cid": 5001,
                    "pages": [{ "cid": 5001, "page": 1, "part": "P1", "duration": 60 }]
                }
            }),
            "/x/player/wbi/playurl" => json!({
                "code": 0,
                "data": {
                    "dash": {
                        "audio": [{ "id": 30280, "bandwidth": 128000, "codecs": "mp4a.40.2", "baseUrl": "https://cdn.bili/a.m4s" }]
                    }
                }
            }),
            "/x/player/wbi/v2" => json!({ "code": -500, "message": "internal server error" }),
            _ => json!({ "code": -404 }),
        };
        (200, vec![("Content-Type".into(), "application/json".into())], body.to_string())
    })
    .await;

    let client = RdlpBridge::build_client(&RdlpClientParams::default(), Platform::Bilibili, &[], None).unwrap();
    let extractor = BilibiliExtractor::with_api_base(format!("http://{addr}"));
    let entries = extractor
        .extract(&client, "https://www.bilibili.com/video/BV1errv21234", None, false)
        .await
        .unwrap()
        .into_entries();
    let msg = entries[0]
        .extra
        .get("subtitle_fetch_error")
        .and_then(Value::as_str)
        .expect("v2 error must be preserved on info.extra");
    assert!(msg.contains("-500"), "got: {msg}");
}
