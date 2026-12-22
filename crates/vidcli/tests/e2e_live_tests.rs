use tempfile::tempdir;
use vidcli::{
    AsrAudioPolicy, AsrRequest, AudioFormatSpec, AudioRequest, SubtitleOptions, VidCli,
};

/// Live end-to-end test against real Chrome CDP + real platforms.
///
/// Enable explicitly with (run with `PATH=""` on the test binary to prove zero external runtimes):
/// ```bash
/// VIDCLI_LIVE_E2E=1 \
///   VIDCLI_LIVE_YOUTUBE_URL="https://www.youtube.com/watch?v=..." \
///   VIDCLI_LIVE_BILIBILI_URL="https://www.bilibili.com/video/BV..." \
///   VIDCLI_LIVE_DOUYIN_URL="https://www.douyin.com/video/..." \
///   VIDCLI_LIVE_XHS_URL="https://www.xiaohongshu.com/explore/..." \
///   VIDCLI_LIVE_TWITTER_URL="https://x.com/.../status/..." \
///   cargo test --test e2e_live_tests -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore]
async fn test_live_e2e_platforms_via_cdp() {
    if std::env::var("VIDCLI_LIVE_E2E").as_deref() != Ok("1") {
        eprintln!("skipping live E2E test: set VIDCLI_LIVE_E2E=1 to run");
        return;
    }

    let dir = tempdir().unwrap();
    let mut builder = VidCli::builder().temp_dir(dir.path().join("tmp"));
    if let Some(proxy) = ["VIDCLI_PROXY", "HTTPS_PROXY", "ALL_PROXY", "https_proxy", "all_proxy"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        eprintln!("Using proxy from env: {proxy}");
        builder = builder.proxy(proxy);
    }
    let vidcli = builder.build().unwrap();

    let allow_anon = std::env::var("VIDCLI_LIVE_ALLOW_ANON").as_deref() == Ok("1");
    match vidcli.check_cdp().await {
        Ok(status) => eprintln!("CDP connected: {} ({:?})", status.endpoint, status.browser),
        Err(err) if allow_anon => {
            eprintln!("CDP unavailable (VIDCLI_LIVE_ALLOW_ANON=1): {err}");
        }
        Err(err) => panic!(
            "CDP must be reachable for live CDP E2E (set VIDCLI_LIVE_ALLOW_ANON=1 to bypass): {err}"
        ),
    }

    let expect_subtitles = std::env::var("VIDCLI_LIVE_EXPECT_SUBTITLES").as_deref() == Ok("1");

    let targets = [
        ("youtube", "VIDCLI_LIVE_YOUTUBE_URL"),
        ("bilibili", "VIDCLI_LIVE_BILIBILI_URL"),
        ("douyin", "VIDCLI_LIVE_DOUYIN_URL"),
        ("xiaohongshu", "VIDCLI_LIVE_XHS_URL"),
        ("twitter", "VIDCLI_LIVE_TWITTER_URL"),
    ];

    let mut executed = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for (name, env_key) in targets {
        let Ok(url) = std::env::var(env_key) else {
            continue;
        };
        if url.trim().is_empty() {
            continue;
        }
        executed += 1;
        eprintln!("[live:{name}] inspecting {url}");
        let info = match vidcli.inspect(&url).await {
            Ok(info) => info,
            Err(e) => {
                eprintln!("[live:{name}] FAILED inspect: {e}");
                failures.push(format!("{name}: inspect failed: {e}"));
                continue;
            }
        };
        if info.id.is_empty() {
            failures.push(format!("{name}: empty media id"));
            continue;
        }

        let req = AsrRequest {
            audio: AudioRequest {
                output_dir: dir.path().join(name),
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
        let bundle = match vidcli.fetch_for_asr(&url, &req).await {
            Ok(bundle) => bundle,
            Err(e) => {
                eprintln!("[live:{name}] FAILED fetch_for_asr: {e}");
                failures.push(format!("{name}: fetch_for_asr failed: {e}"));
                continue;
            }
        };
        let Some(audio) = bundle.audio else {
            failures.push(format!("{name}: expected audio output"));
            continue;
        };
        if audio.file_size == 0 {
            failures.push(format!("{name}: empty audio output"));
            continue;
        }
        let probe = match vidcli.probe_audio(&audio.path) {
            Ok(p) => p,
            Err(e) => {
                failures.push(format!("{name}: probe_audio failed: {e}"));
                continue;
            }
        };
        if probe.sample_rate != 16_000 || probe.channels != 1 || probe.codec != "pcm" {
            failures.push(format!(
                "{name}: unexpected probe sr={} ch={} codec={}",
                probe.sample_rate, probe.channels, probe.codec
            ));
            continue;
        }
        if expect_subtitles
            && !bundle
                .subtitles
                .iter()
                .any(|t| !t.plain_text.trim().is_empty())
        {
            failures.push(format!("{name}: expected non-empty subtitles"));
            continue;
        }
        eprintln!(
            "[live:{name}] ok: audio={} ({} bytes), subtitles={}, warnings={:?}",
            audio.path.display(),
            audio.file_size,
            bundle.subtitles.len(),
            bundle.warnings
        );
    }

    assert!(
        executed > 0,
        "VIDCLI_LIVE_E2E=1 set, but no VIDCLI_LIVE_*_URL env var was provided"
    );
    assert!(
        failures.is_empty(),
        "live E2E failures:\n{}",
        failures.join("\n")
    );
}
