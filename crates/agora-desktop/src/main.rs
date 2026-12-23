//! Agora Desktop: Agora on your computer. A client of an Agora server: the models, the
//! conversations and the rules live there; this app adds what only a program on the computer
//! can do for a model: code in dev containers, a browser, local connectors.

// Release builds are GUI programs on Windows, without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod account;
mod app;
mod bridge_log;
mod chat;
mod chat_list;
mod icons;
mod markdown;
mod panels;
#[cfg(test)]
mod screenshots;
mod server_form;
mod theme;

use std::fs::{self, File};
use std::sync::Mutex;

use agora_core::config::Paths;
use tracing::{error, info, warn};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

fn main() -> anyhow::Result<()> {
    let paths = Paths::detect();
    if let Err(e) = &paths {
        eprintln!("agora-desktop: no settings folder ({e:#}); nothing will be remembered");
    }
    let paths = paths.ok();
    init_logging(paths.as_ref());
    install_panic_hook(paths.as_ref());
    info!(version = env!("CARGO_PKG_VERSION"), "starting Agora Desktop");
    // wgpu first; OpenGL where no Vulkan, DirectX or Metal adapter can draw the window
    let result = run(eframe::Renderer::Wgpu, paths.clone()).or_else(|e| {
        warn!("wgpu renderer failed ({e}), falling back to OpenGL");
        run(eframe::Renderer::Glow, paths.clone())
    });
    if let Err(e) = &result {
        let text = format!("Agora Desktop could not open its window: neither Vulkan/DirectX/Metal nor OpenGL works here ({e}).");
        error!("{text}");
        let _ = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("Agora Desktop")
            .set_description(&text)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
    result.map_err(|e| anyhow::anyhow!("{e}"))
}

fn run(renderer: eframe::Renderer, paths: Option<Paths>) -> eframe::Result {
    let options = eframe::NativeOptions {
        renderer,
        viewport: egui::ViewportBuilder::default()
            .with_title("Agora")
            .with_app_id("agora-desktop")
            .with_inner_size([1320.0, 860.0])
            .with_min_inner_size([760.0, 480.0])
            .with_icon(icon()),
        persistence_path: paths.as_ref().map(|p| p.data_dir.join("window.ron")),
        event_loop_builder: x11_on_wslg(),
        ..Default::default()
    };
    eframe::run_native("agora-desktop", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, paths)))))
}

/// The window's (and taskbar's) icon: Agora's logo, as the web app's favicon. On Windows the
/// program file carries it too (build.rs embeds assets/icon.ico).
fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("assets/icon.png is a PNG")
}

/// Under WSLg the window opens through X11 (Xwayland). WSLg's compositor,
/// Weston 9, keeps a pointer into a client's shm pool and crashes in
/// pixman when the client grows that pool, as winit's cursor theme does for
/// each new cursor shape (microsoft/wslg#1386); Xwayland never grows one
/// (#88). `AGORA_WAYLAND=1` keeps Wayland.
#[cfg(target_os = "linux")]
fn x11_on_wslg() -> Option<eframe::EventLoopBuilderHook> {
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    if !use_x11(&kernel, |name| std::env::var_os(name).is_some_and(|v| !v.is_empty())) {
        return None;
    }
    info!("WSLg: opening the window through X11 (AGORA_WAYLAND=1 keeps Wayland)");
    Some(Box::new(|builder| {
        use winit::platform::x11::EventLoopBuilderExtX11;
        builder.with_x11();
    }))
}

#[cfg(not(target_os = "linux"))]
fn x11_on_wslg() -> Option<eframe::EventLoopBuilderHook> {
    None
}

/// On WSL (its kernel's release names Microsoft) with both Wayland and X11
/// there, unless `AGORA_WAYLAND` is set.
#[cfg(target_os = "linux")]
fn use_x11(kernel: &str, set: impl Fn(&str) -> bool) -> bool {
    kernel.to_ascii_lowercase().contains("microsoft") && set("WAYLAND_DISPLAY") && set("DISPLAY") && !set("AGORA_WAYLAND")
}

/// Logs to stderr and to `<data dir>/logs/agora-desktop.log`. `RUST_LOG` overrides the filter.
fn init_logging(paths: Option<&Paths>) {
    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,wgpu=warn,naga=warn,eframe=warn"));
    let file = paths.and_then(|p| {
        let dir = p.log_dir();
        fs::create_dir_all(&dir).ok()?;
        File::create(dir.join("agora-desktop.log")).ok()
    });
    let file_layer = file.map(|f| fmt::layer().with_ansi(false).with_writer(Mutex::new(f)).with_filter(filter()));
    tracing_subscriber::registry().with(fmt::layer().with_writer(std::io::stderr).with_filter(filter())).with(file_layer).init();
}

/// Logs panics and writes a crash report next to the log file.
fn install_panic_hook(paths: Option<&Paths>) {
    let crash_dir = paths.map(Paths::log_dir);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        error!("panic: {panic}\n{backtrace}");
        if let Some(dir) = &crash_dir {
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let _ = fs::write(dir.join(format!("crash-{stamp}.txt")), format!("{panic}\n\n{backtrace}"));
        }
        default_hook(panic);
    }));
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_icon_decodes() {
        let icon = super::icon();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
