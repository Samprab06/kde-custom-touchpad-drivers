//! Platform-independent core of the touchpad gesture daemon.
//!
//! This crate performs no I/O. It turns a stream of raw evdev events
//! ([`RawEvent`]) into atomic, millimetre-based [`Frame`]s, decides what each touch is
//! ([`router`], using the calibrated [`gesture::Predictor`]), and produces the exact events for
//! the virtual touchpad ([`emitter`]). Keeping it pure means every piece of gesture logic can be
//! unit-tested and replayed from recorded traces on any OS ([`pipeline`]).

pub mod capture;
pub mod codes;
pub mod device;
pub mod emitter;
pub mod geometry;
pub mod gesture;
pub mod keys;
pub mod pipeline;
pub mod router;
pub mod synth;
pub mod tracker;
pub mod volume;

pub use device::{classify, DeviceCaps, DeviceKind};
pub use geometry::{AxisInfo, Geometry};
pub use tracker::{Contact, ContactState, Frame, RawEvent, SlotSnapshot, ToolType, Tracker};
