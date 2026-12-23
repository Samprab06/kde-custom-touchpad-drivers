//! Touchpad selection, validation and the virtual devices.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use evdev::raw_stream::RawDevice;
use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, Device, InputId, KeyCode, PropType,
    RelativeAxisCode, UinputAbsSetup,
};
use tpg_core::device::VIRTUAL_DEVICE_NAME_PREFIX;
use tpg_core::emitter::EmitterCaps;
use tpg_core::{classify, AxisInfo, DeviceCaps, DeviceKind, Geometry};

pub const BUS_USB: u16 = 0x03;
pub const BUS_BLUETOOTH: u16 = 0x05;
pub const BUS_VIRTUAL: u16 = 0x06;

pub fn caps_of_parts(
    name: &str,
    props: &evdev::AttributeSetRef<PropType>,
    abs: Option<&evdev::AttributeSetRef<AbsoluteAxisCode>>,
    keys: Option<&evdev::AttributeSetRef<KeyCode>>,
) -> DeviceCaps {
    let has_abs = |code| abs.is_some_and(|a| a.contains(code));
    DeviceCaps {
        name: name.to_owned(),
        prop_pointer: props.contains(PropType::POINTER),
        prop_direct: props.contains(PropType::DIRECT),
        prop_buttonpad: props.contains(PropType::BUTTONPAD),
        has_mt_position: has_abs(AbsoluteAxisCode::ABS_MT_POSITION_X)
            && has_abs(AbsoluteAxisCode::ABS_MT_POSITION_Y),
        has_mt_slot: has_abs(AbsoluteAxisCode::ABS_MT_SLOT),
        has_btn_tool_finger: keys.is_some_and(|k| k.contains(KeyCode::BTN_TOOL_FINGER)),
    }
}

pub fn caps_of(dev: &Device) -> DeviceCaps {
    caps_of_parts(
        dev.name().unwrap_or_default(),
        dev.properties(),
        dev.supported_absolute_axes(),
        dev.supported_keys(),
    )
}

pub fn raw_caps_of(dev: &RawDevice) -> DeviceCaps {
    caps_of_parts(
        dev.name().unwrap_or_default(),
        dev.properties(),
        dev.supported_absolute_axes(),
        dev.supported_keys(),
    )
}

pub fn sorted_devices() -> Vec<(PathBuf, Device)> {
    let mut devices: Vec<_> = evdev::enumerate().collect();
    devices.sort_by(|a, b| a.0.cmp(&b.0));
    devices
}

pub fn bus_name(bus: u16) -> &'static str {
    match bus {
        0x01 => "PCI",
        0x03 => "USB",
        0x05 => "Bluetooth",
        0x06 => "virtual",
        0x11 => "PS/2 (i8042)",
        0x18 => "I2C",
        0x1C => "SPI",
        0x1D => "RMI",
        _ => "other",
    }
}

/// Facts about the selected touchpad.
#[derive(Clone, Debug)]
pub struct PadInfo {
    pub name: String,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
    pub geometry: Geometry,
    pub slots: usize,
    pub caps: EmitterCaps,
}

/// Geometry, slot count and emitter capabilities of a touchpad.
pub fn pad_info(path: &Path, dev: &RawDevice) -> Result<PadInfo> {
    let mut x = None;
    let mut y = None;
    let mut slots = 1;
    let mut tid_max = 65535;
    for (code, info) in dev.get_absinfo().context("reading axis info")? {
        let axis = AxisInfo {
            minimum: info.minimum(),
            maximum: info.maximum(),
            resolution: info.resolution(),
        };
        match code {
            AbsoluteAxisCode::ABS_MT_POSITION_X => x = Some(axis),
            AbsoluteAxisCode::ABS_MT_POSITION_Y => y = Some(axis),
            AbsoluteAxisCode::ABS_MT_SLOT => {
                slots = usize::try_from(info.maximum()).unwrap_or(0) + 1;
            }
            AbsoluteAxisCode::ABS_MT_TRACKING_ID => tid_max = info.maximum().max(1),
            _ => {}
        }
    }
    let (Some(x), Some(y)) = (x, y) else {
        bail!("{} has no multitouch position axes", path.display());
    };
    let abs = dev.supported_absolute_axes();
    let has = |c| abs.is_some_and(|a| a.contains(c));
    let keys = dev.supported_keys();
    let max_tool = [
        KeyCode::BTN_TOOL_QUINTTAP,
        KeyCode::BTN_TOOL_QUADTAP,
        KeyCode::BTN_TOOL_TRIPLETAP,
    ]
    .iter()
    .position(|k| keys.is_some_and(|ks| ks.contains(*k)))
    .map_or(3, |i| 5 - i as u8)
    .max(3);
    let id = dev.input_id();
    Ok(PadInfo {
        name: dev.name().unwrap_or("?").to_string(),
        bus: id.bus_type().0,
        vendor: id.vendor(),
        product: id.product(),
        version: id.version(),
        geometry: Geometry::new(x, y),
        slots,
        caps: EmitterCaps {
            slots,
            mt_pressure: has(AbsoluteAxisCode::ABS_MT_PRESSURE),
            mt_touch_major: has(AbsoluteAxisCode::ABS_MT_TOUCH_MAJOR),
            mt_tool_type: has(AbsoluteAxisCode::ABS_MT_TOOL_TYPE),
            abs_pressure: has(AbsoluteAxisCode::ABS_PRESSURE),
            max_tool,
            tracking_id_max: tid_max,
        },
    })
}

/// Why a device may not be used, if it may not.
pub fn reject_reason(dev: &RawDevice, allow_external: bool) -> Option<String> {
    let caps = raw_caps_of(dev);
    let name = dev.name().unwrap_or_default();
    let bus = dev.input_id().bus_type().0;
    match classify(&caps) {
        DeviceKind::Touchpad => {}
        DeviceKind::Touchscreen => return Some("it is a touchscreen (INPUT_PROP_DIRECT)".into()),
        DeviceKind::OwnVirtual => return Some("it is one of tpgd's own virtual devices".into()),
        DeviceKind::Other => return Some("it is not a multitouch touchpad".into()),
    }
    if name.starts_with(VIRTUAL_DEVICE_NAME_PREFIX) {
        return Some("it is one of tpgd's own virtual devices".into());
    }
    if bus == BUS_VIRTUAL {
        return Some("it is a virtual (uinput) device made by another program".into());
    }
    if !allow_external && (bus == BUS_USB || bus == BUS_BLUETOOTH) {
        return Some(format!(
            "it is an external {} touchpad (pass --allow-external to use it anyway)",
            bus_name(bus)
        ));
    }
    if !caps.has_mt_slot {
        return Some("it has no multitouch slots (protocol A); not supported".into());
    }
    None
}

/// The touchpad to use: `--device`, or the single internal touchpad found.
pub fn select(device: Option<&Path>, allow_external: bool) -> Result<(PathBuf, RawDevice)> {
    if let Some(p) = device {
        let dev = RawDevice::open(p).with_context(|| format!("opening {}", p.display()))?;
        if let Some(why) = reject_reason(&dev, allow_external) {
            bail!(
                "refusing {} ({}): {why}",
                p.display(),
                dev.name().unwrap_or("?")
            );
        }
        return Ok((p.to_path_buf(), dev));
    }
    let mut found = Vec::new();
    let mut paths: Vec<PathBuf> = std::fs::read_dir("/dev/input")
        .context("listing /dev/input")?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("event"))
        })
        .collect();
    paths.sort_by_key(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.trim_start_matches("event").parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });
    let mut opened_any = false;
    for p in paths {
        let Ok(dev) = RawDevice::open(&p) else {
            continue;
        };
        opened_any = true;
        if reject_reason(&dev, allow_external).is_none() {
            found.push((p, dev));
        }
    }
    if !opened_any {
        bail!("cannot open any /dev/input/event* device: run tpgd with sudo");
    }
    match found.len() {
        0 => bail!("no usable internal touchpad found; run `sudo tpgd list`"),
        1 => Ok(found.pop().expect("one")),
        _ => {
            let names: Vec<String> = found
                .iter()
                .map(|(p, d)| format!("{} ({})", p.display(), d.name().unwrap_or("?")))
                .collect();
            bail!(
                "several touchpads found, pick one with --device: {}",
                names.join(", ")
            )
        }
    }
}

fn virtual_name(suffix: &str) -> String {
    // uinput names are limited to 80 bytes including the terminator.
    let mut s = format!("{VIRTUAL_DEVICE_NAME_PREFIX} {suffix}");
    while s.len() > 76 {
        s.pop();
    }
    s
}

/// The virtual touchpad: same axes, properties, buttons and ids as the physical pad, name
/// prefixed so tpgd never selects it and libinput's name-glob quirks (`*<name>`) still match.
pub fn create_clone(src: &RawDevice, info: &PadInfo) -> Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    if let Some(k) = src.supported_keys() {
        for key in k.iter() {
            keys.insert(key);
        }
    }
    for k in [
        KeyCode::BTN_LEFT,
        KeyCode::BTN_TOUCH,
        KeyCode::BTN_TOOL_FINGER,
        KeyCode::BTN_TOOL_DOUBLETAP,
        KeyCode::BTN_TOOL_TRIPLETAP,
    ] {
        keys.insert(k);
    }
    let mut props = AttributeSet::<PropType>::new();
    for p in src.properties().iter() {
        props.insert(p);
    }
    let name = virtual_name(&info.name);
    let id = InputId::new(BusType(info.bus), info.vendor, info.product, info.version);
    let mut b = VirtualDevice::builder()
        .context("opening /dev/uinput")?
        .name(&name)
        .input_id(id)
        .with_keys(&keys)?
        .with_properties(&props)?;
    for (code, a) in src.get_absinfo()? {
        let setup = UinputAbsSetup::new(
            code,
            AbsInfo::new(
                a.value(),
                a.minimum(),
                a.maximum(),
                a.fuzz(),
                a.flat(),
                a.resolution(),
            ),
        );
        b = b.with_absolute_axis(&setup)?;
    }
    b.build().context("creating the virtual touchpad")
}

pub fn create_keyboard() -> Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    for k in tpg_core::keys::keyboard_keys() {
        keys.insert(KeyCode::new(k));
    }
    let name = virtual_name("keyboard");
    VirtualDevice::builder()
        .context("opening /dev/uinput")?
        .name(&name)
        .input_id(InputId::new(BusType(BUS_VIRTUAL), 0, 0, 1))
        .with_keys(&keys)?
        .build()
        .context("creating the virtual keyboard")
}

pub fn create_mouse() -> Result<VirtualDevice> {
    let mut keys = AttributeSet::<KeyCode>::new();
    for k in [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE] {
        keys.insert(k);
    }
    let mut rel = AttributeSet::<RelativeAxisCode>::new();
    for r in [
        RelativeAxisCode::REL_X,
        RelativeAxisCode::REL_Y,
        RelativeAxisCode::REL_WHEEL,
    ] {
        rel.insert(r);
    }
    let name = virtual_name("mouse");
    VirtualDevice::builder()
        .context("opening /dev/uinput")?
        .name(&name)
        .input_id(InputId::new(BusType(BUS_VIRTUAL), 0, 0, 1))
        .with_keys(&keys)?
        .with_relative_axes(&rel)?
        .build()
        .context("creating the virtual mouse")
}

/// Names of tpgd virtual devices currently present (leftovers of a crashed run would show here;
/// the kernel removes them when their owner exits, so normally there are none).
pub fn existing_virtual_devices() -> Vec<String> {
    sorted_devices()
        .into_iter()
        .filter_map(|(p, d)| {
            let n = d.name().unwrap_or_default().to_string();
            n.starts_with(VIRTUAL_DEVICE_NAME_PREFIX)
                .then(|| format!("{} {}", p.display(), n))
        })
        .collect()
}
