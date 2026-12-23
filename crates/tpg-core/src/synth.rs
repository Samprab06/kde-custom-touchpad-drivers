//! Synthetic and recorded input for tests and dry runs: contact snapshots → [`Frame`]s or
//! kernel-style protocol-B events.

use crate::emitter::{Emitter, EmitterCaps, OutContact, OutState};
use crate::geometry::{AxisInfo, Geometry};
use crate::tracker::{Contact, ContactState, Frame, RawEvent, ToolType};

/// A geometry with 1000 units/mm, so mm survive the round trip through raw units almost exactly.
pub fn fine_geometry(width_mm: f64, height_mm: f64) -> Geometry {
    let axis = |mm: f64| AxisInfo {
        minimum: 0,
        maximum: (mm * 1000.).round() as i32,
        resolution: 1000,
    };
    Geometry::new(axis(width_mm), axis(height_mm))
}

/// Builds [`Frame`]s from snapshots of `(contact id, x mm, y mm)`, assigning slots and tracking
/// IDs the way the kernel would.
pub struct FrameSynth {
    geom: Geometry,
    slots: Vec<Option<(i32, i32, i32, i32)>>, // (external id, tracking id, raw x, raw y)
    next_tid: i32,
}

impl FrameSynth {
    pub fn new(geom: Geometry, slots: usize) -> Self {
        Self {
            geom,
            slots: vec![None; slots.max(1)],
            next_tid: 100,
        }
    }

    pub fn frame(&mut self, t: u64, pts: &[(i32, f64, f64)]) -> Frame {
        let mut contacts = Vec::new();
        for (slot, s) in self.slots.iter_mut().enumerate() {
            if let Some((ext, tid, x, y)) = *s {
                if !pts.iter().any(|p| p.0 == ext) {
                    contacts.push(contact(&self.geom, slot, tid, x, y, ContactState::Ended));
                    *s = None;
                }
            }
        }
        for &(ext, xm, ym) in pts {
            let (x, y) = self.geom.to_raw(xm, ym);
            if let Some(slot) = self
                .slots
                .iter()
                .position(|s| s.is_some_and(|s| s.0 == ext))
            {
                let tid = self.slots[slot].expect("present").1;
                self.slots[slot] = Some((ext, tid, x, y));
                contacts.push(contact(&self.geom, slot, tid, x, y, ContactState::Active));
            } else if let Some(slot) = self.slots.iter().position(Option::is_none) {
                let tid = self.next_tid;
                self.next_tid += 1;
                self.slots[slot] = Some((ext, tid, x, y));
                contacts.push(contact(&self.geom, slot, tid, x, y, ContactState::Began));
            }
        }
        contacts.sort_by_key(|c| (c.slot, c.state != ContactState::Ended));
        let down = contacts.iter().filter(|c| c.is_down()).count();
        Frame {
            time_us: t,
            contacts,
            button_left: false,
            tool_finger_count: down.min(5) as u8,
            resynced: false,
        }
    }
}

fn contact(g: &Geometry, slot: usize, tid: i32, x: i32, y: i32, state: ContactState) -> Contact {
    let (x_mm, y_mm) = g.to_mm(x, y);
    Contact {
        slot,
        tracking_id: tid,
        state,
        x_mm,
        y_mm,
        raw_x: x,
        raw_y: y,
        pressure: None,
        touch_major: None,
        tool: ToolType::Finger,
    }
}

/// Encodes snapshots as the kernel would deliver them from a touchpad (changes only, explicit
/// slots, `BTN_TOOL_*`, `SYN_REPORT`), stamped with the snapshot time.
pub struct PhysicalEncoder {
    geom: Geometry,
    em: Emitter,
}

impl PhysicalEncoder {
    pub fn new(geom: Geometry, slots: usize) -> Self {
        Self {
            geom,
            em: Emitter::new(EmitterCaps {
                slots,
                ..Default::default()
            }),
        }
    }

    pub fn encode(&mut self, t: u64, pts: &[(i32, f64, f64)], button: bool) -> Vec<RawEvent> {
        let contacts = pts
            .iter()
            .map(|&(id, x, y)| {
                let (x, y) = self.geom.to_raw(x, y);
                OutContact {
                    key: id as u64,
                    x,
                    y,
                    pressure: None,
                    touch_major: None,
                    palm: false,
                }
            })
            .collect();
        let mut ev = self.em.update(&OutState {
            contacts,
            button_left: button,
        });
        if ev.is_empty() {
            // The pad still reports (e.g. MSC_TIMESTAMP) while nothing changes.
            ev.push(RawEvent::new(
                0,
                crate::codes::EV_SYN,
                crate::codes::SYN_REPORT,
                0,
            ));
        }
        for e in &mut ev {
            e.time_us = t;
        }
        ev
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::Tracker;

    #[test]
    fn synth_and_encoder_agree_through_the_tracker() {
        let g = fine_geometry(150., 90.);
        let mut s = FrameSynth::new(g.clone(), 5);
        let mut enc = PhysicalEncoder::new(g.clone(), 5);
        let mut tr = Tracker::new(g, 5);
        let seq: Vec<Vec<(i32, f64, f64)>> = vec![
            vec![(0, 10., 10.)],
            vec![(0, 11., 10.), (1, 30., 12.)],
            vec![(1, 31., 12.)],
            vec![],
        ];
        for (i, pts) in seq.iter().enumerate() {
            let t = 1000 * i as u64;
            let a = s.frame(t, pts);
            let b: Vec<_> = enc
                .encode(t, pts, false)
                .into_iter()
                .filter_map(|e| tr.feed(e))
                .collect();
            assert_eq!(b.len(), 1);
            assert_eq!(a.finger_count(), b[0].finger_count());
            let ax: Vec<_> = a.down().map(|c| (c.x_mm * 1e3).round()).collect();
            let bx: Vec<_> = b[0].down().map(|c| (c.x_mm * 1e3).round()).collect();
            assert_eq!(ax, bx);
        }
    }
}
