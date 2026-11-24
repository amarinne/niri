//! Exclusive output reservations for IPC clients.
//!
//! A reservation gives one IPC connection sole control of one output's settings. niri restores
//! the settings that the output had when it was reserved once the reservation ends, also when
//! the connection closes without a release. Every change to an output's settings advances its
//! revision, so a holder can apply changes conditionally.

use std::collections::HashMap;

use niri_config::output::{Mode, Modeline as ConfigModeline};
use niri_config::{FloatOrInt, OutputName};
use niri_ipc::{
    ConfiguredMode, ConfiguredPosition, EffectiveOutput, MaxBpc, ModeSetting, Modeline,
    OutputSettings, Request, ReservationReply, ReservedOutput, Transform, VrrSetting,
};

use crate::niri::State;
use crate::utils::logical_output;

/// Identifies an IPC connection.
pub type ClientId = u64;

#[derive(Debug, Clone)]
pub struct Reservation {
    pub id: u64,
    pub client: ClientId,
    pub incarnation: u64,
    /// Settings restored when the reservation ends.
    pub baseline: OutputSettings,
    /// Settings that the holder last applied.
    pub live: OutputSettings,
}

#[derive(Debug)]
pub struct OutputReservations {
    compositor: u64,
    next_id: u64,
    last_revision: u64,
    /// Last observed settings and their revision, by connector name.
    revisions: HashMap<String, (u64, OutputSettings)>,
    /// Current reservations, by connector name.
    reservations: HashMap<String, Reservation>,
}

impl Default for OutputReservations {
    fn default() -> Self {
        Self::new(fastrand::u64(1..))
    }
}

impl OutputReservations {
    pub fn new(compositor: u64) -> Self {
        Self {
            compositor,
            next_id: 0,
            last_revision: 0,
            revisions: HashMap::new(),
            reservations: HashMap::new(),
        }
    }

    pub fn compositor(&self) -> u64 {
        self.compositor
    }

    pub fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Record the current settings of an output and return their revision.
    ///
    /// The revision advances when the settings differ from the last observation.
    pub fn observe(&mut self, name: &str, settings: OutputSettings) -> u64 {
        match self.revisions.get_mut(name) {
            Some((revision, last)) if *last == settings => *revision,
            Some((revision, last)) => {
                self.last_revision += 1;
                *revision = self.last_revision;
                *last = settings;
                *revision
            }
            None => {
                self.last_revision += 1;
                self.revisions
                    .insert(name.to_owned(), (self.last_revision, settings));
                self.last_revision
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<&Reservation> {
        self.reservations.get(name)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Reservation> {
        self.reservations.get_mut(name)
    }

    pub fn is_empty(&self) -> bool {
        self.reservations.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Reservation)> {
        self.reservations.iter()
    }

    pub fn insert(&mut self, name: String, reservation: Reservation) {
        self.reservations.insert(name, reservation);
    }

    pub fn remove(&mut self, name: &str) -> Option<Reservation> {
        self.reservations.remove(name)
    }

    /// Connector name of a reservation that this client holds.
    pub fn held(&self, client: ClientId, id: u64) -> Option<String> {
        self.reservations
            .iter()
            .find(|(_, r)| r.id == id && r.client == client)
            .map(|(name, _)| name.clone())
    }

    pub fn held_by(&self, client: ClientId) -> Vec<String> {
        self.reservations
            .iter()
            .filter(|(_, r)| r.client == client)
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// Settings that an output configuration section gives.
pub fn settings_from_config(config: Option<&niri_config::Output>) -> OutputSettings {
    let Some(config) = config else {
        return OutputSettings {
            off: false,
            mode: None,
            modeline: None,
            scale: None,
            transform: Transform::Normal,
            position: None,
            vrr: None,
            max_bpc: None,
        };
    };
    OutputSettings {
        off: config.off,
        mode: config.mode.map(|mode| ModeSetting {
            custom: mode.custom,
            width: mode.mode.width,
            height: mode.mode.height,
            refresh: mode.mode.refresh,
        }),
        modeline: config.modeline.map(|m| Modeline {
            clock: m.clock,
            hdisplay: m.hdisplay,
            hsync_start: m.hsync_start,
            hsync_end: m.hsync_end,
            htotal: m.htotal,
            vdisplay: m.vdisplay,
            vsync_start: m.vsync_start,
            vsync_end: m.vsync_end,
            vtotal: m.vtotal,
            hsync_polarity: m.hsync_polarity,
            vsync_polarity: m.vsync_polarity,
        }),
        scale: config.scale.map(|s| s.0),
        transform: config.transform,
        position: config
            .position
            .map(|p| ConfiguredPosition { x: p.x, y: p.y }),
        vrr: config.variable_refresh_rate.as_ref().map(|v| VrrSetting {
            on_demand: v.on_demand,
        }),
        max_bpc: config.max_bpc.map(|b| b.0 as u32),
    }
}

/// Write settings into an output configuration section.
///
/// The settings must have passed [`validate`].
pub fn write_settings(config: &mut niri_config::Output, settings: &OutputSettings) {
    config.off = settings.off;
    config.mode = settings.mode.map(|mode| Mode {
        custom: mode.custom,
        mode: ConfiguredMode {
            width: mode.width,
            height: mode.height,
            refresh: mode.refresh,
        },
    });
    config.modeline = settings.modeline.map(|m| ConfigModeline {
        clock: m.clock,
        hdisplay: m.hdisplay,
        hsync_start: m.hsync_start,
        hsync_end: m.hsync_end,
        htotal: m.htotal,
        vdisplay: m.vdisplay,
        vsync_start: m.vsync_start,
        vsync_end: m.vsync_end,
        vtotal: m.vtotal,
        hsync_polarity: m.hsync_polarity,
        vsync_polarity: m.vsync_polarity,
    });
    config.scale = settings.scale.map(FloatOrInt);
    config.transform = settings.transform;
    config.position = settings
        .position
        .map(|p| niri_config::Position { x: p.x, y: p.y });
    config.variable_refresh_rate = settings.vrr.map(|v| niri_config::output::Vrr {
        on_demand: v.on_demand,
    });
    config.max_bpc = settings
        .max_bpc
        .and_then(max_bpc)
        .map(niri_config::output::MaxBpc);
}

fn max_bpc(bpc: u32) -> Option<MaxBpc> {
    Some(match bpc {
        6 => MaxBpc::_6,
        8 => MaxBpc::_8,
        10 => MaxBpc::_10,
        12 => MaxBpc::_12,
        14 => MaxBpc::_14,
        16 => MaxBpc::_16,
        _ => return None,
    })
}

/// Reject settings that niri cannot apply exactly.
pub fn validate(settings: &OutputSettings) -> Result<(), String> {
    if let Some(mode) = settings.mode {
        if mode.width == 0 || mode.height == 0 {
            return Err("mode size must be positive".into());
        }
        if let Some(refresh) = mode.refresh {
            if !refresh.is_finite() || refresh <= 0. {
                return Err("mode refresh rate must be positive".into());
            }
        } else if mode.custom {
            return Err("custom mode requires a refresh rate".into());
        }
    }
    if let Some(m) = settings.modeline {
        if !m.clock.is_finite() || m.clock <= 0. {
            return Err("modeline clock must be positive".into());
        }
        let horizontal =
            0 < m.hdisplay && m.hdisplay <= m.hsync_start && m.hsync_start <= m.hsync_end;
        let vertical =
            0 < m.vdisplay && m.vdisplay <= m.vsync_start && m.vsync_start <= m.vsync_end;
        if !(horizontal && m.hsync_end <= m.htotal && vertical && m.vsync_end <= m.vtotal) {
            return Err("modeline timings are out of order".into());
        }
    }
    if let Some(scale) = settings.scale {
        if !scale.is_finite() || scale <= 0. || scale > 10. {
            return Err("scale must be in (0, 10]".into());
        }
    }
    if let Some(bpc) = settings.max_bpc {
        if max_bpc(bpc).is_none() {
            return Err("max-bpc must be 6, 8, 10, 12, 14, or 16".into());
        }
    }
    Ok(())
}

impl State {
    /// Exact connector name, incarnation, and matching name of a connected output.
    fn connected_output(&self, connector: &str) -> Option<(u64, OutputName)> {
        let ipc_outputs = self.backend.ipc_outputs();
        let ipc_outputs = ipc_outputs.lock().unwrap();
        ipc_outputs
            .iter()
            .find(|(_, output)| output.name == connector)
            .map(|(id, output)| (id.get(), OutputName::from_ipc_output(output)))
    }

    /// Settings that the current configuration gives an output.
    fn configured_settings(&self, name: &OutputName) -> OutputSettings {
        settings_from_config(self.niri.config.borrow().outputs.find(name))
    }

    /// Record the settings of every connected output, advancing revisions that changed.
    pub fn refresh_output_revisions(&mut self) {
        let outputs: Vec<(String, OutputName)> = {
            let ipc_outputs = self.backend.ipc_outputs();
            let ipc_outputs = ipc_outputs.lock().unwrap();
            ipc_outputs
                .values()
                .map(|output| (output.name.clone(), OutputName::from_ipc_output(output)))
                .collect()
        };
        for (connector, name) in outputs {
            let settings = self.configured_settings(&name);
            self.niri.output_reservations.observe(&connector, settings);
        }
    }

    /// End reservations whose output disappeared, keeping their baseline as the configuration.
    pub fn end_reservations_of_removed_outputs(&mut self) {
        if self.niri.output_reservations.is_empty() {
            return;
        }
        let removed: Vec<String> = self
            .niri
            .output_reservations
            .iter()
            .filter(|(name, r)| {
                self.connected_output(name)
                    .is_none_or(|(incarnation, _)| incarnation != r.incarnation)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in removed {
            let reservation = self.niri.output_reservations.remove(&name).unwrap();
            self.modify_output_config(&name, |config| {
                write_settings(config, &reservation.baseline)
            });
        }
    }

    /// Whether any reserved output matches this IPC output name.
    pub fn output_is_reserved(&self, name_match: &str) -> bool {
        self.niri.output_reservations.iter().any(|(connector, _)| {
            self.connected_output(connector)
                .is_some_and(|(_, name)| name.matches(name_match))
        })
    }

    /// Whether replacing the output configuration would change a reserved output.
    pub fn output_config_changes_reserved(&self, config: &niri_config::Outputs) -> bool {
        self.niri.output_reservations.iter().any(|(connector, r)| {
            self.connected_output(connector)
                .is_some_and(|(_, name)| settings_from_config(config.find(&name)) != r.live)
        })
    }

    /// After a configuration file reload, keep reserved outputs' live settings and take the
    /// new file settings as their baselines.
    pub fn keep_reserved_outputs_on_reload(&mut self) {
        let reserved: Vec<(String, OutputSettings)> = self
            .niri
            .output_reservations
            .iter()
            .map(|(name, r)| (name.clone(), r.live))
            .collect();
        for (connector, live) in reserved {
            let Some((_, name)) = self.connected_output(&connector) else {
                continue;
            };
            let file = self.configured_settings(&name);
            self.niri
                .output_reservations
                .get_mut(&connector)
                .unwrap()
                .baseline = file;
            self.modify_output_config(&connector, |config| write_settings(config, &live));
        }
    }

    /// Restore the reservations of a closed IPC connection.
    pub fn release_client_reservations(&mut self, client: ClientId) {
        for name in self.niri.output_reservations.held_by(client) {
            self.end_reservation(&name);
        }
    }

    /// Restore the baseline and end the reservation. Returns whether the settings changed.
    fn end_reservation(&mut self, connector: &str) -> bool {
        let reservation = self.niri.output_reservations.remove(connector).unwrap();
        let restored = reservation.live != reservation.baseline;
        self.apply_output_settings(connector, &reservation.baseline);
        restored
    }

    fn apply_output_settings(&mut self, connector: &str, settings: &OutputSettings) {
        self.modify_output_config(connector, |config| write_settings(config, settings));
        self.reload_output_config();
    }

    fn effective_output(&self, connector: &str) -> Option<EffectiveOutput> {
        let output = self
            .niri
            .global_space
            .outputs()
            .find(|output| output.name() == connector)?;
        let mode = output.current_mode()?;
        let logical = logical_output(output);
        Some(EffectiveOutput {
            width: u16::try_from(mode.size.w).ok()?,
            height: u16::try_from(mode.size.h).ok()?,
            refresh_rate: u32::try_from(mode.refresh).ok()?,
            x: logical.x,
            y: logical.y,
            scale: logical.scale,
            transform: logical.transform,
        })
    }

    fn reserved_output(&mut self, connector: &str, reservation: u64) -> Option<ReservedOutput> {
        let (incarnation, name) = self.connected_output(connector)?;
        let settings = self.configured_settings(&name);
        let revision = self.niri.output_reservations.observe(connector, settings);
        Some(ReservedOutput {
            reservation,
            compositor: self.niri.output_reservations.compositor(),
            incarnation,
            output: connector.to_owned(),
            revision,
            settings,
            effective: self.effective_output(connector),
        })
    }

    /// Handle one reservation request from an IPC connection.
    pub fn handle_reservation_request(
        &mut self,
        client: ClientId,
        request: Request,
    ) -> Result<ReservationReply, String> {
        self.end_reservations_of_removed_outputs();
        let reply = match request {
            Request::ReserveOutput { output } => {
                if let Some(held) = self.niri.output_reservations.get(&output) {
                    return Ok(ReservationReply::Busy {
                        reservation: held.id,
                    });
                }
                let id = self.niri.output_reservations.next_id();
                let Some(current) = self.reserved_output(&output, id) else {
                    return Ok(ReservationReply::Missing);
                };
                self.niri.output_reservations.insert(
                    output,
                    Reservation {
                        id,
                        client,
                        incarnation: current.incarnation,
                        baseline: current.settings,
                        live: current.settings,
                    },
                );
                ReservationReply::Granted(current)
            }
            Request::ApplyReservedOutput {
                reservation,
                expected_revision,
                settings,
            } => {
                validate(&settings)?;
                let Some(connector) = self.niri.output_reservations.held(client, reservation)
                else {
                    return Ok(ReservationReply::Lost);
                };
                let Some(current) = self.reserved_output(&connector, reservation) else {
                    return Ok(ReservationReply::Lost);
                };
                if current.revision != expected_revision {
                    return Ok(ReservationReply::Conflict(current));
                }
                self.niri
                    .output_reservations
                    .get_mut(&connector)
                    .unwrap()
                    .live = settings;
                self.apply_output_settings(&connector, &settings);
                match self.reserved_output(&connector, reservation) {
                    Some(current) => ReservationReply::Applied(current),
                    None => ReservationReply::Lost,
                }
            }
            Request::ReleaseOutput { reservation } => {
                let Some(connector) = self.niri.output_reservations.held(client, reservation)
                else {
                    return Ok(ReservationReply::Lost);
                };
                let restored = self.end_reservation(&connector);
                ReservationReply::Released {
                    reservation,
                    restored,
                }
            }
            Request::OutputReservations => {
                let reserved: Vec<(String, u64)> = self
                    .niri
                    .output_reservations
                    .iter()
                    .map(|(name, r)| (name.clone(), r.id))
                    .collect();
                ReservationReply::Reservations(
                    reserved
                        .into_iter()
                        .filter_map(|(name, id)| self.reserved_output(&name, id))
                        .collect(),
                )
            }
            _ => return Err("not an output reservation request".into()),
        };
        Ok(reply)
    }
}
