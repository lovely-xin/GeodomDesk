use super::*;

fn abr_session() -> VideoQoS {
    let mut qos = stable_qos();
    qos.new_display("test".to_owned());
    qos.set_support_changing_quality("test", true);
    qos.store_bitrate("test", 4000);
    // Linux skips the first-reply adjustment; exercise it on every platform.
    qos.first_reply_adjusts_ratio = true;
    qos.advance_ms(4000);
    qos
}

#[test]
fn bitrate_reduction_precedes_ordinary_fps_reduction() {
    let mut qos = abr_session();
    let ratio = qos.ratio();
    qos.user_network_delay(1, 400);
    assert_eq!(qos.fps(), FPS);
    assert_eq!(qos.ratio(), ratio);
    qos.user_network_delay(1, 400);
    assert_eq!(qos.fps(), FPS);
    assert!(qos.ratio() < ratio);
    qos.user_network_delay(1, 400);
    assert_eq!(qos.fps(), FPS);
    qos.user_network_delay(1, 400);
    assert!(qos.fps() < FPS);
}

#[test]
fn unavailable_abr_or_minimum_bitrate_does_not_prevent_fps_reduction() {
    for mode in ["disabled", "unsupported", "minimum"] {
        let mut qos = abr_session();
        match mode {
            "disabled" => qos.abr_config = false,
            "unsupported" => qos.set_support_changing_quality("test", false),
            "minimum" => qos.ratio = BR_MIN_HIGH_RESOLUTION,
            _ => unreachable!(),
        }
        for _ in 0..3 {
            qos.user_network_delay(1, 400);
        }
        assert!(qos.fps() < FPS, "{mode}");
    }
}

#[test]
fn severe_delay_and_timeout_bypass_bitrate_cooldown() {
    let mut qos = abr_session();
    qos.last_bitrate_cut = Some(qos.now());
    qos.user_network_delay(1, 1200);
    assert_eq!(qos.fps(), 15);
    qos.user_delay_response_elapsed(1, 2500, FeedbackStall::NativeProbe);
    assert_eq!(qos.fps(), 7);
}

#[test]
fn a_single_stall_does_not_cut_bitrate() {
    // One probe out for 2.5 s, then its late reply: jitter, not congestion.
    let mut qos = abr_session();
    let ratio = qos.ratio();
    qos.user_delay_response_elapsed(1, 2500, FeedbackStall::NativeProbe);
    qos.advance_ms(1000);
    qos.update_display_data("test", 30);
    assert_eq!(qos.ratio(), ratio, "the timeout tick alone");
    qos.user_network_delay(1, 2600);
    assert_eq!(qos.ratio(), ratio, "the late reply alone");
    qos.user_network_delay(1, 400);
    assert!(qos.ratio() < ratio, "a second bad reply confirms");
}

#[test]
fn idle_accounting_does_not_delay_a_cut_but_real_cuts_are_spaced() {
    let mut qos = abr_session();
    let ratio = qos.ratio();
    qos.update_display_data("test", 0);
    for _ in 0..2 {
        qos.advance_ms(1000);
        qos.user_network_delay(1, 400);
    }
    let first = qos.ratio();
    assert!(first < ratio, "the idle window did not reduce bitrate");

    qos.advance_ms(2999);
    qos.user_network_delay(1, 400);
    assert_eq!(qos.ratio(), first);
    qos.advance_ms(1);
    qos.update_display_data("test", 30);
    let second = qos.ratio();
    assert!(second < first, "confirmed congestion survived the cooldown");
    qos.advance_ms(3000);
    qos.update_display_data("test", 30);
    assert_eq!(qos.ratio(), second, "no new measurement");
}

#[test]
fn sustained_stall_brakes_once_without_waiting_for_capture() {
    for first_tick in [2000, 2001] {
        let mut qos = abr_session();
        let ratio = qos.ratio();
        qos.user_delay_response_elapsed(1, first_tick, FeedbackStall::NativeProbe);
        qos.update_display_data("test", 30);
        assert_eq!(qos.ratio(), ratio);
        qos.advance_ms(1000);
        qos.user_delay_response_elapsed(1, first_tick + 1000, FeedbackStall::NativeProbe);
        assert_eq!(qos.ratio(), ratio / 2.0);
        for elapsed in [4001, 5001, 6001] {
            qos.advance_ms(1000);
            qos.user_delay_response_elapsed(1, elapsed, FeedbackStall::NativeProbe);
            qos.update_display_data("test", 30);
        }
        qos.user_network_delay(1, 6100);
        qos.update_display_data("test", 30);
        assert_eq!(qos.ratio(), ratio / 2.0, "one stalled probe and its reply");
    }
}

#[test]
fn stall_during_another_viewers_cooldown_needs_no_capture_tick() {
    for recovered in [true, false] {
        let mut qos = abr_session();
        qos.users.insert(2, UserData::default());
        qos.user_network_delay(2, 10);
        qos.user_network_delay(1, 400);
        qos.user_network_delay(1, 400);
        let first = qos.ratio();
        qos.advance_ms(2000);
        qos.user_delay_response_elapsed(2, 3000, FeedbackStall::NativeProbe);
        assert_eq!(qos.ratio(), first);
        if recovered {
            qos.user_network_delay(2, 10);
        }
        qos.advance_ms(1000);
        if recovered {
            qos.update_display_data("test", 30);
            assert_eq!(qos.ratio(), first);
        } else {
            qos.user_delay_response_elapsed(2, 4000, FeedbackStall::NativeProbe);
            assert_eq!(qos.ratio(), first / 2.0);
        }
    }
}

#[test]
fn viewers_do_not_combine_spikes_or_keep_a_recovered_cut() {
    let mut qos = abr_session();
    qos.users.insert(2, UserData::default());
    qos.user_network_delay(2, 10);
    let ratio = qos.ratio();
    qos.user_network_delay(1, 400);
    qos.user_network_delay(2, 1200);
    assert_eq!(qos.ratio(), ratio);
    qos.user_network_delay(1, 400);
    let first = qos.ratio();
    assert_eq!(first, ratio * 0.85, "only viewer 1 confirmed");

    qos.advance_ms(1000);
    qos.user_network_delay(2, 1200);
    assert_eq!(qos.ratio(), first);
    qos.user_network_delay(2, 10);
    qos.advance_ms(2000);
    qos.update_display_data("test", 30);
    assert_eq!(qos.ratio(), first, "viewer 2 recovered before the next cut");
}

#[test]
fn viewers_confirm_congestion_independently() {
    let mut qos = stable_qos();
    qos.users.insert(2, UserData::default());
    for _ in 0..30 {
        qos.user_network_delay(2, 10);
        qos.user_network_delay(1, 10);
    }
    for id in [1, 2, 1, 2] {
        qos.user_network_delay(id, 400);
        assert_eq!(qos.fps(), FPS);
    }
    qos.user_network_delay(2, 10);
    qos.user_network_delay(1, 400);
    assert!(qos.fps() < FPS);
    qos.user_custom_fps(2, 12);
    qos.user_network_delay(1, 10);
    assert_eq!(qos.fps(), 12);
}

#[test]
fn a_congested_viewer_does_not_lower_another_viewers_target() {
    let mut qos = stable_qos();
    qos.users.insert(2, UserData::default());
    for _ in 0..30 {
        qos.user_network_delay(2, 10);
        qos.user_network_delay(1, 10);
    }
    assert_eq!(qos.fps(), FPS);
    // Viewer 1 congests; the stream follows the slowest viewer.
    for _ in 0..2 {
        qos.user_network_delay(1, 1200);
    }
    assert_eq!(qos.fps(), 8);
    // Viewer 2 is fine and keeps its own target rather than inheriting viewer 1's.
    qos.user_network_delay(2, 10);
    assert_eq!(qos.users[&2].delay.fps, Some(FPS));
    // Once viewer 1 restores, the stream is back at once.
    for _ in 0..3 {
        qos.user_network_delay(1, 10);
    }
    assert_eq!(qos.fps(), FPS);
}
