//! Comprehensive unit & integration tests for `studio-media`.

use image::{ImageBuffer, ImageFormat, Rgba, RgbaImage};
use serde_json::json;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use studio_media::audio_sync::{
    build_sfx_chunk_filtergraph, build_story_timeline, clamp_atempo, compute_video_driven_atempo,
    sync_master_voiceover, SyncMode, SyncOptions,
};
use studio_media::bgm::{
    build_bgm_ducking_filtergraph, list_music_tracks, resolve_default_bgm, select_bgm_track,
    BgmDuckingOptions,
};
use studio_media::error::MediaError;
use studio_media::ffmpeg::{
    build_assemble_command_args, build_assemble_filters, clip_duration_seconds,
    compute_video_delogo_box, ffmpeg_video_encode_args, format_concat_entry, parse_astats_output,
    probe_video_dimensions, slice_video_segment, to_ffmpeg_posix_path, AssemblePlanItem,
};
use studio_media::image_ops::{
    clean_chroma_green_rgba, compose_thumbnail_with_hook, extract_transparent_rgba,
    maybe_apply_chroma_cutout, maybe_apply_chroma_cutout_with_flag, remove_image_watermark,
    rgb_to_hsv_opencv,
};
use studio_media::mode_b::{
    build_composition, build_dynamic_scene_spec, discover_action_templates,
    extract_template_placeholders, list_mode_b_templates, motion_capability,
    register_novel_action_template, resolve_template, SceneSpec, MAX_CLIP_DURATION_SECONDS,
};
use studio_media::mode_b_contract::{
    assert_valid_template, extract_layers, validate_template, OPTIONAL_FIELDS, REQUIRED_FIELDS,
};
use tempfile::TempDir;

fn encode_png(img: &RgbaImage) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    img.write_to(&mut cursor, ImageFormat::Png)
        .expect("encode synthetic png");
    cursor.into_inner()
}

fn decode_png(bytes: &[u8]) -> RgbaImage {
    image::load_from_memory(bytes)
        .expect("decode output png")
        .to_rgba8()
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

// ---------------------------------------------------------------------------
// 1. FFmpeg path & helper tests
// ---------------------------------------------------------------------------

#[test]
fn to_ffmpeg_posix_path_strips_windows_verbatim_prefix() {
    assert_eq!(
        to_ffmpeg_posix_path(Path::new(
            r"\\?\F:\truyen_ma\nightmare_studio\data\clip.mp4"
        )),
        "F:/truyen_ma/nightmare_studio/data/clip.mp4"
    );
    assert_eq!(
        to_ffmpeg_posix_path(Path::new(r"\\?\UNC\server\share\dir\file.wav")),
        "//server/share/dir/file.wav"
    );
    assert_eq!(
        to_ffmpeg_posix_path(Path::new(r"C:\tmp\seg-001.wav")),
        "C:/tmp/seg-001.wav"
    );
    assert_eq!(
        format_concat_entry(Path::new(r"\\?\F:\it's\clip.mp4")),
        r"file 'F:/it'\''s/clip.mp4'"
    );
}

#[test]
fn ffmpeg_encode_args_select_gpu_or_cpu() {
    let gpu = ffmpeg_video_encode_args(true, 19);
    assert!(gpu.contains(&"h264_nvenc".to_string()));
    assert!(gpu.contains(&"-cq".to_string()));
    assert!(gpu.contains(&"19".to_string()));
    assert!(gpu.contains(&"yuv420p".to_string()));

    let cpu = ffmpeg_video_encode_args(false, 20);
    assert!(cpu.contains(&"libx264".to_string()));
    assert!(cpu.contains(&"-crf".to_string()));
    assert!(cpu.contains(&"20".to_string()));
    assert!(cpu.contains(&"yuv420p".to_string()));
}

#[test]
fn assemble_filters_and_command_avoid_filter_complex_stream_copy_bug() {
    let plan = vec![
        AssemblePlanItem {
            scene_number: 1,
            start_seconds: 0.0,
            end_seconds: 4.0,
            playback_rate: 1.0,
            transition: "cut".to_string(),
        },
        AssemblePlanItem {
            scene_number: 2,
            start_seconds: 0.5,
            end_seconds: 5.5,
            playback_rate: 1.25,
            transition: "cut".to_string(),
        },
    ];
    let filters = build_assemble_filters(&plan, &[true, false]).expect("valid filters");
    assert_eq!(filters.len(), 4);
    assert!(filters[0].contains("[0:v]trim=start=0:end=4"));
    assert!(filters[1].contains("atempo=1,aformat=sample_rates=48000:channel_layouts=stereo[a0]"));
    assert!(filters[3].contains("anullsrc=channel_layout=stereo:sample_rate=48000"));
    assert!(filters[3].contains("duration=4"));

    let clips = vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")];
    let cmd = build_assemble_command_args(
        &plan,
        &clips,
        &[true, false],
        Path::new("out.mp4"),
        false,
        18,
    )
    .expect("valid command");
    assert!(cmd.contains(&"-filter_complex".to_string()));
    assert!(cmd.contains(&"libx264".to_string()));
    assert!(!cmd.contains(&"copy".to_string()));
}

#[test]
fn parse_astats_prefers_overall_section() {
    let stderr = r#"
[Parsed_astats_0 @ 000] Channel: 1
[Parsed_astats_0 @ 000] Peak level dB: -9.500000
[Parsed_astats_0 @ 000] RMS level dB: -21.200000
[Parsed_astats_0 @ 000] Overall
[Parsed_astats_0 @ 000] DC offset: 0.000123
[Parsed_astats_0 @ 000] Peak level dB: -3.250000
[Parsed_astats_0 @ 000] RMS level dB: -16.750000
[Parsed_astats_0 @ 000] Dynamic range: 48.000000
[Parsed_astats_0 @ 000] Flat factor: 0.000000
"#;
    let stats = parse_astats_output(stderr);
    assert_eq!(stats.peak_db, Some(-3.25));
    assert_eq!(stats.rms_db, Some(-16.75));
    assert_eq!(stats.dc_offset, Some(0.000123));
    assert_eq!(stats.dynamic_range_db, Some(48.0));
    assert!(!stats.is_silent(-60.0));

    let silent = parse_astats_output("Overall\nPeak level dB: -inf\nRMS level dB: -inf\n");
    assert!(silent.is_silent(-60.0));
}

#[test]
fn compute_video_delogo_box_stays_inside_frame() {
    let (x, y, w, h) = compute_video_delogo_box(1280, 720).expect("box");
    assert!(x >= 1 && y >= 1);
    assert!(x + w < 1280);
    assert!(y + h < 720);
    assert!(compute_video_delogo_box(4, 4).is_none());
}

// ---------------------------------------------------------------------------
// 2. Pure-Rust image ops tests
// ---------------------------------------------------------------------------

#[test]
fn rgb_to_hsv_matches_opencv_scale() {
    assert_eq!(rgb_to_hsv_opencv(0, 255, 0), (60, 255, 255));
    assert_eq!(rgb_to_hsv_opencv(255, 0, 0), (0, 255, 255));
    assert_eq!(rgb_to_hsv_opencv(0, 0, 255), (120, 255, 255));
    assert_eq!(rgb_to_hsv_opencv(0, 0, 0), (0, 0, 0));
    assert_eq!(rgb_to_hsv_opencv(255, 255, 255), (0, 0, 255));
}

#[test]
fn clean_chroma_green_zeroes_transparent_rgb_and_preserves_muted_olive() {
    let mut img = RgbaImage::from_pixel(40, 40, Rgba([0, 255, 0, 255]));
    // Draw a muted olive coat block in center (H~36/low excess, must remain opaque!)
    for y in 12..28 {
        for x in 12..28 {
            img.put_pixel(x, y, Rgba([92, 102, 58, 255]));
        }
    }
    // Add an enclosed chroma-green pocket inside the olive block
    for y in 18..22 {
        for x in 18..22 {
            img.put_pixel(x, y, Rgba([0, 255, 0, 255]));
        }
    }
    // Place a skin-tone pixel with mild green spill right on the outer edge of the coat (x=12, y=15)
    // (green_excess=20 < 24 so it stays opaque as halo instead of fringe-keyed, and gets clamped to <= 180)
    img.put_pixel(12, 15, Rgba([180, 200, 140, 255]));

    let raw = encode_png(&img);
    let cleaned = clean_chroma_green_rgba(&raw).expect("chroma clean");
    let out = decode_png(&cleaned);

    // Outer green corner is fully transparent with zeroed RGB
    assert_eq!(*out.get_pixel(0, 0), Rgba([0, 0, 0, 0]));
    assert_eq!(*out.get_pixel(39, 39), Rgba([0, 0, 0, 0]));

    // Enclosed green pocket is also keyed out with zeroed RGB
    assert_eq!(*out.get_pixel(20, 20), Rgba([0, 0, 0, 0]));

    // Interior muted olive pixels remain opaque!
    assert_eq!(out.get_pixel(15, 15)[3], 255);
    assert_eq!(out.get_pixel(25, 25)[3], 255);

    // Halo pixel green spill was clamped to <= max(r, b)
    let spill = out.get_pixel(12, 15);
    assert!(spill[3] > 0);
    assert!(
        spill[1] <= spill[0].max(spill[2]),
        "expected green spill clamped, got {spill:?}"
    );
}

#[test]
fn maybe_apply_chroma_cutout_checks_opacity_and_green_corners() {
    // 1. Opaque with green backdrop -> cutout applied
    let mut green = RgbaImage::from_pixel(24, 24, Rgba([10, 245, 20, 255]));
    for y in 8..16 {
        for x in 8..16 {
            green.put_pixel(x, y, Rgba([180, 60, 50, 255]));
        }
    }
    let (cut, applied) = maybe_apply_chroma_cutout_with_flag(&encode_png(&green)).expect("cutout");
    assert!(applied);
    let cut_img = decode_png(&cut);
    assert_eq!(*cut_img.get_pixel(0, 0), Rgba([0, 0, 0, 0]));
    assert!(cut_img.get_pixel(12, 12)[3] > 200);

    // Also verify single-return wrapper
    let cut_only = maybe_apply_chroma_cutout(&encode_png(&green)).expect("cutout wrapper");
    assert_eq!(decode_png(&cut_only).get_pixel(0, 0)[3], 0);

    // 2. Non-green dark image -> untouched
    let dark = RgbaImage::from_pixel(24, 24, Rgba([18, 22, 30, 255]));
    let (_, applied_dark) =
        maybe_apply_chroma_cutout_with_flag(&encode_png(&dark)).expect("dark skip");
    assert!(!applied_dark);

    // 3. Already transparent PNG -> untouched
    let mut trans = RgbaImage::from_pixel(24, 24, Rgba([0, 255, 0, 255]));
    trans.put_pixel(10, 10, Rgba([0, 0, 0, 120]));
    let (_, applied_trans) =
        maybe_apply_chroma_cutout_with_flag(&encode_png(&trans)).expect("trans skip");
    assert!(!applied_trans);
}

#[test]
fn extract_transparent_rgba_border_flood_fills_solid_non_green_backdrop() {
    let mut img = RgbaImage::from_pixel(32, 32, Rgba([20, 24, 34, 255]));
    // White ring enclosing an interior patch matching the background color
    for y in 8..24 {
        for x in 8..24 {
            if x == 8 || x == 23 || y == 8 || y == 23 {
                img.put_pixel(x, y, Rgba([230, 225, 215, 255]));
            }
        }
    }
    let out = decode_png(&extract_transparent_rgba(&encode_png(&img)).expect("flood fill"));
    // Outer border removed & RGB zeroed
    assert_eq!(*out.get_pixel(0, 0), Rgba([0, 0, 0, 0]));
    // White ring preserved
    assert!(out.get_pixel(8, 12)[3] > 150);
    // Enclosed interior patch is NOT connected to border, so stays opaque!
    assert_eq!(out.get_pixel(16, 16)[3], 255);
}

#[test]
fn remove_image_watermark_inpaints_bright_corner_star() {
    let tmp = TempDir::new().expect("tempdir");
    let img_path = tmp.path().join("scene.png");
    let mut img: RgbaImage = ImageBuffer::from_pixel(200, 150, Rgba([16, 18, 24, 255]));
    // Paint a bright 10x10 star watermark in the bottom-right 16% corner (x in 168..200, y in 120..150)
    for y in 130..140 {
        for x in 178..188 {
            img.put_pixel(x, y, Rgba([235, 238, 245, 255]));
        }
    }
    img.save(&img_path).expect("save dark image with star");

    remove_image_watermark(&img_path).expect("watermark removal");
    let cleaned = image::open(&img_path).expect("reopen").to_rgb8();
    let center = cleaned.get_pixel(183, 135);
    let luma = 0.299 * center[0] as f32 + 0.587 * center[1] as f32 + 0.114 * center[2] as f32;
    assert!(
        luma < 45.0,
        "expected bright corner star to be inpainted dark, got pixel={center:?} luma={luma}"
    );
}

#[test]
fn compose_thumbnail_with_hook_produces_1280x720_jpeg_under_limit() {
    let tmp = TempDir::new().expect("tempdir");
    let src = tmp.path().join("src.png");
    let out = tmp.path().join("thumb.jpg");

    let mut base = RgbaImage::from_pixel(1920, 1080, Rgba([40, 52, 74, 255]));
    // Add bright texture on right side to verify subject stays visible while left darkens
    for y in 0..1080 {
        for x in 960..1920 {
            base.put_pixel(x, y, Rgba([150, 165, 190, 255]));
        }
    }
    base.save(&src).expect("save src");

    let lines = vec!["DO NOT OPEN".to_string(), "THE BASEMENT".to_string()];
    let result = compose_thumbnail_with_hook(&src, &out, &lines, 1).expect("compose thumb");
    assert_eq!(result, out);
    let meta = std::fs::metadata(&out).expect("stat thumb");
    assert!(
        meta.len() > 10_000,
        "thumbnail suspiciously tiny: {}",
        meta.len()
    );
    assert!(
        meta.len() < 1_950_000,
        "thumbnail exceeds 1.95MB: {}",
        meta.len()
    );

    let decoded = image::open(&out).expect("open jpg").to_rgb8();
    assert_eq!(decoded.dimensions(), (1280, 720));
    // Verify left edge is darkened by vignette
    let left_px = decoded.get_pixel(10, 10);
    assert!(
        left_px[0] < 25 && left_px[1] < 25,
        "expected vignette on left, got {left_px:?}"
    );
    // Verify blood-crimson accent pixels exist on left half for line index 1
    let mut crimson_hits = 0usize;
    for y in 200..600 {
        for x in 50..680 {
            let p = decoded.get_pixel(x, y);
            if p[0] > 180 && p[1] < 80 && p[2] < 80 {
                crimson_hits += 1;
            }
        }
    }
    assert!(
        crimson_hits > 100,
        "expected crimson accent hook text, found {crimson_hits} px"
    );
}

// ---------------------------------------------------------------------------
// 3. BGM & Audio Sync tests
// ---------------------------------------------------------------------------

#[test]
fn bgm_filtergraph_and_track_selection() {
    let opts = BgmDuckingOptions {
        bgm_volume: 0.48,
        fade_out_start: Some(56.0),
        lowpass_hz: 9500,
        normalize_bgm: true,
        ..BgmDuckingOptions::default()
    };
    let fg = build_bgm_ducking_filtergraph(&opts).expect("valid bgm fg");
    assert!(fg.contains("loudnorm=I=-18:TP=-1.5:LRA=11"));
    assert!(fg.contains("afade=t=out:st=56.00:d=4.00"));
    assert!(fg.contains("sidechaincompress="));
    assert!(fg.contains("volume=0.480"));
    assert!(fg.contains("lowpass=f=9500"));

    assert!(build_bgm_ducking_filtergraph(&BgmDuckingOptions {
        bgm_volume: 0.0,
        ..BgmDuckingOptions::default()
    })
    .is_err());

    let tmp = TempDir::new().expect("tempdir");
    std::fs::write(tmp.path().join("z_other.mp3"), b"x").expect("write");
    std::fs::write(tmp.path().join("00_starter_abyss_drone.mp3"), b"x").expect("write");
    std::fs::write(tmp.path().join("notes.txt"), b"x").expect("write");
    assert_eq!(list_music_tracks(tmp.path()).len(), 2);
    assert!(resolve_default_bgm(tmp.path())
        .expect("default")
        .ends_with("00_starter_abyss_drone.mp3"));
    std::fs::write(tmp.path().join("ES_Ambient Horror_01.wav"), b"x").expect("write");
    assert!(resolve_default_bgm(tmp.path())
        .expect("preferred")
        .ends_with("ES_Ambient Horror_01.wav"));
    assert!(select_bgm_track(tmp.path(), 3).is_some());
}

#[test]
fn audio_sync_atempo_sfx_filtergraph_and_story_timeline() {
    assert_eq!(clamp_atempo(0.2), 0.5);
    assert_eq!(clamp_atempo(3.5), 2.0);
    assert_eq!(clamp_atempo(f64::NAN), 1.0);
    assert_eq!(compute_video_driven_atempo(4.0, 5.0), None);
    let sped = compute_video_driven_atempo(6.0, 5.0).expect("needs speedup");
    assert!((1.0..=1.35).contains(&sped));

    let fg = build_sfx_chunk_filtergraph(2, &[(1200, 3.0, 0.85), (4500, 2.5, 0.65)]);
    assert!(fg.contains("loudnorm=I=-16:TP=-1.5:LRA=11"));
    assert!(fg.contains("adelay=1200|1200[sfx1]"));
    assert!(fg.contains("adelay=4500|4500[sfx2]"));
    assert!(fg.contains("amix=inputs=3:duration=first:normalize=0"));

    // Story timeline with alignment JSON (no ffprobe required when alignment provides spans)
    let tmp = TempDir::new().expect("tempdir");
    let audio_dir = tmp.path().join("audio_story");
    std::fs::create_dir_all(&audio_dir).expect("mkdir");
    std::fs::write(audio_dir.join("scene-001.mp3"), b"fake").expect("write");
    std::fs::write(audio_dir.join("scene-002.mp3"), b"fake").expect("write");
    let align_path = tmp.path().join("story_alignment.json");
    std::fs::write(
        &align_path,
        json!({
            "chunks": [{
                "spans": [
                    {"scene_number": 1, "start_s": 0.0, "end_s": 4.2},
                    {"scene_number": 2, "start_s": 4.2, "end_s": 9.7}
                ]
            }]
        })
        .to_string(),
    )
    .expect("write align");

    let edl = vec![
        AssemblePlanItem {
            scene_number: 1,
            start_seconds: 0.0,
            end_seconds: 5.0,
            playback_rate: 1.0,
            transition: "cut".to_string(),
        },
        AssemblePlanItem {
            scene_number: 2,
            start_seconds: 0.0,
            end_seconds: 6.0,
            playback_rate: 1.0,
            transition: "cut".to_string(),
        },
    ];
    let timeline =
        build_story_timeline(&edl, &audio_dir, Some(&align_path)).expect("story timeline");
    assert_eq!(timeline.len(), 2);
    assert!((timeline[0].rendered_duration - 4.2).abs() < 1e-6);
    assert!((timeline[1].start_time - 4.2).abs() < 1e-6);
    assert!((timeline[1].rendered_duration - 5.5).abs() < 1e-6);

    // Missing voiceover file must fail closed (never silence fallback!)
    std::fs::remove_file(audio_dir.join("scene-002.mp3")).expect("remove");
    assert!(build_story_timeline(&edl, &audio_dir, Some(&align_path)).is_err());
}

// ---------------------------------------------------------------------------
// 4. Mode B Contract tests (including ALL real templates/mode_b/*.html)
// ---------------------------------------------------------------------------

#[test]
fn mode_b_contract_constants_and_d94_z_index_rule() {
    assert_eq!(REQUIRED_FIELDS.len(), 4);
    assert_eq!(OPTIONAL_FIELDS.len(), 7);

    let bad_html = r#"
    <div id="root" data-composition-id="s1" data-width="1920" data-height="1080">
      <div id="bg" data-layer="background" data-start="0" data-duration="5" data-track-index="0"></div>
      <div id="char" class="layer-character" data-start="0" data-duration="5" style="z-index: auto;"></div>
    </div>"#;
    let violations = validate_template(bad_html);
    assert_eq!(violations.len(), 2, "violations: {violations:?}");
    assert!(violations[0].contains("data-track-index"));
    assert!(violations[1].contains("non-numeric CSS 'z-index'"));
    assert!(assert_valid_template(bad_html).is_err());

    let css_html = r#"
    <style>
      .layer-background { z-index: 1; }
      #hero { z-index: 15; }
      .layer-character { z-index: 5; }
    </style>
    <div data-composition-id="s1" data-width="1920" data-height="1080">
      <div class="layer-background clip" data-start="0" data-duration="4.5"></div>
      <div id="hero" class="layer-character" data-start="0" data-duration="4.5"></div>
    </div>"#;
    assert_valid_template(css_html).expect("valid css template");
    let layers = extract_layers(css_html);
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].z_index, Some(1));
    assert!(layers[0].has_clip_class);
    assert_eq!(layers[1].z_index, Some(15)); // #id beats .class
}

#[test]
fn mode_b_contract_validates_all_real_templates_in_repo() {
    let templates_dir = repo_root().join("templates").join("mode_b");
    let files = list_mode_b_templates(&templates_dir);
    assert!(
        !files.is_empty(),
        "expected real templates in {}",
        templates_dir.display()
    );

    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let raw_html = std::fs::read_to_string(&path).expect("read template");
        let placeholders = extract_template_placeholders(&raw_html);

        let mut spec = SceneSpec::new(1, 6.0, name).expect("valid spec");
        for asset_key in placeholders.assets {
            spec.assets
                .insert(asset_key.clone(), format!("{asset_key}.png"));
        }
        for var_key in placeholders.variables {
            let val = if var_key.contains("keyframes") {
                "0% { opacity: 0; } 100% { opacity: 1; }"
            } else if var_key.contains("origin") {
                "50% 50%"
            } else if var_key.contains("height") {
                "90%"
            } else {
                "0"
            };
            spec.variables.insert(var_key, json!(val));
        }
        let composed =
            build_composition(&spec, &raw_html, None, None, None, None).expect("build composition");
        let violations = validate_template(&composed);
        assert!(
            violations.is_empty(),
            "Template '{name}' failed Mode B contract: {violations:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Mode B SceneSpec, path traversal, composition & action registry tests
// ---------------------------------------------------------------------------

#[test]
fn scene_spec_hard_clamps_duration_to_10_seconds() {
    let s1 = SceneSpec::new(1, 15.0, "comic_scene_v2.html").expect("clamped");
    assert_eq!(s1.duration_seconds, MAX_CLIP_DURATION_SECONDS);
    assert_eq!(s1.duration_seconds, 10.0);

    let s2 = SceneSpec::from_json(r#"{"number": 3, "duration": 22.5, "template": "t.html"}"#)
        .expect("from_json clamped");
    assert_eq!(s2.scene_number, 3);
    assert_eq!(s2.duration_seconds, 10.0);

    assert!(SceneSpec::new(0, 5.0, "t.html").is_err());
    assert!(SceneSpec::new(1, 0.0, "t.html").is_err());
    assert!(SceneSpec::new(1, -2.0, "t.html").is_err());
    assert!(SceneSpec::new(1, f64::NAN, "t.html").is_err());
}

#[test]
fn resolve_template_and_build_composition_reject_path_traversal() {
    let tmp = TempDir::new().expect("tempdir");
    let tpl_dir = tmp.path().join("templates");
    let assets_dir = tmp.path().join("assets");
    std::fs::create_dir_all(&tpl_dir).expect("mkdir templates");
    std::fs::create_dir_all(&assets_dir).expect("mkdir assets");
    std::fs::write(tmp.path().join("secret.html"), "<secret/>").expect("write secret");
    let valid_tpl = r#"<div data-composition-id="x" data-width="1920" data-height="1080">
  <img data-layer="background" src="{{assets.background}}" data-start="0" data-duration="5" style="z-index:0">
  <img data-layer="character" src="{{assets.character}}" data-start="0" data-duration="5">
</div>"#;
    std::fs::write(tpl_dir.join("ok.html"), valid_tpl).expect("write ok");

    // Traversal attempts must fail with PathTraversal
    assert!(matches!(
        resolve_template("../secret.html", &tpl_dir),
        Err(MediaError::PathTraversal(_))
    ));
    assert!(matches!(
        resolve_template("sub/../../secret.html", &tpl_dir),
        Err(MediaError::PathTraversal(_))
    ));
    let abs = tmp.path().join("secret.html");
    assert!(matches!(
        resolve_template(&abs.to_string_lossy(), &tpl_dir),
        Err(MediaError::PathTraversal(_))
    ));

    // Inline HTML and .html auto-append succeed
    assert!(resolve_template("<div>hi</div>", &tpl_dir).is_ok());
    assert!(resolve_template("ok", &tpl_dir).is_ok());

    // Asset traversal inside build_composition fails with PathTraversal
    let mut bad_spec = SceneSpec::new(2, 7.5, "ok.html").expect("spec");
    bad_spec
        .assets
        .insert("background".to_string(), "../secret.png".to_string());
    bad_spec
        .assets
        .insert("character".to_string(), "hero.png".to_string());
    assert!(matches!(
        build_composition(&bad_spec, valid_tpl, Some(&assets_dir), None, None, None),
        Err(MediaError::PathTraversal(_))
    ));

    // Valid build_composition expands placeholders, clamps updates, and injects missing z-index
    let mut ok_spec = SceneSpec::new(4, 12.0, "ok.html").expect("spec");
    ok_spec
        .assets
        .insert("background".to_string(), "./bg.png".to_string());
    ok_spec
        .assets
        .insert("character".to_string(), "hero.png".to_string());
    ok_spec.variables.insert("mood".to_string(), json!("dread"));

    let composed =
        build_composition(&ok_spec, valid_tpl, Some(&assets_dir), None, None, None).expect("build");
    assert!(composed.contains("data-composition-id=\"scene-004\""));
    assert!(composed.contains("data-duration=\"10\""));
    assert!(composed.contains("src=\"./bg.png\""));
    assert!(composed.contains("src=\"hero.png\""));
    assert!(composed.contains("z-index: 10;"));
    assert!(composed.contains("data-variable-values="));
    assert_valid_template(&composed).expect("composed must pass contract");
}

#[test]
fn motion_capability_and_novel_action_registry() {
    let animated = r##"
    <style>
      #root { animation: push 6s linear; }
      .layer-background { z-index: 0; animation: pan 6s linear; }
      .layer-character { z-index: 10; }
    </style>
    <div id="root" data-composition-id="s1" data-width="1920" data-height="1080">
      <div class="layer-background" data-start="0" data-duration="6"></div>
      <div id="vic" class="layer-character" data-start="0" data-duration="6"></div>
    </div>
    <script>gsap.to("#vic", { x: 40 });</script>"##;
    let rep = motion_capability(animated, None);
    assert!(rep.meets_minimum);
    assert_eq!(rep.independent_moving_layers, 2);
    assert!(rep.has_camera_move);
    assert!(rep.warnings.is_empty());

    let tmp = TempDir::new().expect("tempdir");
    // Invalid novel template is rejected without writing file
    assert!(
        register_novel_action_template("bad_one", "<div>nope</div>", tmp.path(), false).is_err()
    );
    assert!(discover_action_templates(tmp.path()).is_empty());

    let novel_html = r#"
    <div data-composition-id="{{composition_id}}" data-width="1920" data-height="1080">
      <img data-layer="background" src="{{assets.background}}" data-start="0" data-duration="{{duration}}" style="z-index:0">
      <img data-layer="character" src="{{assets.character}}" data-start="0" data-duration="{{duration}}" style="z-index:10" data-label="{{variables.label}}">
    </div>"#;
    let saved = register_novel_action_template("Mirror Crack!", novel_html, tmp.path(), false)
        .expect("save");
    assert_eq!(
        saved.file_name().and_then(|n| n.to_str()),
        Some("action_mirror_crack.html")
    );
    assert!(register_novel_action_template("mirror_crack", novel_html, tmp.path(), false).is_err());
    assert!(register_novel_action_template("mirror_crack", novel_html, tmp.path(), true).is_ok());

    let discovered = discover_action_templates(tmp.path());
    assert!(discovered.contains_key("action_mirror_crack.html"));

    // Missing variable rejected
    let missing_var_scene = json!({
        "scene_number": 5,
        "template": "action_mirror_crack.html",
        "assets": {"background": "bg.png", "character": "c.png"}
    });
    assert!(build_dynamic_scene_spec(&missing_var_scene, 8.0, tmp.path()).is_err());

    // Valid dynamic scene spec clamps duration <= 10.0s
    let ok_scene = json!({
        "scene_number": 5,
        "template": "action_mirror_crack.html",
        "assets": {"background": "bg.png", "character": "c.png"},
        "variables": {"label": "CRACK"}
    });
    let built = build_dynamic_scene_spec(&ok_scene, 14.0, tmp.path()).expect("dynamic spec");
    assert_eq!(built.scene_number, 5);
    assert_eq!(built.duration_seconds, 10.0);
}

#[test]
fn remove_image_watermark_leaves_clean_dark_image_untouched() {
    let tmp = TempDir::new().expect("tempdir");
    let img_path = tmp.path().join("clean.png");
    let img = RgbaImage::from_pixel(160, 120, Rgba([18, 20, 26, 255]));
    img.save(&img_path).expect("save");
    let before = std::fs::read(&img_path).expect("read before");
    remove_image_watermark(&img_path).expect("noop");
    let after = std::fs::read(&img_path).expect("read after");
    assert_eq!(before, after);
}

#[test]
fn render_clip_deletes_partial_mp4_when_cli_fails() {
    use studio_media::mode_b::{render_clip, RenderClipOptions};

    let tmp = TempDir::new().expect("tempdir");
    let out_mp4 = tmp.path().join("partial.mp4");
    // Pre-create a partial MP4 and pass a non-existent binary -> must clean up / fail cleanly.
    let tpl = r#"<div data-composition-id="s1" data-width="1920" data-height="1080">
  <div data-layer="background" data-start="0" data-duration="5" style="z-index:0"></div>
  <div data-layer="character" data-start="0" data-duration="5" style="z-index:10"></div>
</div>"#;
    let spec = SceneSpec::new(1, 5.0, tpl).expect("spec");
    // Use cmd.exe /C that writes junk bytes to out_mp4 and exits 1 to verify deletion on non-zero exit.
    let fake_bat = tmp.path().join("fail_hf.cmd");
    std::fs::write(
        &fake_bat,
        format!(
            "@echo off\r\necho partial > \"{}\"\r\nexit /b 1\r\n",
            out_mp4.display()
        ),
    )
    .expect("write fake cmd");
    let opts = RenderClipOptions {
        hyperframes_bin: Some(fake_bat.to_string_lossy().into_owned()),
        use_gpu: Some(false),
        ..RenderClipOptions::default()
    };
    let err = render_clip(&spec, tpl, &out_mp4, &opts);
    assert!(err.is_err(), "expected render_clip error");
    assert!(!out_mp4.exists(), "partial MP4 must be deleted on failure");
}

#[test]
fn ffmpeg_end_to_end_probe_assemble_bgm_and_concat_smoke() {
    use std::process::Command;
    use studio_media::bgm::{apply_bgm_to_video, generate_starter_dark_drone};
    use studio_media::ffmpeg::{
        assemble_clips, clip_duration_seconds, clip_has_audio, concat_audio_files,
        probe_audio_stats, probe_video_dimensions, probe_video_mp4, remove_video_watermark,
        which_bin,
    };

    let Ok(ffmpeg) = which_bin("ffmpeg") else {
        return;
    };
    if which_bin("ffprobe").is_err() {
        return;
    }

    let tmp = TempDir::new().expect("tempdir");
    let clip1 = tmp.path().join("clip1.mp4");
    let clip2 = tmp.path().join("clip2.mp4");
    // clip1: 1s video + 440Hz tone; clip2: 1s video only (no audio stream)
    let st1 = Command::new(&ffmpeg)
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=#18202c:s=320x180:d=1.0:r=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1.0:sample_rate=48000",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&clip1)
        .status()
        .expect("ffmpeg clip1");
    assert!(st1.success());

    let st2 = Command::new(&ffmpeg)
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=#241820:s=320x180:d=1.0:r=24",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-an",
        ])
        .arg(&clip2)
        .status()
        .expect("ffmpeg clip2");
    assert!(st2.success());

    assert!(clip_has_audio(&clip1).expect("probe a1"));
    assert!(!clip_has_audio(&clip2).expect("probe a2"));
    assert_eq!(probe_video_dimensions(&clip1).expect("dims"), (320, 180));
    assert!((clip_duration_seconds(&clip1).expect("dur1") - 1.0).abs() < 0.25);
    let stats = probe_audio_stats(&clip1).expect("astats");
    assert!(!stats.is_silent(-40.0));

    let assembled = tmp.path().join("assembled.mp4");
    let plan = vec![
        AssemblePlanItem {
            scene_number: 1,
            start_seconds: 0.0,
            end_seconds: 0.8,
            playback_rate: 1.0,
            transition: "cut".to_string(),
        },
        AssemblePlanItem {
            scene_number: 2,
            start_seconds: 0.0,
            end_seconds: 0.8,
            playback_rate: 1.0,
            transition: "cut".to_string(),
        },
    ];
    assemble_clips(&plan, &[clip1.clone(), clip2], &assembled, false, 23).expect("assemble");
    let asm_dur = probe_video_mp4(&assembled).expect("probe assembled");
    assert!(
        (asm_dur - 1.6).abs() < 0.3,
        "unexpected assembled duration {asm_dur}"
    );

    remove_video_watermark(&clip1).expect("delogo");
    assert!(probe_video_mp4(&clip1).expect("probe delogo") > 0.5);

    let drone = tmp.path().join("drone.mp3");
    generate_starter_dark_drone(&drone, 2.0).expect("drone");
    let with_bgm = tmp.path().join("with_bgm.mp4");
    apply_bgm_to_video(&assembled, &drone, &with_bgm, 0.22).expect("apply bgm");
    assert!(probe_video_mp4(&with_bgm).expect("probe bgm mp4") > 1.2);

    let concat_mp3 = tmp.path().join("concat.mp3");
    concat_audio_files(&[drone.clone(), drone], &concat_mp3).expect("concat audio");
    assert!(clip_duration_seconds(&concat_mp3).expect("concat dur") > 3.5);

    // Per-scene SyncMode::AudioDriven (no master_story_voiceover.wav) keeps natural audio duration.
    let sync_dir = tmp.path().join("audio_driven_test");
    let sync_audio_dir = sync_dir.join("audio");
    std::fs::create_dir_all(&sync_audio_dir).expect("mkdir sync audio");
    std::fs::copy(&assembled, sync_dir.join("final_no_voiceover.mp4")).expect("copy no_vo");
    let scene1_mp3 = sync_audio_dir.join("scene-001.mp3");
    let scene2_mp3 = sync_audio_dir.join("scene-002.mp3");
    generate_starter_dark_drone(&scene1_mp3, 1.4).expect("scene1 mp3");
    generate_starter_dark_drone(&scene2_mp3, 0.9).expect("scene2 mp3");
    let expected_audio_dur =
        clip_duration_seconds(&scene1_mp3).unwrap() + clip_duration_seconds(&scene2_mp3).unwrap();
    let mut sync_opts = SyncOptions::new(sync_audio_dir);
    sync_opts.mode = Some(SyncMode::AudioDriven);
    let sync_res = sync_master_voiceover(&sync_dir, &plan, &sync_opts).expect("audio-driven sync");
    assert_eq!(sync_res.mode, SyncMode::AudioDriven);
    let master_dur = probe_video_mp4(&sync_res.output_mp4).expect("probe master");
    assert!(
        (master_dur - expected_audio_dur).abs() < 0.3,
        "expected natural audio duration ~{expected_audio_dur:.2}s, got {master_dur:.2}s"
    );
}

#[test]
fn slice_video_segment_cuts_frame_accurately_to_720p() {
    let tmp = TempDir::new().expect("tempdir");
    let src = tmp.path().join("group_6s.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=24:duration=6",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&src)
        .status()
        .expect("spawn ffmpeg");
    assert!(status.success(), "expected synthetic 6s MP4 creation");

    for (idx, start_s) in [0.0_f64, 2.0, 4.0].iter().enumerate() {
        let out = tmp.path().join(format!("seg-{:03}.mp4", idx + 1));
        slice_video_segment(&src, *start_s, 2.0, &out).expect("slice segment");
        let dur = clip_duration_seconds(&out).expect("slice duration");
        assert!(
            (dur - 2.0).abs() < 0.15,
            "expected ~2.0s slice for segment {}, got {dur:.3}s",
            idx + 1
        );
        let (w, h) = probe_video_dimensions(&out).expect("slice dims");
        assert_eq!((w, h), (1280, 720));
    }
}

#[test]
fn resolve_asset_path_maps_workspace_relative_asset_inside_assets_root() {
    let cwd = std::env::current_dir().expect("cwd");
    let tmp = TempDir::new_in(&cwd).expect("tempdir in cwd");
    let assets_root = tmp.path().join("assets");
    std::fs::create_dir_all(&assets_root).expect("mkdir assets");
    let img_path = assets_root.join("background_bg_01.png");
    std::fs::write(&img_path, b"fake-png").expect("write asset");
    let workspace_rel = img_path
        .strip_prefix(&cwd)
        .expect("relative to cwd")
        .to_string_lossy()
        .replace('/', "\\");

    let tpl = r#"<div data-composition-id="{{composition_id}}" data-width="1920" data-height="1080">
  <div data-layer="background" data-start="0" data-duration="{{duration_seconds}}" style="z-index:0">
    <img src="{{assets.background}}" alt="">
  </div>
</div>"#;
    let mut spec = SceneSpec::new(1, 5.0, tpl).expect("spec");
    spec.assets
        .insert("background".to_string(), workspace_rel.clone());

    let html = build_composition(&spec, tpl, Some(&assets_root), None, None, None)
        .expect("build composition");
    assert!(
        html.contains(r#"src="./background_bg_01.png""#),
        "expected workspace-relative asset to resolve to ./background_bg_01.png, got html:\n{html}"
    );
    assert!(
        !html.contains(&workspace_rel.replace('\\', "/")),
        "expected duplicated workspace-relative prefix to be stripped, got html:\n{html}"
    );
}

#[test]
fn render_clip_passes_relative_composition_and_absolute_output_without_verbatim_prefix() {
    use studio_media::mode_b::{render_clip, RenderClipOptions};

    let cwd = std::env::current_dir().expect("cwd");
    let tmp = TempDir::new_in(&cwd).expect("tempdir in cwd");
    let assets_root = tmp.path().join("assets");
    std::fs::create_dir_all(&assets_root).expect("mkdir assets");
    let out_mp4_abs = tmp.path().join("clips").join("scene-001.mp4");
    let out_mp4_rel = out_mp4_abs
        .strip_prefix(&cwd)
        .expect("relative output path")
        .to_path_buf();
    let log_path = tmp.path().join("hf_args.log");

    let fake_bat = tmp.path().join("log_hf.cmd");
    std::fs::write(
        &fake_bat,
        format!(
            "@echo off\r\necho CD=%CD% > \"{}\"\r\necho ARGS=%* >> \"{}\"\r\nexit /b 1\r\n",
            log_path.display(),
            log_path.display()
        ),
    )
    .expect("write fake cmd");

    let tpl = r#"<div data-composition-id="s1" data-width="1920" data-height="1080">
  <div data-layer="background" data-start="0" data-duration="5" style="z-index:0"></div>
  <div data-layer="character" data-start="0" data-duration="5" style="z-index:10"></div>
</div>"#;
    let spec = SceneSpec::new(1, 5.0, tpl).expect("spec");
    let opts = RenderClipOptions {
        assets_root: Some(assets_root),
        hyperframes_bin: Some(fake_bat.to_string_lossy().into_owned()),
        use_gpu: Some(false),
        ..RenderClipOptions::default()
    };
    let err = render_clip(&spec, tpl, &out_mp4_rel, &opts)
        .expect_err("expected render_clip error from fake cmd");

    let log = std::fs::read_to_string(&log_path)
        .unwrap_or_else(|e| panic!("read args log failed ({e}); render_clip err was: {err}"));
    assert!(
        !log.contains(r"\\?\"),
        "expected no Windows verbatim prefix in CD or args, got:\n{log}"
    );
    assert!(
        log.contains("render -c scene-001.composition.html"),
        "expected relative composition filename after -c, got:\n{log}"
    );
    let expected_abs_out = out_mp4_abs.to_string_lossy();
    assert!(
        log.contains(expected_abs_out.as_ref()),
        "expected absolute output path '{expected_abs_out}' after -o, got:\n{log}"
    );
}

#[test]
fn google_flow_logo_removal_opaque_preserves_synthid_and_skips_bright_snow() {
    use image::{Rgb, RgbImage};
    use studio_media::google_flow_logo::GOOGLE_FLOW_STAR_MASK_51;

    let tmp = TempDir::new().expect("tempdir");
    // 1. Opaque 1344x756 dark image with synthetic Google Flow star at (1193, 605).
    let star_path = tmp.path().join("flow_bg.png");
    let base_px = Rgb([30u8, 36, 44]);
    let mut img = RgbImage::from_pixel(1344, 756, base_px);
    for ly in 0..51usize {
        for lx in 0..51usize {
            let m = GOOGLE_FLOW_STAR_MASK_51[ly * 51 + lx] as f32;
            if m > 0.0 {
                let a = (m / 77.0) * 0.30;
                let px = img.get_pixel_mut(1193 + lx as u32, 605 + ly as u32);
                for c in 0..3 {
                    px[c] = (px[c] as f32 * (1.0 - a) + 255.0 * a).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    let orig = img.clone();
    img.save(&star_path).expect("save star img");

    remove_image_watermark(&star_path).expect("remove star");
    let cleaned = image::open(&star_path).expect("reopen").to_rgb8();

    let center = cleaned.get_pixel(1218, 630);
    assert!(
        center[0].abs_diff(30) <= 6 && center[1].abs_diff(36) <= 6 && center[2].abs_diff(44) <= 6,
        "expected star center restored near [30,36,44], got {center:?}"
    );
    let total = (1344 * 756) as usize;
    let identical = orig
        .pixels()
        .zip(cleaned.pixels())
        .filter(|(a, b)| a == b)
        .count();
    let ratio = identical as f64 / total as f64;
    assert!(
        ratio > 0.995,
        "expected >99.5% pixels bit-for-bit untouched (SynthID preserved), got {:.4}%",
        ratio * 100.0
    );

    // 2. Bright snowy corner without a star must NOT be smeared.
    let snow_path = tmp.path().join("snow_corner.png");
    let mut snow = RgbImage::from_pixel(1344, 756, Rgb([140, 155, 175]));
    for y in 650..690 {
        for x in 1200..1240 {
            snow.put_pixel(x, y, Rgb([235, 240, 245]));
        }
    }
    snow.save(&snow_path).expect("save snow");
    let before = std::fs::read(&snow_path).expect("read before");
    remove_image_watermark(&snow_path).expect("skip snow");
    let after = std::fs::read(&snow_path).expect("read after");
    assert_eq!(before, after, "bright snowy corner without star must stay untouched");
}

#[test]
fn google_flow_logo_removal_transparent_rgba_zeroes_star_and_preserves_sprite() {
    use studio_media::google_flow_logo::GOOGLE_FLOW_STAR_MASK_51;

    let tmp = TempDir::new().expect("tempdir");
    let sprite_path = tmp.path().join("character_test.png");
    let mut rgba = RgbaImage::from_pixel(1344, 756, Rgba([0, 0, 0, 0]));
    // Draw opaque character torso in center.
    for y in 200..600 {
        for x in 550..790 {
            rgba.put_pixel(x, y, Rgba([90, 42, 46, 255]));
        }
    }
    // Composite exact 51x51 Google Flow star at (1193, 605).
    for ly in 0..51usize {
        for lx in 0..51usize {
            let m = GOOGLE_FLOW_STAR_MASK_51[ly * 51 + lx];
            if m > 0 {
                rgba.put_pixel(1193 + lx as u32, 605 + ly as u32, Rgba([255, 255, 255, m]));
            }
        }
    }
    rgba.save(&sprite_path).expect("save sprite");

    remove_image_watermark(&sprite_path).expect("remove rgba star");
    let decoded = image::open(&sprite_path).expect("reopen sprite");
    assert!(decoded.color().has_alpha(), "RGBA mode must be preserved");
    let out = decoded.to_rgba8();

    // All 1,060 star pixels must be zeroed back to [0, 0, 0, 0].
    let mut leftover = 0usize;
    for ly in 0..51usize {
        for lx in 0..51usize {
            if GOOGLE_FLOW_STAR_MASK_51[ly * 51 + lx] > 0 {
                let p = *out.get_pixel(1193 + lx as u32, 605 + ly as u32);
                if p != Rgba([0, 0, 0, 0]) {
                    leftover += 1;
                }
            }
        }
    }
    assert_eq!(leftover, 0, "expected 0 leftover star pixels in RGBA sprite");
    // Center character pixels untouched.
    assert_eq!(*out.get_pixel(650, 400), Rgba([90, 42, 46, 255]));
}

#[test]
fn quantize_batch_slots_aligns_frames_and_clamps_duration() {
    use studio_media::mode_b::quantize_batch_slots;

    let slots = quantize_batch_slots(&[0.4, 2.256, 15.0], 24);
    assert_eq!(slots.len(), 3);
    assert_eq!(slots[0].start_frame, 0);
    assert_eq!(slots[0].frame_count, 24); // clamped to 1.0s min
    assert!((slots[0].duration_seconds - 1.0).abs() < 1e-6);

    assert_eq!(slots[1].start_frame, 24);
    assert_eq!(slots[1].frame_count, 54); // (2.256 * 24).round() == 54
    assert!((slots[1].start_seconds - 1.0).abs() < 1e-6);
    assert!((slots[1].duration_seconds - (54.0 / 24.0)).abs() < 1e-6);

    assert_eq!(slots[2].start_frame, 78);
    assert_eq!(slots[2].frame_count, 240); // clamped to 10.0s max
    assert!((slots[2].start_seconds - (78.0 / 24.0)).abs() < 1e-6);
    assert!((slots[2].duration_seconds - 10.0).abs() < 1e-6);
}

#[test]
fn build_chapter_composition_emits_nested_data_composition_src_slots() {
    use studio_media::mode_b::build_chapter_composition;

    let slots = vec![
        ("scene-001".to_string(), "scene-001.composition.html".to_string(), 0.0, 2.0),
        ("scene-002".to_string(), "scene-002.composition.html".to_string(), 2.0, 3.5),
    ];
    let html = build_chapter_composition("chapter-000", &slots, 1920, 1080, 24);
    assert!(html.contains(r#"data-composition-id="chapter-000""#));
    assert!(html.contains(r#"data-fps="24""#));
    assert!(html.contains(r#"data-duration="5.500000""#));
    assert!(html.contains(r#"class="chapter-slot""#));
    assert!(html.contains(r#"data-composition-id="scene-001" data-composition-src="./scene-001.composition.html" data-start="0.000000" data-duration="2.000000""#));
    assert!(html.contains(r#"data-composition-id="scene-002" data-composition-src="./scene-002.composition.html" data-start="2.000000" data-duration="3.500000""#));
}

#[test]
fn render_clips_batched_invokes_hyperframes_once_per_chapter_and_slices_valid_clips() {
    use studio_media::ffmpeg::{probe_video_mp4, which_bin};
    use studio_media::mode_b::{render_clips_batched, BatchSceneInput, RenderClipOptions};

    let Ok(ffmpeg) = which_bin("ffmpeg") else {
        return;
    };
    if which_bin("ffprobe").is_err() {
        return;
    }

    let tmp = TempDir::new().expect("tempdir");
    let assets_dir = tmp.path().join("assets");
    let clips_dir = tmp.path().join("clips");
    std::fs::create_dir_all(&assets_dir).expect("mkdir assets");
    std::fs::create_dir_all(&clips_dir).expect("mkdir clips");
    let counter_file = tmp.path().join("calls.txt");

    // Fake hyperframes CLI counts invocations and builds a real 3-color 6s MP4 at -o.
    let fake_bat = tmp.path().join("fake_hf_batch.cmd");
    let script = format!(
        "@echo off\r\n\
         setlocal enabledelayedexpansion\r\n\
         echo call>>\"{counter}\"\r\n\
         set OUT=\r\n\
         :loop\r\n\
         if \"%~1\"==\"\" goto done\r\n\
         if \"%~1\"==\"-o\" (\r\n\
           set OUT=%~2\r\n\
           shift\r\n\
         )\r\n\
         shift\r\n\
         goto loop\r\n\
         :done\r\n\
         \"{ffmpeg}\" -y -v error -f lavfi -i \"color=c=#cc2222:s=320x180:d=2:r=24\" -f lavfi -i \"color=c=#22cc22:s=320x180:d=2:r=24\" -f lavfi -i \"color=c=#2222cc:s=320x180:d=2:r=24\" -filter_complex \"[0:v][1:v][2:v]concat=n=3:v=1:a=0\" -c:v libx264 -preset ultrafast -pix_fmt yuv420p -an \"!OUT!\"\r\n\
         exit /b %ERRORLEVEL%\r\n",
        counter = counter_file.display(),
        ffmpeg = ffmpeg.display(),
    );
    std::fs::write(&fake_bat, script).expect("write fake hf");

    let tpl = r#"<div data-composition-id="{{composition_id}}" data-width="1920" data-height="1080">
  <div data-layer="background" data-start="0" data-duration="{{duration}}" style="z-index:0"></div>
  <div data-layer="character" data-start="0" data-duration="{{duration}}" style="z-index:10"></div>
</div>"#;
    let items: Vec<BatchSceneInput> = (1..=3)
        .map(|n| BatchSceneInput {
            spec: SceneSpec::new(n, 2.0, tpl).expect("spec"),
            template_html: tpl.to_string(),
            output_path: clips_dir.join(format!("scene-{n:03}.mp4")),
            composition_id: Some(format!("scene-{n:03}")),
        })
        .collect();

    let opts = RenderClipOptions {
        assets_root: Some(assets_dir.clone()),
        fps: 24,
        quality: "looks".to_string(),
        use_gpu: Some(false),
        hyperframes_bin: Some(fake_bat.to_string_lossy().into_owned()),
        ..RenderClipOptions::default()
    };

    let results = render_clips_batched(&items, &opts).expect("batched render");
    assert_eq!(results.len(), 3);
    let calls = std::fs::read_to_string(&counter_file).expect("read counter");
    assert_eq!(
        calls.lines().count(),
        1,
        "expected HyperFrames to be invoked exactly once for 3 scenes, got: {calls:?}"
    );
    for (idx, res) in results.iter().enumerate() {
        let dur = probe_video_mp4(&res.output_path).expect("probe sliced clip");
        assert!(
            (dur - 2.0).abs() < 0.2,
            "scene {} duration mismatch: {dur:.3}s",
            idx + 1
        );
    }
    // Temporary chapter composition and MP4 must be cleaned up.
    assert!(!assets_dir.join("chapter-000.composition.html").exists());
    assert!(!clips_dir.join("_chapter-000.mp4").exists());
}
