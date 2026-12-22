use futures_util::{SinkExt, StreamExt};
use rff_codec::CodecRegistry;
use rff_core::{AudioFrame, CodecId, Error as RffError, Frame, Packet, Rational, SampleFormat};
use rff_format::{FormatRegistry, Stream};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::fs::File;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use vidcli::{
    AsrAudioPolicy, AsrRequest, AudioFormatSpec, AudioRequest, CdpConfig, CookieSource,
    SubtitleOptions, VidCli, VidCliError,
};

fn synthesize_aac_m4a() -> Vec<u8> {
    let mut codecs = CodecRegistry::new();
    rff_codec_aac::register(&mut codecs);
    let mut formats = FormatRegistry::new();
    rff_format_mp4::register(&mut formats);

    let sr = 48_000u32;
    let ch = 2u16;
    let num_samples = sr as usize; // 1.0s
    let mut pcm_bytes = Vec::with_capacity(num_samples * ch as usize * 4);
    for i in 0..num_samples {
        let s = (TAU * 440.0 * i as f64 / f64::from(sr)).sin() as f32 * 0.5;
        for _ in 0..ch {
            pcm_bytes.extend_from_slice(&s.to_le_bytes());
        }
    }

    let mut enc = codecs.find_encoder(CodecId::Aac).unwrap();
    let frame = Frame::Audio(AudioFrame {
        sample_rate: sr,
        channels: ch,
        format: SampleFormat::F32,
        planes: vec![pcm_bytes],
        samples: num_samples,
        pts: Some(0),
    });
    enc.send_frame(&frame).unwrap();
    enc.flush();

    let mut raw_aac = Vec::new();
    let mut next_pts = 0i64;
    loop {
        match enc.receive_packet() {
            Ok(pkt) => {
                let pts = pkt.pts.unwrap_or(next_pts);
                next_pts = pts + 1024;
                raw_aac.push((pts, pkt.data));
            }
            Err(RffError::Eof | RffError::Again) => break,
            Err(e) => panic!("aac encode error: {e}"),
        }
    }

    let dir = tempdir().unwrap();
    let m4a_path = dir.path().join("audio.m4a");
    {
        let file = File::create(&m4a_path).unwrap();
        let mut muxer = formats.open_muxer_seekable("mp4", Box::new(file)).unwrap();
        let mut a = Stream::new(0, CodecId::Aac);
        a.sample_rate = sr;
        a.channels = ch;
        a.time_base = Rational::new(1, sr as i32);
        a.extradata = rff_format::aac::audio_specific_config(sr, ch);
        muxer.write_header(&[a]).unwrap();
        for (pts, data) in raw_aac {
            let mut pkt = Packet::from_data(0, data);
            pkt.pts = Some(pts);
            pkt.dts = Some(pts);
            pkt.duration = 1024;
            pkt.time_base = Rational::new(1, sr as i32);
            pkt.flags.keyframe = true;
            muxer.write_packet(&pkt).unwrap();
        }
        muxer.write_trailer().unwrap();
    }
    std::fs::read(&m4a_path).unwrap()
}

struct MockHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

struct MockHttpResponse {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl MockHttpResponse {
    fn json(val: Value) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: val.to_string().into_bytes(),
        }
    }

    fn binary(content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status: 200,
            content_type,
            body,
        }
    }

    fn not_found() -> Self {
        Self {
            status: 404,
            content_type: "text/plain",
            body: b"not found".to_vec(),
        }
    }
}

async fn spawn_mock_http<F>(handler: F) -> SocketAddr
where
    F: Fn(&MockHttpRequest) -> MockHttpResponse + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                if buf.is_empty() {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf);
                let mut lines = raw.split("\r\n");
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let path = parts.next().unwrap_or("/").to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let req = MockHttpRequest {
                    method,
                    path,
                    headers,
                };
                let resp = handler(&req);
                let reason = match resp.status {
                    200 => "OK",
                    404 => "Not Found",
                    _ => "Error",
                };
                let head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nAccept-Ranges: none\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.status,
                    reason,
                    resp.content_type,
                    resp.body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                if req.method != "HEAD" {
                    let _ = stream.write_all(&resp.body).await;
                }
                let _ = stream.shutdown().await;
            });
        }
    });

    addr
}

/// Spawns a mock Chrome CDP server exposing `/json/version` (HTTP) and a WebSocket server
/// responding to `Storage.getCookies` using `cookies_fn(call_index)`.
async fn spawn_mock_cdp<F>(cookies_fn: F) -> (String, Arc<AtomicUsize>)
where
    F: Fn(usize) -> Vec<Value> + Send + Sync + 'static,
{
    let ws_calls = Arc::new(AtomicUsize::new(0));
    let ws_calls_clone = Arc::clone(&ws_calls);
    let cookies_fn = Arc::new(cookies_fn);

    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = ws_listener.accept().await else {
                break;
            };
            let ws_calls = Arc::clone(&ws_calls_clone);
            let cookies_fn = Arc::clone(&cookies_fn);
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(msg)) = ws.next().await {
                    match msg {
                        Message::Text(text) => {
                            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                continue;
                            };
                            let id = val.get("id").and_then(Value::as_u64).unwrap_or(1);
                            let method = val.get("method").and_then(Value::as_str).unwrap_or("");
                            if method == "Storage.getCookies" || method == "Network.getCookies" {
                                let idx = ws_calls.fetch_add(1, Ordering::SeqCst);
                                let cookies = cookies_fn(idx);
                                let reply = json!({
                                    "id": id,
                                    "result": { "cookies": cookies }
                                });
                                if ws.send(Message::Text(reply.to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Message::Close(_) => {
                            let _ = ws.close(None).await;
                            return;
                        }
                        _ => {}
                    }
                }
            });
        }
    });

    let ws_url = format!("ws://{ws_addr}/devtools/browser/mock");
    let http_addr = spawn_mock_http(move |req| {
        if req.path == "/json/version" {
            MockHttpResponse::json(json!({
                "Browser": "Chrome/134.0.0.0-mock",
                "webSocketDebuggerUrl": ws_url,
            }))
        } else {
            MockHttpResponse::not_found()
        }
    })
    .await;

    (format!("http://{http_addr}"), ws_calls)
}

fn sessdata_cookie(value: &str) -> Value {
    json!({
        "name": "SESSDATA",
        "value": value,
        "domain": ".bilibili.com",
        "path": "/",
        "expires": -1.0,
        "httpOnly": false,
        "secure": false
    })
}

fn bilibili_nav_json() -> Value {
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

fn bilibili_view_two_pages_json() -> Value {
    json!({
        "code": 0,
        "data": {
            "bvid": "BV1AbCdEfGhIj",
            "aid": 170001,
            "title": "Bilibili E2E Demo",
            "duration": 120,
            "owner": { "name": "TestUploader" },
            "pages": [
                { "cid": 1001, "page": 1, "part": "Intro", "duration": 60 },
                { "cid": 1002, "page": 2, "part": "Deep Dive", "duration": 60 }
            ]
        }
    })
}

fn bilibili_playurl_json(port: u16) -> Value {
    json!({
        "code": 0,
        "data": {
            "dash": {
                "audio": [
                    {
                        "id": 30280,
                        "baseUrl": format!("http://api.bilibili.com:{port}/media/audio.m4a"),
                        "bandwidth": 192000,
                        "mimeType": "audio/mp4",
                        "codecs": "mp4a.40.2"
                    }
                ]
            }
        }
    })
}

fn bilibili_v2_subtitle_json(port: u16) -> Value {
    json!({
        "code": 0,
        "data": {
            "need_login_subtitle": false,
            "subtitle": {
                "subtitles": [
                    {
                        "lan": "zh-CN",
                        "lan_doc": "中文（中国）",
                        "subtitle_url": format!("http://api.bilibili.com:{port}/subs/zh.json"),
                        "ai_type": 0
                    }
                ]
            }
        }
    })
}

#[tokio::test]
async fn test_e2e_fetch_for_asr_always_and_skip_if_subtitles() {
    let dir = tempdir().unwrap();
    let temp_dir = dir.path().join("tmp");
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&temp_dir).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();

    let m4a_bytes = Arc::new(synthesize_aac_m4a());
    let audio_hits = Arc::new(AtomicUsize::new(0));
    let port_slot: Arc<Mutex<u16>> = Arc::new(Mutex::new(0));

    let m4a_for_srv = Arc::clone(&m4a_bytes);
    let audio_hits_srv = Arc::clone(&audio_hits);
    let port_for_srv = Arc::clone(&port_slot);

    let mock_addr = spawn_mock_http(move |req| {
        let port = *port_for_srv.lock().unwrap();
        let path_only = req.path.split('?').next().unwrap_or(&req.path);
        match path_only {
            "/x/web-interface/nav" => MockHttpResponse::json(bilibili_nav_json()),
            "/x/web-interface/view" => MockHttpResponse::json(bilibili_view_two_pages_json()),
            "/x/player/wbi/playurl" => MockHttpResponse::json(bilibili_playurl_json(port)),
            "/x/player/wbi/v2" => MockHttpResponse::json(bilibili_v2_subtitle_json(port)),
            "/subs/zh.json" => MockHttpResponse::json(json!({
                "body": [
                    { "from": 0.5, "to": 2.0, "content": "你好世界" },
                    { "from": 2.2, "to": 4.0, "content": "测试字幕" }
                ]
            })),
            "/media/audio.m4a" => {
                if req.method == "GET" {
                    audio_hits_srv.fetch_add(1, Ordering::SeqCst);
                }
                MockHttpResponse::binary("audio/mp4", (*m4a_for_srv).clone())
            }
            _ => MockHttpResponse::not_found(),
        }
    })
    .await;
    *port_slot.lock().unwrap() = mock_addr.port();

    let (cdp_endpoint, _cdp_calls) = spawn_mock_cdp(|_| vec![sessdata_cookie("valid_token")]).await;

    let vidcli = VidCli::builder()
        .cookie_source(CookieSource::Cdp(CdpConfig {
            endpoint: Some(cdp_endpoint),
            timeout: Duration::from_secs(5),
            cookie_cache_ttl: Duration::from_secs(300),
            allow_anonymous_fallback: false,
        }))
        .bilibili_api_base(format!("http://api.bilibili.com:{}", mock_addr.port()))
        .host_override("api.bilibili.com", mock_addr)
        .temp_dir(&temp_dir)
        .retries(1)
        .build()
        .unwrap();

    // 1. check_cdp
    let status = vidcli.check_cdp().await.unwrap();
    assert_eq!(status.browser.as_deref(), Some("Chrome/134.0.0.0-mock"));
    assert!(status.websocket_url.starts_with("ws://"));

    let url = "https://www.bilibili.com/video/BV1AbCdEfGhIj";

    // 2. inspect_all returns 2 pages with total_entries == 2
    let all = vidcli.inspect_all(url).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].total_entries, 2);
    assert_eq!(all[0].entry_index, 0);
    assert_eq!(all[1].total_entries, 2);
    assert_eq!(all[1].entry_index, 1);

    // 3. fetch_for_asr(Always) -> 16 kHz mono WAV + subtitles + zero temp/ctrl leftovers
    let req_always = AsrRequest {
        audio: AudioRequest {
            output_dir: out_dir.clone(),
            output_path: None,
            format: AudioFormatSpec::AsrWav16kMono,
            item_index: None,
            overwrite: true,
            on_progress: None,
            on_event: None,
        },
        subtitles: SubtitleOptions::default(),
        audio_policy: AsrAudioPolicy::Always,
    };
    let bundle_always = vidcli.fetch_for_asr(url, &req_always).await.unwrap();
    assert!(bundle_always.warnings.is_empty());
    assert_eq!(bundle_always.subtitles.len(), 1);
    assert_eq!(bundle_always.subtitles[0].cues.len(), 2);
    assert!(bundle_always.subtitles[0].plain_text.contains("你好世界"));
    assert!(bundle_always.subtitles[0].plain_text.contains("测试字幕"));

    let audio_out = bundle_always.audio.expect("Always policy must download audio");
    let probed = vidcli.probe_audio(&audio_out.path).unwrap();
    assert_eq!(probed.sample_rate, 16_000);
    assert_eq!(probed.channels, 1);
    assert_eq!(probed.codec, "pcm");
    assert!(audio_hits.load(Ordering::SeqCst) >= 1);

    // Verify fetch_subtitles with save_format: Some(...) and output_dir: None defaults to "."
    let saved_tracks = vidcli
        .fetch_subtitles(
            url,
            &SubtitleOptions {
                save_format: Some(vidcli::SubtitleFileFormat::Srt),
                output_dir: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(saved_tracks.len(), 1);
    let default_sub_path = saved_tracks[0]
        .saved_path
        .as_ref()
        .expect("fetch_subtitles must write file to '.' when save_format is Some and output_dir is None");
    assert!(default_sub_path.exists());
    let _ = std::fs::remove_file(default_sub_path);

    let temp_leftovers: Vec<_> = std::fs::read_dir(&temp_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(
        temp_leftovers.is_empty(),
        "expected zero leftovers in temp_dir, found: {temp_leftovers:?}"
    );
    let out_files: Vec<_> = std::fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        out_files.iter().all(|name| !name.ends_with(".tmp") && !name.ends_with(".ctrl")),
        "unexpected temp/ctrl file in out_dir: {out_files:?}"
    );

    // 4. fetch_for_asr(SkipIfSubtitlesFound) -> audio == None and zero additional audio HTTP hits
    let hits_before = audio_hits.load(Ordering::SeqCst);
    let req_skip = AsrRequest {
        audio: AudioRequest {
            output_dir: out_dir.clone(),
            output_path: None,
            format: AudioFormatSpec::AsrWav16kMono,
            item_index: None,
            overwrite: true,
            on_progress: None,
            on_event: None,
        },
        subtitles: SubtitleOptions::default(),
        audio_policy: AsrAudioPolicy::SkipIfSubtitlesFound,
    };
    let bundle_skip = vidcli.fetch_for_asr(url, &req_skip).await.unwrap();
    assert!(bundle_skip.audio.is_none());
    assert_eq!(bundle_skip.subtitles.len(), 1);
    assert_eq!(
        audio_hits.load(Ordering::SeqCst),
        hits_before,
        "SkipIfSubtitlesFound must make zero audio HTTP requests"
    );
}

#[tokio::test]
async fn test_e2e_auth_required_refreshes_cdp_cookies_once() {
    let dir = tempdir().unwrap();
    let m4a_bytes = Arc::new(synthesize_aac_m4a());
    let url = "https://www.bilibili.com/video/BV1AbCdEfGhIj";

    // --- Trigger (a): API -101 on SESSDATA=old -> refresh CDP once -> SESSDATA=fresh succeeds ---
    {
        let seen_cookies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen_cookies);
        let port_slot: Arc<Mutex<u16>> = Arc::new(Mutex::new(0));
        let port_srv = Arc::clone(&port_slot);

        let mock_addr = spawn_mock_http(move |req| {
            let port = *port_srv.lock().unwrap();
            let path_only = req.path.split('?').next().unwrap_or(&req.path);
            let cookie_hdr = req.headers.get("cookie").cloned().unwrap_or_default();
            match path_only {
                "/x/web-interface/nav" => MockHttpResponse::json(bilibili_nav_json()),
                "/x/web-interface/view" => MockHttpResponse::json(bilibili_view_two_pages_json()),
                "/x/player/wbi/playurl" => {
                    seen_srv.lock().unwrap().push(cookie_hdr.clone());
                    if cookie_hdr.contains("SESSDATA=fresh") {
                        MockHttpResponse::json(bilibili_playurl_json(port))
                    } else {
                        MockHttpResponse::json(json!({
                            "code": -101,
                            "message": "账号未登录"
                        }))
                    }
                }
                "/x/player/wbi/v2" => MockHttpResponse::json(bilibili_v2_subtitle_json(port)),
                _ => MockHttpResponse::not_found(),
            }
        })
        .await;
        *port_slot.lock().unwrap() = mock_addr.port();

        let (cdp_endpoint, cdp_calls) = spawn_mock_cdp(|call_idx| {
            if call_idx == 0 {
                vec![sessdata_cookie("old")]
            } else {
                vec![sessdata_cookie("fresh")]
            }
        })
        .await;

        let vidcli = VidCli::builder()
            .cookie_source(CookieSource::Cdp(CdpConfig {
                endpoint: Some(cdp_endpoint),
                timeout: Duration::from_secs(5),
                cookie_cache_ttl: Duration::from_secs(300),
                allow_anonymous_fallback: false,
            }))
            .bilibili_api_base(format!("http://api.bilibili.com:{}", mock_addr.port()))
            .host_override("api.bilibili.com", mock_addr)
            .retries(1)
            .build()
            .unwrap();

        let info = vidcli.inspect(url).await.unwrap();
        assert_eq!(info.id, "BV1AbCdEfGhIj_p1");
        assert_eq!(
            cdp_calls.load(Ordering::SeqCst),
            2,
            "CDP must be queried initially and refreshed exactly once on -101"
        );
        let cookies = seen_cookies.lock().unwrap().clone();
        assert_eq!(cookies.len(), 2);
        assert!(cookies[0].contains("SESSDATA=old"), "first call must carry old cookie: {cookies:?}");
        assert!(cookies[1].contains("SESSDATA=fresh"), "retry call must carry fresh cookie: {cookies:?}");
    }

    // --- Trigger (b): need_login_subtitle: true on SESSDATA=old during fetch_subtitles & fetch_for_asr ---
    let make_subtitle_auth_server = |m4a: Arc<Vec<u8>>| async move {
        let seen_v2_cookies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen_v2_cookies);
        let port_slot: Arc<Mutex<u16>> = Arc::new(Mutex::new(0));
        let port_srv = Arc::clone(&port_slot);

        let mock_addr = spawn_mock_http(move |req| {
            let port = *port_srv.lock().unwrap();
            let path_only = req.path.split('?').next().unwrap_or(&req.path);
            let cookie_hdr = req.headers.get("cookie").cloned().unwrap_or_default();
            match path_only {
                "/x/web-interface/nav" => MockHttpResponse::json(bilibili_nav_json()),
                "/x/web-interface/view" => MockHttpResponse::json(bilibili_view_two_pages_json()),
                "/x/player/wbi/playurl" => MockHttpResponse::json(bilibili_playurl_json(port)),
                "/x/player/wbi/v2" => {
                    seen_srv.lock().unwrap().push(cookie_hdr.clone());
                    if cookie_hdr.contains("SESSDATA=fresh") {
                        MockHttpResponse::json(bilibili_v2_subtitle_json(port))
                    } else {
                        MockHttpResponse::json(json!({
                            "code": 0,
                            "data": {
                                "need_login_subtitle": true,
                                "subtitle": { "subtitles": [] }
                            }
                        }))
                    }
                }
                "/subs/zh.json" => MockHttpResponse::json(json!({
                    "body": [{ "from": 1.0, "to": 2.5, "content": "登录后字幕" }]
                })),
                "/media/audio.m4a" => MockHttpResponse::binary("audio/mp4", (*m4a).clone()),
                _ => MockHttpResponse::not_found(),
            }
        })
        .await;
        *port_slot.lock().unwrap() = mock_addr.port();
        (mock_addr, seen_v2_cookies)
    };

    // (b.1) fetch_subtitles refreshes CDP once and succeeds
    {
        let (mock_addr, seen_v2) = make_subtitle_auth_server(Arc::clone(&m4a_bytes)).await;
        let (cdp_endpoint, cdp_calls) = spawn_mock_cdp(|call_idx| {
            if call_idx == 0 {
                vec![sessdata_cookie("old")]
            } else {
                vec![sessdata_cookie("fresh")]
            }
        })
        .await;

        let vidcli = VidCli::builder()
            .cookie_source(CookieSource::Cdp(CdpConfig {
                endpoint: Some(cdp_endpoint),
                timeout: Duration::from_secs(5),
                cookie_cache_ttl: Duration::from_secs(300),
                allow_anonymous_fallback: false,
            }))
            .bilibili_api_base(format!("http://api.bilibili.com:{}", mock_addr.port()))
            .host_override("api.bilibili.com", mock_addr)
            .retries(1)
            .build()
            .unwrap();

        let tracks = vidcli
            .fetch_subtitles(url, &SubtitleOptions::default())
            .await
            .unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].plain_text, "登录后字幕");
        assert_eq!(cdp_calls.load(Ordering::SeqCst), 2);
        let cookies = seen_v2.lock().unwrap().clone();
        assert_eq!(cookies.len(), 2);
        assert!(cookies[0].contains("SESSDATA=old"));
        assert!(cookies[1].contains("SESSDATA=fresh"));
    }

    // (b.2) fetch_for_asr refreshes CDP once and returns subtitles with zero warnings
    {
        let (mock_addr, seen_v2) = make_subtitle_auth_server(Arc::clone(&m4a_bytes)).await;
        let (cdp_endpoint, cdp_calls) = spawn_mock_cdp(|call_idx| {
            if call_idx == 0 {
                vec![sessdata_cookie("old")]
            } else {
                vec![sessdata_cookie("fresh")]
            }
        })
        .await;

        let vidcli = VidCli::builder()
            .cookie_source(CookieSource::Cdp(CdpConfig {
                endpoint: Some(cdp_endpoint),
                timeout: Duration::from_secs(5),
                cookie_cache_ttl: Duration::from_secs(300),
                allow_anonymous_fallback: false,
            }))
            .bilibili_api_base(format!("http://api.bilibili.com:{}", mock_addr.port()))
            .host_override("api.bilibili.com", mock_addr)
            .temp_dir(dir.path().join("tmp_b2"))
            .retries(1)
            .build()
            .unwrap();

        let req = AsrRequest {
            audio: AudioRequest {
                output_dir: dir.path().join("out_b2"),
                overwrite: true,
                ..Default::default()
            },
            subtitles: SubtitleOptions::default(),
            audio_policy: AsrAudioPolicy::SkipIfSubtitlesFound,
        };
        let bundle = vidcli.fetch_for_asr(url, &req).await.unwrap();
        assert!(bundle.warnings.is_empty());
        assert_eq!(bundle.subtitles.len(), 1);
        assert_eq!(bundle.subtitles[0].plain_text, "登录后字幕");
        assert!(bundle.audio.is_none());
        assert_eq!(cdp_calls.load(Ordering::SeqCst), 2);
        let cookies = seen_v2.lock().unwrap().clone();
        assert_eq!(cookies.len(), 2);
        assert!(cookies[0].contains("SESSDATA=old"));
        assert!(cookies[1].contains("SESSDATA=fresh"));
    }

    // (b.3) fetch_for_asr when need_login_subtitle persists after 1-shot retry -> warning + audio fallback
    {
        let (mock_addr, _seen_v2) = make_subtitle_auth_server(Arc::clone(&m4a_bytes)).await;
        let (cdp_endpoint, cdp_calls) = spawn_mock_cdp(|_| vec![sessdata_cookie("old")]).await;

        let vidcli = VidCli::builder()
            .cookie_source(CookieSource::Cdp(CdpConfig {
                endpoint: Some(cdp_endpoint),
                timeout: Duration::from_secs(5),
                cookie_cache_ttl: Duration::from_secs(300),
                allow_anonymous_fallback: false,
            }))
            .bilibili_api_base(format!("http://api.bilibili.com:{}", mock_addr.port()))
            .host_override("api.bilibili.com", mock_addr)
            .temp_dir(dir.path().join("tmp_b3"))
            .retries(1)
            .build()
            .unwrap();

        let req = AsrRequest {
            audio: AudioRequest {
                output_dir: dir.path().join("out_b3"),
                overwrite: true,
                ..Default::default()
            },
            subtitles: SubtitleOptions::default(),
            audio_policy: AsrAudioPolicy::SkipIfSubtitlesFound,
        };
        let bundle = vidcli.fetch_for_asr(url, &req).await.unwrap();
        assert_eq!(cdp_calls.load(Ordering::SeqCst), 2, "must retry at most once");
        assert!(bundle.subtitles.is_empty());
        assert!(!bundle.warnings.is_empty(), "must record need_login_subtitle warning");
        let audio = bundle.audio.expect("must fall back to audio download");
        assert_eq!(audio.probe.sample_rate, 16_000);
        assert_eq!(audio.probe.channels, 1);
    }
}

#[tokio::test]
async fn test_unsupported_site_and_invalid_url_rejected() {
    let vidcli = VidCli::builder()
        .cookie_source(CookieSource::None)
        .build()
        .unwrap();

    let err = vidcli.inspect("https://vimeo.com/123").await.unwrap_err();
    assert!(
        matches!(err, VidCliError::UnsupportedSite(_)),
        "expected UnsupportedSite, got: {err:?}"
    );

    let err = vidcli.inspect("not-a-valid-url").await.unwrap_err();
    assert!(
        matches!(err, VidCliError::InvalidUrl(_)),
        "expected InvalidUrl, got: {err:?}"
    );
}

#[tokio::test]
async fn test_empty_subtitle_downloads_audio_and_v2_error_surfaces() {
    let m4a_bytes = Arc::new(synthesize_aac_m4a());
    let dir = tempdir().unwrap();

    let mode = Arc::new(Mutex::new("empty_sub"));
    let mode_srv = Arc::clone(&mode);
    let m4a_srv = Arc::clone(&m4a_bytes);
    let server_addr = Arc::new(Mutex::new(None::<SocketAddr>));
    let server_addr_srv = Arc::clone(&server_addr);

    let api_addr = spawn_mock_http(move |req| {
        let base = format!("http://{}", server_addr_srv.lock().unwrap().unwrap());
        let (path, _) = req.path.split_once('?').unwrap_or((&req.path, ""));
        match path {
            "/x/web-interface/nav" => MockHttpResponse::json(json!({
                "code": 0,
                "data": {
                    "wbi_img": {
                        "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                        "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                    }
                }
            })),
            "/x/web-interface/view" => MockHttpResponse::json(json!({
                "code": 0,
                "data": {
                    "bvid": "BV1emptySub12",
                    "title": "Empty Sub Test",
                    "duration": 1,
                    "cid": 8801,
                    "pages": [{ "cid": 8801, "page": 1, "part": "P1", "duration": 1 }]
                }
            })),
            "/x/player/wbi/playurl" => MockHttpResponse::json(json!({
                "code": 0,
                "data": {
                    "dash": {
                        "audio": [{
                            "id": 30280,
                            "bandwidth": 128000,
                            "codecs": "mp4a.40.2",
                            "baseUrl": format!("{base}/audio.m4a")
                        }]
                    }
                }
            })),
            "/x/player/wbi/v2" => match *mode_srv.lock().unwrap() {
                "empty_sub" => MockHttpResponse::json(json!({
                    "code": 0,
                    "data": {
                        "subtitle": {
                            "subtitles": [{
                                "lan": "zh-CN",
                                "lan_doc": "中文",
                                "subtitle_url": format!("{base}/empty.json")
                            }]
                        }
                    }
                })),
                _ => MockHttpResponse::json(json!({
                    "code": -500,
                    "message": "upstream subtitle error"
                })),
            },
            "/empty.json" => MockHttpResponse::json(json!({ "body": [] })),
            "/audio.m4a" => MockHttpResponse::binary("audio/mp4", m4a_srv.as_ref().clone()),
            _ => MockHttpResponse::not_found(),
        }
    })
    .await;
    *server_addr.lock().unwrap() = Some(api_addr);

    let vidcli = VidCli::builder()
        .cookie_source(CookieSource::None)
        .bilibili_api_base(format!("http://{api_addr}"))
        .temp_dir(dir.path().join("tmp"))
        .build()
        .unwrap();

    let url = "https://www.bilibili.com/video/BV1emptySub12";

    // 1. Empty subtitle body must NOT satisfy SkipIfSubtitlesFound; audio must still download.
    let req = AsrRequest {
        audio: AudioRequest {
            output_dir: dir.path().join("out_empty"),
            overwrite: true,
            ..Default::default()
        },
        subtitles: SubtitleOptions::default(),
        audio_policy: AsrAudioPolicy::SkipIfSubtitlesFound,
    };
    let bundle = vidcli.fetch_for_asr(url, &req).await.unwrap();
    assert!(bundle.subtitles.is_empty());
    let audio = bundle.audio.expect("empty subtitle must still download audio");
    assert_eq!(audio.probe.sample_rate, 16_000);

    // 2. Bilibili /x/player/wbi/v2 error: fetch_subtitles fails, fetch_for_asr warns & gets audio.
    *mode.lock().unwrap() = "v2_error";
    let sub_err = vidcli
        .fetch_subtitles(url, &SubtitleOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(sub_err, VidCliError::Subtitle(ref m) if m.contains("-500")),
        "expected Subtitle(-500), got {sub_err:?}"
    );

    let req2 = AsrRequest {
        audio: AudioRequest {
            output_dir: dir.path().join("out_v2err"),
            overwrite: true,
            ..Default::default()
        },
        subtitles: SubtitleOptions::default(),
        audio_policy: AsrAudioPolicy::SkipIfSubtitlesFound,
    };
    let bundle2 = vidcli.fetch_for_asr(url, &req2).await.unwrap();
    assert!(bundle2.subtitles.is_empty());
    assert!(
        bundle2.warnings.iter().any(|w| w.contains("-500")),
        "expected v2 warning, got: {:?}",
        bundle2.warnings
    );
    assert!(bundle2.audio.is_some());
}
