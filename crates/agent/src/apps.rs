//! Applications the phone can start: desktop entries from the XDG data directories,
//! their icons from the current icon theme, and launching them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use zremote_proto::AppEntry;

/// Edge of the icons sent to the phone, in pixels.
const ICON_SIZE: u32 = 96;

/// A desktop entry worth showing, with the file it came from.
#[derive(Debug, Clone)]
pub struct App {
    pub entry: AppEntry,
    pub path: PathBuf,
    icon: Option<String>,
}

/// Graphical applications, sorted by name. Terminal-only entries are left out: they
/// would open a terminal running the tool, and Kali alone ships hundreds of them.
pub fn scan() -> Vec<App> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for dir in application_dirs() {
        for path in desktop_files(&dir) {
            let id = path
                .strip_prefix(&dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('/', "-");
            // The first directory wins, also when its copy hides the entry.
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(app) = parse(&id, &path, &text, desktop.as_deref()) {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.entry.name.to_lowercase());
    apps
}

fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut dirs: Vec<PathBuf> = data_home.into_iter().collect();
    dirs.extend(data_dirs.split(':').map(PathBuf::from));
    // Flatpak and Snap export here; a service started without a login shell misses them.
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    if let Some(h) = &home {
        dirs.push(h.join(".local/share/flatpak/exports/share"));
    }
    dirs.push(PathBuf::from("/var/lib/snapd/desktop"));
    let mut unique = HashSet::new();
    dirs.into_iter()
        .map(|d| d.join("applications"))
        .filter(|d| unique.insert(d.clone()) && d.is_dir())
        .collect()
}

fn desktop_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "desktop") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn parse(id: &str, path: &Path, text: &str, desktop: Option<&str>) -> Option<App> {
    let mut keys: HashMap<&str, &str> = HashMap::new();
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if in_entry && let Some((k, v)) = line.split_once('=') {
            keys.entry(k.trim()).or_insert(v.trim());
        }
    }
    let yes = |k: &str| keys.get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if keys.get("Type") != Some(&"Application")
        || yes("NoDisplay")
        || yes("Hidden")
        || yes("Terminal")
    {
        return None;
    }
    if let Some(desktop) = desktop {
        let names: Vec<&str> = desktop.split(':').collect();
        let listed = |k: &str| {
            keys.get(k)
                .map(|v| v.split(';').any(|d| names.contains(&d)))
        };
        if listed("OnlyShowIn") == Some(false) || listed("NotShowIn") == Some(true) {
            return None;
        }
    }
    if let Some(try_exec) = keys.get("TryExec")
        && find_program(try_exec).is_none()
    {
        return None;
    }
    let exec = keys.get("Exec")?;
    let name = keys.get("Name")?.to_string();

    let mut classes = Vec::new();
    if let Some(c) = keys.get("StartupWMClass") {
        classes.push(c.to_lowercase());
    }
    if let Some(program) = exec_program(exec) {
        classes.push(program.to_lowercase());
    }
    let stem = id.trim_end_matches(".desktop").to_lowercase();
    if let Some(last) = stem.rsplit('.').next() {
        classes.push(last.to_owned());
    }
    classes.push(stem);
    classes.push(name.to_lowercase());
    let mut unique = HashSet::new();
    classes.retain(|c| !c.is_empty() && unique.insert(c.clone()));

    Some(App {
        entry: AppEntry {
            id: id.to_owned(),
            name,
            comment: keys
                .get("Comment")
                .or(keys.get("GenericName"))
                .unwrap_or(&"")
                .to_string(),
            window_classes: classes,
        },
        path: path.to_path_buf(),
        icon: keys.get("Icon").map(|s| s.to_string()),
    })
}

/// The program an Exec line runs, without its directory and past an `env VAR=x` prefix.
fn exec_program(exec: &str) -> Option<String> {
    let mut words = exec.split_whitespace().map(|w| w.trim_matches('"'));
    let mut word = words.next()?;
    if Path::new(word).file_name().is_some_and(|n| n == "env") {
        word = words.find(|w| !w.contains('=') && !w.starts_with('-'))?;
    }
    Path::new(word)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

fn find_program(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|c| c.is_file())
}

/// Starts the application in its own systemd scope, so restarting the agent's service
/// does not take the application down with it.
pub fn launch(app: &App) -> Result<()> {
    let path = app.path.to_string_lossy().into_owned();
    let mut cmd = if find_program("systemd-run").is_some() {
        let mut c = Command::new("systemd-run");
        c.args(["--user", "--scope", "--collect", "--quiet", "gio", "launch"])
            .arg(&path);
        c
    } else {
        let mut c = Command::new("gio");
        c.arg("launch").arg(&path);
        c
    };
    // The application inherits these; a pipe would keep us waiting until it exits.
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("running gio launch")?;
    if !status.success() {
        bail!("launching {} failed ({status})", app.entry.name);
    }
    Ok(())
}

/// The app's icon as a square PNG, from the user's icon theme; None if none is found.
pub fn icon_png(app: &App) -> Option<Vec<u8>> {
    let name = app.icon.as_deref()?;
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Vec<u8>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().unwrap().get(name) {
        return hit.clone();
    }
    let png = find_icon(name).and_then(|p| match render(&p) {
        Ok(png) => Some(png),
        Err(e) => {
            tracing::debug!(icon = %p.display(), "icon not usable: {e:#}");
            None
        }
    });
    cache.lock().unwrap().insert(name.to_owned(), png.clone());
    png
}

fn find_icon(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    static THEMES: OnceLock<Vec<HashMap<String, Vec<PathBuf>>>> = OnceLock::new();
    let themes = THEMES.get_or_init(|| theme_chain().iter().map(|d| index_icons(d)).collect());
    themes
        .iter()
        .find_map(|index| index.get(name).and_then(|paths| best_icon(paths)))
}

/// Directories to search, best first: the configured theme, the themes it inherits,
/// hicolor, then the flat pixmaps directory.
fn theme_chain() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let roots: Vec<PathBuf> = home
        .iter()
        .flat_map(|h| [h.join(".local/share/icons"), h.join(".icons")])
        .chain([
            PathBuf::from("/usr/local/share/icons"),
            PathBuf::from("/usr/share/icons"),
        ])
        .collect();
    let locate = |theme: &str| -> Vec<PathBuf> {
        roots
            .iter()
            .map(|r| r.join(theme))
            .filter(|d| d.is_dir())
            .collect()
    };

    let mut queue = vec![current_theme().unwrap_or_else(|| "hicolor".into())];
    let mut done = HashSet::new();
    let mut dirs = Vec::new();
    while let Some(theme) = queue.pop() {
        if !done.insert(theme.clone()) {
            continue;
        }
        for dir in locate(&theme) {
            if let Ok(index) = std::fs::read_to_string(dir.join("index.theme"))
                && let Some(line) = index.lines().find(|l| l.starts_with("Inherits="))
            {
                // Inherited themes are searched in order, so push them reversed.
                let parents: Vec<String> = line["Inherits=".len()..]
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .collect();
                queue.extend(parents.into_iter().rev());
            }
            dirs.push(dir);
        }
    }
    if !done.contains("hicolor") {
        dirs.extend(locate("hicolor"));
    }
    dirs.push(PathBuf::from("/usr/share/pixmaps"));
    dirs
}

fn current_theme() -> Option<String> {
    let out = Command::new("xfconf-query")
        .args(["-c", "xsettings", "-p", "/Net/IconThemeName"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .or_else(|| {
            Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", "icon-theme"])
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
        })?;
    let name = String::from_utf8_lossy(&out.stdout)
        .trim()
        .trim_matches('\'')
        .to_owned();
    (!name.is_empty()).then_some(name)
}

/// Every PNG and SVG under `dir`, keyed by file name without extension.
fn index_icons(dir: &Path) -> HashMap<String, Vec<PathBuf>> {
    let mut index: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
            if (ext == "png" || ext == "svg")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
            {
                index.entry(stem.to_owned()).or_default().push(p);
            }
        }
    }
    index
}

/// Prefers a PNG near the target size, then a scalable SVG, then the largest PNG.
fn best_icon(paths: &[PathBuf]) -> Option<PathBuf> {
    let size_of = |p: &Path| -> Option<u32> {
        p.components().rev().skip(1).find_map(|c| {
            let s = c.as_os_str().to_str()?;
            let first = s.split(['x', '@']).next()?;
            first.parse().ok()
        })
    };
    let png = |p: &&PathBuf| p.extension().is_some_and(|x| x == "png");
    let near = paths
        .iter()
        .filter(png)
        .filter_map(|p| size_of(p).map(|s| (s, p)))
        .filter(|(s, _)| *s >= 64)
        .min_by_key(|(s, _)| s.abs_diff(ICON_SIZE))
        .map(|(_, p)| p);
    near.or_else(|| {
        paths
            .iter()
            .find(|p| p.extension().is_some_and(|x| x == "svg"))
    })
    .or_else(|| {
        paths
            .iter()
            .filter(png)
            .max_by_key(|p| size_of(p).unwrap_or(0))
    })
    .cloned()
}

fn render(path: &Path) -> Result<Vec<u8>> {
    use resvg::tiny_skia::{Pixmap, PixmapPaint, Transform};
    let data = std::fs::read(path)?;
    let mut out = Pixmap::new(ICON_SIZE, ICON_SIZE).context("allocating icon")?;
    if path.extension().is_some_and(|x| x == "svg") {
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default())?;
        let size = tree.size();
        let scale = ICON_SIZE as f32 / size.width().max(size.height());
        let dx = (ICON_SIZE as f32 - size.width() * scale) / 2.0;
        let dy = (ICON_SIZE as f32 - size.height() * scale) / 2.0;
        resvg::render(
            &tree,
            Transform::from_scale(scale, scale).post_translate(dx, dy),
            &mut out.as_mut(),
        );
    } else {
        let src = Pixmap::decode_png(&data)?;
        let scale = ICON_SIZE as f32 / src.width().max(src.height()) as f32;
        let dx = (ICON_SIZE as f32 - src.width() as f32 * scale) / 2.0;
        let dy = (ICON_SIZE as f32 - src.height() as f32 * scale) / 2.0;
        let paint = PixmapPaint {
            quality: resvg::tiny_skia::FilterQuality::Bicubic,
            ..Default::default()
        };
        out.draw_pixmap(
            0,
            0,
            src.as_ref(),
            &paint,
            Transform::from_scale(scale, scale).post_translate(dx, dy),
            None,
        );
    }
    Ok(out.encode_png()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUSEPAD: &str = "[Desktop Entry]\nName=Mousepad\nComment=Simple text editor\n\
        Exec=mousepad %U\nIcon=org.xfce.mousepad\nType=Application\nStartupWMClass=Mousepad\n\
        [Desktop Action new]\nName=New Window\nExec=mousepad --new\n";

    #[test]
    fn parses_a_graphical_entry() {
        let app = parse(
            "org.xfce.mousepad.desktop",
            Path::new("/x"),
            MOUSEPAD,
            Some("XFCE"),
        )
        .unwrap();
        assert_eq!(app.entry.name, "Mousepad");
        assert_eq!(app.entry.comment, "Simple text editor");
        assert_eq!(app.icon.as_deref(), Some("org.xfce.mousepad"));
        assert_eq!(app.entry.window_classes, ["mousepad", "org.xfce.mousepad"]);
    }

    #[test]
    fn skips_terminal_hidden_and_other_desktops() {
        let p = Path::new("/x");
        let term = "[Desktop Entry]\nName=nmap\nExec=nmap\nType=Application\nTerminal=true\n";
        assert!(parse("nmap.desktop", p, term, None).is_none());
        let hidden = "[Desktop Entry]\nName=a\nExec=a\nType=Application\nNoDisplay=true\n";
        assert!(parse("a.desktop", p, hidden, None).is_none());
        let gnome = "[Desktop Entry]\nName=b\nExec=b\nType=Application\nOnlyShowIn=GNOME;\n";
        assert!(parse("b.desktop", p, gnome, Some("XFCE")).is_none());
        assert!(parse("b.desktop", p, gnome, Some("GNOME")).is_some());
    }

    #[test]
    fn exec_program_skips_env_and_paths() {
        assert_eq!(exec_program("/usr/bin/code --new").as_deref(), Some("code"));
        assert_eq!(
            exec_program("env GDK_BACKEND=x11 firefox-esr %u").as_deref(),
            Some("firefox-esr")
        );
    }

    #[test]
    fn best_icon_prefers_png_near_target() {
        let paths: Vec<PathBuf> = [
            "/i/hicolor/16x16/apps/a.png",
            "/i/hicolor/scalable/apps/a.svg",
            "/i/hicolor/128x128/apps/a.png",
            "/i/hicolor/256x256/apps/a.png",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(
            best_icon(&paths).unwrap(),
            PathBuf::from("/i/hicolor/128x128/apps/a.png")
        );
        let svg_only = [PathBuf::from("/i/t/apps/scalable/a.svg")];
        assert_eq!(best_icon(&svg_only).unwrap(), svg_only[0]);
    }
}
