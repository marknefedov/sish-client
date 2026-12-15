#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod manager;
mod ssh;
mod state;
mod tray;
mod ui;
mod updater;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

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

    gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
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

            let window_slot: Rc<RefCell<Option<AnyWindowHandle>>> = Rc::new(RefCell::new(None));

            // When the main window closes, clear the handle; app stays running in the tray.
            let window_slot_closed = window_slot.clone();
            cx.on_window_closed(move |_cx, closed_id| {
                let mut slot = window_slot_closed.borrow_mut();
                if slot.is_some_and(|h| h.window_id() == closed_id) {
                    *slot = None;
                }
            })
            .detach();

            // Create the OS tray / menubar icon on the main thread.
            let initial_snapshot = manager_handle.snapshot();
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

            let tray_controller = match TrayController::new(&initial_snapshot) {
                Ok(t) => Some(t),
                Err(err) => {
                    tracing::error!("Failed to initialize system tray icon: {err:#}");
                    None
                }
            };

            if !start_minimized || tray_controller.is_none() {
                show_or_open_window(
                    window_slot.clone(),
                    manager_handle.clone(),
                    cfg_path.clone(),
                    cx,
                );
            }

            // Poll tray actions and sync tray icon/menu + OS autostart from manager snapshots.
            let mut snapshot_rx = manager_handle.snapshot_rx.clone();
            let mut last_auto_launch = initial_snapshot.config.auto_launch;
            let handle_for_loop = manager_handle.clone();
            let cfg_path_for_loop = cfg_path.clone();
            let window_slot_for_loop = window_slot.clone();

            cx.spawn(async move |cx| {
                let mut tray = tray_controller;
                let sparkle = sparkle_controller;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;

                    let actions = tray
                        .as_ref()
                        .map(|t| t.poll_actions())
                        .unwrap_or_default();

                    let mut snap_changed = false;
                    let latest_snap = if snapshot_rx.has_changed().unwrap_or(false) {
                        snap_changed = true;
                        Some(snapshot_rx.borrow_and_update().clone())
                    } else {
                        None
                    };

                    if let Some(ref snap) = latest_snap {
                        if let Some(t) = tray.as_mut() {
                            t.sync(snap);
                        }
                        if snap.config.auto_launch != last_auto_launch {
                            last_auto_launch = snap.config.auto_launch;
                            if let Err(err) = autostart::set_enabled(last_auto_launch) {
                                tracing::warn!(
                                    "Failed to update OS autostart to {}: {err:#}",
                                    last_auto_launch
                                );
                            }
                        }
                    }

                    let manager_requested_quit = latest_snap
                        .as_ref()
                        .is_some_and(|s| s.quit_requested);

                    if actions.is_empty() && !snap_changed {
                        continue;
                    }

                    let handle = handle_for_loop.clone();
                    let cfg_path = cfg_path_for_loop.clone();
                    let win_slot = window_slot_for_loop.clone();

                    let mut quit_requested = manager_requested_quit;
                    cx.update(|cx| {
                        if manager_requested_quit {
                            cx.quit();
                            return;
                        }
                        for action in actions {
                            match action {
                                TrayAction::ShowWindow => {
                                    show_or_open_window(
                                        win_slot.clone(),
                                        handle.clone(),
                                        cfg_path.clone(),
                                        cx,
                                    );
                                }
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
                                TrayAction::Quit => {
                                    quit_requested = true;
                                    cx.quit();
                                    return;
                                }
                            }
                        }
                    });

                    if quit_requested {
                        break;
                    }
                }
            })
            .detach();
        });
}

fn show_or_open_window(
    window_slot: Rc<RefCell<Option<AnyWindowHandle>>>,
    manager: ManagerHandle,
    config_path: PathBuf,
    cx: &mut App,
) {
    if let Some(existing) = *window_slot.borrow() {
        let activated = existing
            .update(cx, |_, window, _| {
                window.activate_window();
            })
            .is_ok();
        if activated {
            cx.activate(true);
            return;
        }
        *window_slot.borrow_mut() = None;
    }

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

    let slot_for_task = window_slot.clone();
    let open_task = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| SishAppView::new(manager, config_path, window, cx))
    });

    cx.spawn(async move |cx| {
        if let Ok((handle, _view)) = open_task.await {
            cx.update(|cx| {
                *slot_for_task.borrow_mut() = Some(handle);
                cx.activate(true);
            });
        }
    })
    .detach();
}
