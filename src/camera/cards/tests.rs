use super::*;

fn draft(theme: usize) -> Draft {
    Draft {
        title: ["The Night Shift", "Interval", "À bientôt"][theme].into(),
        detail: [
            "Live at the hall",
            "Back in 15 minutes",
            "Thank you for coming",
        ][theme]
            .into(),
        theme,
    }
}

#[test]
fn only_renderable_text_is_prepared_and_both_lines_are_visible() {
    for title in ["", "a\nb", "a\u{2029}b", "\u{0000}", &"m".repeat(49)] {
        assert!(
            Draft {
                title: title.into(),
                ..draft(0)
            }
            .render()
            .is_err()
        );
    }
    for theme in 0..3 {
        let rendered = draft(theme).render().unwrap();
        let preview = rendered.preview;
        assert_eq!(preview.size, [640, 360]);
        for y in [128..180, 191..226] {
            let counts = preview
                .pixels
                .chunks_exact(640)
                .skip(y.start)
                .take(y.len())
                .flat_map(|row| &row[50..590])
                .filter(|c| c.g() > 170)
                .count();
            assert!(counts > 150, "Missing line in theme {theme}");
        }
    }
}

#[test]
fn cards_scale_proportionally_across_720p_1080p_and_4k() {
    let long = Draft {
        title: "Live at the Grand Concert Hall Tonight, Stage A!".into(),
        detail: "Featuring the quartet live on stage with special guests all night long!!".into(),
        theme: 0,
    };
    assert_eq!(long.title.chars().count(), 48);
    assert_eq!(long.detail.chars().count(), 72);
    for (w, h) in [(1280u32, 720u32), (1920, 1080), (3840, 2160)] {
        for item in [&draft(0), &long] {
            let rendered = item.render_sized(w, h).unwrap();
            assert_eq!(rendered.image.dimensions(), (w, h));
            assert_eq!(rendered.preview.size, [640, 360]);
            let bright = rendered
                .preview
                .pixels
                .iter()
                .filter(|c| c.g() > 170)
                .count();
            assert!(bright > 150, "Missing glyph energy at {w}x{h}");
        }
    }
}

#[test]
fn preview_requires_a_distinct_cut_and_fits_a_short_desk() {
    let ctx = Context::default();
    let mut desk = Camera::new(true);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
    let paint = |desk: &mut Camera| {
        ctx.run(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                assert!(!desk.update(ctx));
            },
        )
    };
    desk.cards.open = true;
    desk.cards.slots[0].draft = draft(0);
    desk.cards.prepare();
    let deadline = Instant::now() + Duration::from_secs(5);
    while desk.frame.is_none() || desk.cards.job.is_some() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(12));
        paint(&mut desk);
    }
    paint(&mut desk);
    let output = paint(&mut desk);
    for label in [
        "Programme cards…",
        "Prepare preview",
        "Cut to card A",
        "Close",
    ] {
        assert!(
            output.shapes.iter().any(|item| {
                if let Shape::Text(t) = &item.shape
                    && t.galley.text() == label
                {
                    return screen
                        .intersect(item.clip_rect)
                        .contains_rect(t.visual_bounding_rect());
                }
                false
            }),
            "Missing or clipped {label}"
        );
    }
    let session = desk.session.as_ref().unwrap();
    let image = &desk.cards.slots[0].prepared.as_ref().unwrap().image;
    assert!(session.cut_card(Some(image)).is_err());
    assert!(session.folder().is_none());
    desk.cut_picture(Some(0));
    assert!(!desk.cards.on_card());
    desk.reset();
    assert!(!desk.cards.open && desk.cards.slots[0].prepared.is_some());
}

#[test]
fn a_late_render_cannot_replace_an_edited_draft_or_appear_on_air() {
    let mut bank = Cards::default();
    bank.slots[0].draft = draft(0);
    bank.prepare();
    bank.slots[0].draft = draft(2);
    let ctx = Context::default();
    let deadline = Instant::now() + Duration::from_secs(4);
    while bank.job.is_some() {
        assert!(Instant::now() < deadline);
        bank.collect(&ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(bank.slots[0].prepared.is_none());
    assert!(!bank.on_card());
}

#[test]
fn holding_frames_cannot_enable_cut_to_camera_during_loss_or_switch() {
    assert_eq!(camera_return_block_state(true, false, false, false), None);
    assert_eq!(
        camera_return_block_state(true, true, false, false),
        Some("Wait for the camera picture before returning.")
    );
    assert_eq!(
        camera_return_block_state(true, false, true, false),
        Some("Wait for the camera switch to finish.")
    );
    assert_eq!(
        camera_return_block_state(true, true, true, false),
        Some("Wait for the camera switch to finish.")
    );
    assert_eq!(
        camera_return_block_state(false, false, false, false),
        Some("Wait for a fresh camera picture.")
    );
    assert_eq!(
        camera_return_block_state(true, false, false, true),
        Some("The camera picture has stopped.")
    );
}

#[test]
fn failed_cut_to_camera_shows_inline_error_without_opening_modal() {
    let ctx = Context::default();
    let mut desk = Camera::new(true);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1170., 736.));
    let paint = |desk: &mut Camera| {
        ctx.run(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                assert!(!desk.update(ctx));
            },
        )
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while desk.frame.is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(12));
        paint(&mut desk);
    }

    desk.cards.active = Some(0);
    desk.cards.open = false;
    let err = "Wait for the camera picture before returning.";
    assert!(!desk.cards.apply_cut_result(None, Err(err), false));
    assert!(!desk.cards.open);
    assert_eq!(desk.cards.active, Some(0));
    assert_eq!(desk.cards.return_error, Some(err));

    let output = paint(&mut desk);
    let has_text = |wanted: &str| {
        output.shapes.iter().any(|item| {
            if let Shape::Text(t) = &item.shape {
                t.galley.text() == wanted
            } else {
                false
            }
        })
    };
    assert!(has_text("Card A selected"));
    assert!(has_text(err));
    assert!(!has_text("Programme cards"));

    // Cutting to a card still surfaces errors inside the modal.
    assert!(
        !desk
            .cards
            .apply_cut_result(Some(1), Err("Take inactive."), false)
    );
    assert!(desk.cards.open);
    assert_eq!(desk.cards.note, Some("Take inactive."));

    // A successful return clears both inline and modal notes.
    assert!(desk.cards.apply_cut_result(None, Ok(()), false));
    assert!(!desk.cards.open);
    assert_eq!(desk.cards.active, None);
    assert_eq!(desk.cards.note, None);
    assert_eq!(desk.cards.return_error, None);

    // Stopping video clears active card state cleanly.
    desk.cards.active = Some(0);
    desk.cards.return_error = Some(err);
    assert!(
        !desk
            .cards
            .apply_cut_result(None, Err("The camera picture has stopped."), true)
    );
    assert_eq!(desk.cards.active, None);
    assert_eq!(desk.cards.return_error, None);
    assert!(!desk.cards.open);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn portable_video_error_clears_active_card_and_blocks_cuts() {
    assert_eq!(camera_return_block_state(true, false, false, false), None);
    assert_eq!(
        camera_return_block_state(true, false, false, true),
        Some("The camera picture has stopped.")
    );
    let ctx = Context::default();
    let mut desk = Camera::new(true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while desk.frame.is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(12));
        desk.refresh(&ctx);
    }
    desk.cards.active = Some(0);
    desk.cards.return_error = Some("Wait for a fresh camera picture.");
    desk.status.video_error = Some("Camera picture stopped.");
    desk.last_image = Instant::now();
    assert_eq!(
        desk.camera_return_block(),
        Some("The camera picture has stopped.")
    );
    let _ = ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1170., 736.))),
            ..Default::default()
        },
        |ctx| {
            TopBottomPanel::top("camera-top").show(ctx, |ui| desk.cards_header(ui));
        },
    );
    assert!(!desk.cards.on_card());
    assert_eq!(desk.cards.active, None);
    assert_eq!(desk.cards.return_error, None);
}

fn verify_cuts(path: &std::path::Path, cards: &[ColorImage]) {
    // Independent decoder for this generated fixture only, never used by the app.
    let output = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args([
            "-an",
            "-vf",
            "fps=2,scale=640:360",
            "-frames:v",
            "10",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let frames: Vec<_> = output.stdout.chunks_exact(640 * 360 * 3).collect();
    assert!(frames.len() >= 8);
    // One frame well inside each interval, away from encoder/transport delay.
    for (frame, expected) in [(1, None), (3, Some(0)), (5, Some(1)), (7, None)] {
        let distance = |card: &ColorImage| {
            let sum: u64 = frames[frame]
                .chunks_exact(3)
                .zip(&card.pixels)
                .map(|(pixel, reference)| {
                    pixel
                        .iter()
                        .zip(reference.to_array())
                        .map(|(a, b)| u64::from(a.abs_diff(b)))
                        .sum::<u64>()
                })
                .sum();
            sum as f32 / (640. * 360. * 3.)
        };
        let a = distance(&cards[0]);
        let b = distance(&cards[1]);
        println!(
            "{} · sample {frame} · card differences {a:.1} and {b:.1}",
            path.file_name().unwrap().to_string_lossy()
        );
        if let Some(index) = expected {
            // Check both lines, not just the much larger coloured backdrop.
            for band in [128..180, 191..226] {
                let mut text = 0;
                let mut bright = 0;
                for (i, pixel) in cards[index as usize].pixels.iter().enumerate() {
                    if band.contains(&(i / 640)) && pixel.g() > 160 {
                        text += 1;
                        bright += usize::from(frames[frame][i * 3 + 1] > 90);
                    }
                }
                assert!(
                    text > 150 && bright * 4 > text * 3,
                    "Missing title pixels {bright}/{text}"
                );
            }
        }
        match expected {
            Some(0) => assert!(a < 9. && b > 15.),
            Some(1) => assert!(b < 9. && a > 15.),
            _ => assert!(a > 30. && b > 30.),
        }
    }
}

#[test]
#[ignore = "generated video with native encoders and independent FFmpeg readback"]
fn generated_cards_reach_movie_and_rehearsal_without_changing_the_audio_clock() {
    struct Local(std::path::PathBuf);
    impl Drop for Local {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let path = std::env::temp_dir().join(format!("studio-card-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let local = Local(path);
    let ctx = Context::default();
    let mut desk = Camera::new(true);
    let mut images = vec![];
    for i in 0..2 {
        let Rendered { image, preview } = draft(i).render().unwrap();
        images.push(preview.clone());
        desk.cards.slots[i].prepared = Some(Prepared {
            image,
            preview: ctx.load_texture("Test card", preview, TextureOptions::LINEAR),
        });
    }
    let wait = |desk: &mut Camera, ready: fn(&Camera) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !ready(desk) {
            assert!(
                Instant::now() < deadline && desk.status.error().is_none(),
                "{:?}",
                desk.status
            );
            std::thread::sleep(Duration::from_millis(12));
            desk.refresh(&ctx);
        }
    };
    wait(&mut desk, |d| {
        d.frame.is_some() && d.session.as_ref().unwrap().mix_status().mix.is_some()
    });
    let mix = desk.session.as_ref().unwrap().mix_status().mix;
    desk.session
        .as_mut()
        .unwrap()
        .stream_and_record(&local.0, Stream::Rehearsal)
        .unwrap();
    wait(&mut desk, |d| d.status.milliseconds >= 1000);
    let preview = desk.status.preview;
    desk.cut_picture(Some(0));
    assert_eq!(desk.cards.active, Some(0));
    wait(&mut desk, |d| d.status.milliseconds >= 2000);
    assert!(desk.status.preview > preview);
    desk.cut_picture(Some(1));
    assert_eq!(desk.cards.active, Some(1));
    wait(&mut desk, |d| d.status.milliseconds >= 3000);
    desk.last_image = Instant::now() - Duration::from_secs(2);
    desk.cut_picture(None);
    assert_eq!(desk.cards.active, Some(1));
    wait(&mut desk, |d| {
        d.last_image.elapsed() < Duration::from_millis(500)
    });
    desk.cut_picture(None);
    assert!(!desk.cards.on_card());
    wait(&mut desk, |d| d.status.milliseconds >= 4200);
    desk.session.as_mut().unwrap().stop();
    wait(&mut desk, |d| d.status.finished());
    #[cfg(target_os = "macos")]
    wait(&mut desk, |d| d.playback.is_none());
    let session = desk.session.as_ref().unwrap();
    assert!(session.cut_card(None).is_err());
    assert_eq!(session.mix_status().mix, mix);
    assert!(matches!(session.stream_status(), Some(StreamStatus::Saved(n)) if n > 0));
    let Some(MasterStatus::Saved(samples)) = session.master_status() else {
        panic!("Missing WAV");
    };
    #[cfg(target_os = "macos")]
    assert_eq!(samples, desk.status.frames as u64 * 1600);
    let dir = session.folder().unwrap();
    assert_eq!(
        std::fs::metadata(dir.join("Audio-001.wav")).unwrap().len(),
        60 + samples * 6
    );
    #[cfg(target_os = "macos")]
    {
        // The generated source starts on a whole second. Its two pilot tones
        // and sync pulse repeat exactly across the three picture changes.
        let wav = std::fs::read(dir.join("Audio-001.wav")).unwrap();
        let mut seconds = wav[60..].chunks_exact(48000 * 6);
        let first = seconds.next().unwrap();
        assert!(first.iter().any(|&b| b != 0));
        assert!(seconds.len() >= 3 && seconds.all(|second| second == first));
    }
    let movie = if cfg!(target_os = "macos") {
        "Video-001.mp4"
    } else {
        "Video-001.mkv"
    };
    for file in [movie, "Stream.mp4"] {
        verify_cuts(&dir.join(file), &images);
    }
}
