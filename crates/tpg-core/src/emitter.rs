//! Shadow-state multitouch emitter for the virtual touchpad (protocol B).
//!
//! The legacy daemon replayed a *filtered* evdev stream onto its clone. Evdev only carries
//! changes, so every dropped frame left the clone believing stale `BTN_TOOL_*`, `BTN_TOUCH`,
//! slot or button state (DISSECTION.md §1). This emitter never replays. The caller says what the
//! clone should show *now* ([`OutState`]); the emitter diffs that against what the clone
//! currently believes and writes exactly the events needed, with:
//!
//! * an explicit `ABS_MT_SLOT` before every slot's events,
//! * fresh tracking IDs for every new contact and slots that are never reused in the frame that
//!   freed them,
//! * `BTN_TOUCH` and exactly one `BTN_TOOL_*` bit derived from the contact count every frame,
//! * `ABS_X`/`ABS_Y` (and `ABS_PRESSURE` when present) following the oldest contact, as the
//!   kernel's pointer emulation does, and
//! * `release_all()`, which always returns the clone to "nothing touching, no button".

use crate::codes::*;
use crate::tracker::RawEvent;

/// One contact the clone should show. `key` is the caller's stable identity for the contact;
/// the emitter maps it to a slot and tracking ID.
#[derive(Clone, Debug, PartialEq)]
pub struct OutContact {
    pub key: u64,
    pub x: i32,
    pub y: i32,
    pub pressure: Option<i32>,
    pub touch_major: Option<i32>,
    pub palm: bool,
}

/// Everything the clone should show after the next frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutState {
    pub contacts: Vec<OutContact>,
    pub button_left: bool,
}

/// What the virtual touchpad supports (copied from the physical pad).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmitterCaps {
    pub slots: usize,
    pub mt_pressure: bool,
    pub mt_touch_major: bool,
    pub mt_tool_type: bool,
    pub abs_pressure: bool,
    /// Largest `BTN_TOOL_*` count supported (1 = FINGER only ... 5 = QUINTTAP).
    pub max_tool: u8,
    pub tracking_id_max: i32,
}

impl Default for EmitterCaps {
    fn default() -> Self {
        Self {
            slots: 5,
            mt_pressure: false,
            mt_touch_major: false,
            mt_tool_type: true,
            abs_pressure: false,
            max_tool: 5,
            tracking_id_max: 65535,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct SlotShadow {
    key: Option<u64>,
    tracking_id: i32,
    x: i32,
    y: i32,
    pressure: Option<i32>,
    major: Option<i32>,
    palm: bool,
    /// Allocation order, for pointer emulation ("oldest contact").
    age: u64,
}

const TOOLS: [u16; 5] = [
    BTN_TOOL_FINGER,
    BTN_TOOL_DOUBLETAP,
    BTN_TOOL_TRIPLETAP,
    BTN_TOOL_QUADTAP,
    BTN_TOOL_QUINTTAP,
];

pub struct Emitter {
    caps: EmitterCaps,
    slots: Vec<SlotShadow>,
    next_id: i32,
    alloc: u64,
    touch: bool,
    tools: [bool; 5],
    button: bool,
    abs_xy: Option<(i32, i32)>,
    abs_p: Option<i32>,
}

impl Emitter {
    pub fn new(caps: EmitterCaps) -> Self {
        let n = caps.slots.max(1);
        Self {
            caps,
            slots: (0..n)
                .map(|_| SlotShadow {
                    tracking_id: -1,
                    ..Default::default()
                })
                .collect(),
            next_id: 0,
            alloc: 0,
            touch: false,
            tools: [false; 5],
            button: false,
            abs_xy: None,
            abs_p: None,
        }
    }

    pub fn caps(&self) -> EmitterCaps {
        self.caps
    }

    /// Contacts the clone currently shows.
    pub fn active(&self) -> usize {
        self.slots.iter().filter(|s| s.key.is_some()).count()
    }

    /// True if the clone shows no contact and no button.
    pub fn is_idle(&self) -> bool {
        self.active() == 0 && !self.touch && !self.button && !self.tools.iter().any(|&b| b)
    }

    fn fresh_id(&mut self) -> i32 {
        let max = self.caps.tracking_id_max.max(1);
        let id = self.next_id;
        self.next_id = if self.next_id >= max {
            0
        } else {
            self.next_id + 1
        };
        id
    }

    /// Events (terminated by `SYN_REPORT`) that make the clone show `want`. Empty when nothing
    /// changes. Contacts beyond the slot count are dropped (never more than the pad has).
    pub fn update(&mut self, want: &OutState) -> Vec<RawEvent> {
        let mut ev = Vec::new();
        let push = |ev: &mut Vec<RawEvent>, kind, code, value| {
            ev.push(RawEvent::new(0, kind, code, value));
        };
        let mut freed = vec![false; self.slots.len()];
        // 1. Lift contacts that are no longer wanted.
        for (i, s) in self.slots.iter_mut().enumerate() {
            if let Some(k) = s.key {
                if !want.contacts.iter().any(|c| c.key == k) {
                    push(&mut ev, EV_ABS, ABS_MT_SLOT, i as i32);
                    push(&mut ev, EV_ABS, ABS_MT_TRACKING_ID, -1);
                    s.key = None;
                    s.tracking_id = -1;
                    freed[i] = true;
                }
            }
        }
        // 2. Update existing contacts, 3. start new ones.
        for c in &want.contacts {
            let existing = self.slots.iter().position(|s| s.key == Some(c.key));
            let (i, new) = match existing {
                Some(i) => (i, false),
                None => {
                    let free = (0..self.slots.len())
                        .find(|&i| self.slots[i].key.is_none() && !freed[i])
                        .or_else(|| (0..self.slots.len()).find(|&i| self.slots[i].key.is_none()));
                    match free {
                        Some(i) => (i, true),
                        None => continue, // more contacts than slots: drop the extra
                    }
                }
            };
            let mut slot_ev = Vec::new();
            if new {
                let id = self.fresh_id();
                self.alloc += 1;
                let s = &mut self.slots[i];
                s.key = Some(c.key);
                s.tracking_id = id;
                s.age = self.alloc;
                push(&mut slot_ev, EV_ABS, ABS_MT_TRACKING_ID, id);
                // Always state every axis of a new contact explicitly.
                push(&mut slot_ev, EV_ABS, ABS_MT_POSITION_X, c.x);
                push(&mut slot_ev, EV_ABS, ABS_MT_POSITION_Y, c.y);
                s.x = c.x;
                s.y = c.y;
                if self.caps.mt_pressure {
                    let p = c.pressure.unwrap_or(0);
                    push(&mut slot_ev, EV_ABS, ABS_MT_PRESSURE, p);
                    s.pressure = Some(p);
                }
                if self.caps.mt_touch_major {
                    let m = c.touch_major.unwrap_or(0);
                    push(&mut slot_ev, EV_ABS, ABS_MT_TOUCH_MAJOR, m);
                    s.major = Some(m);
                }
                if self.caps.mt_tool_type {
                    let tool = if c.palm { MT_TOOL_PALM } else { MT_TOOL_FINGER };
                    push(&mut slot_ev, EV_ABS, ABS_MT_TOOL_TYPE, tool);
                    s.palm = c.palm;
                }
            } else {
                let s = &mut self.slots[i];
                if s.x != c.x {
                    push(&mut slot_ev, EV_ABS, ABS_MT_POSITION_X, c.x);
                    s.x = c.x;
                }
                if s.y != c.y {
                    push(&mut slot_ev, EV_ABS, ABS_MT_POSITION_Y, c.y);
                    s.y = c.y;
                }
                if self.caps.mt_pressure {
                    let p = c.pressure.unwrap_or(0);
                    if s.pressure != Some(p) {
                        push(&mut slot_ev, EV_ABS, ABS_MT_PRESSURE, p);
                        s.pressure = Some(p);
                    }
                }
                if self.caps.mt_touch_major {
                    let m = c.touch_major.unwrap_or(0);
                    if s.major != Some(m) {
                        push(&mut slot_ev, EV_ABS, ABS_MT_TOUCH_MAJOR, m);
                        s.major = Some(m);
                    }
                }
                if self.caps.mt_tool_type && s.palm != c.palm {
                    let tool = if c.palm { MT_TOOL_PALM } else { MT_TOOL_FINGER };
                    push(&mut slot_ev, EV_ABS, ABS_MT_TOOL_TYPE, tool);
                    s.palm = c.palm;
                }
            }
            if !slot_ev.is_empty() {
                push(&mut ev, EV_ABS, ABS_MT_SLOT, i as i32);
                ev.extend(slot_ev);
            }
        }
        // 4. Pointer emulation: oldest active contact.
        let oldest = self
            .slots
            .iter()
            .filter(|s| s.key.is_some())
            .min_by_key(|s| s.age)
            .map(|s| (s.x, s.y, s.pressure));
        if let Some((x, y, p)) = oldest {
            if self.abs_xy.map_or(true, |(ox, _)| ox != x) {
                push(&mut ev, EV_ABS, ABS_X, x);
            }
            if self.abs_xy.map_or(true, |(_, oy)| oy != y) {
                push(&mut ev, EV_ABS, ABS_Y, y);
            }
            self.abs_xy = Some((x, y));
            if self.caps.abs_pressure {
                let p = p.unwrap_or(0);
                if self.abs_p != Some(p) {
                    push(&mut ev, EV_ABS, ABS_PRESSURE, p);
                    self.abs_p = Some(p);
                }
            }
        } else if self.caps.abs_pressure && self.abs_p != Some(0) && self.abs_p.is_some() {
            push(&mut ev, EV_ABS, ABS_PRESSURE, 0);
            self.abs_p = Some(0);
        }
        // 5. Keys: BTN_TOUCH, exactly one BTN_TOOL_* bit, BTN_LEFT.
        let n = self.active();
        let touch = n > 0;
        let mut tools = [false; 5];
        if n > 0 {
            let idx = n.min(usize::from(self.caps.max_tool.clamp(1, 5))) - 1;
            tools[idx] = true;
        }
        // Releases first, then presses, so no frame ever shows two tool bits.
        for (i, code) in TOOLS.iter().enumerate() {
            if self.tools[i] && !tools[i] {
                push(&mut ev, EV_KEY, *code, 0);
            }
        }
        if self.touch != touch {
            push(&mut ev, EV_KEY, BTN_TOUCH, i32::from(touch));
        }
        for (i, code) in TOOLS.iter().enumerate() {
            if !self.tools[i] && tools[i] {
                push(&mut ev, EV_KEY, *code, 1);
            }
        }
        self.tools = tools;
        self.touch = touch;
        if self.button != want.button_left {
            push(&mut ev, EV_KEY, BTN_LEFT, i32::from(want.button_left));
            self.button = want.button_left;
        }
        if !ev.is_empty() {
            push(&mut ev, EV_SYN, SYN_REPORT, 0);
        }
        ev
    }

    /// Events that lift every contact and release the button (empty if already idle).
    pub fn release_all(&mut self) -> Vec<RawEvent> {
        self.update(&OutState::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{AxisInfo, Geometry};
    use crate::tracker::Tracker;

    fn c(key: u64, x: i32, y: i32) -> OutContact {
        OutContact {
            key,
            x,
            y,
            pressure: None,
            touch_major: None,
            palm: false,
        }
    }
    fn st(cs: Vec<OutContact>, button: bool) -> OutState {
        OutState {
            contacts: cs,
            button_left: button,
        }
    }
    fn tracker() -> Tracker {
        let a = AxisInfo {
            minimum: 0,
            maximum: 4000,
            resolution: 20,
        };
        Tracker::new(Geometry::new(a, a), 5)
    }
    fn keys(ev: &[RawEvent], code: u16) -> Vec<i32> {
        ev.iter()
            .filter(|e| e.kind == EV_KEY && e.code == code)
            .map(|e| e.value)
            .collect()
    }

    #[test]
    fn begins_moves_and_lifts_with_correct_tool_bits() {
        let mut e = Emitter::new(EmitterCaps::default());
        let mut t = tracker();
        let f1 = e.update(&st(vec![c(1, 100, 100)], false));
        assert_eq!(keys(&f1, BTN_TOUCH), [1]);
        assert_eq!(keys(&f1, BTN_TOOL_FINGER), [1]);
        let f2 = e.update(&st(vec![c(1, 120, 100), c(2, 300, 100)], false));
        assert_eq!(keys(&f2, BTN_TOOL_FINGER), [0]);
        assert_eq!(keys(&f2, BTN_TOOL_DOUBLETAP), [1]);
        assert!(e
            .update(&st(vec![c(1, 120, 100), c(2, 300, 100)], false))
            .is_empty());
        let f3 = e.release_all();
        assert_eq!(keys(&f3, BTN_TOUCH), [0]);
        assert_eq!(keys(&f3, BTN_TOOL_DOUBLETAP), [0]);
        assert!(e.is_idle());
        let frames: Vec<_> = f1
            .into_iter()
            .chain(f2)
            .chain(f3)
            .filter_map(|ev| t.feed(ev))
            .collect();
        assert_eq!(
            frames.iter().map(|f| f.finger_count()).collect::<Vec<_>>(),
            [1, 2, 0]
        );
        assert_eq!(frames[1].tool_finger_count, 2);
        assert_eq!(frames[2].tool_finger_count, 0);
        assert_eq!(t.down_count(), 0);
    }

    #[test]
    fn freed_slot_is_not_reused_in_the_same_frame() {
        let mut e = Emitter::new(EmitterCaps::default());
        let mut t = tracker();
        let mut all = e.update(&st(vec![c(1, 100, 100)], false));
        all.extend(e.update(&st(vec![c(2, 900, 900)], false)));
        let frames: Vec<_> = all.into_iter().filter_map(|ev| t.feed(ev)).collect();
        let f = &frames[1];
        assert_eq!(f.contacts.len(), 2);
        assert_ne!(f.contacts[0].slot, f.contacts[1].slot);
        assert_eq!(f.finger_count(), 1);
        assert_ne!(f.contacts[0].tracking_id, f.contacts[1].tracking_id);
    }

    #[test]
    fn every_slot_change_is_preceded_by_its_slot_number() {
        let mut e = Emitter::new(EmitterCaps::default());
        e.update(&st(vec![c(1, 1, 1), c(2, 2, 2), c(3, 3, 3)], false));
        let ev = e.update(&st(vec![c(1, 1, 1), c(3, 30, 3)], false));
        // slot 1 lifted, slot 2 moved: each block starts with ABS_MT_SLOT.
        let slots: Vec<_> = ev
            .iter()
            .filter(|x| x.kind == EV_ABS && x.code == ABS_MT_SLOT)
            .map(|x| x.value)
            .collect();
        assert_eq!(slots, [1, 2]);
    }

    #[test]
    fn button_is_released_by_release_all() {
        let mut e = Emitter::new(EmitterCaps::default());
        e.update(&st(vec![c(1, 1, 1)], true));
        let ev = e.release_all();
        assert_eq!(keys(&ev, BTN_LEFT), [0]);
        assert!(e.release_all().is_empty());
    }

    #[test]
    fn palm_flag_is_written_as_tool_type() {
        let mut e = Emitter::new(EmitterCaps::default());
        let mut t = tracker();
        let mut p = c(1, 5, 5);
        p.palm = true;
        let frames: Vec<_> = e
            .update(&st(vec![p], false))
            .into_iter()
            .filter_map(|ev| t.feed(ev))
            .collect();
        assert!(frames[0].contacts[0].is_palm());
    }

    #[test]
    fn extra_contacts_beyond_slots_are_dropped() {
        let mut e = Emitter::new(EmitterCaps {
            slots: 2,
            ..Default::default()
        });
        e.update(&st(vec![c(1, 1, 1), c(2, 2, 2), c(3, 3, 3)], false));
        assert_eq!(e.active(), 2);
    }
}
