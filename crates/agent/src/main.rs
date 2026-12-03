mod apps;
mod encoder;
mod icon;
mod platform;
mod server;
mod stream;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use zremote_proto::{DesktopEvent, Snapshot};

#[derive(Parser)]
#[command(version, about = "zremote desktop agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print workspaces and windows once.
    List {
        /// Also report each window's icon size.
        #[arg(long)]
        icons: bool,
    },
    /// Print desktop events as they happen.
    Watch,
    /// Print the applications the phone can start, and whether each has an icon.
    Apps,
    /// Bring a window to the phone layout for a few seconds, then put it back.
    Open {
        /// Window id as `list` prints it (hex with 0x, or decimal).
        id: String,
        #[arg(long, default_value_t = 5)]
        seconds: u64,
        /// Phone view size, WIDTHxHEIGHT.
        #[arg(long, default_value = "1080x2400")]
        view: String,
    },
    /// Capture a window through the encoder into an .h264 file and report timings.
    Capture {
        id: String,
        #[arg(long, default_value_t = 5)]
        seconds: u64,
        #[arg(long, default_value = "1080x2400")]
        view: String,
        #[arg(long, default_value = "capture.h264")]
        out: PathBuf,
    },
    /// Serve paired devices over QUIC.
    Serve {
        /// Address to listen on. Defaults to this machine's Tailscale IPv4 address.
        #[arg(long)]
        bind: Option<IpAddr>,
        #[arg(long, default_value_t = 47800)]
        port: u16,
        /// Show a QR code that admits one new device.
        #[arg(long)]
        pair: bool,
        /// Where the agent keeps its certificate and trusted devices.
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into())
                // Icon themes are full of SVGs that usvg and resvg warn about but draw fine.
                .add_directive("usvg=error".parse().expect("valid directive"))
                .add_directive("resvg=error".parse().expect("valid directive")),
        )
        .init();

    match Cli::parse().command {
        Command::Serve {
            bind,
            port,
            pair,
            config_dir,
        } => {
            let ip = match bind {
                Some(ip) => ip,
                None => tailscale_ip()?,
            };
            let config_dir = match config_dir {
                Some(dir) => dir,
                None => default_config_dir()?,
            };
            tokio::runtime::Runtime::new()?.block_on(server::serve(server::ServeOptions {
                bind: SocketAddr::new(ip, port),
                config_dir,
                pair,
            }))?;
        }
        Command::Open { id, seconds, view } => {
            let id = parse_window_id(&id)?;
            let (vw, vh) = parse_size(&view)?;
            let mut session = platform::open_window(id, vw, vh)?;
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(seconds) {
                for event in session.poll_events()? {
                    println!("{event:?}");
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            println!("size {:?}, restoring", session.size());
            session.restore()?;
        }
        Command::Capture {
            id,
            seconds,
            view,
            out,
        } => capture_to_file(parse_window_id(&id)?, parse_size(&view)?, seconds, &out)?,
        Command::Apps => {
            for app in apps::scan() {
                let icon = apps::icon_png(&app).map_or(0, |p| p.len());
                println!(
                    "{:<40} {:>6}  {}  [{}]",
                    app.entry.name,
                    icon,
                    app.entry.id,
                    app.entry.window_classes.join(", ")
                );
            }
        }
        Command::List { icons } => {
            let mut source = platform::open()?;
            let snapshot = source.snapshot()?;
            print_snapshot(&snapshot);
            if icons {
                for w in &snapshot.windows {
                    match source.icon_png(w.id)? {
                        Some(png) => print_event(&DesktopEvent::WindowIcon { id: w.id, png }),
                        None => println!("icon    {:#010x} none", w.id),
                    }
                }
            }
        }
        Command::Watch => {
            let mut source = platform::open()?;
            let mut last = source.snapshot()?;
            print_snapshot(&last);
            loop {
                let change = source.wait_change()?;
                let next = source.snapshot()?;
                for event in last.diff(&next) {
                    print_event(&event);
                }
                for id in change.icons {
                    if let Some(png) = source.icon_png(id)? {
                        print_event(&DesktopEvent::WindowIcon { id, png });
                    }
                }
                last = next;
            }
        }
    }
    Ok(())
}

fn print_snapshot(s: &Snapshot) {
    for ws in &s.workspaces {
        let mark = if ws.index == s.current_workspace {
            "*"
        } else {
            " "
        };
        println!("{mark} workspace {} \"{}\"", ws.index, ws.name);
        for w in s.windows.iter().filter(|w| w.workspace == Some(ws.index)) {
            print_window(s, w);
        }
    }
    let sticky: Vec<_> = s.windows.iter().filter(|w| w.workspace.is_none()).collect();
    if !sticky.is_empty() {
        println!("  all workspaces");
        for w in sticky {
            print_window(s, w);
        }
    }
}

fn print_window(s: &Snapshot, w: &zremote_proto::WindowInfo) {
    let active = if s.active_window == Some(w.id) {
        ">"
    } else {
        " "
    };
    println!("   {active} {:#010x}  {:<20} {}", w.id, w.app_id, w.title);
}

fn print_event(e: &DesktopEvent) {
    match e {
        DesktopEvent::WindowIcon { id, png } => {
            println!("icon    {id:#010x} ({} bytes PNG)", png.len())
        }
        other => println!("event   {other:?}"),
    }
}

/// Listening only on the tailnet keeps the agent off the LAN and the internet.
fn tailscale_ip() -> Result<IpAddr> {
    let out = std::process::Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
        .context("running `tailscale ip -4`; pass --bind to choose an address")?;
    if !out.status.success() {
        bail!(
            "`tailscale ip -4` failed: {}; pass --bind to choose an address",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
        .with_context(|| format!("unexpected `tailscale ip -4` output: {text:?}"))
}

fn default_config_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(base.join("zremote"))
}

fn parse_window_id(s: &str) -> Result<u64> {
    let parsed = match s.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => s.parse(),
    };
    parsed.with_context(|| format!("not a window id: {s}"))
}

fn parse_size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s
        .split_once('x')
        .with_context(|| format!("expected WIDTHxHEIGHT, got {s}"))?;
    Ok((w.parse()?, h.parse()?))
}

fn capture_to_file(
    id: u64,
    (vw, vh): (u32, u32),
    seconds: u64,
    out: &std::path::Path,
) -> Result<()> {
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let mut session = platform::open_window(id, vw, vh)?;
    let file = Arc::new(Mutex::new(std::fs::File::create(out)?));
    let latencies = Arc::new(Mutex::new(Vec::<Duration>::new()));
    let start_encoder = |w, h| {
        let file = file.clone();
        let latencies = latencies.clone();
        encoder::Encoder::start(w, h, move |f| {
            latencies.lock().unwrap().push(f.submitted.elapsed());
            let _ = file.lock().unwrap().write_all(&f.data);
        })
    };
    // Let the window manager apply the new size before the first frame.
    std::thread::sleep(Duration::from_millis(150));
    session.poll_events()?;
    let (w, h) = session.size();
    let mut enc = start_encoder(w, h)?;
    let mut captures = Vec::new();
    let mut dirty = true;
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(seconds) {
        for event in session.poll_events()? {
            match event {
                platform::WindowEvent::Damaged => dirty = true,
                platform::WindowEvent::Resized(w, h) => {
                    println!("resized to {w}x{h}; this command keeps the first size");
                    dirty = true;
                }
                platform::WindowEvent::Gone(reason) => bail!("window gone: {reason}"),
            }
        }
        if dirty {
            let t = Instant::now();
            if let Ok(pixels) = session.capture() {
                captures.push(t.elapsed());
                let (cw, _) = session.size();
                if cw >= enc.size().0 {
                    enc.push(&pixels, cw)?;
                }
            }
            dirty = false;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    std::thread::sleep(Duration::from_millis(200));
    drop(enc);
    session.restore()?;
    let lat = latencies.lock().unwrap();
    let avg = |v: &[Duration]| v.iter().sum::<Duration>() / v.len().max(1) as u32;
    println!(
        "{} frames captured at {w}x{h}, capture avg {:?}, encode avg {:?}, file {}",
        captures.len(),
        avg(&captures),
        avg(&lat),
        out.display()
    );
    Ok(())
}
