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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuPhaseKey {
    Disabled,
    WaitingForPort,
    Connecting,
    Connected,
    Error,
}

impl MenuPhaseKey {
    fn from_runtime(phase: Option<&TunnelPhase>, enabled: bool) -> Self {
        if !enabled {
            return Self::Disabled;
        }
        match phase {
            Some(TunnelPhase::Connected) => Self::Connected,
            Some(TunnelPhase::Connecting | TunnelPhase::Reconnecting { .. }) => Self::Connecting,
            Some(TunnelPhase::Error(_)) => Self::Error,
            Some(TunnelPhase::WaitingForPort) => Self::WaitingForPort,
            Some(TunnelPhase::Disabled) | None => Self::Disabled,
        }
    }

    fn marker(self) -> &'static str {
        match self {
            Self::Connected => "●",
            Self::Connecting => "◐",
            Self::Error => "✕",
            Self::WaitingForPort | Self::Disabled => "○",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TunnelMenuFingerprint {
    id: String,
    name: String,
    subdomain: String,
    public_url: String,
    enabled: bool,
    phase: MenuPhaseKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuFingerprint {
    summary: String,
    update_status: UpdateStatus,
    tunnels: Vec<TunnelMenuFingerprint>,
}

impl MenuFingerprint {
    fn from_snapshot(snapshot: &AppSnapshot) -> Self {
        let summary = summary_label(snapshot);
        let tunnels = snapshot
            .config
            .tunnels
            .iter()
            .map(|t| {
                let phase = MenuPhaseKey::from_runtime(
                    snapshot.runtimes.get(&t.id).map(|rt| &rt.phase),
                    t.enabled,
                );
                TunnelMenuFingerprint {
                    id: t.id.clone(),
                    name: t.name.clone(),
                    subdomain: t.subdomain.clone(),
                    public_url: t.public_url(),
                    enabled: t.enabled,
                    phase,
                }
            })
            .collect();
        Self {
            summary,
            update_status: snapshot.update_status.clone(),
            tunnels,
        }
    }
}

pub struct TrayController {
    tray: TrayIcon,
    actions: HashMap<String, TrayAction>,
    last_status: OverallStatus,
    last_tooltip: String,
    last_fingerprint: MenuFingerprint,
}

impl TrayController {
    pub fn new(snapshot: &AppSnapshot) -> Result<Self> {
        let overall = snapshot.overall_status();
        let (connected, enabled) = snapshot.counts();
        let tooltip = overall.tooltip(connected, enabled);
        let icon = status_icon(overall)?;
        let fingerprint = MenuFingerprint::from_snapshot(snapshot);
        let (menu, actions) = build_menu(snapshot)?;

        let tray = TrayIconBuilder::new()
            .with_tooltip(&tooltip)
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .build()
            .context("failed to build system tray icon")?;

        Ok(Self {
            tray,
            actions,
            last_status: overall,
            last_tooltip: tooltip,
            last_fingerprint: fingerprint,
        })
    }

    /// Synchronizes icon, tooltip, and context menu with the latest snapshot,
    /// updating OS resources only when their visible representation changes.
    pub fn sync(&mut self, snapshot: &AppSnapshot) {
        let overall = snapshot.overall_status();
        if overall != self.last_status {
            match status_icon(overall) {
                Ok(icon) => {
                    if let Err(err) = self.tray.set_icon(Some(icon)) {
                        tracing::warn!("failed to update tray icon: {err}");
                    } else {
                        self.last_status = overall;
                    }
                }
                Err(err) => {
                    tracing::warn!("failed to generate tray icon: {err}");
                }
            }
        }

        let (connected, enabled) = snapshot.counts();
        let tooltip = overall.tooltip(connected, enabled);
        if tooltip != self.last_tooltip {
            if let Err(err) = self.tray.set_tooltip(Some(&tooltip)) {
                tracing::warn!("failed to update tray tooltip: {err}");
            } else {
                self.last_tooltip = tooltip;
            }
        }

        let fingerprint = MenuFingerprint::from_snapshot(snapshot);
        if fingerprint != self.last_fingerprint {
            match build_menu(snapshot) {
                Ok((menu, actions)) => {
                    self.tray.set_menu(Some(Box::new(menu)));
                    self.actions = actions;
                    self.last_fingerprint = fingerprint;
                }
                Err(err) => {
                    tracing::warn!("failed to rebuild tray menu: {err}");
                }
            }
        }
    }

    /// Non-blockingly drains pending tray icon and menu events into high-level actions.
    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let mut out = Vec::new();
        let mut pushed_show = false;

        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if event.id() != self.tray.id() {
                continue;
            }
            let should_show = matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            );
            if should_show && !pushed_show {
                out.push(TrayAction::ShowWindow);
                pushed_show = true;
            }
        }

        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some(action) = self.actions.get(&event.id.0) {
                out.push(action.clone());
            }
        }

        out
    }
}

fn summary_label(snapshot: &AppSnapshot) -> String {
    let (connected, enabled) = snapshot.counts();
    match snapshot.overall_status() {
        OverallStatus::Connected | OverallStatus::Partial => {
            format!("sish-client · {connected}/{enabled} connected")
        }
        OverallStatus::Connecting => {
            format!("sish-client · connecting ({connected}/{enabled})")
        }
        OverallStatus::Error => {
            format!("sish-client · error ({connected}/{enabled})")
        }
        OverallStatus::Idle => {
            if enabled == 0 {
                "sish-client · idle".to_string()
            } else {
                format!("sish-client · waiting ({enabled} watching)")
            }
        }
    }
}

fn escape_menu_text(text: &str) -> String {
    text.replace('&', "&&")
}

fn build_menu(snapshot: &AppSnapshot) -> Result<(Menu, HashMap<String, TrayAction>)> {
    let menu = Menu::new();
    let mut actions = HashMap::new();

    let summary_item = MenuItem::new(escape_menu_text(&summary_label(snapshot)), false, None);
    menu.append(&summary_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    if snapshot.config.tunnels.is_empty() {
        let empty_item = MenuItem::new("No tunnels configured", false, None);
        menu.append(&empty_item)?;
    } else {
        for tunnel in &snapshot.config.tunnels {
            let phase = MenuPhaseKey::from_runtime(
                snapshot.runtimes.get(&tunnel.id).map(|rt| &rt.phase),
                tunnel.enabled,
            );
            let marker = phase.marker();
            let sub = tunnel.subdomain.trim();
            let label = if sub.is_empty() {
                format!("{marker} {}", tunnel.name)
            } else {
                format!("{marker} {} ({sub})", tunnel.name)
            };

            let public_url = tunnel.public_url();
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
                escape_menu_text(&label),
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
            actions.insert(MENU_ID_INSTALL_UPDATE.to_string(), TrayAction::InstallUpdate);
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
        UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::SparkleManaged | UpdateStatus::Error(_) => {
            let item = MenuItem::with_id(MENU_ID_CHECK_UPDATES, "Check for Updates...", true, None);
            actions.insert(MENU_ID_CHECK_UPDATES.to_string(), TrayAction::CheckForUpdates);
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
    use crate::config::{AppConfig, TunnelConfig};
    use crate::state::TunnelRuntime;

    fn sample_snapshot() -> AppSnapshot {
        let mut tunnel = TunnelConfig::new_default();
        tunnel.id = "t1".into();
        tunnel.name = "T3 Code".into();
        tunnel.subdomain = "t3-win".into();
        tunnel.enabled = true;

        let mut rt = TunnelRuntime::new(true);
        rt.phase = TunnelPhase::Connected;

        let mut runtimes = HashMap::new();
        runtimes.insert("t1".into(), rt);

        AppSnapshot {
            config: AppConfig {
                tunnels: vec![tunnel],
                ..AppConfig::default()
            },
            runtimes,
            logs: Vec::new(),
            update_status: UpdateStatus::Idle,
            quit_requested: false,
        }
    }

    #[test]
    fn status_icons_generate_valid_32x32_rgba_for_all_variants() {
        let statuses = [
            (OverallStatus::Connected, [0x22u8, 0xC5, 0x5E]),
            (OverallStatus::Partial, [0xF5, 0x9E, 0x0B]),
            (OverallStatus::Connecting, [0xF5, 0x9E, 0x0B]),
            (OverallStatus::Idle, [0x94, 0xA3, 0xB8]),
            (OverallStatus::Error, [0xEF, 0x44, 0x44]),
        ];

        for (status, expected_dot) in statuses {
            let rgba = render_status_rgba(status);
            assert_eq!(rgba.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);

            // Top-left corner (0, 0) should be fully transparent outside the rounded badge.
            assert_eq!(rgba[3], 0, "corner pixel should be transparent for {status:?}");

            // White arrow shaft pixel (13, 10) should be opaque white (#F8FAFC).
            let glyph_idx = ((10 * ICON_SIZE + 13) * 4) as usize;
            assert_eq!(
                &rgba[glyph_idx..glyph_idx + 4],
                &[248, 250, 252, 255],
                "glyph pixel mismatch for {status:?}"
            );

            // Center of the bottom-right status dot (24, 24) should match the status color.
            let dot_idx = ((24 * ICON_SIZE + 24) * 4) as usize;
            assert_eq!(
                &rgba[dot_idx..dot_idx + 4],
                &[expected_dot[0], expected_dot[1], expected_dot[2], 255],
                "status dot pixel mismatch for {status:?}"
            );

            // Ensure tray_icon::Icon accepts the RGBA payload without error.
            let icon = status_icon(status);
            assert!(icon.is_ok(), "status_icon({status:?}) failed: {icon:?}");
        }
    }

    #[test]
    fn menu_fingerprint_detects_relevant_changes_and_ignores_traffic() {
        let mut snap = sample_snapshot();
        let fp_initial = MenuFingerprint::from_snapshot(&snap);

        // Traffic counters and logs should NOT trigger a menu rebuild.
        if let Some(rt) = snap.runtimes.get_mut("t1") {
            rt.bytes_in = 123_456;
            rt.bytes_out = 654_321;
            rt.active_connections = 4;
            rt.total_connections = 99;
        }
        assert_eq!(MenuFingerprint::from_snapshot(&snap), fp_initial);

        // Phase change from Connected -> Error MUST change the fingerprint.
        if let Some(rt) = snap.runtimes.get_mut("t1") {
            rt.phase = TunnelPhase::Error("boom".into());
        }
        let fp_error = MenuFingerprint::from_snapshot(&snap);
        assert_ne!(fp_error, fp_initial);

        // Reconnecting countdown ticks stay in the Connecting phase bucket so the menu does not churn.
        if let Some(rt) = snap.runtimes.get_mut("t1") {
            rt.phase = TunnelPhase::Reconnecting {
                attempt: 1,
                retry_in_secs: 5,
            };
        }
        let fp_reconn_5 = MenuFingerprint::from_snapshot(&snap);
        assert_ne!(fp_reconn_5, fp_error);
        if let Some(rt) = snap.runtimes.get_mut("t1") {
            rt.phase = TunnelPhase::Reconnecting {
                attempt: 1,
                retry_in_secs: 4,
            };
        }
        assert_eq!(MenuFingerprint::from_snapshot(&snap), fp_reconn_5);

        // Renaming a tunnel MUST change the fingerprint.
        snap.config.tunnels[0].name = "T3 Renamed".into();
        let fp_renamed = MenuFingerprint::from_snapshot(&snap);
        assert_ne!(fp_renamed, fp_reconn_5);

        // Toggling enabled flag MUST change the fingerprint.
        snap.config.tunnels[0].enabled = false;
        let fp_disabled = MenuFingerprint::from_snapshot(&snap);
        assert_ne!(fp_disabled, fp_renamed);

        // Adding a tunnel MUST change the fingerprint.
        let mut second = TunnelConfig::new_default();
        second.id = "t2".into();
        second.name = "Dev API".into();
        second.subdomain = "api-win".into();
        snap.config.tunnels.push(second);
        assert_ne!(MenuFingerprint::from_snapshot(&snap), fp_disabled);
    }

    #[test]
    fn summary_label_and_dock_helper_smoke() {
        let mut snap = sample_snapshot();
        assert_eq!(summary_label(&snap), "sish-client · 1/1 connected");

        snap.config.tunnels[0].enabled = false;
        assert_eq!(summary_label(&snap), "sish-client · idle");

        // Ensure cross-platform helper compiles and runs cleanly on non-macOS hosts.
        #[cfg(not(target_os = "macos"))]
        {
            hide_macos_dock_icon();
        }
    }
}
