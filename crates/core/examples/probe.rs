//! Minimal desktop client for testing an agent without the phone.
//!
//!     cargo run -p zremote-core --example probe -- '<pairing uri>' [seconds] [window id to open]

use std::time::Duration;

use anyhow::{Context, Result};
use zremote_core::{Identity, PairingCode, client_endpoint, connect, read_msg, write_msg};
use zremote_proto::{ClientMsg, DesktopEvent, InputEvent, PROTOCOL_VERSION, ServerMsg, VideoFrame};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let code = PairingCode::parse(
        &args
            .next()
            .context("usage: probe <pairing uri> [seconds]")?,
    )?;
    let seconds: u64 = args.next().map(|s| s.parse()).transpose()?.unwrap_or(10);
    let open: Option<u64> = args
        .next()
        .map(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16))
        .transpose()?;

    let dir = std::env::temp_dir().join("zremote-probe");
    let identity = Identity::load_or_create(&dir, "zremote-probe")?;
    let endpoint = client_endpoint("0.0.0.0:0".parse()?)?;
    let conn = connect(&endpoint, &identity, code.addr, code.server_fingerprint).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    write_msg(
        &mut send,
        &ClientMsg::Hello {
            protocol_version: PROTOCOL_VERSION,
            device_name: "probe".into(),
            pairing_token: Some(code.token),
        },
    )
    .await?;

    if let Some(id) = open {
        write_msg(
            &mut send,
            &ClientMsg::OpenWindow {
                id,
                view_width: 1080,
                view_height: 2400,
            },
        )
        .await?;
        let video_conn = conn.clone();
        tokio::spawn(async move {
            while let Ok(mut uni) = video_conn.accept_uni().await {
                let header: Option<ServerMsg> = read_msg(&mut uni).await.unwrap_or(None);
                println!("video stream: {header:?}");
                let (mut frames, mut bytes, mut keys) = (0, 0, 0);
                while let Ok(Some(f)) = read_msg::<VideoFrame>(&mut uni).await {
                    frames += 1;
                    bytes += f.data.len();
                    keys += f.keyframe as u32;
                    if frames % 30 == 1 {
                        println!(
                            "  frame {frames} pts {} ms, {bytes} bytes so far, {keys} keyframes",
                            f.pts_us / 1000
                        );
                    }
                }
                println!("video stream closed after {frames} frames, {bytes} bytes");
            }
        });
        tokio::time::sleep(Duration::from_millis(800)).await;
        write_msg(
            &mut send,
            &ClientMsg::Input(InputEvent::Text("echo zremote\n".into())),
        )
        .await?;
    }

    let deadline = tokio::time::sleep(Duration::from_secs(seconds));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            msg = read_msg::<ServerMsg>(&mut recv) => match msg {
                Ok(Some(ServerMsg::Snapshot(s))) => {
                    println!("snapshot: {} workspaces, {} windows, current {}", s.workspaces.len(), s.windows.len(), s.current_workspace);
                    for w in &s.windows {
                        println!("  {:#010x} ws={:?} {} | {}", w.id, w.workspace, w.app_id, w.title);
                    }
                }
                Ok(Some(ServerMsg::Event(DesktopEvent::WindowIcon { id, png }))) => {
                    println!("icon {id:#010x} {} bytes", png.len());
                }
                Ok(Some(other)) => println!("{other:?}"),
                Ok(None) => break,
                Err(e) => {
                    println!("closed: {e:#} ({:?})", conn.close_reason());
                    break;
                }
            },
        }
    }
    conn.close(0u32.into(), b"done");
    endpoint.wait_idle().await;
    Ok(())
}
