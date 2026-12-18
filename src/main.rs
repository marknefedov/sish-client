#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod manager;
mod ssh;
mod state;
mod tray;
mod ui;
mod updater;

#[cfg(windows)]
use gpui_kit::{GraphicalEnvironment, WindowingRequest};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::Theme;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, ClipboardItem, QuitMode, TitlebarOptions,
    WindowBounds, WindowOptions, px, size,
};

use crate::config::load_or_create_config;
use crate::manager::RunningManager;
use crate::state::{ManagerCommand, ManagerHandle};
use crate::tray::{TrayAction, TrayController};
use crate::ui::SishAppView;
use crate::updater::{SparkleController, detect_auto_update_disabled};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("sish_client=info")),
        )
        .with_target(false)
        .init();

    let args: Vec<String> = std::env::args().collect();
    let cli_minimized = args.iter().any(|a| a == "--minimized" || a == "-m");

    let (mut cfg, cfg_path) = load_or_create_config();
    let os_autostart = autostart::is_enabled();
    if cfg.auto_launch != os_autostart {
        cfg.auto_launch = os_autostart;
    }

    let start_minimized = cli_minimized || cfg.start_minimized;

    let running_manager = match RunningManager::start(cfg, cfg_path.clone()) {
        Ok(m) => m,
        Err(err) => {
            tracing::error!("Failed to start tunnel manager: {err:#}");
            std::process::exit(1);
        }
    };
    let manager_handle = running_manager.handle.clone();
    let manager_slot = Rc::new(RefCell::new(Some(running_manager)));

    let app = gpui_kit::application();
    // Keep the normal Windows event loop, but attach D3D only when opening a window.
    #[cfg(windows)]
    let app = app.with_windowing(WindowingRequest::Headless);
    app.with_quit_mode(QuitMode::Explicit)
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // Always run as a menubar-only agent on macOS (no Dock icon).
            tray::hide_macos_dock_icon();
            // Follow the OS system light/dark appearance.
            Theme::sync_system_appearance(None, cx);

            // Cleanly shut down the Tokio tunnel engine when quitting.
            let manager_on_quit = manager_slot.clone();
            cx.on_app_quit(move |_cx| {
                let mgr = manager_on_quit.borrow_mut().take();
                async move {
                    if let Some(m) = mgr {
                        m.shutdown();
                    }
                }
            })
            .detach();

            let mut snapshot_rx = manager_handle.snapshot_rx.clone();
            let initial_snapshot = snapshot_rx.borrow_and_update().clone();
            let auto_update_disabled = detect_auto_update_disabled(
                initial_snapshot.config.auto_update,
                cfg_path.parent(),
            )
            .is_some();

            // Initialize Sparkle 2 on macOS when bundled inside sish-client.app.
            let sparkle_controller = if auto_update_disabled {
                None
            } else {
                let ctrl = SparkleController::try_init(true);
                if ctrl.is_some() {
                    manager_handle.send(ManagerCommand::SetSparkleManaged(true));
                }
                ctrl
            };

            let (tx, mut actions) = tokio::sync::mpsc::unbounded_channel();
            let tray_controller = match TrayController::new(&initial_snapshot, tx) {
                Ok(t) => Some(t),
                Err(err) => {
                    tracing::error!("Failed to initialize system tray icon: {err:#}");
                    None
                }
            };

            let has_tray = tray_controller.is_some();

            let slot = Rc::new(Cell::new(WindowState::Closed));
            let closed = slot.clone();
            cx.on_window_closed(move |cx, id| {
                if matches!(closed.get(), WindowState::Open(h) if h.window_id() == id) {
                    closed.set(WindowState::Closed);
                }
                if cx.windows().is_empty() && matches!(closed.get(), WindowState::Closed) {
                    on_last_window(cx, has_tray);
                }
            })
            .detach();

            if !start_minimized || !has_tray {
                show_or_open_window(
                    slot.clone(), manager_handle.clone(), cfg_path.clone(), has_tray, cx,
                );
            }

            let mut last_auto_launch = initial_snapshot.config.auto_launch;
            let handle = manager_handle;
            cx.spawn(async move |cx| {
                let mut tray = tray_controller;
                let sparkle = sparkle_controller;
                loop {
                    let id = tokio::select! {
                        biased;
                        Some(id) = actions.recv(), if has_tray => id,
                        changed = snapshot_rx.changed() => {
                            if changed.is_err() {
                                tracing::error!("Tunnel manager stopped");
                                cx.update(|cx| cx.quit());
                                break;
                            }
                            let snap = snapshot_rx.borrow_and_update().clone();
                            if let Some(t) = tray.as_mut() && let Err(err) = t.sync(&snap) {
                                tracing::warn!("Failed to update tray: {err:#}");
                            }
                            if snap.config.auto_launch != last_auto_launch {
                                last_auto_launch = snap.config.auto_launch;
                                if let Err(err) = autostart::set_enabled(last_auto_launch) {
                                    tracing::warn!("Failed to update OS autostart to {last_auto_launch}: {err:#}");
                                }
                            }
                            if snap.quit_requested {
                                cx.update(|cx| cx.quit());
                                break;
                            }
                            continue;
                        }
                    };
                    let Some(action) = tray.as_ref().and_then(|t| t.action(&id)) else {
                        continue;
                    };
                    let quit = action == TrayAction::Quit;
                    cx.update(|cx| match action {
                        TrayAction::ShowWindow => show_or_open_window(
                            slot.clone(), handle.clone(), cfg_path.clone(), has_tray, cx,
                        ),
                        TrayAction::ToggleTunnel(id) => {
                            let snap = handle.snapshot();
                            if let Some(t) =
                                snap.config.tunnels.iter().find(|t| t.id == id)
                            {
                                handle.send(ManagerCommand::SetTunnelEnabled {
                                    id,
                                    enabled: !t.enabled,
                                });
                            }
                        }
                        TrayAction::OpenUrl(url) => {
                            let _ = open::that(&url);
                        }
                        TrayAction::CopyUrl(url) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(url));
                        }
                        TrayAction::ReconnectAll => {
                            handle.send(ManagerCommand::ReconnectAll);
                        }
                        TrayAction::CheckForUpdates => {
                            if let Some(ref sp) = sparkle {
                                sp.check_for_updates();
                            } else {
                                handle.send(ManagerCommand::CheckForUpdates);
                            }
                        }
                        TrayAction::InstallUpdate => {
                            handle.send(ManagerCommand::InstallUpdate);
                        }
                        TrayAction::Quit => cx.quit(),
                    });
                    if quit {
                        break;
                    }
                }
            })
            .detach();
        });
}

#[derive(Clone, Copy)]
enum WindowState {
    Closed,
    Opening,
    Open(AnyWindowHandle),
}

fn on_last_window(cx: &mut App, has_tray: bool) {
    if !has_tray {
        cx.quit();
        return;
    }
    #[cfg(windows)]
    if cx.graphical_environment().is_some() {
        // GPUI 0.3 on Windows detaches synchronously and returns a ready task.
        let request = cx.request_windowing(WindowingRequest::Headless);
        cx.spawn(async move |_| {
            if let Err(err) = request.await {
                tracing::warn!("Failed to release graphics: {err:#}");
            }
        })
        .detach();
    }
}

fn show_or_open_window(
    slot: Rc<Cell<WindowState>>,
    manager: ManagerHandle,
    config_path: PathBuf,
    has_tray: bool,
    cx: &mut App,
) {
    match slot.get() {
        WindowState::Opening => return,
        WindowState::Open(handle) => {
            if handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                cx.activate(true);
                return;
            }
        }
        WindowState::Closed => {}
    }
    slot.set(WindowState::Opening);
    cx.spawn(async move |cx| {
        let result = async {
            #[cfg(windows)]
            if let Some(request) = cx.update(|cx| {
                cx.graphical_environment().is_none().then(|| {
                    cx.request_windowing(WindowingRequest::Windowed(GraphicalEnvironment::detect()))
                })
            }) {
                request.await?;
            }
            cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(960.0), px(680.0)), cx);
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("sish-client".into()),
                        ..Default::default()
                    }),
                    focus: true,
                    show: true,
                    window_min_size: Some(size(px(720.0), px(480.0))),
                    ..Default::default()
                };

                gpui_kit::open_window(options, cx, move |window, cx| {
                    cx.new(|cx| SishAppView::new(manager, config_path, window, cx))
                })
            })
            .await
        }
        .await;

        cx.update(|cx| {
            match result {
                Ok((handle, _))
                    if cx
                        .windows()
                        .iter()
                        .any(|w| w.window_id() == handle.window_id()) =>
                {
                    slot.set(WindowState::Open(handle));
                    cx.activate(true);
                    return;
                }
                Ok(_) => {} // Closed before the open task completed.
                Err(err) => tracing::error!("Failed to open window: {err:#}"),
            }
            slot.set(WindowState::Closed);
            if cx.windows().is_empty() {
                on_last_window(cx, has_tray);
            }
        });
    })
    .detach();
}
