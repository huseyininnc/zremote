//! A virtual scroll wheel on /dev/uinput.
//!
//! XTest wheel clicks (core buttons 4-7) are ignored by kitty, which reads scrolling
//! from XInput2 scroll valuators. A kernel input device goes through libinput like a
//! real mouse, so every toolkit sees its wheel. The pointer is still positioned with
//! XTest; this device only scrolls, at wherever the pointer is.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0;
const BTN_LEFT: u16 = 0x110;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const REL_WHEEL_HI_RES: u16 = 0x0b;
const REL_HWHEEL_HI_RES: u16 = 0x0c;
const BUS_VIRTUAL: u16 = 0x06;

// ioctl numbers from <linux/uinput.h>.
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_RELBIT: libc::c_ulong = 0x4004_5566;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

pub struct Wheel {
    dev: File,
}

impl Wheel {
    fn create() -> Result<Self> {
        let dev = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .context("opening /dev/uinput")?;
        let fd = dev.as_raw_fd();
        let ioctl = |req: libc::c_ulong, arg: libc::c_ulong| -> Result<()> {
            // SAFETY: fd is an open uinput device and every request takes an int argument.
            if unsafe { libc::ioctl(fd, req, arg) } < 0 {
                bail!("uinput ioctl {req:#x}: {}", std::io::Error::last_os_error());
            }
            Ok(())
        };
        // libinput classifies a device as a pointer only if it has a button and motion.
        ioctl(UI_SET_EVBIT, EV_KEY.into())?;
        ioctl(UI_SET_KEYBIT, BTN_LEFT.into())?;
        ioctl(UI_SET_EVBIT, EV_REL.into())?;
        for rel in [
            REL_X,
            REL_Y,
            REL_WHEEL,
            REL_HWHEEL,
            REL_WHEEL_HI_RES,
            REL_HWHEEL_HI_RES,
        ] {
            ioctl(UI_SET_RELBIT, rel.into())?;
        }
        let mut setup = UinputSetup {
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0x7a72,
                product: 0x0001,
                version: 1,
            },
            name: [0; 80],
            ff_effects_max: 0,
        };
        let name = b"zremote wheel";
        setup.name[..name.len()].copy_from_slice(name);
        // SAFETY: setup is a valid uinput_setup that outlives the call.
        if unsafe { libc::ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup) } < 0 {
            bail!("UI_DEV_SETUP: {}", std::io::Error::last_os_error());
        }
        ioctl(UI_DEV_CREATE, 0)?;
        Ok(Self { dev })
    }

    /// Scrolls by whole wheel clicks; positive `dy` scrolls down, positive `dx` right.
    pub fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        let mut events = Vec::with_capacity(5);
        if dy != 0 {
            // The kernel's wheel axis is positive upwards.
            events.push((EV_REL, REL_WHEEL_HI_RES, -dy * 120));
            events.push((EV_REL, REL_WHEEL, -dy));
        }
        if dx != 0 {
            events.push((EV_REL, REL_HWHEEL_HI_RES, dx * 120));
            events.push((EV_REL, REL_HWHEEL, dx));
        }
        if events.is_empty() {
            return Ok(());
        }
        events.push((EV_SYN, SYN_REPORT, 0));
        let mut buf = Vec::with_capacity(events.len() * 24);
        for (kind, code, value) in events {
            // struct input_event on 64-bit: timeval (16 bytes, zero lets the kernel stamp it),
            // type, code, value.
            buf.extend_from_slice(&[0u8; 16]);
            buf.extend_from_slice(&kind.to_ne_bytes());
            buf.extend_from_slice(&code.to_ne_bytes());
            buf.extend_from_slice(&value.to_ne_bytes());
        }
        self.dev.write_all(&buf).context("writing to /dev/uinput")
    }
}

impl Drop for Wheel {
    fn drop(&mut self) {
        // SAFETY: fd is the uinput device this struct created.
        unsafe { libc::ioctl(self.dev.as_raw_fd(), UI_DEV_DESTROY) };
    }
}

static WHEEL: OnceLock<Option<Mutex<Wheel>>> = OnceLock::new();

/// The shared wheel, created on first use; None when /dev/uinput is not writable.
pub fn wheel() -> Option<&'static Mutex<Wheel>> {
    WHEEL
        .get_or_init(|| match Wheel::create() {
            Ok(w) => {
                tracing::info!("scrolling through a uinput wheel");
                Some(Mutex::new(w))
            }
            Err(e) => {
                tracing::info!("uinput unavailable ({e:#}), scrolling with XTest buttons");
                None
            }
        })
        .as_ref()
}
