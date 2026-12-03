//! One window opened on the phone: brought to the visible workspace, fitted to the
//! phone's aspect ratio, captured through XComposite and driven through XTest.

use anyhow::{Context, Result, bail};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt, EventMask,
    ImageFormat, InputFocus, Pixmap, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use zremote_proto::{InputEvent, Key, MouseButton, WindowId};

use super::{WindowEvent, WindowSession};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_CURRENT_DESKTOP,
        _NET_WORKAREA,
        _NET_ACTIVE_WINDOW,
        _NET_WM_DESKTOP,
        _NET_WM_STATE,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_FULLSCREEN,
        _NET_MOVERESIZE_WINDOW,
        _NET_FRAME_EXTENTS,
    }
}

const NET_WM_STATE_REMOVE: u32 = 0;
const NET_WM_STATE_ADD: u32 = 1;
/// EWMH source indication: a pager or similar tool acting for the user.
const SOURCE_PAGER: u32 = 2;
const STATIC_GRAVITY: u32 = 10;

/// Where the window was before the phone took it, so it can be put back.
struct Original {
    desktop: Option<u32>,
    maximized_vert: bool,
    maximized_horz: bool,
    fullscreen: bool,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

pub struct X11Window {
    conn: RustConnection,
    root: Window,
    window: Window,
    atoms: Atoms,
    original: Original,
    width: u32,
    height: u32,
    capture: Option<Capture>,
    restored: bool,
    /// False while the window manager has it unmapped (moving between workspaces, minimized).
    mapped: bool,
    scroll_rest: (f32, f32),
    scratch_keycode: Option<u8>,
    /// Menus and tooltips over the window. They are separate override-redirect
    /// windows, so they are not in the window's pixmap and get drawn on top of it.
    popups: Vec<Popup>,
}

struct Popup {
    window: Window,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
    /// 32 for ARGB windows (GTK menus with shadows), which are blended.
    depth: u8,
    pixmap: Pixmap,
    damage: damage::Damage,
}

struct Capture {
    pixmap: Pixmap,
    damage: damage::Damage,
}

impl X11Window {
    pub fn open(id: WindowId, view_width: u32, view_height: u32) -> Result<Self> {
        let window = Window::try_from(id).context("X11 window ids are 32-bit")?;
        let (conn, screen) = x11rb::connect(None).context("connecting to the X server")?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;

        let geometry = match conn.get_geometry(window)?.reply() {
            Ok(g) => g,
            Err(ReplyError::X11Error(_)) => bail!("window {id:#x} no longer exists"),
            Err(e) => return Err(e.into()),
        };
        let origin = conn.translate_coordinates(window, root, 0, 0)?.reply()?;
        let state = prop32(&conn, window, atoms._NET_WM_STATE)?;
        let original = Original {
            desktop: prop32(&conn, window, atoms._NET_WM_DESKTOP)?
                .first()
                .copied(),
            maximized_vert: state.contains(&atoms._NET_WM_STATE_MAXIMIZED_VERT),
            maximized_horz: state.contains(&atoms._NET_WM_STATE_MAXIMIZED_HORZ),
            fullscreen: state.contains(&atoms._NET_WM_STATE_FULLSCREEN),
            x: origin.dst_x.into(),
            y: origin.dst_y.into(),
            width: geometry.width.into(),
            height: geometry.height.into(),
        };

        conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;
        // Map and configure events of top-level windows, to see menus open.
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
        )?;

        let mut this = Self {
            conn,
            root,
            window,
            atoms,
            original,
            width: geometry.width.into(),
            height: geometry.height.into(),
            capture: None,
            restored: false,
            mapped: true,
            scroll_rest: (0.0, 0.0),
            scratch_keycode: None,
            popups: Vec::new(),
        };
        this.bring_to_phone(view_width, view_height)?;
        Ok(this)
    }

    fn client_message(&self, window: Window, kind: Atom, data: [u32; 5]) -> Result<()> {
        let event = ClientMessageEvent::new(32, window, kind, data);
        self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?;
        Ok(())
    }

    fn set_state(&self, add: bool, a: Atom, b: Atom) -> Result<()> {
        let action = if add {
            NET_WM_STATE_ADD
        } else {
            NET_WM_STATE_REMOVE
        };
        self.client_message(
            self.window,
            self.atoms._NET_WM_STATE,
            [action, a, b, SOURCE_PAGER, 0],
        )
    }

    fn move_resize(&self, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        // Flags in bits 8-11 say x, y, width and height are all given.
        let flags = STATIC_GRAVITY | (0b1111 << 8) | (SOURCE_PAGER << 12);
        self.client_message(
            self.window,
            self.atoms._NET_MOVERESIZE_WINDOW,
            [flags, x as u32, y as u32, width, height],
        )
    }

    /// Decision B: the window comes to the workspace the computer shows, on top,
    /// sized to the phone's aspect ratio inside the work area.
    fn bring_to_phone(&mut self, view_width: u32, view_height: u32) -> Result<()> {
        let a = &self.atoms;
        let current = prop32(&self.conn, self.root, a._NET_CURRENT_DESKTOP)?
            .first()
            .copied()
            .unwrap_or(0);
        if self
            .original
            .desktop
            .is_some_and(|d| d != current && d != u32::MAX)
        {
            self.client_message(
                self.window,
                a._NET_WM_DESKTOP,
                [current, SOURCE_PAGER, 0, 0, 0],
            )?;
        }
        if self.original.fullscreen {
            self.set_state(false, a._NET_WM_STATE_FULLSCREEN, 0)?;
        }
        self.set_state(
            false,
            a._NET_WM_STATE_MAXIMIZED_VERT,
            a._NET_WM_STATE_MAXIMIZED_HORZ,
        )?;

        let area = prop32(&self.conn, self.root, a._NET_WORKAREA)?;
        let idx = (current as usize) * 4;
        let (ax, ay, aw, ah) = match area.get(idx..idx + 4) {
            Some(r) => (r[0] as i32, r[1] as i32, r[2], r[3]),
            None => (0, 0, 1280, 720),
        };
        // Frame extents: left, right, top, bottom decorations around the client.
        let ext = prop32(&self.conn, self.window, a._NET_FRAME_EXTENTS)?;
        let (el, er, et, eb) = match ext.as_slice() {
            [l, r, t, b, ..] => (*l, *r, *t, *b),
            _ => (0, 0, 0, 0),
        };
        let (width, height) = fit(
            aw.saturating_sub(el + er),
            ah.saturating_sub(et + eb),
            view_width.max(1),
            view_height.max(1),
        );
        // Bottom-right corner of the work area: menus that would run past the screen
        // edge open towards the inside of the window, so they are not cut off on the phone.
        let x = ax + (aw.saturating_sub(er + width)) as i32;
        let y = ay + (ah.saturating_sub(eb + height)) as i32;
        self.move_resize(x, y, width, height)?;
        self.client_message(
            self.window,
            a._NET_ACTIVE_WINDOW,
            [SOURCE_PAGER, 0, 0, 0, 0],
        )?;
        self.conn.flush()?;
        Ok(())
    }

    /// XTest keys go to whichever window has focus, so a focus change on the laptop
    /// (or a window manager that ignored our activation) would send typing elsewhere.
    fn ensure_focus(&self) -> Result<()> {
        let a = &self.atoms;
        let active = self
            .conn
            .get_property(
                false,
                self.root,
                a._NET_ACTIVE_WINDOW,
                AtomEnum::WINDOW,
                0,
                1,
            )?
            .reply()?
            .value32()
            .and_then(|mut v| v.next());
        if active == Some(self.window) {
            return Ok(());
        }
        self.client_message(
            self.window,
            a._NET_ACTIVE_WINDOW,
            [SOURCE_PAGER, 0, 0, 0, 0],
        )?;
        self.conn
            .set_input_focus(InputFocus::PARENT, self.window, x11rb::CURRENT_TIME)?;
        self.conn.sync()?;
        Ok(())
    }

    fn root_point(&self, fx: f32, fy: f32) -> Result<(i16, i16)> {
        let x = (fx.clamp(0.0, 1.0) * self.width as f32) as i16;
        let y = (fy.clamp(0.0, 1.0) * self.height as f32) as i16;
        let t = self
            .conn
            .translate_coordinates(self.window, self.root, x, y)?
            .reply()?;
        Ok((t.dst_x, t.dst_y))
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.conn
            .xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0)?;
        Ok(())
    }

    fn tap_button(&self, button: u8) -> Result<()> {
        self.fake(x11rb::protocol::xproto::BUTTON_PRESS_EVENT, button, 0, 0)?;
        self.fake(x11rb::protocol::xproto::BUTTON_RELEASE_EVENT, button, 0, 0)
    }

    fn tap_keysym(&mut self, keysym: u32) -> Result<()> {
        use x11rb::protocol::xproto::{KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self
            .conn
            .get_keyboard_mapping(min, max - min + 1)?
            .reply()?;
        let per = map.keysyms_per_keycode as usize;
        let find = |col: usize| {
            map.keysyms
                .chunks(per)
                .position(|syms| syms.get(col) == Some(&keysym))
                .map(|i| min + i as u8)
        };
        let shift = 50; // Shift_L on evdev keymaps
        if let Some(code) = find(0) {
            self.fake(KEY_PRESS_EVENT, code, 0, 0)?;
            self.fake(KEY_RELEASE_EVENT, code, 0, 0)?;
        } else if let Some(code) = find(1) {
            self.fake(KEY_PRESS_EVENT, shift, 0, 0)?;
            self.fake(KEY_PRESS_EVENT, code, 0, 0)?;
            self.fake(KEY_RELEASE_EVENT, code, 0, 0)?;
            self.fake(KEY_RELEASE_EVENT, shift, 0, 0)?;
        } else {
            // Not on the keyboard (ğ, emoji...): bind it to an unused keycode for one tap,
            // the way xdotool types arbitrary text.
            let code = match self.scratch_keycode {
                Some(c) => c,
                None => {
                    let free = map
                        .keysyms
                        .chunks(per)
                        .rposition(|syms| syms.iter().all(|s| *s == 0))
                        .map(|i| min + i as u8)
                        .context("no free keycode to type this character")?;
                    self.scratch_keycode = Some(free);
                    free
                }
            };
            let syms = vec![keysym; per];
            self.conn
                .change_keyboard_mapping(1, code, per as u8, &syms)?
                .check()?;
            self.conn.sync()?;
            self.fake(KEY_PRESS_EVENT, code, 0, 0)?;
            self.fake(KEY_RELEASE_EVENT, code, 0, 0)?;
            self.conn.sync()?;
        }
        Ok(())
    }

    fn start_capture(&mut self) -> Result<()> {
        if self.capture.is_some() {
            return Ok(());
        }
        self.conn.composite_query_version(0, 4)?.reply()?;
        self.conn.damage_query_version(1, 1)?.reply()?;
        // Automatic redirection keeps the window on screen while giving it its own pixmap.
        self.conn
            .composite_redirect_window(self.window, composite::Redirect::AUTOMATIC)?
            .check()
            .context("redirecting the window")?;
        let pixmap = self.conn.generate_id()?;
        self.conn
            .composite_name_window_pixmap(self.window, pixmap)?
            .check()?;
        let damage = self.conn.generate_id()?;
        self.conn
            .damage_create(damage, self.window, damage::ReportLevel::NON_EMPTY)?
            .check()?;
        self.capture = Some(Capture { pixmap, damage });
        Ok(())
    }

    fn rename_pixmap(&mut self) -> Result<()> {
        if let Some(c) = &mut self.capture {
            self.conn.free_pixmap(c.pixmap)?;
            c.pixmap = self.conn.generate_id()?;
            self.conn
                .composite_name_window_pixmap(self.window, c.pixmap)?
                .check()?;
        }
        Ok(())
    }

    fn track_popup(&mut self, window: Window) -> Result<()> {
        if self.capture.is_none() || self.popups.iter().any(|p| p.window == window) {
            return Ok(());
        }
        let Ok(g) = self.conn.get_geometry(window)?.reply() else {
            return Ok(());
        };
        let (x, y) = (i32::from(g.x), i32::from(g.y));
        let (wx, wy) = self.origin()?;
        let overlaps = x < wx + self.width as i32
            && y < wy + self.height as i32
            && x + i32::from(g.width) > wx
            && y + i32::from(g.height) > wy;
        if !overlaps {
            return Ok(());
        }
        self.conn
            .composite_redirect_window(window, composite::Redirect::AUTOMATIC)?;
        let pixmap = self.conn.generate_id()?;
        self.conn.composite_name_window_pixmap(window, pixmap)?;
        let damage = self.conn.generate_id()?;
        self.conn
            .damage_create(damage, window, damage::ReportLevel::NON_EMPTY)?;
        // A popup closed before these arrive leaves an error event, logged in poll_events.
        self.conn.flush()?;
        tracing::debug!(
            popup = format_args!("{window:#x}"),
            x,
            y,
            w = g.width,
            h = g.height,
            "popup over window"
        );
        self.popups.push(Popup {
            window,
            x,
            y,
            width: g.width,
            height: g.height,
            depth: g.depth,
            pixmap,
            damage,
        });
        Ok(())
    }

    fn drop_popup(&mut self, window: Window, destroyed: bool) -> Result<bool> {
        let Some(i) = self.popups.iter().position(|p| p.window == window) else {
            return Ok(false);
        };
        let p = self.popups.swap_remove(i);
        self.conn.free_pixmap(p.pixmap)?;
        if !destroyed {
            self.conn.damage_destroy(p.damage)?;
            self.conn
                .composite_unredirect_window(p.window, composite::Redirect::AUTOMATIC)?;
        }
        Ok(true)
    }

    fn origin(&self) -> Result<(i32, i32)> {
        let t = self
            .conn
            .translate_coordinates(self.window, self.root, 0, 0)?
            .reply()?;
        Ok((t.dst_x.into(), t.dst_y.into()))
    }

    /// Draws open popups onto a frame of the window (32 bits per pixel, BGRX).
    fn draw_popups(&mut self, frame: &mut [u8]) -> Result<()> {
        let (w, h) = (self.width as i32, self.height as i32);
        if self.popups.is_empty() || frame.len() != (w * h * 4) as usize {
            return Ok(());
        }
        let (wx, wy) = self.origin()?;
        for p in &self.popups {
            let Ok(image) = self
                .conn
                .get_image(ImageFormat::Z_PIXMAP, p.pixmap, 0, 0, p.width, p.height, !0)?
                .reply()
            else {
                continue;
            };
            self.conn
                .damage_subtract(p.damage, x11rb::NONE, x11rb::NONE)?;
            let pw = i32::from(p.width);
            if image.data.len() != (pw * i32::from(p.height) * 4) as usize {
                continue;
            }
            let (ox, oy) = (p.x - wx, p.y - wy);
            let (x0, x1) = (ox.max(0), (ox + pw).min(w));
            let (y0, y1) = (oy.max(0), (oy + i32::from(p.height)).min(h));
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            for y in y0..y1 {
                let src_row = ((y - oy) * pw + (x0 - ox)) as usize * 4;
                let dst_row = (y * w + x0) as usize * 4;
                let n = (x1 - x0) as usize * 4;
                let src = &image.data[src_row..src_row + n];
                let dst = &mut frame[dst_row..dst_row + n];
                if p.depth == 32 {
                    blend_premultiplied(dst, src);
                } else {
                    dst.copy_from_slice(src);
                }
            }
        }
        self.conn.flush()?;
        Ok(())
    }

    fn release(&mut self) -> Result<()> {
        while let Some(p) = self.popups.first() {
            let window = p.window;
            self.drop_popup(window, false)?;
        }
        if let Some(c) = self.capture.take() {
            self.conn.damage_destroy(c.damage)?;
            self.conn.free_pixmap(c.pixmap)?;
            self.conn
                .composite_unredirect_window(self.window, composite::Redirect::AUTOMATIC)?;
        }
        if let Some(code) = self.scratch_keycode.take() {
            let per = self
                .conn
                .get_keyboard_mapping(code, 1)?
                .reply()?
                .keysyms_per_keycode;
            self.conn
                .change_keyboard_mapping(1, code, per, &vec![0; per as usize])?;
        }
        Ok(())
    }
}

impl WindowSession for X11Window {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn poll_events(&mut self) -> Result<Vec<WindowEvent>> {
        self.start_capture()?;
        let mut out = Vec::new();
        while let Some(event) = self.conn.poll_for_event()? {
            tracing::trace!(?event, "window event");
            match event {
                Event::MapNotify(e) if e.event == self.root && e.override_redirect => {
                    self.track_popup(e.window)?;
                }
                Event::UnmapNotify(e) if e.event == self.root => {
                    if self.drop_popup(e.window, false)? && !out.contains(&WindowEvent::Damaged) {
                        out.push(WindowEvent::Damaged);
                    }
                }
                Event::DestroyNotify(e) if e.event == self.root => {
                    if self.drop_popup(e.window, true)? && !out.contains(&WindowEvent::Damaged) {
                        out.push(WindowEvent::Damaged);
                    }
                }
                Event::ConfigureNotify(e) if e.event == self.root => {
                    if let Some(p) = self.popups.iter_mut().find(|p| p.window == e.window) {
                        p.x = e.x.into();
                        p.y = e.y.into();
                        if (p.width, p.height) != (e.width, e.height) {
                            p.width = e.width;
                            p.height = e.height;
                            self.conn.free_pixmap(p.pixmap)?;
                            p.pixmap = self.conn.generate_id()?;
                            self.conn.composite_name_window_pixmap(p.window, p.pixmap)?;
                        }
                        if !out.contains(&WindowEvent::Damaged) {
                            out.push(WindowEvent::Damaged);
                        }
                    }
                }
                Event::DamageNotify(_) => {
                    if !out.contains(&WindowEvent::Damaged) {
                        out.push(WindowEvent::Damaged);
                    }
                }
                Event::ConfigureNotify(e) if e.window == self.window => {
                    let (w, h) = (u32::from(e.width), u32::from(e.height));
                    if (w, h) != (self.width, self.height) {
                        self.width = w;
                        self.height = h;
                        self.rename_pixmap()?;
                        out.push(WindowEvent::Resized(w, h));
                    }
                }
                Event::DestroyNotify(e) if e.window == self.window => {
                    self.capture = None;
                    self.restored = true;
                    out.push(WindowEvent::Gone("window closed".into()));
                }
                // The pixmap is gone while unmapped; capture resumes once the window is back.
                Event::UnmapNotify(e) if e.window == self.window => self.mapped = false,
                Event::MapNotify(e) if e.window == self.window => {
                    self.mapped = true;
                    self.rename_pixmap()?;
                    if !out.contains(&WindowEvent::Damaged) {
                        out.push(WindowEvent::Damaged);
                    }
                }
                Event::Error(e) => tracing::debug!(?e, "X11 error in window session"),
                _ => {}
            }
        }
        Ok(out)
    }

    fn capture(&mut self) -> Result<Vec<u8>> {
        self.start_capture()?;
        if !self.mapped {
            bail!("window is not mapped");
        }
        let c = self.capture.as_ref().context("capture not started")?;
        let image = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                c.pixmap,
                0,
                0,
                self.width as u16,
                self.height as u16,
                !0,
            )?
            .reply()
            .context("reading window pixels")?;
        self.conn
            .damage_subtract(c.damage, x11rb::NONE, x11rb::NONE)?;
        // poll_for_event does not flush; without this the subtract never reaches the
        // server and no further DamageNotify arrives.
        self.conn.flush()?;
        let mut frame = image.data;
        self.draw_popups(&mut frame)?;
        Ok(frame)
    }

    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        use x11rb::protocol::xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
        };
        match event {
            InputEvent::PointerMove { x, y } => {
                let (rx, ry) = self.root_point(*x, *y)?;
                self.fake(MOTION_NOTIFY_EVENT, 0, rx, ry)?;
            }
            InputEvent::Button {
                button,
                pressed,
                x,
                y,
            } => {
                let (rx, ry) = self.root_point(*x, *y)?;
                self.fake(MOTION_NOTIFY_EVENT, 0, rx, ry)?;
                let detail = match button {
                    MouseButton::Left => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Right => 3,
                };
                let kind = if *pressed {
                    BUTTON_PRESS_EVENT
                } else {
                    BUTTON_RELEASE_EVENT
                };
                self.fake(kind, detail, 0, 0)?;
            }
            InputEvent::Scroll { dx, dy } => {
                let (mut rx, mut ry) = self.scroll_rest;
                rx += dx;
                ry += dy;
                if let Some(wheel) = super::uinput::wheel() {
                    let (cx, cy) = (rx.trunc(), ry.trunc());
                    wheel.lock().unwrap().scroll(cx as i32, cy as i32)?;
                    rx -= cx;
                    ry -= cy;
                }
                while ry >= 1.0 {
                    self.tap_button(5)?;
                    ry -= 1.0;
                }
                while ry <= -1.0 {
                    self.tap_button(4)?;
                    ry += 1.0;
                }
                while rx >= 1.0 {
                    self.tap_button(7)?;
                    rx -= 1.0;
                }
                while rx <= -1.0 {
                    self.tap_button(6)?;
                    rx += 1.0;
                }
                self.scroll_rest = (rx, ry);
            }
            InputEvent::Text(text) => {
                self.ensure_focus()?;
                for ch in text.chars() {
                    let cp = ch as u32;
                    let keysym = match ch {
                        '\n' => 0xff0d,
                        '\t' => 0xff09,
                        _ if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) => cp,
                        _ => 0x0100_0000 + cp,
                    };
                    self.tap_keysym(keysym)?;
                }
            }
            InputEvent::Key(key) => {
                self.ensure_focus()?;
                let keysym = match key {
                    Key::Enter => 0xff0d,
                    Key::Backspace => 0xff08,
                    Key::Delete => 0xffff,
                    Key::Tab => 0xff09,
                    Key::Escape => 0xff1b,
                    Key::Left => 0xff51,
                    Key::Up => 0xff52,
                    Key::Right => 0xff53,
                    Key::Down => 0xff54,
                    Key::Home => 0xff50,
                    Key::End => 0xff57,
                    Key::PageUp => 0xff55,
                    Key::PageDown => 0xff56,
                };
                self.tap_keysym(keysym)?;
            }
        }
        self.conn.flush()?;
        Ok(())
    }

    fn refit(&mut self, view_width: u32, view_height: u32) -> Result<()> {
        self.bring_to_phone(view_width, view_height)
    }

    fn restore(&mut self) -> Result<()> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        self.release()?;
        let o = &self.original;
        let a = &self.atoms;
        tracing::debug!(desktop = ?o.desktop, x = o.x, y = o.y, w = o.width, h = o.height, "restoring");
        // Geometry first: xfwm4 ignores move/resize requests for windows on hidden workspaces.
        self.move_resize(o.x, o.y, o.width, o.height)?;
        if o.maximized_vert || o.maximized_horz {
            let vert = if o.maximized_vert {
                a._NET_WM_STATE_MAXIMIZED_VERT
            } else {
                0
            };
            let horz = if o.maximized_horz {
                a._NET_WM_STATE_MAXIMIZED_HORZ
            } else {
                0
            };
            self.set_state(true, vert, horz)?;
        }
        if o.fullscreen {
            self.set_state(true, a._NET_WM_STATE_FULLSCREEN, 0)?;
        }
        if let Some(d) = o.desktop.filter(|d| *d != u32::MAX) {
            self.client_message(self.window, a._NET_WM_DESKTOP, [d, SOURCE_PAGER, 0, 0, 0])?;
        }
        self.conn.sync()?;
        Ok(())
    }
}

impl Drop for X11Window {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            tracing::warn!("restoring window failed: {e:#}");
        }
    }
}

/// `dst = src + dst * (1 - src_alpha)` for premultiplied BGRA rows; dst stays opaque.
fn blend_premultiplied(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        let keep = 255 - u16::from(s[3]);
        for i in 0..3 {
            d[i] = (u16::from(s[i]) + (u16::from(d[i]) * keep + 127) / 255).min(255) as u8;
        }
    }
}

fn prop32(conn: &RustConnection, window: Window, prop: Atom) -> Result<Vec<u32>> {
    match conn
        .get_property(false, window, prop, AtomEnum::ANY, 0, 1024)?
        .reply()
    {
        Ok(r) => Ok(r.value32().map(|v| v.collect()).unwrap_or_default()),
        Err(ReplyError::X11Error(_)) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Largest size with the view's aspect ratio inside `max_w` x `max_h`; even, for H.264.
fn fit(max_w: u32, max_h: u32, view_w: u32, view_h: u32) -> (u32, u32) {
    let by_height = (u64::from(max_h) * u64::from(view_w) / u64::from(view_h)) as u32;
    let (w, h) = if by_height <= max_w {
        (by_height, max_h)
    } else {
        (
            max_w,
            (u64::from(max_w) * u64::from(view_h) / u64::from(view_w)) as u32,
        )
    };
    (w.max(64) & !1, h.max(64) & !1)
}

#[cfg(test)]
mod tests {
    use super::{blend_premultiplied, fit};

    #[test]
    fn blend_keeps_opaque_and_mixes_shadow() {
        let mut dst = [200, 100, 50, 0, 200, 100, 50, 0, 200, 100, 50, 0];
        // Opaque white, fully transparent, half-transparent black shadow.
        let src = [255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 128];
        blend_premultiplied(&mut dst, &src);
        assert_eq!(&dst[0..3], &[255, 255, 255]);
        assert_eq!(&dst[4..7], &[200, 100, 50]);
        assert_eq!(&dst[8..11], &[100, 50, 25]);
    }

    #[test]
    fn fit_keeps_aspect_inside_area() {
        // Portrait phone on a 1920x1045 work area: height bound.
        assert_eq!(fit(1920, 1010, 1080, 2400), (454, 1010));
        // Landscape phone: width bound.
        assert_eq!(fit(1920, 1010, 2400, 1080), (1920, 864));
    }
}
