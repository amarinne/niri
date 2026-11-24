use niri_config::Config;
use niri_ipc::{
    ConfiguredPosition, OutputSettings, Request, ReservationReply, ReservedOutput, Response,
    Transform,
};
use serde_json::json;

use super::*;
use crate::output_reservation::ClientId;

const TARGET: &str = "headless-2";
const HOLDER: ClientId = 1001;
const OTHER: ClientId = 1002;
/// Also asserted by DisplayWeaver's `wire_format_matches_niri_ipc_conventions` test.
const GOLDEN_GRANT: &str = r#"{"Ok":{"OutputReservation":{"Granted":{"reservation":4,"compositor":77,"incarnation":9,"output":"Virtual-1","revision":12,"settings":{"off":false,"mode":{"custom":true,"width":1848,"height":2960,"refresh":60.0},"modeline":null,"scale":2.0,"transform":"90","position":{"x":3840,"y":0},"vrr":{"on_demand":true},"max_bpc":10},"effective":{"width":1848,"height":2960,"refresh_rate":60000,"x":3840,"y":0,"scale":2.0,"transform":"90"}}}}}"#;

fn fixture() -> Fixture {
    let config = Config::parse_mem(
        r#"
        output "headless-2" {
            scale 1.5
        }
        "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1280, 720));
    f
}

fn request(f: &mut Fixture, client: ClientId, request: Request) -> ReservationReply {
    f.niri_state()
        .handle_reservation_request(client, request)
        .unwrap()
}

fn reserve(f: &mut Fixture, client: ClientId) -> ReservationReply {
    request(
        f,
        client,
        Request::ReserveOutput {
            output: TARGET.into(),
        },
    )
}

fn granted(f: &mut Fixture) -> ReservedOutput {
    match reserve(f, HOLDER) {
        ReservationReply::Granted(granted) => granted,
        other => panic!("expected a grant, got {other:?}"),
    }
}

fn streaming() -> OutputSettings {
    OutputSettings {
        scale: Some(2.),
        transform: Transform::_90,
        position: Some(ConfiguredPosition { x: 4000, y: 0 }),
        ..settings(None)
    }
}

fn settings(scale: Option<f64>) -> OutputSettings {
    OutputSettings {
        off: false,
        mode: None,
        modeline: None,
        scale,
        transform: Transform::Normal,
        position: None,
        vrr: None,
        max_bpc: None,
    }
}

fn apply(f: &mut Fixture, grant: &ReservedOutput, expected: u64) -> ReservationReply {
    request(
        f,
        HOLDER,
        Request::ApplyReservedOutput {
            reservation: grant.reservation,
            expected_revision: expected,
            settings: streaming(),
        },
    )
}

fn applied(f: &mut Fixture, grant: &ReservedOutput) -> ReservedOutput {
    match apply(f, grant, grant.revision) {
        ReservationReply::Applied(applied) => applied,
        other => panic!("expected an apply, got {other:?}"),
    }
}

fn current(f: &mut Fixture) -> OutputSettings {
    let state = f.niri_state();
    let name = state
        .niri
        .global_space
        .outputs()
        .find(|o| o.name() == TARGET)
        .unwrap()
        .user_data()
        .get::<niri_config::OutputName>()
        .unwrap()
        .clone();
    crate::output_reservation::settings_from_config(state.niri.config.borrow().outputs.find(&name))
}

#[test]
fn grant_is_exclusive_exact_and_changes_nothing() {
    let mut f = fixture();
    let grant = granted(&mut f);
    assert_eq!(grant.output, TARGET);
    assert_ne!(grant.compositor, 0);
    assert_ne!(grant.incarnation, 0);
    assert_eq!(grant.settings, settings(Some(1.5)));
    let effective = grant.effective.unwrap();
    assert_eq!((effective.width, effective.height), (1280, 720));
    assert_eq!(effective.scale, 1.5);
    assert_eq!(current(&mut f), settings(Some(1.5)));

    assert_eq!(
        reserve(&mut f, OTHER),
        ReservationReply::Busy {
            reservation: grant.reservation
        }
    );
    assert!(matches!(
        reserve(&mut f, HOLDER),
        ReservationReply::Busy { .. }
    ));
    for name in ["Headless-2", "headless", "niri headless Unknown"] {
        let reply = request(
            &mut f,
            OTHER,
            Request::ReserveOutput {
                output: name.into(),
            },
        );
        assert_eq!(reply, ReservationReply::Missing);
    }

    let listing = request(&mut f, OTHER, Request::OutputReservations);
    assert_eq!(listing, ReservationReply::Reservations(vec![grant]));
}

#[test]
fn apply_is_conditional_and_reports_the_applied_state() {
    let mut f = fixture();
    let grant = granted(&mut f);

    let stale = apply(&mut f, &grant, grant.revision + 1);
    assert!(matches!(stale, ReservationReply::Conflict(ref c) if c.revision == grant.revision));
    assert_eq!(current(&mut f), grant.settings);

    let done = applied(&mut f, &grant);
    assert!(done.revision > grant.revision);
    assert_eq!(done.settings, streaming());
    let effective = done.effective.unwrap();
    assert_eq!(effective.scale, 2.);
    assert_eq!(effective.transform, Transform::_90);
    assert_eq!((effective.x, effective.y), (4000, 0));

    // Equal settings keep the revision.
    let again = match apply(&mut f, &grant, done.revision) {
        ReservationReply::Applied(again) => again,
        other => panic!("expected an apply, got {other:?}"),
    };
    assert_eq!(again.revision, done.revision);

    // Another connection cannot use the reservation.
    let reply = request(
        &mut f,
        OTHER,
        Request::ApplyReservedOutput {
            reservation: grant.reservation,
            expected_revision: done.revision,
            settings: settings(None),
        },
    );
    assert_eq!(reply, ReservationReply::Lost);

    // Invalid settings are an error and change nothing.
    let invalid = f.niri_state().handle_reservation_request(
        HOLDER,
        Request::ApplyReservedOutput {
            reservation: grant.reservation,
            expected_revision: done.revision,
            settings: settings(Some(f64::NAN)),
        },
    );
    assert!(invalid.is_err());
    assert_eq!(current(&mut f), streaming());
}

#[test]
fn foreign_writers_are_refused_while_reserved() {
    let mut f = fixture();
    let grant = granted(&mut f);
    let done = applied(&mut f, &grant);
    let state = f.niri_state();
    assert!(state.output_is_reserved(TARGET));
    assert!(state.output_is_reserved("niri headless Unknown"));
    assert!(!state.output_is_reserved("headless-1"));

    // A Wayland output-management configuration that changes the reserved output fails.
    let mut changed = state.niri.config.borrow().outputs.clone();
    changed.0.iter_mut().for_each(|o| o.scale = None);
    assert!(state.output_config_changes_reserved(&changed));
    let unchanged = state.niri.config.borrow().outputs.clone();
    assert!(!state.output_config_changes_reserved(&unchanged));

    let reply = request(
        &mut f,
        HOLDER,
        Request::ReleaseOutput {
            reservation: done.reservation,
        },
    );
    assert_eq!(
        reply,
        ReservationReply::Released {
            reservation: done.reservation,
            restored: true
        }
    );
    assert_eq!(current(&mut f), settings(Some(1.5)));
    assert!(!f.niri_state().output_is_reserved(TARGET));
    let again = request(
        &mut f,
        HOLDER,
        Request::ReleaseOutput {
            reservation: done.reservation,
        },
    );
    assert_eq!(again, ReservationReply::Lost);
}

#[test]
fn reload_updates_the_baseline_and_keeps_the_live_output() {
    let mut f = fixture();
    let grant = granted(&mut f);
    let done = applied(&mut f, &grant);
    let config = Config::parse_mem(
        r#"
        output "headless-2" {
            scale 1.25
        }
        "#,
    )
    .unwrap();
    f.niri_state().reload_config(Ok(config));
    assert_eq!(current(&mut f), streaming());
    let listing = request(&mut f, OTHER, Request::OutputReservations);
    let ReservationReply::Reservations(listing) = listing else {
        panic!("expected a listing");
    };
    assert_eq!(listing[0].revision, done.revision);

    f.niri_state().release_client_reservations(HOLDER);
    assert_eq!(current(&mut f), settings(Some(1.25)));
}

#[test]
fn connection_loss_restores_the_baseline() {
    let mut f = fixture();
    let grant = granted(&mut f);
    applied(&mut f, &grant);
    f.niri_state().release_client_reservations(OTHER);
    assert_eq!(current(&mut f), streaming());
    f.niri_state().release_client_reservations(HOLDER);
    assert_eq!(current(&mut f), settings(Some(1.5)));
    assert!(matches!(
        reserve(&mut f, OTHER),
        ReservationReply::Granted(_)
    ));
}

#[test]
fn output_removal_ends_the_reservation() {
    let mut f = fixture();
    let grant = granted(&mut f);
    applied(&mut f, &grant);

    let output = f.niri_output(2);
    let state = f.niri_state();
    state
        .backend
        .ipc_outputs()
        .lock()
        .unwrap()
        .retain(|_, o| o.name != TARGET);
    state.niri.remove_output(&output);
    state.niri.ipc_outputs_changed = true;
    state.refresh_ipc_outputs();
    assert!(!state.output_is_reserved(TARGET));

    let lost = apply(&mut f, &grant, grant.revision);
    assert_eq!(lost, ReservationReply::Lost);

    f.add_output(2, (1280, 720));
    assert_eq!(current(&mut f), settings(Some(1.5)));
    let renewed = match reserve(&mut f, HOLDER) {
        ReservationReply::Granted(renewed) => renewed,
        other => panic!("expected a grant, got {other:?}"),
    };
    assert_ne!(renewed.incarnation, grant.incarnation);
    assert_eq!(renewed.compositor, grant.compositor);
}

#[test]
fn change_then_restore_advances_the_revision_twice() {
    let mut f = fixture();
    let start = granted(&mut f);
    f.niri_state().release_client_reservations(HOLDER);
    let state = f.niri_state();
    state.apply_transient_output_config(
        TARGET,
        niri_ipc::OutputAction::Scale {
            scale: niri_ipc::ScaleToSet::Specific(2.),
        },
    );
    state.apply_transient_output_config(
        TARGET,
        niri_ipc::OutputAction::Scale {
            scale: niri_ipc::ScaleToSet::Specific(1.5),
        },
    );
    let later = match reserve(&mut f, HOLDER) {
        ReservationReply::Granted(later) => later,
        other => panic!("expected a grant, got {other:?}"),
    };
    assert_eq!(later.settings, start.settings);
    assert!(later.revision >= start.revision + 2);
}

#[test]
fn wire_format_matches_displayweaver() {
    let golden: serde_json::Value = serde_json::from_str(GOLDEN_GRANT).unwrap();
    let grant: niri_ipc::Reply = Ok(Response::OutputReservation(ReservationReply::Granted(
        ReservedOutput {
            reservation: 4,
            compositor: 77,
            incarnation: 9,
            output: "Virtual-1".into(),
            revision: 12,
            settings: OutputSettings {
                off: false,
                mode: Some(niri_ipc::ModeSetting {
                    custom: true,
                    width: 1848,
                    height: 2960,
                    refresh: Some(60.),
                }),
                modeline: None,
                scale: Some(2.),
                transform: Transform::_90,
                position: Some(ConfiguredPosition { x: 3840, y: 0 }),
                vrr: Some(niri_ipc::VrrSetting { on_demand: true }),
                max_bpc: Some(10),
            },
            effective: Some(niri_ipc::EffectiveOutput {
                width: 1848,
                height: 2960,
                refresh_rate: 60_000,
                x: 3840,
                y: 0,
                scale: 2.,
                transform: Transform::_90,
            }),
        },
    )));
    assert_eq!(serde_json::to_value(&grant).unwrap(), golden);

    let request: Request = serde_json::from_value(json!({"ApplyReservedOutput": {
        "reservation": 7,
        "expected_revision": 3,
        "settings": {
            "off": true,
            "mode": {"custom": true, "width": 2960, "height": 1848, "refresh": 119.895},
            "modeline": null,
            "scale": 2.0,
            "transform": "Normal",
            "position": null,
            "vrr": null,
            "max_bpc": null
        }
    }}))
    .unwrap();
    let Request::ApplyReservedOutput { settings, .. } = &request else {
        panic!("expected an apply request");
    };
    assert!(settings.off);
    assert_eq!(settings.mode.unwrap().refresh, Some(119.895));
    assert_eq!(
        serde_json::to_value(Request::OutputReservations).unwrap(),
        json!("OutputReservations")
    );
    let reply: niri_ipc::Reply = serde_json::from_value(json!({
        "Ok": {"OutputReservation": {"Released": {"reservation": 7, "restored": true}}}
    }))
    .unwrap();
    assert!(matches!(
        reply,
        Ok(Response::OutputReservation(ReservationReply::Released {
            reservation: 7,
            restored: true
        }))
    ));
}
