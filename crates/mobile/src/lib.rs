//! Client library exposed to Android through uniffi. Kotlin gets the whole desktop
//! state on every change, so the UI never applies events itself.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use anyhow::Context;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use zremote_core::{Identity, PairingCode, client_endpoint, connect, read_msg, write_msg};
use zremote_proto::{
    AppEntry, ClientMsg, DesktopEvent, InputEvent, Key, MouseButton, PROTOCOL_VERSION, ServerMsg,
    Snapshot, VideoFrame,
};

uniffi::setup_scaffolding!();

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("zremote")
        .enable_all()
        .build()
        .expect("starting tokio runtime")
});

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum ZremoteError {
    #[error("invalid pairing code: {msg}")]
    InvalidPairingCode { msg: String },
    #[error("{msg}")]
    Io { msg: String },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingInfo {
    pub address: String,
    pub fingerprint: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct RemoteWorkspace {
    pub index: u32,
    pub name: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct RemoteWindow {
    pub id: u64,
    pub title: String,
    pub app_id: String,
    pub workspace: Option<u32>,
}

/// An application the computer can start.
#[derive(Debug, Clone, uniffi::Record)]
pub struct RemoteApp {
    pub id: String,
    pub name: String,
    pub comment: String,
    /// Lowercase `RemoteWindow::app_id` values its windows are likely to have.
    pub window_classes: Vec<String>,
}

impl From<AppEntry> for RemoteApp {
    fn from(a: AppEntry) -> Self {
        Self {
            id: a.id,
            name: a.name,
            comment: a.comment,
            window_classes: a.window_classes,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DesktopState {
    pub host_name: String,
    pub workspaces: Vec<RemoteWorkspace>,
    pub current_workspace: u32,
    /// Stacking order, bottom first.
    pub windows: Vec<RemoteWindow>,
    pub active_window: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DisconnectKind {
    /// Network trouble; the session keeps retrying.
    Retrying,
    /// The agent no longer trusts this device; scan a new code.
    NotPaired,
    /// App and agent speak different protocol versions.
    VersionMismatch,
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum PointerButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum SpecialKey {
    Enter,
    Backspace,
    Delete,
    Tab,
    Escape,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

/// Pointer coordinates are fractions (0..1) of the video frame.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum RemoteInput {
    Move {
        x: f32,
        y: f32,
    },
    Button {
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    Scroll {
        dx: f32,
        dy: f32,
    },
    Text {
        text: String,
    },
    Key {
        key: SpecialKey,
    },
}

impl From<RemoteInput> for InputEvent {
    fn from(i: RemoteInput) -> Self {
        match i {
            RemoteInput::Move { x, y } => InputEvent::PointerMove { x, y },
            RemoteInput::Button {
                button,
                pressed,
                x,
                y,
            } => InputEvent::Button {
                button: match button {
                    PointerButton::Left => MouseButton::Left,
                    PointerButton::Middle => MouseButton::Middle,
                    PointerButton::Right => MouseButton::Right,
                },
                pressed,
                x,
                y,
            },
            RemoteInput::Scroll { dx, dy } => InputEvent::Scroll { dx, dy },
            RemoteInput::Text { text } => InputEvent::Text(text),
            RemoteInput::Key { key } => InputEvent::Key(match key {
                SpecialKey::Enter => Key::Enter,
                SpecialKey::Backspace => Key::Backspace,
                SpecialKey::Delete => Key::Delete,
                SpecialKey::Tab => Key::Tab,
                SpecialKey::Escape => Key::Escape,
                SpecialKey::Left => Key::Left,
                SpecialKey::Right => Key::Right,
                SpecialKey::Up => Key::Up,
                SpecialKey::Down => Key::Down,
                SpecialKey::Home => Key::Home,
                SpecialKey::End => Key::End,
                SpecialKey::PageUp => Key::PageUp,
                SpecialKey::PageDown => Key::PageDown,
            }),
        }
    }
}

#[uniffi::export(with_foreign)]
pub trait DesktopListener: Send + Sync {
    fn on_state(&self, state: DesktopState);
    fn on_icon(&self, window_id: u64, png: Vec<u8>);
    fn on_disconnected(&self, kind: DisconnectKind, reason: String);
    /// A video stream begins; reconfigure the decoder for this size. Sent again on resize.
    fn on_stream_started(&self, window_id: u64, width: u32, height: u32);
    /// One H.264 access unit (Annex-B) of the current stream.
    fn on_video_frame(&self, data: Vec<u8>, keyframe: bool, pts_us: u64);
    fn on_stream_ended(&self, window_id: u64, reason: String);
    /// Answer to `list_apps`, sorted by name; icons follow through `on_app_icon`.
    fn on_apps(&self, apps: Vec<RemoteApp>);
    fn on_app_icon(&self, app_id: String, png: Vec<u8>);
    fn on_launch_failed(&self, app_id: String, reason: String);
}

#[uniffi::export]
pub fn parse_pairing_code(uri: String) -> Result<PairingInfo, ZremoteError> {
    let code = PairingCode::parse(&uri)
        .map_err(|e| ZremoteError::InvalidPairingCode { msg: e.to_string() })?;
    Ok(PairingInfo {
        address: code.addr.to_string(),
        fingerprint: code.server_fingerprint.to_hex(),
    })
}

/// A connection that reconnects on its own until `stop` is called.
#[derive(uniffi::Object)]
pub struct Session {
    task: Mutex<Option<JoinHandle<()>>>,
    commands: mpsc::UnboundedSender<ClientMsg>,
    /// Reopened after a reconnect, so a dropped network does not close the window.
    open_window: Arc<Mutex<Option<ClientMsg>>>,
}

#[uniffi::export]
impl Session {
    /// `data_dir` holds this device's certificate (`Context.filesDir` on Android).
    #[uniffi::constructor]
    pub fn start(
        pairing_uri: String,
        data_dir: String,
        device_name: String,
        listener: Arc<dyn DesktopListener>,
    ) -> Result<Arc<Self>, ZremoteError> {
        let code = PairingCode::parse(&pairing_uri)
            .map_err(|e| ZremoteError::InvalidPairingCode { msg: e.to_string() })?;
        let identity =
            Identity::load_or_create(&PathBuf::from(data_dir).join("identity"), &device_name)
                .map_err(|e| ZremoteError::Io {
                    msg: format!("{e:#}"),
                })?;
        let (commands, rx) = mpsc::unbounded_channel();
        let open_window = Arc::new(Mutex::new(None));
        let task = RUNTIME.spawn(run(
            code,
            identity,
            device_name,
            listener,
            rx,
            open_window.clone(),
        ));
        Ok(Arc::new(Self {
            task: Mutex::new(Some(task)),
            commands,
            open_window,
        }))
    }

    /// Streams the window; the computer fits it to a `view_width` x `view_height` view.
    pub fn open_window(&self, window_id: u64, view_width: u32, view_height: u32) {
        let msg = ClientMsg::OpenWindow {
            id: window_id,
            view_width,
            view_height,
        };
        *self.open_window.lock().unwrap() = Some(msg.clone());
        let _ = self.commands.send(msg);
    }

    pub fn close_window(&self) {
        *self.open_window.lock().unwrap() = None;
        let _ = self.commands.send(ClientMsg::CloseWindow);
    }

    /// Asks the computer for its applications; the answer comes through `on_apps`.
    pub fn list_apps(&self) {
        let _ = self.commands.send(ClientMsg::ListApps);
    }

    /// Starts an application on the computer; its window then appears in `on_state`.
    pub fn launch_app(&self, app_id: String) {
        let _ = self.commands.send(ClientMsg::LaunchApp { id: app_id });
    }

    pub fn send_input(&self, input: RemoteInput) {
        let _ = self.commands.send(ClientMsg::Input(input.into()));
    }

    pub fn stop(&self) {
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Ended {
    Retry(String),
    Stop(DisconnectKind, String),
}

async fn run(
    code: PairingCode,
    identity: Identity,
    device_name: String,
    listener: Arc<dyn DesktopListener>,
    mut commands: mpsc::UnboundedReceiver<ClientMsg>,
    open_window: Arc<Mutex<Option<ClientMsg>>>,
) {
    let mut delay = Duration::from_millis(500);
    loop {
        let started = tokio::time::Instant::now();
        // Input typed while offline is stale by now.
        while commands.try_recv().is_ok() {}
        let reopen = open_window.lock().unwrap().clone();
        match session_once(
            &code,
            &identity,
            &device_name,
            &listener,
            &mut commands,
            reopen,
        )
        .await
        {
            Ended::Stop(kind, reason) => {
                listener.on_disconnected(kind, reason);
                return;
            }
            Ended::Retry(reason) => listener.on_disconnected(DisconnectKind::Retrying, reason),
        }
        if started.elapsed() > Duration::from_secs(10) {
            delay = Duration::from_millis(500);
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

async fn session_once(
    code: &PairingCode,
    identity: &Identity,
    device_name: &str,
    listener: &Arc<dyn DesktopListener>,
    commands: &mut mpsc::UnboundedReceiver<ClientMsg>,
    reopen: Option<ClientMsg>,
) -> Ended {
    let result: anyhow::Result<()> = async {
        let bind: SocketAddr = if code.addr.is_ipv4() {
            "0.0.0.0:0".parse()?
        } else {
            "[::]:0".parse()?
        };
        let endpoint = client_endpoint(bind)?;
        let conn = connect(&endpoint, identity, code.addr, code.server_fingerprint).await?;
        let outcome = stream_desktop(&conn, code, device_name, listener, commands, reopen).await;
        if let Some(ended) = close_reason(&conn) {
            return Err(anyhow::Error::new(ended));
        }
        outcome
    }
    .await;
    match result {
        Ok(()) => Ended::Retry("agent closed the connection".into()),
        Err(e) => match e.downcast_ref::<StopError>() {
            Some(stop) => Ended::Stop(stop.0, stop.1.clone()),
            None => Ended::Retry(format!("{e:#}")),
        },
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{1}")]
struct StopError(DisconnectKind, String);

fn close_reason(conn: &quinn::Connection) -> Option<StopError> {
    let quinn::ConnectionError::ApplicationClosed(close) = conn.close_reason()? else {
        return None;
    };
    let reason = String::from_utf8_lossy(&close.reason).into_owned();
    match u32::try_from(close.error_code.into_inner()).ok()? {
        zremote_proto::CLOSE_NOT_PAIRED => Some(StopError(DisconnectKind::NotPaired, reason)),
        zremote_proto::CLOSE_PROTOCOL => Some(StopError(DisconnectKind::VersionMismatch, reason)),
        _ => None,
    }
}

async fn stream_desktop(
    conn: &quinn::Connection,
    code: &PairingCode,
    device_name: &str,
    listener: &Arc<dyn DesktopListener>,
    commands: &mut mpsc::UnboundedReceiver<ClientMsg>,
    reopen: Option<ClientMsg>,
) -> anyhow::Result<()> {
    let (mut send, mut recv) = conn.open_bi().await?;
    write_msg(
        &mut send,
        &ClientMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: device_name.to_owned(),
            pairing_token: Some(code.token.clone()),
        },
    )
    .await?;
    if let Some(msg) = reopen {
        write_msg(&mut send, &msg).await?;
    }

    let video_conn = conn.clone();
    let video_listener = listener.clone();
    let video = tokio::spawn(async move {
        // Only the newest stream may feed the decoder: after a window switch the old
        // stream can still deliver a few frames of the wrong size.
        let latest = Arc::new(AtomicU64::new(0));
        let mut generation = 0;
        while let Ok(uni) = video_conn.accept_uni().await {
            generation += 1;
            tokio::spawn(read_video(
                uni,
                video_listener.clone(),
                latest.clone(),
                generation,
            ));
        }
    });
    let _abort_video = AbortOnDrop(video);

    let mut host_name = String::new();
    let mut snapshot: Option<Snapshot> = None;
    loop {
        tokio::select! {
            msg = read_msg::<ServerMsg>(&mut recv) => {
                let Some(msg) = msg.context("reading from agent")? else {
                    return Ok(());
                };
                match msg {
                    ServerMsg::Hello { host_name: h, .. } => host_name = h,
                    ServerMsg::Snapshot(s) => {
                        listener.on_state(to_state(&host_name, &s));
                        snapshot = Some(s);
                    }
                    ServerMsg::Event(DesktopEvent::WindowIcon { id, png }) => {
                        listener.on_icon(id, png);
                    }
                    ServerMsg::Event(event) => {
                        if let Some(s) = snapshot.as_mut() {
                            s.apply(&event);
                            listener.on_state(to_state(&host_name, s));
                        }
                    }
                    ServerMsg::StreamEnded { id, reason } => listener.on_stream_ended(id, reason),
                    // Arrives as the header of each video stream instead.
                    ServerMsg::StreamStarted { .. } => {}
                    ServerMsg::Apps(apps) => {
                        listener.on_apps(apps.into_iter().map(RemoteApp::from).collect());
                    }
                    ServerMsg::AppIcon { id, png } => listener.on_app_icon(id, png),
                    ServerMsg::LaunchFailed { id, reason } => listener.on_launch_failed(id, reason),
                }
            }
            Some(cmd) = commands.recv() => write_msg(&mut send, &cmd).await?,
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn read_video(
    mut uni: quinn::RecvStream,
    listener: Arc<dyn DesktopListener>,
    latest: Arc<AtomicU64>,
    generation: u64,
) {
    match read_msg::<ServerMsg>(&mut uni).await {
        Ok(Some(ServerMsg::StreamStarted { id, width, height })) => {
            if latest.fetch_max(generation, Ordering::SeqCst) > generation {
                return;
            }
            listener.on_stream_started(id, width, height)
        }
        other => {
            tracing::warn!(?other, "video stream without a header");
            return;
        }
    }
    while let Ok(Some(frame)) = read_msg::<VideoFrame>(&mut uni).await {
        if latest.load(Ordering::SeqCst) != generation {
            return;
        }
        listener.on_video_frame(frame.data, frame.keyframe, frame.pts_us);
    }
}

fn to_state(host_name: &str, s: &Snapshot) -> DesktopState {
    DesktopState {
        host_name: host_name.to_owned(),
        workspaces: s
            .workspaces
            .iter()
            .map(|w| RemoteWorkspace {
                index: w.index,
                name: w.name.clone(),
            })
            .collect(),
        current_workspace: s.current_workspace,
        windows: s
            .windows
            .iter()
            .map(|w| RemoteWindow {
                id: w.id,
                title: w.title.clone(),
                app_id: w.app_id.clone(),
                workspace: w.workspace,
            })
            .collect(),
        active_window: s.active_window,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zremote_proto::{WindowInfo, Workspace};

    #[derive(Default)]
    struct Recorder {
        states: Mutex<Vec<DesktopState>>,
        icons: Mutex<Vec<u64>>,
        disconnects: Mutex<Vec<DisconnectKind>>,
        streams: Mutex<Vec<(u64, u32, u32)>>,
        frames: Mutex<Vec<(Vec<u8>, bool)>>,
        ended: Mutex<Vec<u64>>,
    }

    impl DesktopListener for Recorder {
        fn on_state(&self, state: DesktopState) {
            self.states.lock().unwrap().push(state);
        }
        fn on_icon(&self, window_id: u64, _png: Vec<u8>) {
            self.icons.lock().unwrap().push(window_id);
        }
        fn on_disconnected(&self, kind: DisconnectKind, _reason: String) {
            self.disconnects.lock().unwrap().push(kind);
        }
        fn on_stream_started(&self, window_id: u64, width: u32, height: u32) {
            self.streams
                .lock()
                .unwrap()
                .push((window_id, width, height));
        }
        fn on_video_frame(&self, data: Vec<u8>, keyframe: bool, _pts_us: u64) {
            self.frames.lock().unwrap().push((data, keyframe));
        }
        fn on_stream_ended(&self, window_id: u64, _reason: String) {
            self.ended.lock().unwrap().push(window_id);
        }
        fn on_apps(&self, _apps: Vec<RemoteApp>) {}
        fn on_app_icon(&self, _app_id: String, _png: Vec<u8>) {}
        fn on_launch_failed(&self, _app_id: String, _reason: String) {}
    }

    fn window(id: u64, title: &str) -> WindowInfo {
        WindowInfo {
            id,
            title: title.into(),
            app_id: "kitty".into(),
            workspace: Some(0),
        }
    }

    /// Stands in for the agent: accepts one device, then either refuses it or
    /// sends a snapshot followed by a few events.
    async fn fake_agent(refuse: bool) -> (String, tokio::task::JoinHandle<()>) {
        fake_agent_with(refuse, None).await
    }

    async fn fake_agent_with(
        refuse: bool,
        seen: Option<Arc<Mutex<Vec<ClientMsg>>>>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let id = Identity::generate("agent").unwrap();
        let endpoint = zremote_core::server_endpoint(&id, "127.0.0.1:0".parse().unwrap()).unwrap();
        let code = PairingCode {
            addr: endpoint.local_addr().unwrap(),
            server_fingerprint: id.fingerprint(),
            token: "t".into(),
        };
        let task = tokio::spawn(async move {
            let conn = endpoint.accept().await.unwrap().await.unwrap();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            let hello: ClientMsg = read_msg(&mut recv).await.unwrap().unwrap();
            if let Some(seen) = &seen {
                seen.lock().unwrap().push(hello);
            }
            if refuse {
                conn.close(zremote_proto::CLOSE_NOT_PAIRED.into(), b"not paired");
                endpoint.wait_idle().await;
                return;
            }
            let msgs = [
                ServerMsg::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    host_name: "laptop".into(),
                    os: "linux".into(),
                },
                ServerMsg::Snapshot(Snapshot {
                    workspaces: vec![Workspace {
                        index: 0,
                        name: "1".into(),
                    }],
                    current_workspace: 0,
                    windows: vec![window(1, "a")],
                    active_window: Some(1),
                }),
                ServerMsg::Event(DesktopEvent::WindowIcon {
                    id: 1,
                    png: vec![1],
                }),
                ServerMsg::Event(DesktopEvent::WindowAdded(window(2, "b"))),
                ServerMsg::Event(DesktopEvent::WindowRemoved(1)),
            ];
            for m in &msgs {
                write_msg(&mut send, m).await.unwrap();
            }
            // Answer an OpenWindow with a video stream and record everything else.
            while let Ok(Some(msg)) = read_msg::<ClientMsg>(&mut recv).await {
                if let ClientMsg::OpenWindow { id, .. } = msg {
                    let mut uni = conn.open_uni().await.unwrap();
                    write_msg(
                        &mut uni,
                        &ServerMsg::StreamStarted {
                            id,
                            width: 454,
                            height: 1008,
                        },
                    )
                    .await
                    .unwrap();
                    for i in 0..3u8 {
                        let frame = VideoFrame {
                            pts_us: u64::from(i),
                            keyframe: i == 0,
                            data: vec![0, 0, 0, 1, i],
                        };
                        write_msg(&mut uni, &frame).await.unwrap();
                    }
                    uni.finish().unwrap();
                }
                if let Some(seen) = &seen {
                    seen.lock().unwrap().push(msg);
                }
            }
        });
        (code.to_uri(), task)
    }

    async fn wait_until(cond: impl Fn() -> bool) {
        for _ in 0..200 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not met within 2 s");
    }

    #[tokio::test]
    async fn session_reports_state_after_each_event() {
        let (uri, _agent) = fake_agent(false).await;
        let dir = std::env::temp_dir().join(format!("zremote-mobile-{}", std::process::id()));
        let rec = Arc::new(Recorder::default());
        let session =
            Session::start(uri, dir.display().to_string(), "test".into(), rec.clone()).unwrap();
        wait_until(|| rec.states.lock().unwrap().len() == 3).await;
        session.stop();

        let states = rec.states.lock().unwrap();
        assert_eq!(states[0].host_name, "laptop");
        assert_eq!(states[0].windows.len(), 1);
        assert_eq!(states[1].windows.len(), 2);
        let last: Vec<u64> = states[2].windows.iter().map(|w| w.id).collect();
        assert_eq!(last, vec![2]);
        assert_eq!(*rec.icons.lock().unwrap(), vec![1]);
    }

    #[tokio::test]
    async fn refused_device_stops_with_not_paired() {
        let (uri, _agent) = fake_agent(true).await;
        let dir = std::env::temp_dir().join(format!("zremote-mobile-r-{}", std::process::id()));
        let rec = Arc::new(Recorder::default());
        let _session =
            Session::start(uri, dir.display().to_string(), "test".into(), rec.clone()).unwrap();
        wait_until(|| !rec.disconnects.lock().unwrap().is_empty()).await;
        assert_eq!(
            rec.disconnects.lock().unwrap()[0],
            DisconnectKind::NotPaired
        );
    }

    #[tokio::test]
    async fn open_window_delivers_video_and_sends_input() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (uri, _agent) = fake_agent_with(false, Some(seen.clone())).await;
        let dir = std::env::temp_dir().join(format!("zremote-mobile-v-{}", std::process::id()));
        let rec = Arc::new(Recorder::default());
        let session =
            Session::start(uri, dir.display().to_string(), "test".into(), rec.clone()).unwrap();
        wait_until(|| !rec.states.lock().unwrap().is_empty()).await;

        session.open_window(1, 1080, 2400);
        wait_until(|| rec.frames.lock().unwrap().len() == 3).await;
        assert_eq!(*rec.streams.lock().unwrap(), vec![(1, 454, 1008)]);
        assert!(rec.frames.lock().unwrap()[0].1);

        session.send_input(RemoteInput::Text { text: "hi".into() });
        session.send_input(RemoteInput::Button {
            button: PointerButton::Right,
            pressed: true,
            x: 0.5,
            y: 0.5,
        });
        session.close_window();
        wait_until(|| seen.lock().unwrap().len() == 5).await;
        let seen = seen.lock().unwrap();
        assert!(matches!(
            seen[1],
            ClientMsg::OpenWindow {
                id: 1,
                view_width: 1080,
                view_height: 2400
            }
        ));
        assert_eq!(seen[2], ClientMsg::Input(InputEvent::Text("hi".into())));
        assert!(matches!(
            seen[3],
            ClientMsg::Input(InputEvent::Button {
                button: MouseButton::Right,
                pressed: true,
                ..
            })
        ));
        assert_eq!(seen[4], ClientMsg::CloseWindow);
        session.stop();
    }

    #[test]
    fn bad_pairing_code_is_an_error() {
        assert!(matches!(
            parse_pairing_code("hello".into()),
            Err(ZremoteError::InvalidPairingCode { .. })
        ));
    }
}
