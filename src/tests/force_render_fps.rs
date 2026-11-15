use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use niri_config::Config;

use super::client::SyncData;
use super::Fixture;
use crate::utils::get_monotonic_time;

#[test]
fn force_render_fps_paces_callbacks_and_keeps_default_opt_in() {
    for (enabled, monitors_active) in [(false, true), (true, true), (false, false), (true, false)] {
        let config = if enabled {
            Config::parse_mem("window-rule { force-render true; force-render-fps 15; }").unwrap()
        } else {
            Config::default()
        };
        let mut f = Fixture::with_config(config);
        f.add_output(1, (1920, 1080));
        let output = f.niri_output(1);
        let id = f.add_client();
        let window = f.client(id).create_window();
        let surface = window.surface.clone();
        window.commit();
        f.roundtrip(id);
        let window = f.client(id).window(&surface);
        window.attach_new_buffer();
        window.ack_last_and_commit();
        f.double_roundtrip(id);

        // Consume the initial configure-response override before requesting timed callbacks.
        f.niri().layout.with_windows_mut(|mapped, _| {
            mapped.send_frame(&output, get_monotonic_time(), None, |_, _| None);
        });

        f.niri().monitors_active = monitors_active;

        // The headless fixture does not render, so these surfaces have no scanout output.
        let now = get_monotonic_time() + Duration::from_secs(10);
        let first = Arc::new(SyncData::default());
        let client = f.client(id);
        surface.frame(&client.qh, first.clone());
        surface.commit();
        f.double_roundtrip(id);
        f.niri().layout.with_windows_mut(|mapped, _| {
            assert_eq!(
                mapped.hidden_frame_interval(monitors_active).is_some(),
                enabled
            );
            mapped.send_hidden_frame(&output, now, monitors_active);
        });
        f.double_roundtrip(id);
        assert_eq!(first.done.load(Ordering::Relaxed), enabled);
        if !enabled {
            continue;
        }

        let second = Arc::new(SyncData::default());
        let client = f.client(id);
        surface.frame(&client.qh, second.clone());
        surface.commit();
        f.double_roundtrip(id);
        f.niri().layout.with_windows_mut(|mapped, _| {
            mapped.send_hidden_frame(&output, now + Duration::from_millis(1), monitors_active);
            // Normal redraws and the 1 Hz fallback must not bypass the rule's timer.
            mapped.send_frame(
                &output,
                now + Duration::from_millis(2),
                Some(Duration::from_millis(995)),
                |_, _| None,
            );
        });
        f.double_roundtrip(id);
        assert!(!second.done.load(Ordering::Relaxed));

        f.niri().layout.with_windows_mut(|mapped, _| {
            mapped.send_hidden_frame(&output, now + Duration::from_millis(68), monitors_active);
        });
        f.double_roundtrip(id);
        assert!(second.done.load(Ordering::Relaxed));
    }
}
