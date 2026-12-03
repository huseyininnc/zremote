//! Window and workspace list from an EWMH window manager (xfwm4, Openbox, KWin, Mutter on X11).

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask, GetPropertyReply, Window,
};
use x11rb::rust_connection::RustConnection;
use zremote_proto::{Snapshot, WindowId, WindowInfo, Workspace};

use super::{Change, WindowSource};
use crate::icon::{argb_to_png, pick_ewmh_icon};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        UTF8_STRING,
        _NET_CLIENT_LIST_STACKING,
        _NET_CURRENT_DESKTOP,
        _NET_NUMBER_OF_DESKTOPS,
        _NET_DESKTOP_NAMES,
        _NET_ACTIVE_WINDOW,
        _NET_WM_NAME,
        _NET_WM_DESKTOP,
        _NET_WM_ICON,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_STATE,
        _NET_WM_STATE_SKIP_TASKBAR,
    }
}

/// `_NET_WM_DESKTOP` value for windows shown on every workspace.
const ALL_DESKTOPS: u32 = 0xFFFF_FFFF;
/// Upper bound for one property read, in 32-bit units (4 MiB covers any icon set).
const MAX_PROP_LONGS: u32 = 1 << 20;
const ICON_MIN_SIZE: u32 = 64;

pub struct X11Source {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    watched: HashSet<Window>,
}

/// A failed request about one window usually means it was destroyed meanwhile.
enum Lookup<T> {
    Found(T),
    Gone,
}

impl X11Source {
    pub fn connect() -> Result<Self> {
        let (conn, screen) =
            x11rb::connect(None).context("connecting to the X server ($DISPLAY)")?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        Ok(Self {
            conn,
            root,
            atoms,
            watched: HashSet::new(),
        })
    }

    fn prop(&self, window: Window, prop: impl Into<Atom>) -> Result<Lookup<GetPropertyReply>> {
        let cookie =
            self.conn
                .get_property(false, window, prop, AtomEnum::ANY, 0, MAX_PROP_LONGS)?;
        match cookie.reply() {
            Ok(r) => Ok(Lookup::Found(r)),
            Err(ReplyError::X11Error(_)) => Ok(Lookup::Gone),
            Err(e) => Err(e.into()),
        }
    }

    fn root_u32s(&self, prop: Atom) -> Result<Vec<u32>> {
        Ok(match self.prop(self.root, prop)? {
            Lookup::Found(r) => r.value32().map(|v| v.collect()).unwrap_or_default(),
            Lookup::Gone => Vec::new(),
        })
    }

    fn workspaces(&self) -> Result<Vec<Workspace>> {
        let count = self
            .root_u32s(self.atoms._NET_NUMBER_OF_DESKTOPS)?
            .first()
            .copied()
            .unwrap_or(1);
        let names: Vec<String> = match self.prop(self.root, self.atoms._NET_DESKTOP_NAMES)? {
            Lookup::Found(r) => r
                .value
                .split(|b| *b == 0)
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect(),
            Lookup::Gone => Vec::new(),
        };
        Ok((0..count)
            .map(|i| Workspace {
                index: i,
                name: names
                    .get(i as usize)
                    .filter(|n| !n.is_empty())
                    .cloned()
                    .unwrap_or_else(|| (i + 1).to_string()),
            })
            .collect())
    }

    fn window_info(&self, w: Window) -> Result<Lookup<Option<WindowInfo>>> {
        let a = &self.atoms;
        macro_rules! get {
            ($prop:expr) => {
                match self.prop(w, $prop)? {
                    Lookup::Found(r) => r,
                    Lookup::Gone => return Ok(Lookup::Gone),
                }
            };
        }

        let types: Vec<u32> = get!(a._NET_WM_WINDOW_TYPE)
            .value32()
            .map(|v| v.collect())
            .unwrap_or_default();
        let state: Vec<u32> = get!(a._NET_WM_STATE)
            .value32()
            .map(|v| v.collect())
            .unwrap_or_default();
        if types.contains(&a._NET_WM_WINDOW_TYPE_DOCK)
            || types.contains(&a._NET_WM_WINDOW_TYPE_DESKTOP)
            || state.contains(&a._NET_WM_STATE_SKIP_TASKBAR)
        {
            return Ok(Lookup::Found(None));
        }

        let net_name = get!(a._NET_WM_NAME);
        let title = if net_name.type_ == a.UTF8_STRING && !net_name.value.is_empty() {
            String::from_utf8_lossy(&net_name.value).into_owned()
        } else {
            // WM_NAME is Latin-1 (STRING) for old clients.
            get!(AtomEnum::WM_NAME)
                .value
                .iter()
                .map(|&b| b as char)
                .collect()
        };
        let class = get!(AtomEnum::WM_CLASS);
        // WM_CLASS holds "instance\0class\0"; the class names the application.
        let app_id = class
            .value
            .split(|b| *b == 0)
            .nth(1)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .unwrap_or_default();
        let workspace = get!(a._NET_WM_DESKTOP)
            .value32()
            .and_then(|mut v| v.next())
            .filter(|d| *d != ALL_DESKTOPS);

        Ok(Lookup::Found(Some(WindowInfo {
            id: w.into(),
            title,
            app_id,
            workspace,
        })))
    }

    fn watch(&mut self, w: Window) {
        if self.watched.insert(w) {
            // An error here means the window is already gone; it arrives as an
            // event and is ignored in `note`.
            let _ = self.conn.change_window_attributes(
                w,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            );
        }
    }

    fn note(&self, event: Event, change: &mut Change) {
        match event {
            Event::PropertyNotify(e) if e.atom == self.atoms._NET_WM_ICON => {
                change.icons.push(e.window.into());
            }
            Event::Error(e) => tracing::debug!(?e, "X11 error for a vanished window"),
            _ => {}
        }
    }
}

impl WindowSource for X11Source {
    fn snapshot(&mut self) -> Result<Snapshot> {
        let a = &self.atoms;
        let workspaces = self.workspaces()?;
        let current_workspace = self
            .root_u32s(a._NET_CURRENT_DESKTOP)?
            .first()
            .copied()
            .unwrap_or(0);
        let active_window = self
            .root_u32s(a._NET_ACTIVE_WINDOW)?
            .first()
            .copied()
            .filter(|w| *w != 0)
            .map(WindowId::from);
        let stacking = self.root_u32s(a._NET_CLIENT_LIST_STACKING)?;

        let mut windows = Vec::with_capacity(stacking.len());
        for &w in &stacking {
            if let Lookup::Found(Some(info)) = self.window_info(w)? {
                windows.push(info);
            }
            self.watch(w);
        }
        self.watched.retain(|w| stacking.contains(w));
        self.conn.flush()?;

        Ok(Snapshot {
            workspaces,
            current_workspace,
            active_window: active_window.filter(|id| windows.iter().any(|w| w.id == *id)),
            windows,
        })
    }

    fn icon_png(&mut self, id: WindowId) -> Result<Option<Vec<u8>>> {
        let window = u32::try_from(id).context("X11 window ids are 32-bit")?;
        let reply = match self.prop(window, self.atoms._NET_WM_ICON)? {
            Lookup::Found(r) => r,
            Lookup::Gone => return Ok(None),
        };
        let Some(data) = reply.value32().map(|v| v.collect::<Vec<u32>>()) else {
            return Ok(None);
        };
        match pick_ewmh_icon(&data, ICON_MIN_SIZE) {
            Some((w, h, px)) => Ok(Some(argb_to_png(w, h, px)?)),
            None => Ok(None),
        }
    }

    fn wait_change(&mut self) -> Result<Change> {
        let mut change = Change::default();
        let first = self.conn.wait_for_event()?;
        self.note(first, &mut change);
        // A new window sets a dozen properties in a row; answer the burst once.
        std::thread::sleep(Duration::from_millis(20));
        while let Some(event) = self.conn.poll_for_event()? {
            self.note(event, &mut change);
        }
        Ok(change)
    }
}
