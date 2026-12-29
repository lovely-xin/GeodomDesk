use super::*;

const DISPLAY: &str = "adaptation";

fn session(abr: bool) -> VideoQoS {
    let mut qos = super::smoke::session(FPS, Quality::Balanced);
    qos.abr_config = abr;
    qos.new_display(DISPLAY.to_owned());
    qos.set_support_changing_quality(DISPLAY, true);
    sync_bitrate(&mut qos);
    qos
}

fn sync_bitrate(qos: &mut VideoQoS) {
    let bitrate = (6000.0 * qos.ratio()) as u32;
    qos.store_bitrate(DISPLAY, bitrate);
}

fn second(qos: &mut VideoQoS, delay: u32, dynamic: bool) {
    let encoded = if dynamic { qos.fps() as usize } else { 0 };
    qos.advance_ms(1000);
    sync_bitrate(qos);
    qos.user_network_delay(1, delay);
    sync_bitrate(qos);
    qos.update_display_data(DISPLAY, encoded);
    sync_bitrate(qos);
}

#[test]
fn idle_refinement_requires_fresh_clean_replies_from_every_viewer() {
    let mut qos = session(true);
    qos.users.insert(2, UserData::default());
    qos.ratio = 0.3;
    let low = qos.ratio();
    for _ in 0..6 {
        qos.user_network_delay(2, 10);
        second(&mut qos, 10, false);
    }
    let raised = qos.ratio();
    assert!(raised > low);
    // No feedback from the second viewer. Old samples may not fuel new increases.
    for _ in 0..12 {
        second(&mut qos, 10, false);
    }
    assert_eq!(qos.ratio(), raised);
    for delay in [10, 110, 10, 110, 10, 110] {
        qos.user_network_delay(2, delay);
        second(&mut qos, 10, false);
    }
    assert_eq!(qos.ratio(), raised);
}

#[test]
fn only_a_congested_single_adaptive_balanced_viewer_defers_background_detail() {
    let mut qos = session(true);
    qos.users.get_mut(&1).unwrap().adaptive = true;
    qos.ratio = BR_SPEED;
    assert!(!qos.defer_detail());
    qos.ratio = 0.3;
    assert!(qos.defer_detail());
    qos.users.insert(2, UserData::default());
    assert!(!qos.defer_detail());
    qos.users.remove(&2);
    qos.users.get_mut(&1).unwrap().record = true;
    assert!(!qos.defer_detail());
    qos.users.get_mut(&1).unwrap().record = false;
    qos.users.get_mut(&1).unwrap().quality = Some((2, Quality::Custom(0.3)));
    assert!(!qos.defer_detail());
}

#[test]
fn healthy_idle_high_resolution_recovers_detail_without_a_motion_burst() {
    for (adaptive, recording) in [(true, false), (false, false), (true, true)] {
        let mut qos = session(true);
        let viewer = qos.users.get_mut(&1).unwrap();
        viewer.adaptive = adaptive;
        viewer.record = recording;
        qos.ratio = 0.30;
        for _ in 0..24 {
            // A quiet 4K screen: no new damage or frames to drive restoration.
            qos.advance_ms(1000);
            qos.store_bitrate(DISPLAY, (24_000.0 * qos.ratio) as u32);
            qos.user_network_delay(1, 10);
            qos.update_display_data(DISPLAY, 0);
        }
        if adaptive && !recording {
            assert_eq!(qos.ratio(), BR_BALANCED);
        } else {
            assert!(qos.ratio() < BR_SPEED);
        }
    }
}

#[test]
fn static_to_dynamic_ratio_recovery() {
    println!("Static recovery: 90 s healthy video, 12 s confirmed 800 ms delay, 60 s healthy static screen, then 90 s video. Bitrate is modeled as ratio * 6000 kbps.");
    println!("| restart profile | ratio after cut | ratio after static | time to 90% | time to 95% | final ratio | final FPS | modeled bitrate |");
    println!("|---|---:|---:|---|---|---:|---:|---:|");
    for (profile, restart_delay, growing_queue) in [
        ("healthy 10 ms", 10, false),
        ("stable path 800 ms", 800, false),
        ("growing queue 800 + 10 ms/s", 800, true),
    ] {
        let mut qos = session(true);
        for _ in 0..90 {
            second(&mut qos, 10, true);
        }
        let target = qos.latest_quality().ratio();
        assert_eq!(qos.ratio(), target);
        for _ in 0..12 {
            second(&mut qos, 800, true);
        }
        let after_cut = qos.ratio();
        assert!(
            after_cut < target * 0.5,
            "fixture must confirm congestion and cut bitrate"
        );
        for _ in 0..60 {
            second(&mut qos, 10, false);
        }
        let after_static = qos.ratio();
        assert!(
            after_static > after_cut * 2.0,
            "a healthy idle desktop stayed blurry"
        );
        assert!(after_static <= target);
        let mut t90 = (after_static >= target * 0.90).then_some(0);
        let mut t95 = (after_static >= target * 0.95).then_some(0);
        for s in 1..=90 {
            let delay = restart_delay + if growing_queue { s * 10 } else { 0 };
            second(&mut qos, delay, true);
            let ratio = qos.ratio();
            if ratio >= target * 0.90 {
                t90.get_or_insert(s);
            }
            if ratio >= target * 0.95 {
                t95.get_or_insert(s);
            }
            if growing_queue {
                assert!(
                    ratio <= after_static * 1.02,
                    "activity must not restore quality into congestion"
                );
            }
        }
        let seconds = |time: Option<u32>| {
            time.map(|s| format!("{s} s"))
                .unwrap_or_else(|| "never".to_owned())
        };
        let ratio = qos.ratio();
        println!("| {profile} | {after_cut:.3} | {after_static:.3} | {} | {} | {ratio:.3} | {} | {} kbps |",
            seconds(t90), seconds(t95), qos.fps(), qos.bitrate());
        if !growing_queue {
            assert!(
                t95.is_some(),
                "{profile}: video did not regain 95% quality within 90 s"
            );
            assert_eq!(qos.fps(), FPS);
        }
    }
}
