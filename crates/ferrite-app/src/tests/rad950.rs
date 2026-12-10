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

    // 2. Operate '#' Menu item 9 toggles Monitor Audio ON/OFF
    t.tap(Key::Hash);
    assert!(matches!(t.app.screen(), Screen::Rad950(s) if s.page == PAGE_OPERATE_MENU));
    for _ in 0..9 {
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
