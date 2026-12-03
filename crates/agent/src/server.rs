//! Serves the desktop model to paired devices over QUIC.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use quinn::{Connection, VarInt};
use tokio::sync::broadcast;
use zremote_core::{Identity, PairingCode, TrustStore, peer_fingerprint, read_msg, write_msg};
use zremote_proto::{
    ClientMsg, DesktopEvent, PROTOCOL_VERSION, ServerMsg, Snapshot, VideoFrame, WindowId,
};

use crate::platform;
use crate::stream::{self, Output, StreamHandle};

const CLOSE_NOT_PAIRED: VarInt = VarInt::from_u32(zremote_proto::CLOSE_NOT_PAIRED);
const CLOSE_PROTOCOL: VarInt = VarInt::from_u32(zremote_proto::CLOSE_PROTOCOL);

#[derive(Default)]
struct Desktop {
    snapshot: Snapshot,
    icons: HashMap<WindowId, Vec<u8>>,
}

struct Shared {
    desktop: Mutex<Desktop>,
    events: broadcast::Sender<DesktopEvent>,
    trust: Mutex<TrustStore>,
    /// One-time pairing token; cleared once a device pairs.
    pairing_token: Mutex<Option<String>>,
    host_name: String,
    /// One connection per device: a reconnecting phone replaces its stale connection,
    /// which then releases any window it held.
    connections: Mutex<HashMap<zremote_core::Fingerprint, Connection>>,
}

pub struct ServeOptions {
    pub bind: SocketAddr,
    pub config_dir: PathBuf,
    pub pair: bool,
}

pub async fn serve(opts: ServeOptions) -> Result<()> {
    crate::platform::warm_input();
    let identity = Identity::load_or_create(&opts.config_dir, "zremote-agent")?;
    let trust = TrustStore::load(opts.config_dir.join("trusted_devices"))?;
    let endpoint = zremote_core::server_endpoint(&identity, opts.bind)?;
    let addr = endpoint.local_addr()?;

    let token = (opts.pair || trust.devices().next().is_none()).then(PairingCode::new_token);
    if let Some(token) = &token {
        print_pairing_qr(&PairingCode {
            addr,
            server_fingerprint: identity.fingerprint(),
            token: token.clone(),
        })?;
    }
    for (fp, name) in trust.devices() {
        tracing::info!(device = name, fingerprint = &fp[..16], "trusted device");
    }

    let (events, _) = broadcast::channel(1024);
    let shared = Arc::new(Shared {
        desktop: Mutex::new(Desktop::default()),
        events,
        trust: Mutex::new(trust),
        pairing_token: Mutex::new(token),
        host_name: host_name(),
        connections: Mutex::new(HashMap::new()),
    });

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let desktop_shared = shared.clone();
    std::thread::Builder::new()
        .name("desktop".into())
        .spawn(move || {
            if let Err(e) = run_desktop(&desktop_shared, ready_tx) {
                tracing::error!("desktop watcher stopped: {e:#}");
                std::process::exit(1);
            }
        })?;
    ready_rx.await.context("desktop watcher failed to start")?;
    tracing::info!(%addr, fingerprint = %identity.fingerprint(), "listening");

    let mut clients = tokio::task::JoinSet::new();
    loop {
        let incoming = tokio::select! {
            incoming = endpoint.accept() => match incoming {
                Some(i) => i,
                None => break,
            },
            _ = shutdown_signal() => {
                tracing::info!("shutting down, putting windows back");
                endpoint.close(0u32.into(), b"agent stopped");
                // Each client task drops its window, which restores it.
                while clients.join_next().await.is_some() {}
                // Window threads restore after the handles drop; give them a moment.
                tokio::time::sleep(Duration::from_millis(300)).await;
                break;
            }
        };
        let shared = shared.clone();
        clients.spawn(async move {
            let remote = incoming.remote_address();
            match incoming.await {
                Ok(conn) => {
                    if let Err(e) = handle_client(&shared, conn).await {
                        tracing::info!(%remote, "client gone: {e:#}");
                    }
                }
                Err(e) => tracing::info!(%remote, "handshake failed: {e}"),
            }
        });
    }
    Ok(())
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("installing SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// Polls the window system on its own thread and publishes every change.
fn run_desktop(shared: &Shared, ready: tokio::sync::oneshot::Sender<()>) -> Result<()> {
    let mut source = platform::open()?;
    let snapshot = source.snapshot()?;
    let mut icons = HashMap::new();
    for w in &snapshot.windows {
        if let Some(png) = source.icon_png(w.id)? {
            icons.insert(w.id, png);
        }
    }
    *shared.desktop.lock().unwrap() = Desktop { snapshot, icons };
    let _ = ready.send(());

    loop {
        let change = source.wait_change()?;
        let next = source.snapshot()?;
        let mut events = shared.desktop.lock().unwrap().snapshot.diff(&next);

        let mut icon_ids: Vec<WindowId> = events
            .iter()
            .filter_map(|e| match e {
                DesktopEvent::WindowAdded(w) => Some(w.id),
                _ => None,
            })
            .chain(change.icons)
            .filter(|id| next.windows.iter().any(|w| w.id == *id))
            .collect();
        icon_ids.dedup();
        let mut new_icons = Vec::new();
        for id in icon_ids {
            if let Some(png) = source.icon_png(id)? {
                new_icons.push((id, png));
            }
        }

        let mut desktop = shared.desktop.lock().unwrap();
        for (id, png) in new_icons {
            if desktop.icons.get(&id) != Some(&png) {
                desktop.icons.insert(id, png.clone());
                events.push(DesktopEvent::WindowIcon { id, png });
            }
        }
        desktop
            .icons
            .retain(|id, _| next.windows.iter().any(|w| w.id == *id));
        desktop.snapshot = next;
        // Sent under the lock so a client that copies the snapshot and then
        // subscribes sees every later event exactly once.
        for event in events {
            let _ = shared.events.send(event);
        }
    }
}

async fn handle_client(shared: &Shared, conn: Connection) -> Result<()> {
    let fingerprint = peer_fingerprint(&conn)?;
    let (mut send, mut recv) = conn
        .accept_bi()
        .await
        .context("waiting for control stream")?;
    let hello = tokio::time::timeout(Duration::from_secs(10), read_msg::<ClientMsg>(&mut recv))
        .await
        .context("no hello within 10 s")??;
    let Some(ClientMsg::Hello {
        protocol_version,
        device_name,
        pairing_token,
    }) = hello
    else {
        bail!("stream closed before hello");
    };
    if protocol_version != PROTOCOL_VERSION {
        conn.close(
            CLOSE_PROTOCOL,
            b"protocol version mismatch, update the app or the agent",
        );
        bail!("protocol version {protocol_version}, expected {PROTOCOL_VERSION}");
    }

    if !shared.trust.lock().unwrap().contains(&fingerprint) {
        let mut token = shared.pairing_token.lock().unwrap();
        let offered = pairing_token.as_deref();
        if token.is_none() || token.as_deref() != offered {
            conn.close(
                CLOSE_NOT_PAIRED,
                b"device is not paired, scan a new code (zremote-agent serve --pair)",
            );
            bail!("unpaired device {device_name:?} refused");
        }
        shared
            .trust
            .lock()
            .unwrap()
            .add(&fingerprint, &device_name)?;
        *token = None;
        tracing::info!(device = device_name, "paired new device");
    }
    tracing::info!(device = device_name, remote = %conn.remote_address(), "connected");
    if let Some(old) = shared
        .connections
        .lock()
        .unwrap()
        .insert(fingerprint, conn.clone())
    {
        old.close(0u32.into(), b"replaced by a new connection");
    }

    write_msg(
        &mut send,
        &ServerMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            host_name: shared.host_name.clone(),
            os: std::env::consts::OS.into(),
        },
    )
    .await?;

    let mut events = send_full_state(shared, &mut send).await?;
    let mut window: Option<StreamHandle> = None;
    let (video_tx, mut video_rx) = tokio::sync::mpsc::channel::<(u64, Output)>(32);
    let mut next_seq = 0u64;
    let mut video: Option<quinn::SendStream> = None;
    // When the open window was asked for, until its first frame goes out.
    let mut opened_at: Option<std::time::Instant> = None;
    let started = std::time::Instant::now();
    // Answers to app requests, produced on blocking threads.
    let (app_tx, mut app_rx) = tokio::sync::mpsc::channel::<ServerMsg>(64);
    loop {
        tokio::select! {
            Some(msg) = app_rx.recv() => write_msg(&mut send, &msg).await?,
            event = events.recv() => match event {
                Ok(event) => write_msg(&mut send, &ServerMsg::Event(event)).await?,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "client fell behind, resending state");
                    events = send_full_state(shared, &mut send).await?;
                }
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            },
            msg = read_msg::<ClientMsg>(&mut recv) => match msg? {
                None => return Ok(()),
                Some(ClientMsg::OpenWindow { id, view_width, view_height })
                    if window.as_ref().is_some_and(|w| w.id == id) =>
                {
                    if let Some(w) = &window {
                        w.refit(view_width, view_height);
                    }
                }
                Some(ClientMsg::OpenWindow { id, view_width, view_height }) => {
                    // Dropping the old handle stops that stream and puts its window back.
                    drop(window.take());
                    next_seq += 1;
                    tracing::info!(window = format!("{id:#x}"), view_width, view_height, "opening window");
                    opened_at = Some(std::time::Instant::now());
                    window = Some(stream::start(id, view_width, view_height, next_seq, video_tx.clone())?);
                }
                Some(ClientMsg::CloseWindow) => window = None,
                Some(ClientMsg::Input(event)) => {
                    if let Some(w) = &window {
                        w.input(event);
                    }
                }
                Some(ClientMsg::Hello { .. }) => tracing::debug!("ignoring repeated hello"),
                Some(ClientMsg::ListApps) => {
                    let tx = app_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let apps = crate::apps::scan();
                        let entries = apps.iter().map(|a| a.entry.clone()).collect();
                        if tx.blocking_send(ServerMsg::Apps(entries)).is_err() {
                            return;
                        }
                        for app in &apps {
                            if let Some(png) = crate::apps::icon_png(app) {
                                let msg = ServerMsg::AppIcon { id: app.entry.id.clone(), png };
                                if tx.blocking_send(msg).is_err() {
                                    return;
                                }
                            }
                        }
                    });
                }
                Some(ClientMsg::LaunchApp { id }) => {
                    let tx = app_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let result = crate::apps::scan()
                            .into_iter()
                            .find(|a| a.entry.id == id)
                            .context("no such application")
                            .and_then(|app| {
                                tracing::info!(app = app.entry.name, "launching");
                                crate::apps::launch(&app)
                            });
                        if let Err(e) = result {
                            tracing::warn!(app = id, "launch failed: {e:#}");
                            let _ = tx.blocking_send(ServerMsg::LaunchFailed { id, reason: format!("{e:#}") });
                        }
                    });
                }
            },
            Some((seq, out)) = video_rx.recv() => {
                if window.as_ref().map(|w| w.seq) != Some(seq) {
                    continue;
                }
                match out {
                Output::Started { width, height } => {
                    // Each size gets its own stream, opened by its header.
                    if let Some(mut old) = video.take() {
                        let _ = old.finish();
                    }
                    let Some(id) = window.as_ref().map(|w| w.id) else { continue };
                    let mut uni = conn.open_uni().await?;
                    write_msg(&mut uni, &ServerMsg::StreamStarted { id, width, height }).await?;
                    video = Some(uni);
                }
                Output::Frame(frame) => {
                    if let Some(t) = opened_at.take() {
                        tracing::info!(ms = t.elapsed().as_millis() as u64, "first frame sent");
                    }
                    if let Some(uni) = video.as_mut() {
                        let msg = VideoFrame {
                            pts_us: frame.submitted.duration_since(started).as_micros() as u64,
                            keyframe: frame.keyframe,
                            data: frame.data,
                        };
                        write_msg(uni, &msg).await?;
                    }
                }
                Output::Ended(reason) => {
                    if let Some(mut old) = video.take() {
                        let _ = old.finish();
                    }
                    if let Some(w) = window.take() {
                        write_msg(&mut send, &ServerMsg::StreamEnded { id: w.id, reason }).await?;
                    }
                }
            }
            },
        }
    }
}

async fn send_full_state(
    shared: &Shared,
    send: &mut quinn::SendStream,
) -> Result<broadcast::Receiver<DesktopEvent>> {
    let (snapshot, icons, rx) = {
        let desktop = shared.desktop.lock().unwrap();
        (
            desktop.snapshot.clone(),
            desktop.icons.clone(),
            shared.events.subscribe(),
        )
    };
    write_msg(send, &ServerMsg::Snapshot(snapshot)).await?;
    for (id, png) in icons {
        write_msg(
            send,
            &ServerMsg::Event(DesktopEvent::WindowIcon { id, png }),
        )
        .await?;
    }
    Ok(rx)
}

fn print_pairing_qr(code: &PairingCode) -> Result<()> {
    use qrcode::render::unicode::Dense1x2;
    let uri = code.to_uri();
    let qr = qrcode::QrCode::new(uri.as_bytes())
        .map_err(|e| anyhow::anyhow!("encoding pairing QR code: {e}"))?;
    // Light modules drawn dark: terminals use light text on a dark background.
    let art = qr
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .build();
    println!("\nScan with the zremote app to pair this device:\n\n{art}\n{uri}\n");
    Ok(())
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "desktop".into())
}
