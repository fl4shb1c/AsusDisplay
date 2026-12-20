#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

mod pages;
mod state;
mod system;
mod theme;
mod ui;
mod worker;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, AppContext, Bounds, Entity, QuitMode, SharedString, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, px, size};

use crate::state::{DaemonState, Page, settings};
use crate::system::{
    gamepad::GamepadManager, hotkeys::HotkeyManager, ipc,
    overlays::{MultiFrameHookManager, TargetModeManager},
    tray::{SystemTrayHandle, TrayAction},
};
use crate::theme::assets;
use crate::ui::shell::MainView;
use crate::worker::WorkerCommand;

struct GuiArgs { start_in_tray: bool, initial_monitor: Option<usize>, initial_page: Option<String> }

impl GuiArgs {
    fn parse() -> Option<Self> {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
            println!(
                "AsusDisplay {}\n\nUsage: asusdisplay-gui [OPTIONS]\n\nOptions:\n  --tray, --minimized     Start hidden in the system tray\n  -m, --monitor <INDEX>   Open on a specific monitor tab (0-based)\n  -p, --page <PAGE>       Open on a specific page (picture, color, gaming, oled-care, spatial, inputs, multiscreen, hotkeys, system, lightbar, proart, zenscreen, profiles, settings)\n  --all-vcp               Also show unsupported settings\n  -V, --version           Print version\n  -h, --help              Print help",
                env!("CARGO_PKG_VERSION")
            );
            return None;
        }
        if args.iter().any(|a| matches!(a.as_str(), "-V" | "--version")) { println!("asusdisplay-gui {}", env!("CARGO_PKG_VERSION")); return None; }
        let val = |s: &str, l: &str| args.iter().skip_while(|a| a.as_str() != s && a.as_str() != l).nth(1).cloned();
        Some(Self {
            start_in_tray: args.iter().any(|a| matches!(a.as_str(), "--tray" | "--minimized" | "--background")),
            initial_monitor: val("-m", "--monitor").and_then(|v| v.parse().ok()),
            initial_page: val("-p", "--page"),
        })
    }
}

pub(crate) fn shutdown_app(daemon: &Entity<DaemonState>, cx: &mut App) {
    let worker = daemon.update(cx, |s, _| { s.stop_background_managers(); s.worker.clone() });
    worker.send(WorkerCommand::Shutdown);
    ipc::cleanup_ipc_file();
    cx.quit();
}

/// Quit from the tray or Settings: asks first when monitor settings have unsaved changes.
/// Returns `true` when the app is shutting down now.
pub(crate) fn request_quit(daemon: &Entity<DaemonState>, cx: &mut App) -> bool {
    if daemon.update(cx, |s, cx| s.request_quit(cx)) { shutdown_app(daemon, cx); return true; }
    if let Some(w) = cx.windows().first().copied() {
        let _ = w.update(cx, |_, w, cx| { w.activate(); cx.activate(true); }); daemon.update(cx, |s, _| s.sync_window_visible(true));
    } else { open_main_window(cx, daemon.clone()); }
    false
}

fn open_main_window(cx: &mut App, daemon: Entity<DaemonState>) -> bool {
    let bounds = Bounds::centered(None, size(px(1060.0), px(740.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some(SharedString::from("AsusDisplay")), appears_transparent: true, traffic_light_position: None }),
        window_decorations: Some(WindowDecorations::Client), app_id: Some("asusdisplay".into()),
        icon: Some(Arc::new(assets::app_icon(128))), window_min_size: Some(size(px(820.0), px(540.0))), ..Default::default()
    };
    let d_sync = daemon.clone();
    match cx.open_window(options, |w, cx| cx.new(|cx| MainView::new(daemon, w, cx))) {
        Ok(win) => {
            d_sync.update(cx, |s, _| s.sync_window_visible(true));
            let _ = win.update(cx, |_, w, cx| {
                let d_close = d_sync.clone();
                w.on_window_should_close(cx, move |_, cx| { d_close.update(cx, |s, _| s.sync_window_visible(false)); true });
            });
            cx.activate(true);
            true
        }
        Err(err) => {
            eprintln!("asusdisplay-gui: failed to open window: {err:#}");
            #[cfg(target_os = "linux")]
            eprintln!("hint: check Vulkan/OpenGL drivers. On Wayland try 'WAYLAND_DISPLAY= asusdisplay-gui', or in a VM 'ZED_ALLOW_EMULATED_GPU=1'.");
            false
        }
    }
}

fn main() {
    let Some(cli) = GuiArgs::parse() else { return };
    if ipc::try_activate_existing(cli.initial_monitor, cli.initial_page.as_deref(), !cli.start_in_tray) { return; }

    let initial_settings = settings::load();
    theme::set_active_theme(initial_settings.theme, asusdisplay::ProductLine::Unknown);
    let (worker_handle, worker_rx) = worker::spawn_worker(&initial_settings);
    let (tray_tx, tray_rx) = async_channel::unbounded::<TrayAction>();
    let tray_handle = SystemTrayHandle::spawn(tray_tx.clone());
    let hotkeys_cfg = asusdisplay::hotkeys_config::load_config(initial_settings.hotkeys_enabled);
    let (hotkey_mgr, gamepad_mgr) = (HotkeyManager::new(hotkeys_cfg.clone(), tray_tx.clone()), GamepadManager::new(hotkeys_cfg.gamepad_osd_enabled, tray_tx.clone()));
    let (target_mode_mgr, multiframe_mgr) = (TargetModeManager::new(), MultiFrameHookManager::new(asusdisplay::multiframe::load_config()));
    ipc::spawn_ipc_listener(tray_tx, worker_handle.clone());

    let (initial_page, startup_failed) = (cli.initial_page.as_deref().and_then(Page::parse), Arc::new(AtomicBool::new(false)));
    let failed_inner = Arc::clone(&startup_failed);

    gpui_platform::application().with_quit_mode(QuitMode::Explicit).run(move |cx: &mut App| {
        let daemon = cx.new(|cx| DaemonState::new(
            worker_handle, tray_handle, hotkey_mgr, hotkeys_cfg, gamepad_mgr, target_mode_mgr, multiframe_mgr,
            initial_settings, !cli.start_in_tray, cli.initial_monitor, initial_page, cx,
        ));
        if !cli.start_in_tray && !open_main_window(cx, daemon.clone()) { failed_inner.store(true, Ordering::Release); shutdown_app(&daemon, cx); return; }

        let wd = daemon.clone();
        cx.spawn(async move |cx: &mut gpui::AsyncApp| {
            while let Ok(first) = worker_rx.recv().await {
                let mut batch = vec![first];
                while let Ok(ev) = worker_rx.try_recv() { batch.push(ev); }
                cx.update(|cx| wd.update(cx, |s, cx| s.handle_worker_events(batch, cx)));
            }
        }).detach();

        let td = daemon.clone();
        cx.spawn(async move |cx: &mut gpui::AsyncApp| {
            while let Ok(first) = tray_rx.recv().await {
                let mut batch = vec![first];
                while let Ok(act) = tray_rx.try_recv() { batch.push(act); }
                let quit = cx.update(|cx| {
                    for action in batch {
                        match action {
                            TrayAction::ToggleWindow => if let Some(w) = cx.windows().first().copied() {
                                let _ = w.update(cx, |_, w, _| w.remove_window()); td.update(cx, |s, _| s.sync_window_visible(false));
                            } else { open_main_window(cx, td.clone()); },
                            TrayAction::ShowWindow { monitor, page } => {
                                if monitor.is_some() || page.is_some() {
                                    td.update(cx, |s, cx| {
                                        if let Some(i) = monitor { s.handle_tray_action(TrayAction::SelectMonitor(i), cx); }
                                        if let Some(p) = page { s.request_page(&p, cx); }
                                    });
                                }
                                if let Some(w) = cx.windows().first().copied() {
                                    let _ = w.update(cx, |_, w, cx| { w.activate(); cx.activate(true); }); td.update(cx, |s, _| s.sync_window_visible(true));
                                } else { open_main_window(cx, td.clone()); }
                            }
                            TrayAction::Quit => if request_quit(&td, cx) { return true; },
                            other => td.update(cx, |s, cx| s.handle_tray_action(other, cx)),
                        }
                    }
                    false
                });
                if quit { break; }
            }
        }).detach();
    });
    if startup_failed.load(Ordering::Acquire) { std::process::exit(1); }
}
