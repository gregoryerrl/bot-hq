//! Capture the bot-hq main window to a PNG for the `webview_screenshot`
//! MCP tool (agent-triggered "eyes on the UI").
//!
//! # Platform support
//!
//! This shipped in 1.0.0 as a macOS-only implementation with no `cfg` gate at
//! all — `/usr/sbin/screencapture` hardcoded, called unconditionally from
//! `signaling/jsonrpc.rs`. On Linux and Windows the tool therefore failed at
//! RUNTIME ("screencapture spawn"), which no build could catch, and its error
//! text then told the user to open a macOS Settings pane that does not exist on
//! their OS. Found on Fedora 2026-08-25 by an agent trying to screenshot a
//! rendering bug on the user's own machine.
//!
//! Now: macOS asks WebKit for the picture; Linux runs the first available of
//! ImageMagick `import` on the window's own X11 id / Spectacle / grim /
//! `import` on the root window / gnome-screenshot; Windows says so plainly
//! instead of pretending.
//!
//! # What a picture can hold
//!
//! **macOS: the page and nothing else** (feedback #178). WebKit's
//! `takeSnapshot` draws the webview itself, after the page's pending changes,
//! so no other program's window can be in the file, the window is not raised,
//! and macOS asks for no Screen Recording permission. It is current while the
//! window is covered, hidden or minimised too (measured December 25, 2026,
//! each state for a few seconds). What it does NOT hold is what WebKit does
//! not draw: the title bar, native menus, dialogs and pop-up lists. And a page
//! that is not in view gets no animation frames and no resize notices, so a
//! part laid out by those can stand as it last did: the answer says how the
//! window stood ([`Seen`]).
//!
//! **Linux: what is on the screen, except on X11 with ImageMagick**, where
//! `import -window <id>` names the window. Without a compositor X11 keeps no
//! copy of a covered window, so even that can show what covers it. Every other
//! backend captures whatever pixels are AT the coordinates, or the active
//! window: if another window overlaps bot-hq and the best-effort raise did not
//! take, the capture is of that window, at exactly the right size.
//! [`plausible_capture`] catches wrong GEOMETRY there and never wrong CONTENT.
//!
//! The PNG lands under `<data_dir>/.local/screenshots/<ts>.png`; the caller
//! reads the file back as an image.

use anyhow::Context;
use chrono::Utc;
use std::path::{Path, PathBuf};
use tauri::Manager;

/// The window rectangle in LOGICAL screen coordinates, which is what every
/// capture backend here takes.
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Region {
    pub x: i64,
    pub y: i64,
    pub w: u64,
    pub h: u64,
}

/// A resolved capture invocation: program plus argv.
// Built only by the Linux capture path; kept un-gated, with the two helpers
// below, so their tests run on every platform.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Capture {
    pub program: String,
    pub args: Vec<String>,
    /// True when the backend applies the RECTANGLE it was given (`grim -g`,
    /// `import -crop`), false when it returns whatever window is active
    /// (`spectacle -a`, `gnome-screenshot -w`). This changes how the result is
    /// size-checked — see [`plausible_capture`] — and nothing more. It does
    /// NOT mean the pixels are ours: `import -window root -crop` grabs the
    /// composited desktop and cuts our rectangle out of it, so an overlapping
    /// window lands in the crop at exactly the requested size.
    pub geometry: bool,
}

impl Capture {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn new(program: &str, args: &[String], geometry: bool) -> Self {
        Self {
            program: program.to_string(),
            args: args.to_vec(),
            geometry,
        }
    }
}

/// How bot-hq's window stood when its picture was taken.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    InView,
    /// Nothing of it is on the screen, though it is neither minimised nor
    /// hidden: another window covers it, or it is on another Space.
    Covered,
    Minimised,
    Hidden,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Seen {
    /// AppKit's three answers. A minimised window is not visible either, and
    /// neither has any part on the screen, so the narrower word comes first.
    fn of(minimised: bool, visible: bool, any_on_screen: bool) -> Self {
        match (minimised, visible, any_on_screen) {
            (true, _, _) => Seen::Minimised,
            (_, false, _) => Seen::Hidden,
            (_, _, false) => Seen::Covered,
            _ => Seen::InView,
        }
    }

    /// The `window` field of the tool's answer.
    pub(crate) fn told(self) -> &'static str {
        match self {
            Seen::InView => "in view",
            Seen::Covered => "covered or on another Space: the page is current, but a part of it that lays itself out on animation frames or on a resize can stand as it last did in view",
            Seen::Minimised => "minimised: the page is current, but a part of it that lays itself out on animation frames or on a resize can stand as it last did in view",
            Seen::Hidden => "hidden: the page is current, but a part of it that lays itself out on animation frames or on a resize can stand as it last did in view",
        }
    }
}

/// A picture of the main window, and how the window stood where that is known.
pub(crate) struct Captured {
    pub path: PathBuf,
    pub seen: Option<Seen>,
    pub cut_bottom: u32,
}

/// Capture the main bot-hq window to a PNG under `<data_dir>/.local/screenshots/`.
/// Used by the `webview_screenshot` MCP tool (agent-triggered) — returns the
/// path; the agent reads the PNG back as an image. Blocks: not for the main
/// thread, which has to answer it.
pub(crate) fn capture_main_window(
    app_handle: &tauri::AppHandle,
    data_dir: &Path,
    page: Option<(u32, u32)>,
) -> anyhow::Result<Captured> {
    let window = app_handle
        .get_webview_window("main")
        .context("main window not found")?;

    let dir = crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).screenshots_dir;
    std::fs::create_dir_all(&dir).context("mkdir screenshots dir")?;

    let ts = Utc::now().format("%Y%m%dT%H%M%S%3f").to_string();
    let path = dir.join(format!("{ts}.png"));
    #[cfg(target_os = "macos")]
    let (seen, cut_bottom) = capture_window(&window, &path, page)?;
    #[cfg(not(target_os = "macos"))]
    let (seen, cut_bottom) = {
        let _ = page;
        (capture_window(&window, &path)?, 0)
    };
    Ok(Captured { path, seen, cut_bottom })
}

// ---------------------------------------------------------------- macOS ----

/// How long WebKit has to answer. It took 0 to 3 ms when measured.
#[cfg(target_os = "macos")]
const SNAPSHOT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// WebKit's picture as it arrives on the main thread.
#[cfg(target_os = "macos")]
struct Drawn {
    tiff: Vec<u8>,
    /// The webview's size in device pixels.
    expected: (u32, u32),
    seen: Seen,
}

#[cfg(target_os = "macos")]
fn capture_window(
    window: &tauri::WebviewWindow, path: &Path, page: Option<(u32, u32)>,
) -> anyhow::Result<(Option<Seen>, u32)> {
    let (tx, rx) = std::sync::mpsc::channel::<anyhow::Result<Drawn>>();
    window
        .with_webview(move |webview| {
            // SAFETY: tauri runs this on the main thread, with the live
            // WKWebView of this window.
            unsafe { ask_webkit(webview.inner().cast(), tx) }
        })
        .context("asking the main thread for the picture")?;
    let drawn = match rx.recv_timeout(SNAPSHOT_WAIT) {
        Ok(drawn) => drawn?,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            anyhow::bail!("WebKit did not draw the page within {} s: no picture was taken", SNAPSHOT_WAIT.as_secs())
        }
        Err(_) => anyhow::bail!("WebKit let go of the request without an answer: no picture was taken"),
    };
    let (png, cut_bottom) = checked_page(png_of(&drawn.tiff)?, drawn.expected, page)?;
    std::fs::write(path, &png).with_context(|| format!("writing {}", path.display()))?;
    Ok((Some(drawn.seen), cut_bottom))
}

/// Ask for the page as it stands after its pending changes; the answer comes
/// on the main thread, through `tx`.
///
/// # Safety
/// `webview` is null or a live `WKWebView`.
#[cfg(target_os = "macos")]
unsafe fn ask_webkit(
    webview: *mut objc2_web_kit::WKWebView,
    tx: std::sync::mpsc::Sender<anyhow::Result<Drawn>>,
) {
    use objc2_app_kit::{NSImage, NSWindowOcclusionState};
    use objc2_foundation::NSError;
    use objc2_web_kit::WKSnapshotConfiguration;

    let (Some(mtm), Some(view)) = (objc2::MainThreadMarker::new(), webview.as_ref()) else {
        let _ = tx.send(Err(anyhow::anyhow!("the webview is not there to draw")));
        return;
    };
    let Some(window) = view.window() else {
        let _ = tx.send(Err(anyhow::anyhow!("the webview has no window")));
        return;
    };
    let seen = Seen::of(
        window.isMiniaturized(),
        window.isVisible(),
        window.occlusionState().contains(NSWindowOcclusionState::Visible),
    );
    let (size, scale) = (view.bounds().size, window.backingScaleFactor());
    let expected = ((size.width * scale).round() as u32, (size.height * scale).round() as u32);

    let config = WKSnapshotConfiguration::new(mtm);
    // WebKit's default, said because the picture's truth rests on it.
    config.setAfterScreenUpdates(true);
    let answer = block2::RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        let drawn = match (image.as_ref().and_then(|i| i.TIFFRepresentation()), error.as_ref()) {
            (Some(tiff), None) => Ok(Drawn { tiff: tiff.to_vec(), expected, seen }),
            (_, Some(e)) => Err(anyhow::anyhow!("WebKit could not draw the page: {}", e.localizedDescription())),
            (None, None) => Err(anyhow::anyhow!("WebKit answered with no picture")),
        };
        let _ = tx.send(drawn);
    });
    view.takeSnapshotWithConfiguration_completionHandler(Some(&config), &answer);
}

#[cfg(target_os = "macos")]
fn png_of(tiff: &[u8]) -> anyhow::Result<Vec<u8>> {
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
    use objc2_foundation::{NSData, NSDictionary};
    objc2::rc::autoreleasepool(|_| {
        let bitmap = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(tiff))
            .context("WebKit's picture could not be read")?;
        // SAFETY: the dictionary is empty, so no property has a wrong type.
        let png = unsafe {
            bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
        };
        Ok(png.context("the picture could not be written as a PNG")?.to_vec())
    })
}

/// The context is sampled just before capture. A missing or implausible
/// measurement is never a reason to discard the WebKit picture.
pub(crate) fn page_pixels(viewport: &serde_json::Value) -> Option<(u32, u32)> {
    let scale = viewport["scale"].as_f64()?;
    if !scale.is_finite() || scale <= 0.0 { return None; }
    let pixels = |key: &str| {
        let n = (viewport[key].as_f64()? * scale).round();
        (1.0..=f64::from(u32::MAX)).contains(&n).then_some(n as u32)
    };
    Some((pixels("width")?, pixels("height")?))
}

#[cfg(any(target_os = "macos", test))]
fn extra_rows((width, height): (u32, u32), page: Option<(u32, u32)>) -> u32 {
    match page {
        Some((w, h)) if w == width && h > 0 && height.saturating_sub(h) <= 200 => height.saturating_sub(h),
        _ => 0,
    }
}

/// Preserve the original in memory until the replacement PNG is complete.
#[cfg(any(target_os = "macos", test))]
fn checked_page(png: Vec<u8>, expected: (u32, u32), page: Option<(u32, u32)>) -> anyhow::Result<(Vec<u8>, u32)> {
    whole_page(&png, expected)?;
    let cut = extra_rows(expected, page);
    if cut > 0 {
        if let Ok(shorter) = top_rows(&png, expected.1 - cut) {
            return Ok((shorter, cut));
        }
    }
    Ok((png, 0))
}

#[cfg(any(target_os = "macos", test))]
fn top_rows(png: &[u8], height: u32) -> anyhow::Result<Vec<u8>> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info()?;
    let mut info = reader.info().clone();
    anyhow::ensure!(!info.interlaced && info.animation_control.is_none(), "expected a still bitmap");
    let size = reader.output_buffer_size().context("picture size overflow")?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(size)?;
    pixels.resize(size, 0);
    let frame = reader.next_frame(&mut pixels)?;
    reader.finish()?;
    let end = frame.line_size.checked_mul(height as usize).context("row size overflow")?;
    // A resize can put real page content in the apparent excess. Compare
    // complete pixels, including alpha, against one colour for the whole band.
    // Leave packed and palette images alone.
    let sample_bytes = match frame.bit_depth {
        png::BitDepth::Eight => 1,
        png::BitDepth::Sixteen => 2,
        _ => anyhow::bail!("packed screenshot"),
    };
    anyhow::ensure!(frame.color_type != png::ColorType::Indexed, "indexed screenshot");
    let pixel_bytes = frame.color_type.samples() * sample_bytes;
    let band = pixels.get(end..frame.buffer_size()).context("incomplete bottom band")?;
    let first = band.get(..pixel_bytes).context("empty bottom band")?;
    anyhow::ensure!(band.chunks(pixel_bytes).all(|pixel| pixel == first), "bottom band contains detail");
    info.height = height;
    let mut cropped = Vec::new();
    let mut writer = png::Encoder::with_info(&mut cropped, info)?.write_header()?;
    writer.write_image_data(pixels.get(..end).context("incomplete rows")?)?;
    writer.finish()?;
    Ok(cropped)
}

/// The picture is the whole page or it is refused: its size is the webview's
/// own in device pixels, exactly.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn whole_page(png: &[u8], expected: (u32, u32)) -> anyhow::Result<()> {
    let got = png_dimensions(png).context("the picture is not a PNG")?;
    anyhow::ensure!(
        got == expected && got.0 > 0 && got.1 > 0,
        "WebKit's picture is {}x{} pixels and bot-hq's page {}x{}: it is not the whole page, so it was not kept",
        got.0,
        got.1,
        expected.0,
        expected.1
    );
    Ok(())
}

// ------------------------------------------------------ Linux and Windows ----

#[cfg(not(target_os = "macos"))]
fn capture_window(window: &tauri::WebviewWindow, path: &Path) -> anyhow::Result<Option<Seen>> {
    // Every backend but `import` on the window's id captures whatever pixels
    // are at the given screen coordinates (or whatever window is ACTIVE, for
    // Spectacle), and without a compositor that one does too. Raise the window
    // first so we capture its actual contents instead of whatever covers it.
    // Brief sleep lets the compositor redraw. The focus RESULT is kept, not
    // discarded: the Spectacle backend captures the ACTIVE window, so a
    // refused focus request is the leading explanation when the capture turns
    // out not to be ours. Compositors routinely refuse focus-stealing — native
    // Wayland almost always.
    let focus = window.set_focus();
    std::thread::sleep(std::time::Duration::from_millis(150));

    let pos = window.outer_position().context("outer_position")?;
    let size = window.outer_size().context("outer_size")?;
    let scale = window.scale_factor().context("scale_factor")?;

    let region = Region {
        x: (pos.x as f64 / scale).round() as i64,
        y: (pos.y as f64 / scale).round() as i64,
        w: (size.width as f64 / scale).round() as u64,
        h: (size.height as f64 / scale).round() as u64,
    };
    // Physical size too: a capture is in device pixels, `region` is logical.
    let physical = (size.width, size.height);
    run_capture(region, physical, focus.is_ok(), x11_id(window), path)?;
    Ok(None)
}

/// The window's own X11 id; `None` under Wayland, which gives none.
#[cfg(target_os = "linux")]
fn x11_id(window: &tauri::WebviewWindow) -> Option<u64> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(handle) => Some(handle.window),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get().into()),
        _ => None,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn x11_id(_window: &tauri::WebviewWindow) -> Option<u64> {
    None
}

// ---------------------------------------------------------------- Linux ----

/// The backends, in preference order, as (program, argv builder).
///
/// Spectacle first: it is KDE's own and works on both X11 and Wayland, where
/// `import` is X11-only and `grim` is wlroots-only. `gnome-screenshot` last —
/// it is deprecated upstream but still present on older GNOME installs.
///
/// Before all of them, on X11, ImageMagick on the window's own id: the one
/// form that names bot-hq's window (feedback #178).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn linux_captures(
    available: impl Fn(&str) -> bool,
    region: Region,
    window: Option<u64>,
    path: &Path,
) -> Vec<Capture> {
    // Cloned per candidate: every backend now lands in the list rather than
    // returning early, so a single moved String no longer works.
    let out = path.display().to_string();
    let Region { x, y, w, h } = region;
    let mut all = Vec::new();

    if let (Some(id), true) = (window, available("import")) {
        // Held to the window's size like a rectangle: never larger than it.
        all.push(Capture::new("import", &["-window".into(), format!("{id:#x}"), out.clone()], true));
    }
    if available("spectacle") {
        // -b background (no GUI), -n no notification, -a active window.
        all.push(Capture::new(
            "spectacle",
            &["-b".into(), "-n".into(), "-a".into(), "-o".into(), out.clone()],
            false,
        ));
    }
    if available("grim") {
        all.push(Capture::new(
            "grim",
            &["-g".into(), format!("{x},{y} {w}x{h}"), out.clone()],
            true,
        ));
    }
    if available("import") {
        // ImageMagick: grab the root window, then crop to ours. `+repage`
        // drops the crop offset so the PNG is a plain w×h image.
        //
        // MEASURED LIMIT (Fedora 44 / KDE Wayland, ImageMagick 7.1.2): this
        // ROOT-window form fails here — `import: missing an image filename`,
        // no file written — with a real filename supplied. It is not name
        // resolution: passing the numeric root id from `xdpyinfo` (0x400)
        // fails identically, while `-window <ordinary window id>` on the same
        // binary succeeds. So root capture specifically does not work here and
        // the error text is misleading; WHY is not established, and guessing
        // (XWayland, portals) would just be reading a mechanism off an error
        // message that does not mention one.
        //
        // Kept because the root grab is correct on a real X11 session, ordered
        // after Spectacle, and the fall-through means its failure no longer
        // ends the attempt. The window-id form above comes first where there
        // is an id.
        all.push(Capture::new(
            "import",
            &[
                "-window".into(),
                "root".into(),
                "-crop".into(),
                format!("{w}x{h}+{x}+{y}"),
                "+repage".into(),
                out.clone(),
            ],
            true,
        ));
    }
    if available("gnome-screenshot") {
        all.push(Capture::new(
            "gnome-screenshot",
            &["-w".into(), "-f".into(), out],
            false,
        ));
    }
    all
}

#[cfg(target_os = "linux")]
fn on_path(program: &str) -> bool {
    // `which` without the shell: walk PATH ourselves so a scrubbed or unusual
    // environment does not change the answer.
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(program);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn run_capture(
    region: Region,
    physical: (u32, u32),
    focused: bool,
    window: Option<u64>,
    path: &Path,
) -> anyhow::Result<()> {
    let candidates = linux_captures(on_path, region, window, path);
    if candidates.is_empty() {
        anyhow::bail!(
            "no screenshot backend found. Install one of: spectacle (KDE), grim \
             (wlroots/Sway), ImageMagick (`import`), or gnome-screenshot."
        );
    }
    // Try each in turn rather than only the first. A backend can be PRESENT
    // and inapplicable — measured here: ImageMagick's root grab fails under
    // XWayland while Spectacle succeeds on the same host — so "found on PATH"
    // is not "will work", and stopping at the first would surface an error
    // when a working backend was installed all along.
    let mut failures = Vec::new();
    for capture in &candidates {
        match try_capture(capture, region, physical, focused, path) {
            Ok(()) => return Ok(()),
            Err(e) => failures.push(format!("{}: {e}", capture.program)),
        }
    }
    anyhow::bail!("every screenshot backend failed —\n  {}", failures.join("\n  "))
}

#[cfg(target_os = "linux")]
fn try_capture(
    capture: &Capture,
    region: Region,
    physical: (u32, u32),
    focused: bool,
    path: &Path,
) -> anyhow::Result<()> {
    // Start from no file. Every candidate writes to the SAME path, and a
    // backend can exit nonzero having written a partial one (a portal denial
    // mid-write) or exit ZERO having written nothing — `import` does exactly
    // that here. Without this, the next backend's `len() > 0` and size checks
    // would read the PREVIOUS backend's leftover bytes and report success,
    // attributing one backend's image to another.
    let _ = std::fs::remove_file(path);

    let mut cmd = crate::process::command(&capture.program);
    cmd.args(&capture.args);
    // Under an AppImage launch the payload's library paths would follow the
    // backend into its own process. Measured on Fedora: Spectacle dies on
    // LD_LIBRARY_PATH — `liblzma.so.5: version XZ_5.4 not found (required by
    // libKF6Archive.so.6)` and `libgnutls.so.30: version GNUTLS_3_7_7 not
    // found` — NOT on QT_PLUGIN_PATH, which is harmless to it. Two more host
    // libraries the payload shadows. See `appimage_env`.
    crate::appimage_env::scrub_std(&mut cmd);

    let output = cmd
        .output()
        .with_context(|| format!("{} spawn", capture.program))?;

    if !output.status.success() {
        anyhow::bail!(
            "{} failed: {}",
            capture.program,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    // Spectacle and gnome-screenshot capture the ACTIVE WINDOW rather than a
    // rectangle, and report success even when they wrote nothing (no active
    // window, portal denied) — or, worse, when they wrote SOMEBODY ELSE's
    // window because the compositor refused our focus request. A non-empty
    // file rules out the first failure and not the second, and the second is
    // the dangerous one: the consumer is an agent, which cannot tell it is
    // looking at the wrong application and will report on it confidently.
    let bytes = std::fs::read(path).unwrap_or_default();
    if bytes.is_empty() {
        anyhow::bail!(
            "{} reported success but wrote no image to {}",
            capture.program,
            path.display()
        );
    }
    let Some(got) = png_dimensions(&bytes) else {
        anyhow::bail!("{} wrote a file that is not a PNG", capture.program);
    };
    if !plausible_capture(got, region, physical, capture.geometry) {
        let _ = std::fs::remove_file(path);
        anyhow::bail!(
            "{} captured a {}x{} image, but the bot-hq window is {}x{} logical \
             ({}x{} physical) — this is very likely a DIFFERENT window. \
             {}Raise bot-hq to the front and try again.",
            capture.program,
            got.0,
            got.1,
            region.w,
            region.h,
            physical.0,
            physical.1,
            if capture.geometry {
                "A geometry backend returned a LARGER image than the window, \
                 which usually means the window moved mid-capture. "
            } else if focused {
                ""
            } else {
                "The focus request was refused by the compositor, which is the \
                 usual cause. "
            }
        );
    }
    Ok(())
}

/// Width and height from a PNG's IHDR chunk — fixed offsets, no dependency.
///
/// IHDR is mandated to be the FIRST chunk, so width and height always live at
/// bytes 16..24: 8-byte signature, 4-byte length, 4-byte type, then two
/// big-endian u32s.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w, h))
}

/// Could an image of size `got` plausibly BE the bot-hq window?
///
/// Two modes, because the backends differ in kind. A geometry backend
/// (`geometry`) is held to the rectangle it was given — never larger, and
/// smaller only because the compositor clipped it at a screen edge. An
/// active-window backend cannot be held to anything, and gets the loose band
/// below.
///
/// Deliberately loose for the latter, because such a capture is not pixel-exact: window
/// decorations and compositor shadows add to an active-window grab, and a
/// geometry-based backend on a HiDPI screen returns device pixels where
/// `region` is logical. So the test is proportional, not exact — both
/// dimensions within [0.75, 1.5] of either the logical or the physical size,
/// AND an aspect ratio within 25%.
///
/// In the loose mode this cannot prove identity, and its reach is narrower
/// than it looks: measured on a 1920x1080 screen with a 1920x1006 window, a
/// FULL-SCREEN grab passes every test (ratios 1.00 and 1.07, aspect within
/// 7%). A maximized window is nearly the shape of the screen, so the guard is
/// weakest exactly where the app is most often run. What it reliably catches
/// is a small or dialog-shaped wrong window. Stated here and in
/// `docs/FEDORA-LINUX-COMPAT.md` rather than pretended away.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn plausible_capture(
    got: (u32, u32),
    region: Region,
    physical: (u32, u32),
    geometry: bool,
) -> bool {
    let logical = (region.w as u32, region.h as u32);
    if geometry {
        // `grim -g` and `import -crop` apply our rectangle to the whole
        // screen, so they get the GEOMETRY right by construction — but not the
        // CONTENT: whatever is stacked on top of bot-hq is what lies at those
        // coordinates, and it arrives at exactly the requested size. Occlusion
        // is mitigated only by the best-effort raise above, on every backend.
        // What this check covers is wrong geometry, never wrong content.
        //
        // They may legitimately return LESS than asked for: ImageMagick clips rather than erroring when the
        // rectangle runs off an edge (measured: `-crop 50x50+80+0` on a 100x100
        // root yields 20x50), which happens whenever the window is dragged
        // partly off-screen or sits at a negative x on a multi-monitor layout.
        // A clipped capture of the RIGHT window is still useful, so the rule is
        // "never LARGER than requested" rather than "exactly equal" — demanding
        // equality would refuse an ordinary dragged window and blame it on a
        // wrong-window failure that did not happen (finding 2b65c105).
        let within =
            |want: (u32, u32)| got.0 > 0 && got.1 > 0 && got.0 <= want.0 && got.1 <= want.1;
        return within(logical) || within(physical);
    }
    let fits = |want: (u32, u32)| {
        if want.0 == 0 || want.1 == 0 || got.0 == 0 || got.1 == 0 {
            return false;
        }
        let rw = got.0 as f64 / want.0 as f64;
        let rh = got.1 as f64 / want.1 as f64;
        let in_range = |r: f64| (0.75..=1.5).contains(&r);
        if !in_range(rw) || !in_range(rh) {
            return false;
        }
        let got_aspect = got.0 as f64 / got.1 as f64;
        let want_aspect = want.0 as f64 / want.1 as f64;
        (got_aspect - want_aspect).abs() / want_aspect <= 0.25
    };
    fits(logical) || fits(physical)
}

// -------------------------------------------------------------- Windows ----

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn run_capture(
    _region: Region,
    _physical: (u32, u32),
    _focused: bool,
    _window: Option<u64>,
    _path: &Path,
) -> anyhow::Result<()> {
    anyhow::bail!(
        "webview_screenshot is not implemented on this platform \
         ({}). Take the screenshot manually and share the file instead.",
        std::env::consts::OS
    )
}

// The backends are plain data and the checks plain arithmetic: every platform
// compiles and runs them, so a change made on a Mac cannot break them unseen.
#[cfg(test)]
mod tests {
    use super::*;

    const R: Region = Region {
        x: 100,
        y: 50,
        w: 1280,
        h: 800,
    };

    fn args_of(c: &Capture) -> Vec<&str> {
        c.args.iter().map(String::as_str).collect()
    }

    /// The single candidate a one-tool `available` predicate produces.
    fn only(mut v: Vec<Capture>) -> Capture {
        assert_eq!(v.len(), 1, "expected exactly one candidate, got {v:?}");
        v.remove(0)
    }

    #[test]
    fn prefers_spectacle_when_present() {
        let c = only(linux_captures(|p| p == "spectacle", R, None, Path::new("/tmp/s.png")));
        assert_eq!(c.program, "spectacle");
        assert_eq!(args_of(&c), ["-b", "-n", "-a", "-o", "/tmp/s.png"]);
    }

    #[test]
    fn grim_gets_the_wayland_geometry_string() {
        let c = only(linux_captures(|p| p == "grim", R, None, Path::new("/tmp/s.png")));
        assert_eq!(c.program, "grim");
        assert_eq!(args_of(&c), ["-g", "100,50 1280x800", "/tmp/s.png"]);
    }

    #[test]
    fn import_crops_the_root_window_to_ours() {
        let c = only(linux_captures(|p| p == "import", R, None, Path::new("/tmp/s.png")));
        assert_eq!(c.program, "import");
        assert_eq!(
            args_of(&c),
            ["-window", "root", "-crop", "1280x800+100+50", "+repage", "/tmp/s.png"]
        );
    }

    #[test]
    fn falls_through_to_gnome_screenshot_last() {
        let c = only(linux_captures(|p| p == "gnome-screenshot", R, None, Path::new("/tmp/s.png")));
        assert_eq!(c.program, "gnome-screenshot");
        assert_eq!(args_of(&c), ["-w", "-f", "/tmp/s.png"]);
    }

    #[test]
    fn preference_order_holds_when_several_are_present() {
        let names: Vec<String> = linux_captures(|_| true, R, None, Path::new("/tmp/s.png"))
            .into_iter()
            .map(|c| c.program)
            .collect();
        // All four are offered, in order — the runner falls through to the
        // next when one fails, so the list matters, not just its head.
        assert_eq!(names, ["spectacle", "grim", "import", "gnome-screenshot"]);
        let no_spectacle: Vec<String> = linux_captures(|p| p != "spectacle", R, None, Path::new("/tmp/s.png"))
            .into_iter()
            .map(|c| c.program)
            .collect();
        assert_eq!(no_spectacle, ["grim", "import", "gnome-screenshot"]);
    }

    // --- capture validation (the wrong-window failure) --------------------

    const PHYS: (u32, u32) = (1280, 800);

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v
    }

    #[test]
    fn reads_dimensions_from_a_png_header() {
        assert_eq!(png_dimensions(&png(1280, 800)), Some((1280, 800)));
    }

    #[test]
    fn rejects_a_non_png_and_a_truncated_one() {
        assert_eq!(png_dimensions(b"not a png at all really"), None);
        assert_eq!(png_dimensions(&png(1280, 800)[..20]), None);
        assert_eq!(png_dimensions(&[]), None);
    }

    #[test]
    fn an_exact_capture_is_plausible() {
        assert!(plausible_capture((1280, 800), R, PHYS, false));
    }

    #[test]
    fn decorations_and_shadows_stay_plausible() {
        // An active-window grab includes the frame; a little larger is fine.
        assert!(plausible_capture((1310, 840), R, PHYS, false));
    }

    #[test]
    fn a_hidpi_capture_matches_the_physical_size() {
        // region is logical; grim/import return device pixels.
        let logical = Region { x: 0, y: 0, w: 640, h: 400 };
        assert!(plausible_capture((1280, 800), logical, PHYS, false));
    }

    #[test]
    fn a_full_screen_grab_instead_of_the_window_is_rejected() {
        assert!(!plausible_capture((3840, 2160), R, PHYS, false));
    }

    #[test]
    fn a_different_window_of_a_different_shape_is_rejected() {
        // The failure this exists for: focus refused, Spectacle grabs the
        // terminal, the agent analyses the wrong application.
        assert!(!plausible_capture((900, 1600), R, PHYS, false));
    }

    #[test]
    fn a_geometry_backend_is_never_larger_than_requested() {
        // grim -g and import -crop apply our rectangle to the screen, so the
        // SIZE is theirs to get right; a CLIPPED result is ordinary, so
        // smaller is accepted. (Occlusion is a separate problem this check
        // cannot see — see plausible_capture.)
        assert!(plausible_capture((1280, 800), R, PHYS, true));
        // Larger than asked for → the rectangle was not honoured.
        assert!(!plausible_capture((1310, 840), R, PHYS, true));
        // SMALLER is fine: ImageMagick CLIPS a rectangle that runs off an edge,
        // so a window dragged half off-screen yields a short image of the RIGHT
        // window. Refusing it would blame a wrong-window failure that did not
        // happen (reviewer finding 2b65c105).
        assert!(plausible_capture((1279, 800), R, PHYS, true));
        assert!(plausible_capture((640, 200), R, PHYS, true));
        assert!(!plausible_capture((0, 0), R, PHYS, true));
    }

    #[test]
    fn a_geometry_backend_accepts_hidpi_device_pixels() {
        let logical = Region { x: 0, y: 0, w: 640, h: 400 };
        assert!(plausible_capture((1280, 800), logical, PHYS, true));
    }

    #[test]
    fn the_loose_band_admits_a_full_screen_grab_and_we_know_it() {
        // Measured on this host: 1920x1006 window on a 1920x1080 screen. The
        // ratios are 1.00 and 1.07 and the aspect is within 7%, so a
        // full-screen grab PASSES. This test pins the limit as KNOWN rather
        // than letting a future reader assume the guard proves identity.
        let win = Region { x: 0, y: 0, w: 1920, h: 1006 };
        assert!(plausible_capture((1920, 1080), win, (1920, 1006), false));
        // ...and the geometry backends are not fooled by it.
        assert!(!plausible_capture((1920, 1080), win, (1920, 1006), true));
    }

    #[test]
    fn backends_declare_whether_they_apply_our_geometry() {
        let path = Path::new("/tmp/s.png");
        assert!(!only(linux_captures(|p| p == "spectacle", R, None, path)).geometry);
        assert!(only(linux_captures(|p| p == "grim", R, None, path)).geometry);
        assert!(only(linux_captures(|p| p == "import", R, None, path)).geometry);
        assert!(!only(linux_captures(|p| p == "gnome-screenshot", R, None, path)).geometry);
    }

    #[test]
    fn a_zero_dimension_is_never_plausible() {
        assert!(!plausible_capture((0, 800), R, PHYS, false));
        assert!(!plausible_capture((1280, 0), R, PHYS, false));
        assert!(!plausible_capture((0, 0), R, PHYS, true));
    }

    #[test]
    fn none_available_yields_an_empty_list_not_a_panic() {
        assert!(linux_captures(|_| false, R, None, Path::new("/tmp/s.png")).is_empty());
    }
}

/// The picture of bot-hq's own window (feedback #178).
#[cfg(test)]
mod own_window_tests {
    use super::*;

    const R: Region = Region { x: 100, y: 50, w: 1280, h: 800 };

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        v.extend(w.to_be_bytes());
        v.extend(h.to_be_bytes());
        v
    }

    #[test]
    fn on_x11_the_window_is_named_before_any_rectangle() {
        let all = linux_captures(|_| true, R, Some(0x4a0_0007), Path::new("/tmp/s.png"));
        assert_eq!(all[0].program, "import");
        assert_eq!(all[0].args, ["-window", "0x4a00007", "/tmp/s.png"]);
        let rest: Vec<&str> = all[1..].iter().map(|c| c.program.as_str()).collect();
        assert_eq!(rest, ["spectacle", "grim", "import", "gnome-screenshot"], "and the others stay behind it");
        let wayland: Vec<String> = linux_captures(|_| true, R, None, Path::new("/tmp/s.png")).into_iter().map(|c| c.program).collect();
        assert_eq!(wayland, rest, "without an id nothing changes");
    }

    #[test]
    fn only_a_small_extra_band_at_the_measured_width_can_go() {
        let page = page_pixels(&serde_json::json!({"width": 1400, "height": 868.5, "scale": 2}));
        assert_eq!(page, Some((2800, 1737)));
        for (width, height, cut) in [(2800, 1800, 63), (2800, 1937, 200), (2800, 1938, 0),
            (2799, 1800, 0), (2800, 1737, 0), (2800, 1736, 0)] {
            assert_eq!(extra_rows((width, height), page), cut);
        }
        for bad in [serde_json::Value::Null, serde_json::json!({"width":0,"height":10,"scale":2}),
            serde_json::json!({"width":100,"height":10,"scale":-1}), serde_json::json!({"width":100,"height":10})] {
            assert_eq!(page_pixels(&bad), None);
            assert_eq!(extra_rows((200, 100), page_pixels(&bad)), 0);
        }
    }

    #[test]
    fn a_real_png_keeps_the_top_rows_after_the_whole_image_check() {
        let mut source = Vec::new();
        let pixels: Vec<u8> = (0..12).chain([13, 14, 15, 13, 14, 15]).collect();
        {
            let mut encoder = ::png::Encoder::new(&mut source, 2, 3);
            encoder.set_color(::png::ColorType::Rgb);
            encoder.set_depth(::png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&pixels).unwrap();
        }
        let page = Some((2, 2));
        assert!(checked_page(source.clone(), (2, 2), page).is_err());
        assert_eq!(checked_page(source.clone(), (2, 3), None).unwrap(), (source.clone(), 0));
        let damaged = png(2, 3);
        assert_eq!(checked_page(damaged.clone(), (2, 3), page).unwrap(), (damaged, 0));
        let (picture, cut) = checked_page(source, (2, 3), page).unwrap();
        assert_eq!(cut, 1);
        let mut reader = ::png::Decoder::new(std::io::Cursor::new(picture)).read_info().unwrap();
        let mut got = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut got).unwrap();
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(got, pixels[..12]);
    }

    #[test]
    fn a_resize_preserves_any_variation_in_the_proposed_bottom_band() {
        let picture = |pixels: &[u8]| {
            let mut source = Vec::new();
            let mut encoder = ::png::Encoder::new(&mut source, 2, 3);
            encoder.set_color(::png::ColorType::Rgba);
            encoder.set_depth(::png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(pixels).unwrap();
            source
        };
        let check = |original| checked_page(original, (2, 3), Some((2, 1))).unwrap();
        let mut pixels = [10, 20, 30, 255].repeat(6);
        pixels[0] = 80; // content retained above the band
        assert_eq!(check(picture(&pixels)).1, 2);
        for byte in [8, 13, 19, 23] {
            let mut changed = pixels.clone();
            changed[byte] ^= 1;
            let source = picture(&changed);
            assert_eq!(check(source.clone()), (source, 0), "changed byte {byte}");
        }
        // Two individually solid rows are insufficient if their colours differ.
        pixels[16] = 3;
        pixels[20] = 3;
        let source = picture(&pixels);
        assert_eq!(check(source.clone()), (source, 0));
    }

    #[test]
    fn a_picture_that_is_not_the_whole_page_is_refused() {
        assert!(whole_page(&png(2560, 1600), (2560, 1600)).is_ok());
        for got in [(2559, 1600), (2560, 1599), (1280, 800), (0, 0)] {
            let said = whole_page(&png(got.0, got.1), (2560, 1600)).unwrap_err().to_string();
            assert!(said.contains(&format!("{}x{}", got.0, got.1)) && said.contains("2560x1600"), "{said}");
        }
        assert!(whole_page(&png(0, 0), (0, 0)).is_err(), "a page of no size is no picture");
        assert!(whole_page(b"nothing", (1, 1)).is_err());
    }

    #[test]
    fn the_answer_says_how_the_window_stood() {
        for (minimised, visible, on_screen, seen, word) in [
            (false, true, true, Seen::InView, "in view"),
            (false, true, false, Seen::Covered, "covered or on another Space:"),
            (true, false, false, Seen::Minimised, "minimised:"),
            (true, true, false, Seen::Minimised, "minimised:"),
            (false, false, false, Seen::Hidden, "hidden:"),
        ] {
            let got = Seen::of(minimised, visible, on_screen);
            assert_eq!(got, seen);
            assert!(got.told().starts_with(word), "{}", got.told());
        }
    }

    /// Feedback #178: the picture on macOS was a piece of the screen, taken
    /// after bot-hq had been brought to the front.
    #[test]
    fn on_macos_no_piece_of_the_screen_is_taken_and_no_window_is_raised() {
        let source = include_str!("screenshot.rs");
        let from = source.find("-- macOS ----").unwrap();
        let macos = &source[from..from + source[from..].find("\n// -----").unwrap()];
        let code: String = macos.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
        for gone in ["process::command", "screencapture", "set_focus", "orderFront", "activate"] {
            assert!(!code.contains(gone), "{gone}");
        }
        assert!(code.contains("setAfterScreenUpdates(true)"), "drawn after the page's pending changes");
    }

    /// One pixel each of red and blue, as AppKit writes a TIFF, comes back as a
    /// PNG of the same size.
    #[cfg(target_os = "macos")]
    #[test]
    fn webkits_tiff_becomes_a_png_of_its_size() {
        use objc2_app_kit::NSBitmapImageRep;
        use objc2_foundation::NSData;
        // A 2x1 BMP: AppKit reads it, and writes the TIFF WebKit would hand over.
        let mut bmp = b"BM".to_vec();
        bmp.extend([62u8, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 24, 0]);
        bmp.extend([0u8; 24]);
        bmp.extend([0, 0, 255, 255, 0, 0, 0, 0]);
        let tiff = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&bmp)).unwrap().TIFFRepresentation().unwrap().to_vec();
        assert_eq!(png_dimensions(&png_of(&tiff).unwrap()), Some((2, 1)));
        assert!(png_of(b"no picture").is_err());
    }
}
