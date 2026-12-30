use super::*;

#[test]
fn playthrough_validation_rejects_bad_extension_resolution_and_fps() {
    assert!(ensure_mp4_extension(Path::new("/tmp/out.wav")).is_err());
    assert!(ensure_mp4_extension(Path::new("/tmp/out")).is_err());
    assert!(ensure_mp4_extension(Path::new("/tmp/out.mp4")).is_ok());
    assert!(ensure_mp4_extension(Path::new("/tmp/out.MP4")).is_ok());

    let base = PlaythroughRequest {
        output_path: "/tmp/out.mp4".into(),
        export_id: None,
        width: None,
        height: None,
        fps: None,
        encoding: None,
    };
    assert_eq!(
        VideoSpec::from_request(&base).unwrap(),
        VideoSpec {
            width: 1280,
            height: 720,
            fps: 30
        }
    );
    for (width, height) in [(640, 360), (1080, 1080), (1600, 900), (1920, 1080)] {
        let spec = VideoSpec::from_request(&PlaythroughRequest {
            width: Some(width),
            height: Some(height),
            ..base.clone()
        })
        .unwrap();
        assert_eq!((spec.width, spec.height), (width, height));
    }
    assert!(
        VideoSpec::from_request(&PlaythroughRequest {
            width: Some(1281),
            ..base.clone()
        })
        .is_err()
    );
    assert!(
        VideoSpec::from_request(&PlaythroughRequest {
            height: Some(200),
            ..base.clone()
        })
        .is_err()
    );
    assert!(
        VideoSpec::from_request(&PlaythroughRequest {
            fps: Some(120),
            ..base
        })
        .is_err()
    );
}

#[test]
fn clock_seeks_without_drift_and_includes_the_last_hold() {
    for fps in [15, 24, 25, 30, 60] {
        let duration = 162.037_f64;
        let count = (duration * f64::from(fps)).ceil() as u64;
        assert_eq!(frame_time(0, count, duration, fps), 0.);
        assert_eq!(frame_time(count - 1, count, duration, fps), duration);
        for i in (1..count - 1).rev() {
            assert!((frame_time(i, count, duration, fps) * f64::from(fps) - i as f64).abs() < 1e-9);
        }
    }
    assert_eq!(frame_time(0, 1, 0.01, 15), 0.);
}

fn project() -> Arc<AppState> {
    let state = Arc::new(AppState::new());
    let mut inner = state.lock_inner();
    inner.project = oc_dsl::authored::parse(
        r#"@project "Short Preview"
  tempo: 240
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2}
@clip bar1
  - v | preset: tone
    @0 C4 h

@track lead
  clip: bar1 [0 - 2]
"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    inner.audio.sample_rate = 16_000;
    drop(inner);
    state
}

fn request(path: &Path) -> PlaythroughRequest {
    PlaythroughRequest {
        output_path: path.to_string_lossy().into_owned(),
        export_id: None,
        width: Some(640),
        height: Some(360),
        fps: Some(15),
        encoding: None,
    }
}

// A test frame source exercises the encoder, never a second arrangement renderer.
struct Swatch {
    pixels: Vec<u8>,
    plan: CapturePlan,
    first: Box<dyn Fn() -> Result<(), ExportError>>,
}

impl FrameSource for Swatch {
    fn capture(&mut self, seconds: f64, _: &CancelToken) -> Result<&[u8], ExportError> {
        if seconds == 0.0 {
            (self.first)()?;
        }
        let spec = self.plan.spec;
        let gray = (seconds / self.plan.duration * 240.) as u8;
        self.pixels
            .resize((spec.width * spec.height * 4) as usize, 0);
        self.pixels.fill(gray);
        Ok(&self.pixels)
    }
}

fn plain(plan: CapturePlan, _: &CancelToken) -> Result<Swatch, ExportError> {
    assert_eq!(plan.tracks, 1);
    Ok(Swatch {
        pixels: Vec::new(),
        plan,
        first: Box::new(|| Ok(())),
    })
}

#[tokio::test]
async fn failed_export_preserves_destination_and_releases_reservation() {
    let state = project();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("existing.mp4");
    std::fs::write(&target, b"original").unwrap();
    let pristine = || {
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    };
    let missing = FfmpegBinary {
        path: dir.path().join("absent"),
        video_encoder: VideoEncoder::X264,
    };
    let id = state.reserve_audio_export().unwrap();
    assert!(state.request_export_cancel(Some(&id)));
    let mut req = request(&target);
    req.export_id = Some(id);
    let result = export_playthrough_with_ffmpeg(&state, req, None, missing.clone(), plain).await;
    assert!(matches!(result, Err(ExportError::Cancelled(_))));
    pristine();
    let err = export_playthrough_with_ffmpeg(&state, request(&target), None, missing, plain)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("failed to start FFmpeg"), "{err}");
    pristine();
    #[cfg(unix)]
    {
        let child = FfmpegBinary {
            path: "false".into(),
            video_encoder: VideoEncoder::X264,
        };
        let err = export_playthrough_with_ffmpeg(&state, request(&target), None, child, plain)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("failed streaming")
                || err.to_string().contains("MP4 encoding failed"),
            "{err}"
        );
        pristine();
    }
    let Ok(bin) = probe_ffmpeg() else { return };
    for failure in ["capture", "cancel", "edit"] {
        let mut req = request(&target);
        let id = state.reserve_audio_export().unwrap();
        req.export_id = Some(id.clone());
        let trigger = Arc::clone(&state);
        let err = export_playthrough_with_ffmpeg(&state, req, None, bin.clone(), move |plan, _| {
            Ok(Swatch {
                pixels: Vec::new(),
                plan,
                first: Box::new(move || {
                    match failure {
                        "capture" => return Err("recording view closed".to_string().into()),
                        "cancel" => assert!(trigger.request_export_cancel(Some(&id))),
                        _ => trigger.lock_inner().content_epoch += 1,
                    }
                    Ok(())
                }),
            })
        })
        .await
        .unwrap_err();
        match failure {
            "capture" => assert!(err.to_string().contains("recording view closed"), "{err}"),
            "cancel" => assert!(matches!(err, ExportError::Cancelled(_))),
            _ => assert!(err.to_string().contains("project"), "{err}"),
        }
        pristine();
    }
}

#[tokio::test]
async fn muxes_the_exact_frame_count_in_clock_order() {
    let Ok(bin) = probe_ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("movie.mp4");
    let result =
        export_playthrough_with_ffmpeg(&project(), request(&target), None, bin.clone(), plain)
            .await
            .unwrap();
    assert_eq!(result.frames, (result.duration_seconds * 15.).ceil() as u64);
    assert_eq!(result.sample_rate, 16_000);
    let decoded = Command::new(bin.path)
        .args(["-v", "error", "-i"])
        .arg(&target)
        .args([
            "-vf",
            "scale=1:1",
            "-pix_fmt",
            "gray",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(decoded.status.success(), "{:?}", decoded.stderr);
    assert_eq!(decoded.stdout.len() as u64, result.frames);
    assert!(decoded.stdout[0] < 10 && *decoded.stdout.last().unwrap() > 226);
    assert!(decoded.stdout.windows(2).all(|pair| pair[0] <= pair[1]));
}

#[test]
fn playthrough_rates_are_encoder_specific_and_mutually_exclusive() {
    use VideoEncoder::*;
    use encoding::VideoRate;
    let encoders = " V..... libx264rgb\n V..... mpeg4\n V....D h264_videotoolbox";
    assert_eq!(
        VideoEncoder::detect(&format!("{encoders}\n A..... aac_at")),
        None
    );
    let encoders = format!("{encoders}\n A..... aac");
    assert_eq!(VideoEncoder::detect(&encoders), Some(VideoToolbox));
    assert_eq!(
        VideoEncoder::detect(&format!("{encoders}\n V....D libx264")),
        Some(X264)
    );
    let args = |encoder: VideoEncoder, setting| {
        let mut cmd = Command::new("ffmpeg");
        encoder.apply(&mut cmd, encoder.configure(setting).unwrap());
        cmd.get_args()
            .map(|s| s.to_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        args(X264, None),
        [
            "-c:v", "libx264", "-preset", "fast", "-crf", "20", "-c:a", "aac", "-b:a", "192k"
        ]
    );
    for encoder in [X264, VideoToolbox, Mpeg4] {
        let options = encoder.choices();
        let config = |video| Encoding {
            video,
            audio_kbps: 256,
        };
        for &crf in options.quality_levels {
            let params = args(encoder, Some(config(VideoRate::Quality { crf })));
            assert!(
                params
                    .windows(2)
                    .any(|pair| pair == ["-crf", &crf.to_string()])
            );
            assert!(!params.iter().any(|s| s == "-b:v"));
        }
        if encoder != X264 {
            assert!(encoder.configure(Some(X264.choices().defaults)).is_err());
            assert_eq!(
                args(encoder, None),
                ["-c:v", encoder.name(), "-c:a", "aac", "-b:a", "192k"]
            );
        }
        for kbps in [
            options.min_video_kbps,
            options.initial_video_kbps,
            options.max_video_kbps,
        ] {
            let params = args(encoder, Some(config(VideoRate::Target { kbps })));
            assert!(!params.iter().any(|s| s == "-crf"));
            assert!(
                params
                    .windows(2)
                    .any(|pair| pair == ["-b:v", &format!("{kbps}k")])
            );
            assert!(params.ends_with(&["-b:a".into(), "256k".into()]));
        }
        for kbps in [options.min_video_kbps - 1, options.max_video_kbps + 1] {
            assert!(
                encoder
                    .configure(Some(config(VideoRate::Target { kbps })))
                    .is_err()
            );
        }
        assert!(
            encoder
                .configure(Some(Encoding {
                    audio_kbps: 0,
                    ..options.defaults
                }))
                .is_err()
        );
    }
    assert!(
        serde_json::from_str::<Encoding>(
            r#"{"video":{"mode":"target","kbps":8000,"crf":17},"audio_kbps":256}"#
        )
        .is_err()
    );
}

#[tokio::test]
async fn encoding_is_validated_before_render_and_carries_through_publication() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.mp4");
    let state = project();
    let mut req = request(&target);
    let bin = FfmpegBinary {
        path: dir.path().join("absent"),
        video_encoder: VideoEncoder::X264,
    };
    req.encoding = Some(Encoding {
        video: encoding::VideoRate::Target { kbps: 0 },
        audio_kbps: 192,
    });
    let invalid = export_playthrough_with_ffmpeg(
        &state,
        req.clone(),
        None,
        bin,
        |_, _| -> Result<Swatch, ExportError> { panic!("invalid setting reached capture") },
    )
    .await;
    assert!(invalid.unwrap_err().to_string().contains("video rate"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let Ok(bin) = probe_ffmpeg() else { return };
    req.encoding = Some(Encoding {
        video: encoding::VideoRate::Target { kbps: 1250 },
        audio_kbps: 128,
    });
    let recorded = export_playthrough_with_ffmpeg(&state, req.clone(), None, bin, plain)
        .await
        .unwrap();
    assert_eq!(Some(recorded.encoding), req.encoding);
    assert_eq!(recorded.bytes, target.metadata().unwrap().len());
}
