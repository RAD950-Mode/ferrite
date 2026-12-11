use super::T;
use crate::screens::rad950::*;
use crate::rad950::{SavedContact, Rad950Host, Rad950Store};
use crate::Screen;
use ferrite_core::keys::Key;

#[test]
fn rad950_screens_log_stats_and_worked_grids() {
    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    host.profile.set_base_call(b"NQ6N");
    host.utc_sec = 20_001 * 86_400 + 3600;
    let mut c1 = SavedContact::EMPTY;
    c1.utc_sec = 20_000 * 86_400 + 86_000; // yesterday UTC
    c1.peer_id[..5].copy_from_slice(b"K1ABC");
    c1.peer_grid = *b"FN31";
    c1.rx_snr_db = -14;
    c1.tx_snr_db = -12;
    c1.slot = 100;
    host.store.save_contact(&c1);

    let mut c2 = SavedContact::EMPTY;
    c2.utc_sec = 20_001 * 86_400 + 600; // today UTC
    c2.peer_id[..4].copy_from_slice(b"W1AW");
    c2.peer_grid = *b"FK77";
    c2.rx_snr_db = -9;
    c2.tx_snr_db = -10;
    c2.slot = 500;
    host.store.save_contact(&c2);
    t.app.rad950_attach(host);

    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    // Open RAD950 -> Operate
    t.open(crate::screens::nav::Dest::Rad950);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));
    t.render(&mut fb);

    // Press 2 -> Log -> OK -> Detail -> BACK -> BACK
    t.tap(Key::Digit(2));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_LOG));
    t.render(&mut fb);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_LOG_DETAIL));
    t.render(&mut fb);
    t.tap(Key::Exit);
    t.tap(Key::Exit);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));

    // Press 3 -> Stats (All saved -> toggle Today (UTC))
    t.tap(Key::Digit(3));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_STATS && s.sel == 0));
    t.render(&mut fb);
    t.tap(Key::Right);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_STATS && s.sel == 1));
    t.render(&mut fb);
    t.tap(Key::Exit);

    // Press 4 -> Worked Grids (1x World -> 3x Region -> 10x Field -> Band filter -> Filtered Log)
    t.tap(Key::Digit(4));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_GRIDS_OVERVIEW && s.top == 0));
    t.render(&mut fb);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_GRIDS_OVERVIEW && s.top == 1));
    t.render(&mut fb);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_GRIDS_FIELD));
    t.tap(Key::Star); // Band filter -> 10m
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_GRIDS_FIELD && s.sel == 1));
    t.render(&mut fb);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_LOG));
    assert!(t.app.rad950_host().unwrap().log_grid_filter.is_some());
    t.render(&mut fb);
}

#[test]
fn rad950_side1_toggles_speaker_monitor() {
    use ferrite_core::msg::RadioCmd;
    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    t.app.rad950_attach(host);
    t.open(crate::screens::nav::Dest::Rad950);
    let _ = t.cmds();

    assert!(!t.app.rad950_host().unwrap().spk_monitor);
    t.tap(Key::Side(1));
    assert!(t.app.rad950_host().unwrap().spk_monitor);
    assert!(t.cmds().contains(&RadioCmd::Rad950Monitor(true)));

    t.tap(Key::Side(1));
    assert!(!t.app.rad950_host().unwrap().spk_monitor);
    assert!(t.cmds().contains(&RadioCmd::Rad950Monitor(false)));
}

#[test]
fn phased_starts_muted_and_star_toggles_speaker() {
    use ferrite_core::msg::RadioCmd;
    let mut t = T::new();
    t.open(crate::screens::nav::Dest::Phased);
    assert!(t.app.phased.muted, "Phased node should mute speaker by default");
    let open_cmds = t.cmds();
    assert!(open_cmds.contains(&RadioCmd::HfSpeaker(false)), "{open_cmds:?}");

    // Pressing * unmutes the hardware speaker
    t.tap(Key::Star);
    assert!(!t.app.phased.muted);
    assert!(t.cmds().contains(&RadioCmd::HfSpeaker(true)));

    // Pressing * again mutes it back
    t.tap(Key::Star);
    assert!(t.app.phased.muted);
    assert!(t.cmds().contains(&RadioCmd::HfSpeaker(false)));

    // OK / Menu also toggles
    t.tap(Key::Menu);
    assert!(!t.app.phased.muted);
    assert!(t.cmds().contains(&RadioCmd::HfSpeaker(true)));
}

#[test]
fn phased_and_rtcw_incremental_redraws_avoid_full_screen_repaints() {
    use ferrite_core::msg::ModeLive;

    // 1. Phased RX: idle re-render draws 0 px; level update repaints only the small level strip with 0 flicker.
    let mut t = T::new();
    t.open(crate::screens::nav::Dest::Phased);
    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    t.render(&mut fb);

    fb.begin_pass();
    t.render(&mut fb);
    let idle = fb.end_pass(true);
    assert_eq!(idle.writes, 0, "idle Phased RX render must write 0 pixels");
    assert_eq!(idle.flicker, 0);

    t.app.phased.streaming = true;
    t.app.phased.iq_rms = 42;
    t.render(&mut fb);

    t.app.phased.iq_rms = 64;
    fb.begin_pass();
    t.render(&mut fb);
    let step = fb.end_pass(true);
    assert!(step.writes > 0 && step.writes < 6_000, "Phased RX level update wrote {} px", step.writes);
    assert_eq!(step.flicker, 0, "Phased RX level update must not flicker");

    // 2. RTCW: idle re-render draws 0 px (R_HDR must not collide with R_HINT); RSSI update repaints only RSSI box.
    let mut t = T::new();
    t.open(crate::screens::nav::Dest::Rtcw);
    t.live.mode = ModeLive::Rtcw { rx_ready: true, tx_active: false, rssi: -95, loading: 255 };
    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    t.render(&mut fb);

    fb.begin_pass();
    t.render(&mut fb);
    let idle = fb.end_pass(true);
    assert_eq!(idle.writes, 0, "idle RTCW render must write 0 pixels (no R_HDR/R_HINT collision)");
    assert_eq!(idle.flicker, 0);

    t.live.mode = ModeLive::Rtcw { rx_ready: true, tx_active: false, rssi: -94, loading: 255 };
    fb.begin_pass();
    t.render(&mut fb);
    let rssi = fb.end_pass(true);
    assert!(rssi.writes > 0 && rssi.writes <= 64 * 22, "RTCW RSSI update wrote {} px", rssi.writes);
    assert_eq!(rssi.flicker, 0, "RTCW RSSI update must not flicker");
}

#[test]
fn rad950_active_cq_no_utc_renders_cleanly_and_time_only_gps_enables_utc() {
    use ferrite_core::msg::ModeLive;
    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    t.app.rad950_attach(host);
    t.open(crate::screens::nav::Dest::Rad950);
    t.live.mode = ModeLive::Rad950 { rx_ready: true, tx_active: false, rssi: -90, loading: 100 };

    // Press 1 (CQ) without UTC -> opens Active page cleanly (panafall below status text, no overlap/flicker)
    t.tap(Key::Digit(1));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_ACTIVE));
    assert!(!t.app.rad950_host().unwrap().utc_ready());

    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    t.render(&mut fb);
    fb.begin_pass();
    t.render(&mut fb);
    let idle = fb.end_pass(true);
    assert_eq!(idle.writes, 0, "idle RAD950 Active render must write 0 pixels");
    assert_eq!(idle.flicker, 0);

    // Pressing '#' from Active opens the Operate Menu (where WWV Sync lives)
    t.tap(Key::Hash);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE_MENU));

    // Time-only GPS UTC (no 3D position / gps_grid = None) must mark UTC ready!
    t.app.rad950_host_mut().unwrap().update_clock(
        1_770_000_000,
        250,
        20,
        crate::rad950::ClockSource::Gps,
        None,
    );
    assert!(t.app.rad950_host().unwrap().utc_ready());
    assert!(!t.app.rad950_host().unwrap().has_pnt());
}

#[test]
fn rad950_ssb_warning_monitor_menu_same_call_guard_and_retry_label() {
    use ferrite_core::msg::ModeLive;
    use ferrite_core::rad950::urad950::{frame::encode_grid4, Callsign, Decoded, Frame};
    use ferrite_core::rad950::OpMode;

    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    host.profile.set_base_call(b"W1AW");
    host.profile.suffix = 0;
    host.sync_engine_config();
    t.app.rad950_attach(host);

    // 1. Missing SSB patch triggers warning toast on open & repaints cleanly when SSB becomes available
    t.app.radio.ssb_patch = false;
    t.open(crate::screens::nav::Dest::Rad950);
    t.live.mode = ModeLive::Rad950 { rx_ready: false, tx_active: false, rssi: -127, loading: 255 };
    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    t.render(&mut fb);
    t.app.radio.ssb_patch = true;
    t.live.mode = ModeLive::Rad950 { rx_ready: true, tx_active: false, rssi: -90, loading: 255 };
    fb.begin_pass();
    t.render(&mut fb);
    let flipped = fb.end_pass(true);
    assert!(flipped.writes > 0, "SSB status change must repaint Operate screen");
    fb.begin_pass();
    t.render(&mut fb);
    let idle = fb.end_pass(true);
    assert_eq!(idle.writes, 0, "idle Operate render must write 0 pixels");
    assert_eq!(idle.flicker, 0);

    // 2. Operate '#' Menu item 10 toggles Monitor Audio ON/OFF
    t.tap(Key::Hash);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE_MENU));
    for _ in 0..10 {
        t.tap(Key::Down);
    }
    assert!(!t.app.rad950_host().unwrap().spk_monitor);
    t.tap(Key::Menu);
    assert!(t.app.rad950_host().unwrap().spk_monitor);
    t.tap(Key::Menu);
    assert!(!t.app.rad950_host().unwrap().spk_monitor);
    t.tap(Key::Exit);

    // 3. Same base callsign with different suffix is refused cleanly on OK (prevents silent Frame::Rx drop loop)
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.update_clock(1_770_000_000, 100, 10, crate::rad950::ClockSource::Gps, None);
        h.on_rx_frame(Decoded {
            frame: Frame::Cq {
                sender: Callsign::encode(b"W1AW").unwrap(),
                grid4: encode_grid4(b"FN31").unwrap(),
                tx_pwr: 1,
                reserved: 1, // suffix /1
            },
            audio_hz: 1100,
            snr_db: -5,
            time_offset_ms: 0,
        });
    }
    t.tap(Key::Menu);
    // Must stay on Operate (not enter broken Active QSO loop)
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));

    // 4. Reply retry in Pounce mode tracks tx_frame_kind == 2 and never mislabels as CQ
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.on_rx_frame(Decoded {
            frame: Frame::Cq {
                sender: Callsign::encode(b"K2XYZ").unwrap(),
                grid4: encode_grid4(b"EN61").unwrap(),
                tx_pwr: 1,
                reserved: 0,
            },
            audio_hz: 1300,
            snr_db: -6,
            time_offset_ms: 0,
        });
    }
    // K2XYZ arrived in same slot as W1AW/1 -> row 1; select it and press OK to answer
    t.tap(Key::Down);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_ACTIVE));
    assert_eq!(t.app.rad950_host().unwrap().engine.mode(), OpMode::Pounce);

    // Slot 177_000_001 (opposite parity from 177_000_000): initial RX(ACK=0) staged
    t.app.rad950_host_mut().unwrap().update_clock(1_770_000_010, 0, 10, crate::rad950::ClockSource::Gps, None);
    assert_eq!(t.app.rad950_host().unwrap().tx_frame_kind, 2);
    let _ = t.app.rad950_take_tx();
    t.app.rad950_host_mut().unwrap().on_tx_done(true);
    assert_eq!(t.app.rad950_host().unwrap().tx_frame_kind, 0);

    // Slot +2 (even, RX) then Slot +3 (odd, retry RX(ACK=0) with owed_reply == None): tx_frame_kind must still be 2!
    t.app.rad950_host_mut().unwrap().update_clock(1_770_000_020, 0, 10, crate::rad950::ClockSource::Gps, None);
    t.app.rad950_host_mut().unwrap().update_clock(1_770_000_030, 0, 10, crate::rad950::ClockSource::Gps, None);
    assert_eq!(t.app.rad950_host().unwrap().tx_frame_kind, 2, "retry RX(ACK=0) must be classified as report, not CQ");
    assert_eq!(t.app.rad950_next_wake_ms(), Some(10));
    t.app.rad950_host_mut().unwrap().update_clock(1_770_000_030, 100, 10, crate::rad950::ClockSource::Gps, None);
    assert_eq!(t.app.rad950_next_wake_ms(), Some(9_320), "must wake at +9.420s to match finish_slot");
}

#[test]
fn rad950_chat_renders_messages_above_panafall_without_overlap() {
    use ferrite_core::msg::ModeLive;
    use ferrite_core::rad950::urad950::{chat, Callsign, Decoded};

    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    host.profile.set_base_call(b"W1AW");
    host.sync_engine_config();
    t.app.rad950_attach(host);
    t.app.radio.ssb_patch = true;
    t.open(crate::screens::nav::Dest::Rad950);
    t.live.mode = ModeLive::Rad950 { rx_ready: true, tx_active: false, rssi: -90, loading: 255 };

    let me = Callsign::encode(b"W1AW").unwrap();
    let peer = Callsign::encode(b"K2XYZ").unwrap();
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.update_clock(1_770_000_000, 0, 10, crate::rad950::ClockSource::Gps, None);
        h.chat.invite(me, peer, 10, h.profile.dial());
        let acc = chat::encode_chat_frame(chat::ChatPacket {
            session_ref: h.chat.session_ref,
            seq: 0,
            body: chat::ChatBody::Ctrl(chat::ChatCtrl::Accept),
        });
        h.on_rx_frame(Decoded { frame: acc, audio_hz: 1100, snr_db: -4, time_offset_ms: 0 });
        for seq in 0..4u8 {
            let msg = chat::encode_chat_frame(chat::ChatPacket {
                session_ref: h.chat.session_ref,
                seq,
                body: chat::ChatBody::Phrase(seq),
            });
            h.on_rx_frame(Decoded { frame: msg, audio_hz: 1100, snr_db: -4, time_offset_ms: 0 });
        }
        assert_eq!(h.chat.entry_count, 4);
    }

    t.app.screen = Screen::Rad950(Rad950Scr::CHAT);
    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    t.render(&mut fb);
    fb.begin_pass();
    t.render(&mut fb);
    let idle = fb.end_pass(true);
    assert_eq!(idle.writes, 0, "idle RAD950 Chat render must write 0 pixels (no panafall overlap)");
    assert_eq!(idle.flicker, 0);

    // Up scrolls back into older history, Down returns toward newest (top = 0)
    t.tap(Key::Up);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_CHAT && s.top == 1));
    t.tap(Key::Down);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_CHAT && s.top == 0));

    // Pressing BACK from Active Chat lets Operate return to Chat via OK or # -> Active Chat,
    // and Reply -> End chat stays on Chat showing Ending... (lockstep).
    t.tap(Key::Exit);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_CHAT));
    t.tap(Key::Menu); // Reply menu
    for _ in 0..5 {
        t.tap(Key::Down); // End chat
    }
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_CHAT));
    assert!(t.app.rad950_host().unwrap().chat.pending_end_qsy);
}

#[test]
fn rad950_audit_ux_fixes_grids_back_decline_reason_and_rx_only_answer() {
    use crate::rad950_chat::ChatEndReason;
    use crate::screens::rad950::{PAGE_GRIDS_FIELD, PAGE_LOG, PAGE_OPERATE};
    use ferrite_core::rad950::urad950::{chat, frame::encode_grid4, Callsign, Decoded, Frame};

    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    host.profile.set_base_call(b"N6RO");
    host.sync_engine_config();
    t.app.rad950_attach(host);
    t.app.radio.ssb_patch = true;
    t.open(crate::screens::nav::Dest::Rad950);

    // 1. Grids 10x -> OK (Filtered Log) -> BACK returns to 10x Field (not Operate)
    t.tap(Key::Digit(4));
    t.tap(Key::Menu); // 3x
    t.tap(Key::Menu); // 10x Field
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_GRIDS_FIELD));
    t.tap(Key::Menu); // Filtered Log
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_LOG));
    assert!(t.app.rad950_host().unwrap().log_grid_filter.is_some());
    t.tap(Key::Exit);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_GRIDS_FIELD));
    assert!(t.app.rad950_host().unwrap().log_grid_filter.is_none());
    // Back out to Operate
    t.tap(Key::Exit);
    t.tap(Key::Exit);
    t.tap(Key::Exit);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));

    // 2. OK Answer on RX-only band (40m) refuses TX cleanly
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.profile.set_base_call(b"N6RO");
        h.profile.dial_idx = (crate::rad950::RAD950_DIALS.len() - 1) as u8; // 40m RX-only
        h.sync_engine_config();
        h.on_rx_frame(Decoded {
            frame: Frame::Cq {
                sender: Callsign::encode(b"WP2Z").unwrap(),
                grid4: encode_grid4(b"EN61").unwrap(),
                tx_pwr: 1,
                reserved: 0,
            },
            audio_hz: 1100,
            snr_db: 0,
            time_offset_ms: 0,
        });
    }
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));

    // 3. Peer Decline sets ChatEndReason::Declined (never shows "Connected. Press OK to reply.")
    {
        let h = t.app.rad950_host_mut().unwrap();
        let me = Callsign::encode(b"N6RO").unwrap();
        let peer = Callsign::encode(b"WP2Z").unwrap();
        h.chat.invite(me, peer, 10, 2_807_800);
        let dec = chat::encode_chat_frame(chat::ChatPacket {
            session_ref: h.chat.session_ref,
            seq: 0,
            body: chat::ChatBody::Ctrl(chat::ChatCtrl::Decline),
        });
        assert!(h.chat.on_rx_frame(dec, 11));
        assert_eq!(h.chat.end_reason, ChatEndReason::Declined);
    }

    // 4. TX refusal code produces specific plain-English notice
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.chat.end_chat();
        h.on_tx_done_code(100 + ferrite_core::txplan::Refusal::Battery as u8);
        assert_eq!(h.notice_bytes(), b"TX: Low battery");
    }
}

#[test]
fn rad950_60_chat_invite_accept_qsy_and_end_repeat_five_subbursts() {
    use crate::rad950::ClockSource;
    use crate::rad950_chat::{ChatDelivery, ChatDraft, ChatPhase};
    use ferrite_core::rad950::urad950::{Callsign, Decoded};

    let mut a = T::new();
    let mut b = T::new();
    let ca = Callsign::encode(b"N6RO").unwrap();
    let cb = Callsign::encode(b"WP2Z").unwrap();
    for (rig, call) in [(&mut a, "N6RO"), (&mut b, "WP2Z")] {
        let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
        host.profile.set_base_call(call.as_bytes());
        host.profile.mode60 = true;
        host.sync_engine_config();
        rig.app.rad950_attach(host);
        rig.app.radio.ssb_patch = true;
        rig.open(crate::screens::nav::Dest::Rad950);
    }

    // Minute 10 (utc_sec = 600..659): seed clock on both, then A invites B on minute 10 -> parity 1 (minute 11).
    let base_min = 10u32;
    let t0 = base_min * 60 + 50;
    a.app.rad950_host_mut().unwrap().update_clock(t0, 100, 10, ClockSource::Manual, None);
    b.app.rad950_host_mut().unwrap().update_clock(t0, 100, 10, ClockSource::Manual, None);
    {
        let ha = a.app.rad950_host_mut().unwrap();
        let slot = ha.current_slot();
        assert_eq!(slot, base_min);
        ha.chat.invite(ca, cb, slot, ha.profile.dial());
        assert_eq!(ha.chat.secs_until_tx_mode(t0, true), 10);
    }

    // Minute 11 (odd): A transmits 5 repeated sub-bursts of Invite (:00..:40), B receives all 5.
    let mut invite_frame = None;
    for sub in 0..5u32 {
        let sec = (base_min + 1) * 60 + sub * 10;
        a.app.rad950_host_mut().unwrap().update_clock(sec, 100, 10, ClockSource::Manual, None);
        b.app.rad950_host_mut().unwrap().update_clock(sec, 100, 10, ClockSource::Manual, None);
        let tx = a.app.rad950_take_tx();
        assert!(tx.is_some(), "A must transmit Invite on sub-burst {sub}");
        invite_frame = Some(tx.unwrap().2);
        assert!(b.app.rad950_take_tx().is_none());
        a.app.rad950_host_mut().unwrap().on_tx_done_code(0);
    }
    // B decodes Invite at :49.55 of minute 11 and accepts it during :50..:59 cooldown.
    let inv = invite_frame.unwrap();
    b.app.rad950_host_mut().unwrap().on_rx_frame(Decoded {
        frame: inv,
        audio_hz: 1200,
        snr_db: -6,
        time_offset_ms: 0,
    });
    assert_eq!(b.app.rad950_host().unwrap().chat.phase, ChatPhase::IncomingInvite);
    b.app.rad950_host_mut().unwrap().chat.accept_invite();
    let calling_dial = b.app.rad950_host().unwrap().profile.dial();
    assert_eq!(b.app.rad950_host().unwrap().active_dial(), calling_dial, "must stay on calling dial while sending Accept");

    // Minute 12 (even): B transmits all 5 sub-bursts of Accept on calling dial; QSY happens ONLY after sub-burst 4!
    let mut accept_frame = None;
    for sub in 0..5u32 {
        let sec = (base_min + 2) * 60 + sub * 10;
        a.app.rad950_host_mut().unwrap().update_clock(sec, 100, 10, ClockSource::Manual, None);
        b.app.rad950_host_mut().unwrap().update_clock(sec, 100, 10, ClockSource::Manual, None);
        let tx = b.app.rad950_take_tx();
        assert!(tx.is_some(), "B must transmit Accept on sub-burst {sub}");
        let (rf, _, fr) = tx.unwrap();
        let subch = b.app.rad950_host().unwrap().chat.subch_hz() as u32 / 10;
        assert_eq!(rf, calling_dial + subch, "Accept sub-burst {sub} must stay on calling dial");
        accept_frame = Some(fr);
        b.app.rad950_host_mut().unwrap().on_tx_done_code(0);
        if sub < 4 {
            assert_eq!(b.app.rad950_host().unwrap().active_dial(), calling_dial, "must not QSY before sub-burst 4");
        }
    }
    // After sub-burst 4 finishes, B auto-QSYs to chat_dial (+4 kHz).
    assert_eq!(b.app.rad950_host().unwrap().active_dial(), calling_dial + 400);
    // A receives Accept and auto-QSYs to chat_dial too.
    a.app.rad950_host_mut().unwrap().on_rx_frame(Decoded {
        frame: accept_frame.unwrap(),
        audio_hz: 1200,
        snr_db: -6,
        time_offset_ms: 0,
    });
    assert_eq!(a.app.rad950_host().unwrap().chat.phase, ChatPhase::Active);
    assert_eq!(a.app.rad950_host().unwrap().active_dial(), calling_dial + 400);

    // A queues a phrase ("73!") for minute 13 (odd) and completes 5 sub-bursts -> AwaitingAck only after sub-burst 4.
    {
        let ha = a.app.rad950_host_mut().unwrap();
        ha.chat.draft = Some(ChatDraft::Phrase(0));
        assert!(ha.chat.queue_draft());
    }
    let mut msg_frame = None;
    for sub in 0..5u32 {
        let sec = (base_min + 3) * 60 + sub * 10;
        a.app.rad950_host_mut().unwrap().update_clock(sec, 100, 10, ClockSource::Manual, None);
        b.app.rad950_host_mut().unwrap().update_clock(sec, 100, 10, ClockSource::Manual, None);
        let tx = a.app.rad950_take_tx();
        assert!(tx.is_some(), "A must transmit message on sub-burst {sub}");
        msg_frame = Some(tx.unwrap().2);
        a.app.rad950_host_mut().unwrap().on_tx_done_code(0);
        let st = a.app.rad950_host().unwrap().chat.entries[0].status;
        if sub < 4 {
            assert!(matches!(st, ChatDelivery::Sending { .. }), "should remain Sending on sub-burst {sub}");
        } else {
            assert_eq!(st, ChatDelivery::AwaitingAck, "should become AwaitingAck after sub-burst 4");
        }
    }
    b.app.rad950_host_mut().unwrap().on_rx_frame(Decoded {
        frame: msg_frame.unwrap(),
        audio_hz: 1200,
        snr_db: -6,
        time_offset_ms: 0,
    });
    assert_eq!(b.app.rad950_host().unwrap().chat.entry_count, 1);

    // Mid-burst TX refusal in mode60 cancels remaining sub-bursts and posts notice.
    a.app.rad950_host_mut().unwrap().chat.end_chat();
    let sec = (base_min + 5) * 60;
    a.app.rad950_host_mut().unwrap().update_clock(sec, 100, 10, ClockSource::Manual, None);
    assert!(a.app.rad950_take_tx().is_some());
    a.app.rad950_host_mut().unwrap().on_tx_done_code(100 + ferrite_core::txplan::Refusal::Battery as u8);
    assert_eq!(a.app.rad950_host().unwrap().notice_bytes(), b"TX: Low battery");
    a.app.rad950_host_mut().unwrap().update_clock(sec + 10, 100, 10, ClockSource::Manual, None);
    assert!(a.app.rad950_take_tx().is_none(), "aborted mode60 TX must not keep firing sub-bursts");
}

#[test]
fn ft8_mode_self_cal_and_screen_render() {
    use crate::ft8::{FT8_DIALS, SelfCalPhase};
    use crate::rad950::ClockSource;
    use ferrite_core::msg::ModeLive;

    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    host.profile.set_base_call(b"N6RO");
    host.profile.manual_grid = *b"CM87";
    host.sync_engine_config();
    t.app.rad950_attach(host);
    t.app.radio.ssb_patch = true;
    t.open(crate::screens::nav::Dest::Rad950);
    t.live.mode = ModeLive::Rad950 { rx_ready: true, tx_active: false, rssi: -90, loading: 255 };

    // 1. Key '7' cycles 10s -> 60s -> FT8 15s -> 10s
    assert!(!t.app.rad950_host().unwrap().ft8_mode);
    t.tap(Key::Digit(7));
    assert!(t.app.rad950_host().unwrap().profile.mode60);
    assert!(!t.app.rad950_host().unwrap().ft8_mode);
    t.tap(Key::Digit(7));
    assert!(t.app.rad950_host().unwrap().ft8_mode);
    assert_eq!(t.app.rad950_host().unwrap().active_dial(), FT8_DIALS[0]);
    // Entering FT8 automatically triggers self-cal on uncalibrated band
    assert_eq!(t.app.rad950_host().unwrap().ft8.cal_phase, SelfCalPhase::ArmDsp);

    // 2. Drive Self-Cal through ArmDsp -> Pulsing -> Measuring -> Idle
    let cal_freq = t.app.rad950_take_self_cal_tx().expect("ArmDsp -> Pulsing should emit HfSelfCal freq");
    assert_eq!(cal_freq, FT8_DIALS[0] + 150);
    assert_eq!(t.app.rad950_host().unwrap().ft8.cal_phase, SelfCalPhase::Pulsing);
    // Suppose leakage measured at 1545.0 Hz (+45 Hz high): rx_corr should shift by -45 Hz
    let res = ferrite_core::uft8::CalResult { freq_dhz: 15_450, snr_db: 24, blocks: 6 };
    assert!(t.app.rad950_host_mut().unwrap().on_self_cal_result(Some(res)));
    assert_eq!(t.app.rad950_host().unwrap().ft8.cal_phase, SelfCalPhase::Idle);
    assert_eq!(t.app.rad950_host().unwrap().active_rx_corr_hz(), -45);
    assert_eq!(t.app.rad950_host().unwrap().ft8.cal_last_snr, 24);

    // 3. Band stepping on FT8 Operate switches to 12m (24.915 MHz)
    t.tap(Key::Right);
    assert_eq!(t.app.rad950_host().unwrap().active_dial(), FT8_DIALS[1]);
    t.tap(Key::Left);
    assert_eq!(t.app.rad950_host().unwrap().active_dial(), FT8_DIALS[0]);

    // 4. Render FT8 Operate, inject a decoded CQ, press OK to enter Active, and step TX Hz
    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    t.render(&mut fb);
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.update_clock(1_770_000_000, 100, 10, ClockSource::Gps, None);
        let payload = ferrite_core::uft8::pack_standard(b"CQ", b"WP2Z", b"FK77").unwrap();
        h.on_ft8_rx(ferrite_core::uft8::Decoded {
            payload,
            snr_db: -8,
            audio_hz: 1150,
            dt_ds: 0,
        });
    }
    assert_eq!(t.app.rad950_host().unwrap().ft8.row_count, 1);
    t.render(&mut fb);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_ACTIVE));
    let hz0 = t.app.rad950_host().unwrap().ft8.tx_audio_hz;
    t.tap(Key::Right);
    assert_eq!(t.app.rad950_host().unwrap().ft8.tx_audio_hz, hz0 + 50);
    t.render(&mut fb);

    // 5. Key '0' stops QSO and returns to Operate; Key '7' cycles FT8 -> WSPR -> 10s RAD950
    t.tap(Key::Digit(0));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));
    t.tap(Key::Digit(7));
    assert!(!t.app.rad950_host().unwrap().ft8_mode);
    assert!(t.app.rad950_host().unwrap().wspr_mode);
    t.tap(Key::Digit(7));
    assert!(!t.app.rad950_host().unwrap().wspr_mode);
    assert!(!t.app.rad950_host().unwrap().ft8_mode);
    assert!(!t.app.rad950_host().unwrap().profile.mode60);
}

#[test]
fn wspr_mode_beacon_spots_qrm_dodge_and_screens() {
    use crate::rad950::ClockSource;
    use crate::wspr::{WsprDuty, WSPR_DIALS};
    use ferrite_core::msg::ModeLive;
    use ferrite_core::uwspr::{Decoded, WsprMsg};

    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    host.profile.set_base_call(b"N6RO");
    host.profile.manual_grid = *b"CM87";
    host.gps_grid = Some(*b"CM87");
    host.sync_engine_config();
    t.app.rad950_attach(host);
    t.app.radio.ssb_patch = true;
    t.open(crate::screens::nav::Dest::Rad950);
    t.live.mode = ModeLive::Rad950 { rx_ready: true, tx_active: false, rssi: -92, loading: 255 };

    // Cycle 10s -> 60s -> FT8 -> WSPR
    t.tap(Key::Digit(7));
    t.tap(Key::Digit(7));
    t.tap(Key::Digit(7));
    assert!(t.app.rad950_wspr_mode());
    assert_eq!(t.app.rad950_host().unwrap().active_dial(), WSPR_DIALS[0]);

    // Populate WSPR clock, panafall, and spots
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.ft8.cal_phase = crate::ft8::SelfCalPhase::Idle;
        h.notice_len = 0;
        h.update_clock(1_770_000_105, 200, 10, ClockSource::Gps, Some(*b"CM87"));
        for c in 0..40u8 {
            let mut col = [0u8; 12];
            col[5] = 0xAE; // strong WSPR spot near 1,500 Hz
            col[8] = 0x7C; // second spot near 1,560 Hz
            h.wf.push(col, c % 20 == 0, false);
        }
        let mut c1 = [0u8; 6];
        c1[..4].copy_from_slice(b"WP2Z");
        h.on_wspr_rx(Decoded {
            msg: WsprMsg { call: c1, call_len: 4, grid: *b"FK77", dbm: 27 },
            audio_dhz: 15_020,
            dt_ds: 2,
            snr_db: -18,
            drift_hz: 0,
        });
        let mut c2 = [0u8; 6];
        c2[..4].copy_from_slice(b"W1AW");
        h.on_wspr_rx(Decoded {
            msg: WsprMsg { call: c2, call_len: 4, grid: *b"FN31", dbm: 37 },
            audio_dhz: 15_580,
            dt_ds: -1,
            snr_db: -24,
            drift_hz: 1,
        });
    }

    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    let shot_dir = std::env::var("WSPR_SHOT_DIR").ok();
    let dump = |name: &str, fb: &ferrite_ui::fb::FrameBuffer| {
        if let Some(ref d) = shot_dir {
            let _ = std::fs::create_dir_all(d);
            fb.write_ppm(&std::path::Path::new(d).join(name)).unwrap();
        }
    };

    // Shot 1: WSPR Operate screen with spots + 2m panafall + TX marker
    t.app.radio.ssb_patch = true;
    t.app.now += 5_000;
    t.render(&mut fb);
    dump("01_wspr_operate.ppm", &fb);
    let mut title = ferrite_ui::text::Buf::<10>::new();
    t.app.screen().title(&t.app, &mut title);
    assert_eq!(title.as_bytes(), b"WSPR");

    // Key 6 cycles duty (50% -> 100%); Key 9 cycles dBm (27 -> 30)
    t.tap(Key::Digit(6));
    assert_eq!(t.app.rad950_host().unwrap().wspr.duty, WsprDuty::Pct100);
    t.tap(Key::Digit(9));
    assert_eq!(t.app.rad950_host().unwrap().wspr.tx_dbm, 30);

    // Key 1 arms WSPR Beacon (auto-dodges away from 1502 Hz spot!) -> WSPR TX Active screen
    t.tap(Key::Digit(1));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_ACTIVE));
    assert!(t.app.rad950_host().unwrap().wspr.beacon_on);
    assert_ne!(t.app.rad950_host().unwrap().wspr.tx_audio_hz, 1_500);
    t.app.screen().title(&t.app, &mut title);
    assert_eq!(title.as_bytes(), b"WSPR TX");

    // Advance to next even minute boundary -> stages 162-symbol WSPR TX burst!
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.update_clock(1_770_000_120, 10, 10, ClockSource::Gps, Some(*b"CM87"));
    }
    let tx = t.app.rad950_take_wspr_tx().expect("should stage 162-tone WSPR TX on even UTC minute");
    assert_eq!(tx.3.len(), 162);
    t.app.radio.ssb_patch = true;
    t.app.now += 5_000;
    t.render(&mut fb);
    dump("02_wspr_active_tx.ppm", &fb);

    // Key 0 stops beacon and returns to Operate
    t.tap(Key::Digit(0));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));
    assert!(!t.app.rad950_host().unwrap().wspr.beacon_on);
}

#[test]
fn ft8_ux_audit_screens_hints_guards_and_panafall() {
    use crate::ft8::Ft8Stage;
    use crate::rad950::ClockSource;
    use ferrite_core::msg::ModeLive;
    use ferrite_core::uft8::{pack_free_text, pack_standard, Decoded};

    let mut t = T::new();
    let host: &'static mut Rad950Host = std::boxed::Box::leak(std::boxed::Box::new(Rad950Host::new()));
    // Start with NO callsign to verify callsign guard on CQ / Answer / Free-Text
    host.profile.manual_grid = *b"CM87";
    host.sync_engine_config();
    t.app.rad950_attach(host);
    t.app.radio.ssb_patch = true;
    t.open(crate::screens::nav::Dest::Rad950);
    t.live.mode = ModeLive::Rad950 { rx_ready: true, tx_active: false, rssi: -88, loading: 255 };

    // Enter FT8 mode (10s -> 60s -> FT8)
    t.tap(Key::Digit(7));
    t.tap(Key::Digit(7));
    assert!(t.app.rad950_ft8_mode());

    // Pressing 1 (CQ) or 9 (Free-Text) with unset callsign stays on Operate (no silent arming!)
    t.tap(Key::Digit(1));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));
    assert_eq!(t.app.rad950_host().unwrap().ft8.stage, Ft8Stage::Idle);
    t.tap(Key::Digit(9));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));

    // Set callsign and populate realistic FT8 activity + waterfall columns
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.profile.set_base_call(b"N6RO");
        h.profile.manual_grid = *b"CM87";
        h.gps_grid = Some(*b"CM87");
        h.sync_engine_config();
        h.ft8.cal_phase = crate::ft8::SelfCalPhase::Idle;
        h.notice_len = 0;
        h.update_clock(1_770_000_011, 200, 10, ClockSource::Gps, None);
        for c in 0..40u8 {
            let mut col = [0u8; 12];
            col[4] = 0x9E; // signal around 900 Hz
            col[7] = 0x6B; // second signal around 1300 Hz
            h.wf.push(col, c % 15 == 0, false);
        }
        // Row 2 (oldest): free-text message
        h.on_ft8_rx(Decoded { payload: pack_free_text(b"TNX 73 QRP"), snr_db: -14, audio_hz: 700, dt_ds: 1 });
        // Row 1: own callsign (must NOT get NEW badge!)
        h.on_ft8_rx(Decoded { payload: pack_standard(b"CQ", b"N6RO", b"CM87").unwrap(), snr_db: -4, audio_hz: 900, dt_ds: 0 });
        // Row 0 (newest): long CQ with NEW grid badge
        h.on_ft8_rx(Decoded { payload: pack_standard(b"CQ", b"W1AW/P", b"FN31").unwrap(), snr_db: -18, audio_hz: 1250, dt_ds: 2 });
    }
    assert_eq!(t.app.rad950_host().unwrap().ft8.rows[1].award, crate::rad950::GridAward::None);
    t.app.radio.ssb_patch = true;
    t.app.now += 5_000; // expire toast so bottom hint bar is visible!

    let mut fb = ferrite_ui::fb::FrameBuffer::new();
    let shot_dir = std::env::var("FT8_SHOT_DIR").ok();
    let dump = |name: &str, fb: &ferrite_ui::fb::FrameBuffer| {
        if let Some(ref d) = shot_dir {
            let p = std::path::Path::new(d).join(name);
            let _ = std::fs::create_dir_all(d);
            fb.write_ppm(&p).unwrap();
        }
    };

    // Shot 1: FT8 Operate with rows + NEW badge + 15s panafall + TX marker
    t.render(&mut fb);
    dump("01_operate_activity.ppm", &fb);
    let mut title = ferrite_ui::text::Buf::<10>::new();
    t.app.screen().title(&t.app, &mut title);
    assert_eq!(title.as_bytes(), b"FT8");

    // Pressing OK on own callsign (row 1) or free-text (row 2) must stay on Operate (not enter Active)
    t.tap(Key::Down); // sel=1 (own callsign)
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));
    t.tap(Key::Down); // sel=2 (free-text)
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));

    // Shot 2: FT8 Operate while actively calling CQ (BACK from Active keeps CQ running; hint bar shows 0 Stop!)
    t.tap(Key::Digit(1));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_ACTIVE));
    t.tap(Key::Exit);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE));
    t.app.radio.ssb_patch = true;
    t.app.now += 5_000;
    t.render(&mut fb);
    dump("02_operate_cq_active.ppm", &fb);

    // Shot 3: FT8 Active during QSO with TX message, MON badge, and live panafall below
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.spk_monitor = true;
        h.ft8.peer[..4].copy_from_slice(b"WP2Z");
        h.ft8.peer_len = 4;
        h.ft8.stage = Ft8Stage::Report;
        h.ft8.last_tx_text[..13].copy_from_slice(b"WP2Z N6RO -11");
        h.ft8.last_tx_len = 13;
        h.ft8.tx_audio_hz = 950;
    }
    t.tap(Key::Up);
    t.tap(Key::Up); // sel=0 (W1AW/P)
    // Open Active directly via # Menu -> Active QSO (or re-enter via 1 then restore QSO state)
    t.tap(Key::Hash);
    // Shot 5: FT8 # Operate Menu (should list "FT8 Free-Text  9" at index 0!)
    t.render(&mut fb);
    dump("05_operate_menu.ppm", &fb);
    t.app.screen().title(&t.app, &mut title);
    assert_eq!(title.as_bytes(), b"FT8 MENU");
    // Item 0 is FT8 Free-Text -> Down to item 1 (Rendezvous) -> Down to item 2 (Active QSO) -> OK
    t.tap(Key::Down);
    t.tap(Key::Down);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_ACTIVE));
    t.app.screen().title(&t.app, &mut title);
    assert_eq!(title.as_bytes(), b"FT8 QSO");
    // Key 2 must NOT open RAD950 Chat in FT8 mode
    t.tap(Key::Digit(2));
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_ACTIVE));
    t.app.radio.ssb_patch = true;
    t.app.now += 5_000;
    t.render(&mut fb);
    dump("03_active_qso_panafall.ppm", &fb);

    // Shot 4: FT8 Active with Need UTC warning
    {
        let h = t.app.rad950_host_mut().unwrap();
        h.ft8.peer_len = 0;
        h.ft8.last_tx_len = 0;
        h.ft8.stage = Ft8Stage::Cq;
        h.clock_src = ClockSource::None;
        h.utc_uncert_ms = u16::MAX;
    }
    t.app.radio.ssb_patch = true;
    t.app.now += 5_000;
    t.render(&mut fb);
    dump("04_active_no_utc.ppm", &fb);

    // Shot 6: FT8 Distress SOS preview screen
    t.tap(Key::Hash);
    // Wrap up to last item (Send distress...)
    t.tap(Key::Up);
    t.tap(Key::Menu);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_DISTRESS));
    t.app.screen().title(&t.app, &mut title);
    assert_eq!(title.as_bytes(), b"FT8 SOS");
    t.render(&mut fb);
    dump("06_distress_sos.ppm", &fb);
}
