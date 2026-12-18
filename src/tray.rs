use crate::state::{AppSnapshot, OverallStatus, TunnelPhase};
use crate::updater::UpdateStatus;
use anyhow::{Context, Result};
use std::collections::HashMap;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const ICON_SIZE: u32 = 32;
const MENU_ID_SHOW: &str = "show_window";
const MENU_ID_RECONNECT_ALL: &str = "reconnect_all";
const MENU_ID_CHECK_UPDATES: &str = "check_updates";
const MENU_ID_INSTALL_UPDATE: &str = "install_update";
const MENU_ID_QUIT: &str = "quit";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    ToggleTunnel(String),
    OpenUrl(String),
    CopyUrl(String),
    ReconnectAll,
    CheckForUpdates,
    InstallUpdate,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
struct TunnelMenu {
    id: String,
    label: String,
    public_url: String,
    enabled: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct TrayMenu {
    status: OverallStatus,
    tooltip: String,
    summary: String,
    update_status: UpdateStatus,
    tunnels: Vec<TunnelMenu>,
}

impl TrayMenu {
    fn from_snapshot(snapshot: &AppSnapshot) -> Self {
        let (overall, connected, enabled) = snapshot.status();
        let summary = match overall {
            OverallStatus::Connected | OverallStatus::Partial => {
                format!("{connected}/{enabled} connected")
            }
            OverallStatus::Connecting => format!("connecting ({connected}/{enabled})"),
            OverallStatus::Error => format!("error ({connected}/{enabled})"),
            OverallStatus::Idle if enabled == 0 => "idle".into(),
            OverallStatus::Idle => format!("waiting ({enabled} watching)"),
        };
        let tunnels = snapshot
            .config
            .tunnels
            .iter()
            .map(|t| {
                let marker = match snapshot.runtimes.get(&t.id).map(|rt| &rt.phase) {
                    _ if !t.enabled => "○",
                    Some(TunnelPhase::Connected) => "●",
                    Some(TunnelPhase::Connecting | TunnelPhase::Reconnecting { .. }) => "◐",
                    Some(TunnelPhase::Error(_)) => "✕",
                    _ => "○",
                };
                let sub = t.subdomain.trim();
                let label = if sub.is_empty() {
                    format!("{marker} {}", t.name)
                } else {
                    format!("{marker} {} ({sub})", t.name)
                };
                TunnelMenu {
                    id: t.id.clone(),
                    label,
                    public_url: t.public_url(),
                    enabled: t.enabled,
                }
            })
            .collect();
        Self {
            status: overall,
            tooltip: overall.tooltip(connected, enabled),
            summary: format!("sish-client · {summary}"),
            update_status: snapshot.update_status.clone(),
            tunnels,
        }
    }
}

pub struct TrayController {
    tray: TrayIcon,
    actions: HashMap<String, TrayAction>,
    current: TrayMenu,
}

impl TrayController {
    pub fn new(
        snapshot: &AppSnapshot,
        tx: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> Result<Self> {
        let current = TrayMenu::from_snapshot(snapshot);
        let (menu, actions) = build_menu(&current)?;
        let builder = TrayIconBuilder::new()
            .with_tooltip(&current.tooltip)
            .with_icon(status_icon(current.status)?)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"));

        // tray-icon locks in its global callback on the very first native event.
        let id = builder.id().clone();
        let clicks = tx.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if event.id() == &id
                && matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    }
                )
            {
                let _ = clicks.send(MENU_ID_SHOW.to_owned());
            }
        }));
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event| {
            let _ = tx.send(event.id.0);
        })));
        let tray = builder
            .build()
            .context("failed to build system tray icon")?;
        Ok(Self {
            tray,
            actions,
            current,
        })
    }

    pub fn sync(&mut self, snapshot: &AppSnapshot) -> Result<()> {
        let mut next = TrayMenu::from_snapshot(snapshot);
        if next == self.current {
            return Ok(());
        }
        let (menu, actions) = build_menu(&next)?;
        self.tray.set_menu(Some(Box::new(menu)));
        self.actions = actions;
        // A shell error must not leave the menu stale. Retry failed updates on the next snapshot.
        if next.status != self.current.status
            && let Err(err) =
                status_icon(next.status).and_then(|icon| Ok(self.tray.set_icon(Some(icon))?))
        {
            tracing::warn!("Failed to update tray icon: {err:#}");
            next.status = self.current.status;
        }
        if next.tooltip != self.current.tooltip
            && let Err(err) = self.tray.set_tooltip(Some(&next.tooltip))
        {
            tracing::warn!("Failed to update tooltip: {err}");
            next.tooltip = self.current.tooltip.clone();
        }
        self.current = next;
        Ok(())
    }

    pub fn action(&self, id: &str) -> Option<TrayAction> {
        self.actions.get(id).cloned()
    }
}

fn escape_menu_text(text: &str) -> String {
    text.replace('&', "&&")
}

fn build_menu(snapshot: &TrayMenu) -> Result<(Menu, HashMap<String, TrayAction>)> {
    let menu = Menu::new();
    let mut actions = HashMap::new();

    let summary_item = MenuItem::new(escape_menu_text(&snapshot.summary), false, None);
    menu.append(&summary_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    if snapshot.tunnels.is_empty() {
        let empty_item = MenuItem::new("No tunnels configured", false, None);
        menu.append(&empty_item)?;
    } else {
        for tunnel in &snapshot.tunnels {
            let public_url = tunnel.public_url.clone();
            let toggle_id = format!("toggle:{}", tunnel.id);
            let open_id = format!("open:{}", tunnel.id);
            let copy_id = format!("copy:{}", tunnel.id);

            let enabled_item =
                CheckMenuItem::with_id(&toggle_id, "Enabled", true, tunnel.enabled, None);
            let open_item = MenuItem::with_id(
                &open_id,
                format!("Open {}", escape_menu_text(&public_url)),
                true,
                None,
            );
            let copy_item = MenuItem::with_id(&copy_id, "Copy URL", true, None);

            actions.insert(toggle_id, TrayAction::ToggleTunnel(tunnel.id.clone()));
            actions.insert(open_id, TrayAction::OpenUrl(public_url.clone()));
            actions.insert(copy_id, TrayAction::CopyUrl(public_url));

            let submenu = Submenu::with_items(
                escape_menu_text(&tunnel.label),
                true,
                &[&enabled_item, &open_item, &copy_item],
            )?;
            menu.append(&submenu)?;
        }
    }

    menu.append(&PredefinedMenuItem::separator())?;

    let show_item = MenuItem::with_id(MENU_ID_SHOW, "Open sish-client", true, None);
    let reconnect_item = MenuItem::with_id(MENU_ID_RECONNECT_ALL, "Reconnect All", true, None);
    actions.insert(MENU_ID_SHOW.to_string(), TrayAction::ShowWindow);
    actions.insert(MENU_ID_RECONNECT_ALL.to_string(), TrayAction::ReconnectAll);
    menu.append(&show_item)?;
    menu.append(&reconnect_item)?;

    match &snapshot.update_status {
        UpdateStatus::Available(upd) => {
            let item = MenuItem::with_id(
                MENU_ID_INSTALL_UPDATE,
                format!("Install Update (v{})", upd.version),
                true,
                None,
            );
            actions.insert(
                MENU_ID_INSTALL_UPDATE.to_string(),
                TrayAction::InstallUpdate,
            );
            menu.append(&item)?;
        }
        UpdateStatus::Disabled(reason) => {
            let item = MenuItem::new(format!("Updates: {reason}"), false, None);
            menu.append(&item)?;
        }
        UpdateStatus::Checking => {
            let item = MenuItem::new("Checking for updates...", false, None);
            menu.append(&item)?;
        }
        UpdateStatus::Downloading(ver) => {
            let item = MenuItem::new(format!("Downloading v{ver}..."), false, None);
            menu.append(&item)?;
        }
        UpdateStatus::Idle
        | UpdateStatus::UpToDate
        | UpdateStatus::SparkleManaged
        | UpdateStatus::Error(_) => {
            let item = MenuItem::with_id(MENU_ID_CHECK_UPDATES, "Check for Updates...", true, None);
            actions.insert(
                MENU_ID_CHECK_UPDATES.to_string(),
                TrayAction::CheckForUpdates,
            );
            menu.append(&item)?;
        }
    }

    menu.append(&PredefinedMenuItem::separator())?;

    let quit_item = MenuItem::with_id(MENU_ID_QUIT, "Quit", true, None);
    actions.insert(MENU_ID_QUIT.to_string(), TrayAction::Quit);
    menu.append(&quit_item)?;

    Ok((menu, actions))
}

/// Generates a crisp 32×32 antialiased RGBA tray icon reflecting the overall tunnel status.
pub fn status_icon(status: OverallStatus) -> Result<Icon> {
    let rgba = render_status_rgba(status);
    #[cfg(target_os = "macos")]
    let icon = Icon::from_rgba_with_scale(rgba, ICON_SIZE, ICON_SIZE, 2.0)
        .context("failed to construct macOS tray icon from RGBA")?;
    #[cfg(not(target_os = "macos"))]
    let icon = Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE)
        .context("failed to construct tray icon from RGBA")?;
    Ok(icon)
}

fn status_dot_rgb(status: OverallStatus) -> [f32; 3] {
    match status {
        OverallStatus::Connected => [0x22 as f32, 0xC5 as f32, 0x5E as f32],
        OverallStatus::Partial => [0xF5 as f32, 0x9E as f32, 0x0B as f32],
        OverallStatus::Connecting => [0xF5 as f32, 0x9E as f32, 0x0B as f32],
        OverallStatus::Idle => [0x94 as f32, 0xA3 as f32, 0xB8 as f32],
        OverallStatus::Error => [0xEF as f32, 0x44 as f32, 0x44 as f32],
    }
}

fn render_status_rgba(status: OverallStatus) -> Vec<u8> {
    const SUBSAMPLES: usize = 4;
    const INV_SUBSAMPLES: f32 = 1.0 / (SUBSAMPLES as f32);
    const SAMPLE_WEIGHT: f32 = 1.0 / ((SUBSAMPLES * SUBSAMPLES) as f32);

    let dot_rgb = status_dot_rgb(status);
    let mut buf = vec![0u8; (ICON_SIZE * ICON_SIZE * 4) as usize];

    for py in 0..ICON_SIZE {
        for px in 0..ICON_SIZE {
            // Accumulate premultiplied RGBA across 4×4 supersamples.
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;

            for sy in 0..SUBSAMPLES {
                let y = py as f32 + (sy as f32 + 0.5) * INV_SUBSAMPLES;
                for sx in 0..SUBSAMPLES {
                    let x = px as f32 + (sx as f32 + 0.5) * INV_SUBSAMPLES;
                    let [r, g, b, a] = sample_icon_pixel(x, y, dot_rgb);
                    acc_r += r * a * SAMPLE_WEIGHT;
                    acc_g += g * a * SAMPLE_WEIGHT;
                    acc_b += b * a * SAMPLE_WEIGHT;
                    acc_a += a * SAMPLE_WEIGHT;
                }
            }

            let idx = ((py * ICON_SIZE + px) * 4) as usize;
            if acc_a > 1e-4 {
                buf[idx] = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                buf[idx + 1] = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                buf[idx + 2] = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                buf[idx + 3] = (acc_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    buf
}

#[inline]
fn sample_icon_pixel(x: f32, y: f32, dot_rgb: [f32; 3]) -> [f32; 4] {
    // Bottom-right status dot (rendered on top with dark slate cutout ring).
    let dot_dist = dist_circle(x, y, 24.5, 24.5);
    if dot_dist <= 4.5 {
        return [dot_rgb[0], dot_rgb[1], dot_rgb[2], 1.0];
    }
    if dot_dist <= 6.2 {
        return [15.0, 23.0, 42.0, 1.0]; // #0F172A cutout ring
    }

    // Rounded dark-slate square badge.
    let badge_sd = sdf_rounded_rect(x - 15.0, y - 15.0, 13.0, 13.0, 6.2);
    if badge_sd > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // Crisp white opposing reverse-tunnel arrows (⇄) in the center.
    let glyph_sd = sdf_tunnel_arrows(x, y);
    if glyph_sd <= 0.0 {
        return [248.0, 250.0, 252.0, 1.0]; // #F8FAFC
    }

    // Subtle 1px slate border around the badge perimeter for legibility on dark & light bars.
    if badge_sd >= -1.1 {
        return [71.0, 85.0, 105.0, 1.0]; // #475569
    }

    // Dark-slate vertical gradient fill (#243247 -> #141C2B).
    let t = ((y - 2.0) / 26.0).clamp(0.0, 1.0);
    let r = 36.0 + (20.0 - 36.0) * t;
    let g = 50.0 + (28.0 - 50.0) * t;
    let b = 71.0 + (43.0 - 71.0) * t;
    [r, g, b, 1.0]
}

#[inline]
fn dist_circle(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    let dx = x - cx;
    let dy = y - cy;
    (dx * dx + dy * dy).sqrt()
}

#[inline]
fn sdf_rounded_rect(px: f32, py: f32, hx: f32, hy: f32, radius: f32) -> f32 {
    let qx = px.abs() - (hx - radius);
    let qy = py.abs() - (hy - radius);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - radius
}

#[inline]
fn dist_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

#[inline]
fn sdf_tunnel_arrows(x: f32, y: f32) -> f32 {
    const STROKE_R: f32 = 1.2;

    // Upper right-pointing arrow (→)
    let top_shaft = dist_segment(x, y, 7.5, 10.8, 19.8, 10.8);
    let top_wing_u = dist_segment(x, y, 16.4, 7.4, 20.5, 10.8);
    let top_wing_d = dist_segment(x, y, 16.4, 14.2, 20.5, 10.8);

    // Lower left-pointing arrow (←)
    let bot_shaft = dist_segment(x, y, 9.2, 18.8, 19.8, 18.8);
    let bot_wing_u = dist_segment(x, y, 12.6, 15.4, 8.5, 18.8);
    let bot_wing_d = dist_segment(x, y, 12.6, 22.2, 8.5, 18.8);

    top_shaft
        .min(top_wing_u)
        .min(top_wing_d)
        .min(bot_shaft)
        .min(bot_wing_u)
        .min(bot_wing_d)
        - STROKE_R
}

/// Hides the macOS Dock icon by switching `NSApplicationActivationPolicy` to `Accessory`
/// (menubar-only agent). No-op on other platforms.
#[cfg(target_os = "macos")]
pub fn hide_macos_dock_icon() {
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    #[allow(deprecated)]
    use objc2_foundation::MainThreadMarker;

    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    } else {
        tracing::warn!("hide_macos_dock_icon called off the main thread");
    }
}

/// Hides the macOS Dock icon. No-op on non-macOS platforms.
#[cfg(not(target_os = "macos"))]
pub fn hide_macos_dock_icon() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::state::TunnelRuntime;

    #[test]
    fn tray_menu_ignores_traffic_but_tracks_status_and_updates() {
        let mut config = AppConfig::default();
        config.tunnels[0].enabled = true;
        let id = config.tunnels[0].id.clone();
        let mut snap = AppSnapshot {
            config,
            runtimes: HashMap::from([(id.clone(), TunnelRuntime::new(true))]),
            logs: Vec::new(),
            update_status: UpdateStatus::Idle,
            quit_requested: false,
        };
        let initial = TrayMenu::from_snapshot(&snap);
        snap.runtimes.get_mut(&id).unwrap().bytes_in = 123;
        assert_eq!(TrayMenu::from_snapshot(&snap), initial);
        snap.runtimes.get_mut(&id).unwrap().phase = TunnelPhase::Connected;
        let connected = TrayMenu::from_snapshot(&snap);
        assert_ne!(connected, initial);
        assert_eq!(connected.summary, "sish-client · 1/1 connected");
        snap.update_status = UpdateStatus::Checking;
        assert_ne!(TrayMenu::from_snapshot(&snap), connected);
    }
}
