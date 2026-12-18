use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, Theme, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};

#[cfg(target_os = "macos")]
use crate::autostart::{self, ServiceStatus};
use crate::config::{TriggerMode, TunnelConfig};
use crate::state::{
    AppSnapshot, LogEntry, LogLevel, ManagerCommand, ManagerHandle, OverallStatus, TunnelPhase,
    TunnelRuntime, format_bytes,
};
use crate::updater::{CURRENT_VERSION, UpdateStatus};

const COPIED_CONFIG_KEY: &str = "__config_path__";

struct TunnelEditor {
    is_new: bool,
    original_id: String,
    enabled: bool,
    keepalive_max: usize,
    poll_interval_secs: u64,
    stop_after_misses: u32,
    trigger_mode: TriggerMode,
    error: Option<String>,
    name: Entity<InputState>,
    subdomain: Entity<InputState>,
    remote_port: Entity<InputState>,
    local_host: Entity<InputState>,
    local_port: Entity<InputState>,
    sish_host: Entity<InputState>,
    sish_port: Entity<InputState>,
    username: Entity<InputState>,
    private_key_path: Entity<InputState>,
    key_passphrase: Entity<InputState>,
    keepalive_interval_secs: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl TunnelEditor {
    fn from_config(
        cfg: TunnelConfig,
        is_new: bool,
        window: &mut Window,
        cx: &mut Context<SishAppView>,
    ) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. T3 Code")
                .default_value(cfg.name.clone())
        });
        let subdomain = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. t3-win")
                .default_value(cfg.subdomain.clone())
        });
        let remote_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("80")
                .default_value(cfg.remote_port.to_string())
        });
        let local_host = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("127.0.0.1")
                .default_value(cfg.local_host.clone())
        });
        let local_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("3773")
                .default_value(cfg.local_port.to_string())
        });
        let sish_host = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("tunnels.example.com")
                .default_value(cfg.sish_host.clone())
        });
        let sish_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("2222")
                .default_value(cfg.sish_port.to_string())
        });
        let username = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("sish")
                .default_value(cfg.username.clone())
        });
        let private_key_path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("~/.ssh/id_ed25519")
                .default_value(cfg.private_key_path.clone())
        });
        let key_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional passphrase")
                .masked(true)
                .default_value(cfg.key_passphrase.clone().unwrap_or_default())
        });
        let keepalive_interval_secs = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("15")
                .default_value(cfg.keepalive_interval_secs.to_string())
        });

        let mut subscriptions = Vec::new();
        for input in [&subdomain, &sish_host, &remote_port] {
            subscriptions.push(cx.subscribe(
                input,
                |this: &mut SishAppView, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        if let Some(editor) = this.editing.as_mut() {
                            editor.error = None;
                        }
                        cx.notify();
                    }
                },
            ));
        }

        Self {
            is_new,
            original_id: cfg.id,
            enabled: cfg.enabled,
            keepalive_max: cfg.keepalive_max,
            poll_interval_secs: cfg.poll_interval_secs,
            stop_after_misses: cfg.stop_after_misses,
            trigger_mode: cfg.trigger_mode,
            error: None,
            name,
            subdomain,
            remote_port,
            local_host,
            local_port,
            sish_host,
            sish_port,
            username,
            private_key_path,
            key_passphrase,
            keepalive_interval_secs,
            _subscriptions: subscriptions,
        }
    }

    fn apply_preset(&mut self, cfg: TunnelConfig, window: &mut Window, cx: &mut App) {
        self.trigger_mode = cfg.trigger_mode;
        self.keepalive_max = cfg.keepalive_max;
        self.poll_interval_secs = cfg.poll_interval_secs;
        self.stop_after_misses = cfg.stop_after_misses;
        self.error = None;

        self.name
            .update(cx, |s, cx| s.set_value(cfg.name, window, cx));
        self.subdomain
            .update(cx, |s, cx| s.set_value(cfg.subdomain, window, cx));
        self.remote_port.update(cx, |s, cx| {
            s.set_value(cfg.remote_port.to_string(), window, cx)
        });
        self.local_host
            .update(cx, |s, cx| s.set_value(cfg.local_host, window, cx));
        self.local_port.update(cx, |s, cx| {
            s.set_value(cfg.local_port.to_string(), window, cx)
        });
        self.sish_host
            .update(cx, |s, cx| s.set_value(cfg.sish_host, window, cx));
        self.sish_port.update(cx, |s, cx| {
            s.set_value(cfg.sish_port.to_string(), window, cx)
        });
        self.username
            .update(cx, |s, cx| s.set_value(cfg.username, window, cx));
        self.private_key_path
            .update(cx, |s, cx| s.set_value(cfg.private_key_path, window, cx));
        self.key_passphrase.update(cx, |s, cx| {
            s.set_value(cfg.key_passphrase.unwrap_or_default(), window, cx)
        });
        self.keepalive_interval_secs.update(cx, |s, cx| {
            s.set_value(cfg.keepalive_interval_secs.to_string(), window, cx)
        });
    }

    fn preview_url(&self, cx: &App) -> String {
        let host = self.sish_host.read(cx).value().trim().to_string();
        let sub = self.subdomain.read(cx).value().trim().to_string();
        let remote_port = self
            .remote_port
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(80);

        let host_display = if host.is_empty() {
            "<sish-host>"
        } else {
            host.as_str()
        };
        let sub_display = if sub.is_empty() {
            "<subdomain>"
        } else {
            sub.as_str()
        };

        if remote_port == 80 || remote_port == 443 {
            format!("https://{sub_display}.{host_display}")
        } else {
            format!("tcp://{sub_display}.{host_display}:{remote_port}")
        }
    }

    fn build_config(&self, cx: &App) -> Result<TunnelConfig, String> {
        let remote_port: u32 = self
            .remote_port
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "Remote port must be a valid port number".to_string())?;
        if remote_port == 0 {
            return Err("Remote port must be greater than 0".into());
        }

        let local_port: u16 = self
            .local_port
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "Local port must be between 1 and 65535".to_string())?;

        let sish_port: u16 = self
            .sish_port
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "SSH port must be between 1 and 65535".to_string())?;

        let keepalive_interval_secs: u64 = self
            .keepalive_interval_secs
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "Keepalive interval must be a positive number of seconds".to_string())?;
        if keepalive_interval_secs == 0 {
            return Err("Keepalive interval must be at least 1 second".into());
        }

        let passphrase_raw = self.key_passphrase.read(cx).value().to_string();
        let key_passphrase = if passphrase_raw.is_empty() {
            None
        } else {
            Some(passphrase_raw)
        };

        let cfg = TunnelConfig {
            id: self.original_id.clone(),
            name: self.name.read(cx).value().trim().to_string(),
            enabled: self.enabled,
            sish_host: self.sish_host.read(cx).value().trim().to_string(),
            sish_port,
            username: self.username.read(cx).value().trim().to_string(),
            private_key_path: self.private_key_path.read(cx).value().trim().to_string(),
            key_passphrase,
            subdomain: self.subdomain.read(cx).value().trim().to_string(),
            remote_port,
            local_host: self.local_host.read(cx).value().trim().to_string(),
            local_port,
            trigger_mode: self.trigger_mode,
            keepalive_interval_secs,
            keepalive_max: self.keepalive_max,
            poll_interval_secs: self.poll_interval_secs,
            stop_after_misses: self.stop_after_misses,
        };

        cfg.validate()?;
        Ok(cfg)
    }
}

pub struct SishAppView {
    manager: ManagerHandle,
    config_path: PathBuf,
    snapshot: Arc<AppSnapshot>,
    #[cfg(target_os = "macos")]
    login_item: ServiceStatus,
    editing: Option<TunnelEditor>,
    logs_open: bool,
    log_filter_tunnel_id: Option<String>,
    copied_feedback: Option<(String, Instant)>,
    confirm_delete: Option<(String, Instant)>,
    _appearance_sub: Subscription,
    _snapshot_task: Task<()>,
    refresh: Option<(Instant, Task<()>)>,
}

impl SishAppView {
    pub fn new(
        manager: ManagerHandle,
        config_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut snapshot_rx = manager.snapshot_rx.clone();
        let snapshot = snapshot_rx.borrow_and_update().clone();
        Theme::sync_system_appearance(Some(window), cx);
        let appearance_sub = window.observe_window_appearance(|window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        });

        #[cfg(target_os = "macos")]
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.refresh_login_item(cx);
            }
        })
        .detach();

        let snapshot_task = cx.spawn(async move |this, cx| {
            while snapshot_rx.changed().await.is_ok() {
                let snapshot = snapshot_rx.borrow_and_update().clone();
                if this
                    .update(cx, |view, cx| {
                        view.snapshot = snapshot;
                        if let Some(id) = &view.log_filter_tunnel_id
                            && !view.snapshot.config.tunnels.iter().any(|t| &t.id == id)
                        {
                            view.log_filter_tunnel_id = None;
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });

        Self {
            manager,
            config_path,
            snapshot,
            #[cfg(target_os = "macos")]
            login_item: autostart::status(),
            editing: None,
            logs_open: false,
            log_filter_tunnel_id: None,
            copied_feedback: None,
            confirm_delete: None,
            _appearance_sub: appearance_sub,
            _snapshot_task: snapshot_task,
            refresh: None,
        }
    }

    // Only the uptime label and temporary feedback can change without a new snapshot.
    fn schedule_refresh(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        for feedback in [&mut self.copied_feedback, &mut self.confirm_delete] {
            if feedback.as_ref().is_some_and(|(_, until)| *until <= now) {
                *feedback = None;
            }
        }
        let connected = self
            .snapshot
            .runtimes
            .values()
            .any(|rt| rt.connected_since.is_some());
        let next = [
            connected.then(|| now + Duration::from_secs(1)),
            self.copied_feedback.as_ref().map(|(_, until)| *until),
            self.confirm_delete.as_ref().map(|(_, until)| *until),
        ]
        .into_iter()
        .flatten()
        .min();
        let Some(next) = next else {
            self.refresh = None;
            return;
        };
        if self.refresh.as_ref().is_some_and(|(due, _)| *due <= next) {
            return;
        }
        let timer = cx.background_executor().timer(next.duration_since(now));
        self.refresh = Some((
            next,
            cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |view, cx| {
                    view.refresh = None;
                    cx.notify();
                });
            }),
        ));
    }

    fn open_new_editor(
        &mut self,
        mut cfg: TunnelConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cfg.enabled = true;
        self.editing = Some(TunnelEditor::from_config(cfg, true, window, cx));
        cx.notify();
    }

    fn open_edit_editor(&mut self, cfg: TunnelConfig, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = Some(TunnelEditor::from_config(cfg, false, window, cx));
        cx.notify();
    }

    fn save_editor(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editing.as_mut() else {
            return;
        };
        match editor.build_config(cx) {
            Ok(cfg) => {
                self.manager
                    .send(ManagerCommand::UpsertTunnel(Box::new(cfg)));
                self.editing = None;
                cx.notify();
            }
            Err(err) => {
                editor.error = Some(err);
                cx.notify();
            }
        }
    }

    fn copy_with_feedback(&mut self, key: String, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_feedback = Some((key, Instant::now() + Duration::from_secs(2)));
        cx.notify();
    }

    fn is_copied(&self, key: &str) -> bool {
        self.copied_feedback
            .as_ref()
            .is_some_and(|(k, exp)| k == key && Instant::now() < *exp)
    }

    fn is_confirming_delete(&self, id: &str) -> bool {
        self.confirm_delete
            .as_ref()
            .is_some_and(|(k, exp)| k == id && Instant::now() < *exp)
    }

    #[cfg(target_os = "macos")]
    fn refresh_login_item(&mut self, cx: &mut Context<Self>) {
        self.login_item = autostart::status();
        let enabled = self.login_item == ServiceStatus::Enabled;
        if enabled != self.snapshot.config.auto_launch {
            self.manager.send(ManagerCommand::UpdateAppSettings {
                auto_launch: Some(enabled),
                start_minimized: None,
            });
        }
        cx.notify();
    }

    fn render_autostart(&self, cx: &Context<Self>) -> impl IntoElement {
        let switch = Switch::new("autostart-switch")
            .small()
            .label("Autostart")
            .tooltip("Launch sish-client automatically on login");

        #[cfg(target_os = "macos")]
        {
            use gpui_kit::component::{WindowExt as _, notification::Notification};

            if self.login_item == ServiceStatus::RequiresApproval {
                return Button::new("approve-autostart")
                    .small()
                    .secondary()
                    .label("Approve Autostart…")
                    .tooltip("Open Login Items in System Settings to allow sish-client at login")
                    .on_click(|_, _, _| autostart::open_login_items())
                    .into_any_element();
            }
            if self.login_item == ServiceStatus::NotFound {
                return switch
                    .disabled(true)
                    .label("Autostart unavailable")
                    .tooltip("Open the installed sish-client.app to manage login items")
                    .into_any_element();
            }

            switch
                .checked(self.login_item == ServiceStatus::Enabled)
                .on_change(cx.listener(|this, checked: &bool, window, cx| {
                    let result = autostart::set_enabled(*checked);
                    this.refresh_login_item(cx);
                    if let Err(err) = result
                        && this.login_item != ServiceStatus::RequiresApproval
                    {
                        window.push_notification(
                            Notification::error(format!("Could not change Autostart: {err}")),
                            cx,
                        );
                    }
                }))
                .into_any_element()
        }

        #[cfg(not(target_os = "macos"))]
        switch
            .checked(self.snapshot.config.auto_launch)
            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                this.manager.send(ManagerCommand::UpdateAppSettings {
                    auto_launch: Some(*checked),
                    start_minimized: None,
                });
                cx.notify();
            }))
    }

    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (overall, connected, enabled) = self.snapshot.status();

        let (status_dot, status_label) = match overall {
            OverallStatus::Connected => (theme.green, format!("{connected}/{enabled} connected")),
            OverallStatus::Partial => (theme.yellow, format!("{connected}/{enabled} connected")),
            OverallStatus::Connecting => (theme.yellow, "Connecting...".to_string()),
            OverallStatus::Idle => {
                let label = if enabled > 0 {
                    format!("Waiting ({enabled})")
                } else {
                    "Idle".to_string()
                };
                (theme.muted_foreground, label)
            }
            OverallStatus::Error => (theme.red, "Error".to_string()),
        };

        h_flex()
            .w_full()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(theme.title_bar_border)
            .bg(theme.title_bar)
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size_8()
                            .rounded_md()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .child(
                                Icon::new(IconName::Network)
                                    .small()
                                    .text_color(theme.foreground),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child("sish-client"),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_full()
                                            .bg(status_dot.opacity(0.14))
                                            .border_1()
                                            .border_color(status_dot.opacity(0.32))
                                            .child(div().size(px(7.)).rounded_full().bg(status_dot))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.foreground)
                                                    .whitespace_nowrap()
                                                    .child(status_label),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("SSH Reverse Tunnel Daemon"),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .when_some(
                        match &self.snapshot.update_status {
                            UpdateStatus::Available(upd) => Some(upd.version.clone()),
                            _ => None,
                        },
                        |el, version| {
                            el.child(
                                Button::new("install-update-btn")
                                    .secondary()
                                    .small()
                                    .label(format!("Update v{version}"))
                                    .tooltip("Download, verify SHA-256, and install update")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.manager.send(ManagerCommand::InstallUpdate);
                                    })),
                            )
                        },
                    )
                    .when_some(
                        match &self.snapshot.update_status {
                            UpdateStatus::Downloading(ver) => Some(ver.clone()),
                            _ => None,
                        },
                        |el, ver| {
                            el.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("Updating v{ver}...")),
                            )
                        },
                    )
                    .child(self.render_autostart(cx))
                    .child(div().w(px(1.)).h(px(18.)).bg(theme.border).mx_1())
                    .child(
                        Button::new("reconnect-all")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label("Reconnect All")
                            .on_click(cx.listener(|this, _, _, _| {
                                this.manager.send(ManagerCommand::ReconnectAll);
                            })),
                    )
                    .child(
                        Button::new("add-tunnel")
                            .primary()
                            .small()
                            .icon(IconName::Plus)
                            .label("Add Tunnel")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_new_editor(TunnelConfig::new_default(), window, cx);
                            })),
                    ),
            )
    }

    fn render_empty_state(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div().w_full().py_8().flex().justify_center().child(
            v_flex()
                .w_full()
                .max_w(px(460.))
                .items_center()
                .gap_3()
                .p_6()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.title_bar)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size_10()
                        .rounded_full()
                        .bg(theme.secondary)
                        .child(
                            Icon::new(IconName::Globe)
                                .text_color(theme.muted_foreground),
                        ),
                )
                .child(
                    v_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("No tunnels configured"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .text_center()
                                .child(
                                    "Expose local services over SSH reverse forwarding through your sish server.",
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .pt_1()
                        .child(
                            Button::new("empty-add-t3-preset")
                                .primary()
                                .small()
                                .icon(IconName::Plus)
                                .label("Add T3 Code Tunnel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_new_editor(
                                        TunnelConfig::example_t3_preset(),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("empty-add-custom")
                                .outline()
                                .small()
                                .label("Add Custom Tunnel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_new_editor(TunnelConfig::new_default(), window, cx);
                                })),
                        ),
                ),
        )
    }

    fn render_tunnel_card(
        &self,
        tunnel: &TunnelConfig,
        runtime: Option<&TunnelRuntime>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();

        let fallback_phase = if tunnel.enabled {
            TunnelPhase::Connecting
        } else {
            TunnelPhase::Disabled
        };
        let phase = runtime.map(|r| &r.phase).unwrap_or(&fallback_phase);

        let status_color: Hsla = match phase {
            TunnelPhase::Connected => theme.green,
            TunnelPhase::Connecting | TunnelPhase::Reconnecting { .. } => theme.yellow,
            TunnelPhase::WaitingForPort | TunnelPhase::Disabled => theme.muted_foreground,
            TunnelPhase::Error(_) => theme.red,
        };

        let is_being_edited = self
            .editing
            .as_ref()
            .is_some_and(|e| !e.is_new && e.original_id == tunnel.id);
        let card_border = if is_being_edited {
            theme.primary.opacity(0.65)
        } else {
            theme.border
        };

        let public_url = tunnel.public_url();
        let local_addr = tunnel.local_addr();
        let server_addr = tunnel.server_addr();
        let trigger_pill = match tunnel.trigger_mode {
            TriggerMode::OnLocalPort => "On port",
            TriggerMode::Always => "Always",
        };

        let error_msg: Option<String> = match phase {
            TunnelPhase::Error(msg) => Some(msg.clone()),
            _ => runtime.and_then(|r| r.last_error.clone()),
        };
        let is_host_key_mismatch = error_msg
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains("host key mismatch"));

        let tunnel_id = tunnel.id.clone();
        let tunnel_clone = tunnel.clone();
        let copied = self.is_copied(&tunnel.id);
        let confirming_delete = self.is_confirming_delete(&tunnel.id);

        let stats_line: Option<String> = if let Some(rt) = runtime {
            if let Some(since) = rt.connected_since {
                let mut parts = vec![
                    format!("up {}", format_uptime(since)),
                    format!(
                        "{} active · {} total",
                        rt.active_connections, rt.total_connections
                    ),
                    format!(
                        "↓ {} · ↑ {}",
                        format_bytes(rt.bytes_in),
                        format_bytes(rt.bytes_out)
                    ),
                ];
                if let Some(assigned) = rt.assigned_port
                    && assigned != tunnel.remote_port
                {
                    parts.push(format!("remote :{assigned}"));
                }
                Some(parts.join("   ·   "))
            } else if matches!(rt.phase, TunnelPhase::WaitingForPort) {
                let port_state = match rt.local_port_open {
                    Some(false) => "port not listening",
                    Some(true) => "port detected",
                    None => "polling local port",
                };
                Some(format!(
                    "Watching {}:{} ({port_state}, every {}s)",
                    tunnel.local_host, tunnel.local_port, tunnel.poll_interval_secs
                ))
            } else if rt.total_connections > 0 || rt.bytes_in > 0 || rt.bytes_out > 0 {
                Some(format!(
                    "{} total · ↓ {} · ↑ {}",
                    rt.total_connections,
                    format_bytes(rt.bytes_in),
                    format_bytes(rt.bytes_out)
                ))
            } else {
                None
            }
        } else {
            None
        };

        v_flex()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(card_border)
            .bg(theme.title_bar)
            .p(px(14.))
            .gap_2()
            .child(
                // Top row: identity + status pills on left, enable switch on right
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .flex_wrap()
                            .child(
                                div()
                                    .size(px(8.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(status_color),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(tunnel.name.clone()),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(status_color.opacity(0.14))
                                    .border_1()
                                    .border_color(status_color.opacity(0.30))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(
                                        if matches!(
                                            phase,
                                            TunnelPhase::WaitingForPort | TunnelPhase::Disabled
                                        ) {
                                            theme.muted_foreground
                                        } else {
                                            status_color
                                        },
                                    )
                                    .whitespace_nowrap()
                                    .child(phase.short_label()),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(theme.secondary)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(trigger_pill),
                            ),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("tunnel-switch-{}", tunnel.id)))
                            .small()
                            .checked(tunnel.enabled)
                            .accessibility_label(format!("Enable {}", tunnel.name))
                            .on_change(cx.listener({
                                let id = tunnel_id.clone();
                                move |this, enabled: &bool, _, _| {
                                    this.manager.send(ManagerCommand::SetTunnelEnabled {
                                        id: id.clone(),
                                        enabled: *enabled,
                                    });
                                }
                            })),
                    ),
            )
            .child(
                // Mapping row + right-side action buttons
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(theme.foreground)
                                            .child(public_url.clone()),
                                    )
                                    .child(div().text_color(theme.muted_foreground).child("→"))
                                    .child(div().text_color(theme.foreground).child(local_addr)),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("via {}@{}", tunnel.username, server_addr)),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                Button::new(SharedString::from(format!("copy-url-{}", tunnel.id)))
                                    .ghost()
                                    .xsmall()
                                    .icon(if copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .label(if copied { "Copied" } else { "Copy URL" })
                                    .on_click(cx.listener({
                                        let id = tunnel_id.clone();
                                        let url = public_url.clone();
                                        move |this, _, _, cx| {
                                            this.copy_with_feedback(id.clone(), url.clone(), cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("open-url-{}", tunnel.id)))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ExternalLink)
                                    .label("Open")
                                    .tooltip("Open public URL in browser")
                                    .on_click({
                                        let url = public_url.clone();
                                        move |_, _, _| {
                                            let _ = open::that(&url);
                                        }
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("reconnect-{}", tunnel.id)))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::RefreshCw)
                                    .tooltip("Reconnect tunnel")
                                    .disabled(!tunnel.enabled)
                                    .on_click(cx.listener({
                                        let id = tunnel_id.clone();
                                        move |this, _, _, _| {
                                            this.manager
                                                .send(ManagerCommand::ReconnectTunnel(id.clone()));
                                        }
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("edit-{}", tunnel.id)))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Settings2)
                                    .label("Edit")
                                    .on_click(cx.listener({
                                        let cfg = tunnel_clone.clone();
                                        move |this, _, window, cx| {
                                            this.open_edit_editor(cfg.clone(), window, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("delete-{}", tunnel.id)))
                                    .xsmall()
                                    .map(|btn| {
                                        if confirming_delete {
                                            btn.danger().label("Confirm?")
                                        } else {
                                            btn.ghost()
                                                .icon(IconName::Delete)
                                                .tooltip("Delete tunnel")
                                        }
                                    })
                                    .on_click(cx.listener({
                                        let id = tunnel_id.clone();
                                        move |this, _, _, cx| {
                                            if this.is_confirming_delete(&id) {
                                                this.confirm_delete = None;
                                                if this
                                                    .editing
                                                    .as_ref()
                                                    .is_some_and(|e| e.original_id == id)
                                                {
                                                    this.editing = None;
                                                }
                                                this.manager
                                                    .send(ManagerCommand::DeleteTunnel(id.clone()));
                                                cx.notify();
                                            } else {
                                                this.confirm_delete = Some((
                                                    id.clone(),
                                                    Instant::now() + Duration::from_secs(4),
                                                ));
                                                cx.notify();
                                            }
                                        }
                                    })),
                            ),
                    ),
            )
            .when_some(stats_line, |this, stats| {
                this.child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.6))
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(stats),
                )
            })
            .when_some(error_msg, |this, err| {
                let reset_addr = server_addr.clone();
                let reset_id = tunnel_id.clone();
                this.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .bg(theme.danger.opacity(0.12))
                        .border_1()
                        .border_color(theme.danger.opacity(0.35))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    Icon::new(IconName::TriangleAlert)
                                        .xsmall()
                                        .text_color(theme.red),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(theme.red)
                                        .child(err),
                                ),
                        )
                        .when(is_host_key_mismatch, |row| {
                            row.child(
                                Button::new(SharedString::from(format!(
                                    "reset-host-key-{reset_id}"
                                )))
                                .danger()
                                .outline()
                                .xsmall()
                                .label("Reset Host Key")
                                .on_click(cx.listener(
                                    move |this, _, _, _| {
                                        this.manager.send(ManagerCommand::ResetKnownHost(
                                            reset_addr.clone(),
                                        ));
                                    },
                                )),
                            )
                        }),
                )
            })
    }

    fn render_editor_panel(&self, editor: &TunnelEditor, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let title = if editor.is_new {
            "New Tunnel"
        } else {
            "Edit Tunnel"
        };
        let preview_url = editor.preview_url(cx);
        let trigger_mode = editor.trigger_mode;
        let trigger_hint = match trigger_mode {
            TriggerMode::OnLocalPort => {
                "Connects automatically while the local TCP port is listening."
            }
            TriggerMode::Always => "Maintains the SSH reverse tunnel continuously while enabled.",
        };

        v_flex()
            .w(px(390.))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                // Editor header
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(title),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .when(editor.is_new, |bar| {
                                bar.child(
                                    Button::new("editor-preset-t3")
                                        .outline()
                                        .xsmall()
                                        .label("Preset: T3 Code")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if let Some(ed) = this.editing.as_mut() {
                                                let mut preset = TunnelConfig::example_t3_preset();
                                                preset.enabled = true;
                                                ed.apply_preset(preset, window, cx);
                                                cx.notify();
                                            }
                                        })),
                                )
                            })
                            .child(
                                Button::new("editor-close")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .tooltip("Close editor")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.editing = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                // Scrollable fields
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .id("tunnel-editor-scroll")
                    .p_3()
                    .gap_2p5()
                    .child(
                        // Live URL preview
                        v_flex()
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .rounded_md()
                            .bg(theme.background)
                            .border_1()
                            .border_color(theme.border)
                            .gap_0p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child("Public URL Preview"),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(preview_url),
                            ),
                    )
                    .child(form_field(
                        "Name",
                        Input::new(&editor.name).small(),
                        theme.muted_foreground,
                    ))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(form_field(
                                    "Subdomain",
                                    Input::new(&editor.subdomain)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            )
                            .child(
                                div().w(px(96.)).flex_shrink_0().child(form_field(
                                    "Remote Port",
                                    Input::new(&editor.remote_port)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(form_field(
                                    "Local Host",
                                    Input::new(&editor.local_host)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            )
                            .child(
                                div().w(px(96.)).flex_shrink_0().child(form_field(
                                    "Local Port",
                                    Input::new(&editor.local_port)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(form_field(
                                    "sish Host",
                                    Input::new(&editor.sish_host)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            )
                            .child(
                                div().w(px(96.)).flex_shrink_0().child(form_field(
                                    "SSH Port",
                                    Input::new(&editor.sish_port)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(form_field(
                                    "Username",
                                    Input::new(&editor.username)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            )
                            .child(
                                div().w(px(110.)).flex_shrink_0().child(form_field(
                                    "Keepalive (s)",
                                    Input::new(&editor.keepalive_interval_secs)
                                        .small()
                                        .font_family(mono.clone()),
                                    theme.muted_foreground,
                                )),
                            ),
                    )
                    .child(form_field(
                        "Private Key Path",
                        Input::new(&editor.private_key_path)
                            .small()
                            .font_family(mono.clone()),
                        theme.muted_foreground,
                    ))
                    .child(form_field(
                        "Key Passphrase (optional)",
                        Input::new(&editor.key_passphrase).small().mask_toggle(),
                        theme.muted_foreground,
                    ))
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .pt_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child("Trigger Mode"),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .child(
                                        Button::new("trigger-on-port")
                                            .flex_1()
                                            .xsmall()
                                            .map(|btn| {
                                                if trigger_mode == TriggerMode::OnLocalPort {
                                                    btn.primary()
                                                } else {
                                                    btn.outline()
                                                }
                                            })
                                            .label(TriggerMode::OnLocalPort.label())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(ed) = this.editing.as_mut() {
                                                    ed.trigger_mode = TriggerMode::OnLocalPort;
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("trigger-always")
                                            .xsmall()
                                            .map(|btn| {
                                                if trigger_mode == TriggerMode::Always {
                                                    btn.primary()
                                                } else {
                                                    btn.outline()
                                                }
                                            })
                                            .label(TriggerMode::Always.label())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(ed) = this.editing.as_mut() {
                                                    ed.trigger_mode = TriggerMode::Always;
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(trigger_hint),
                            ),
                    )
                    .when_some(editor.error.clone(), |this, err| {
                        this.child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap_2()
                                .px_2p5()
                                .py_1p5()
                                .rounded_md()
                                .bg(theme.danger.opacity(0.12))
                                .border_1()
                                .border_color(theme.danger.opacity(0.35))
                                .child(
                                    Icon::new(IconName::CircleAlert)
                                        .xsmall()
                                        .text_color(theme.red),
                                )
                                .child(div().text_xs().text_color(theme.red).child(err)),
                        )
                    }),
            )
            .child(
                // Footer actions
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2p5()
                    .border_t_1()
                    .border_color(theme.border)
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("editor-cancel")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.editing = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("editor-save")
                            .primary()
                            .small()
                            .icon(IconName::Check)
                            .label("Save Tunnel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_editor(cx);
                            })),
                    ),
            )
    }

    fn render_logs_drawer(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let total_logs = self.snapshot.logs.len();

        let filtered_logs: Vec<&LogEntry> = self
            .snapshot
            .logs
            .iter()
            .rev()
            .filter(|entry| match &self.log_filter_tunnel_id {
                Some(filter_id) => entry.tunnel_id.as_deref() == Some(filter_id.as_str()),
                None => true,
            })
            .collect();

        let header_label = if self.log_filter_tunnel_id.is_some() {
            format!("Logs ({}/{total_logs})", filtered_logs.len())
        } else {
            format!("Logs ({total_logs})")
        };

        v_flex()
            .w_full()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .flex_1()
                            .child(
                                Button::new("toggle-logs-drawer")
                                    .ghost()
                                    .xsmall()
                                    .icon(if self.logs_open {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronUp
                                    })
                                    .label(header_label)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logs_open = !this.logs_open;
                                        cx.notify();
                                    })),
                            )
                            .when(self.logs_open, |bar| {
                                bar.child(div().w(px(1.)).h(px(14.)).bg(theme.border).mx_1())
                                    .child(
                                        Button::new("log-filter-all")
                                            .xsmall()
                                            .map(|b| {
                                                if self.log_filter_tunnel_id.is_none() {
                                                    b.secondary()
                                                } else {
                                                    b.ghost()
                                                }
                                            })
                                            .label("All")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.log_filter_tunnel_id = None;
                                                cx.notify();
                                            })),
                                    )
                                    .children(self.snapshot.config.tunnels.iter().map(|t| {
                                        let active =
                                            self.log_filter_tunnel_id.as_deref() == Some(&t.id);
                                        let id = t.id.clone();
                                        Button::new(SharedString::from(format!(
                                            "log-filter-{}",
                                            t.id
                                        )))
                                        .xsmall()
                                        .map(|b| if active { b.secondary() } else { b.ghost() })
                                        .label(t.name.clone())
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                if this.log_filter_tunnel_id.as_deref()
                                                    == Some(id.as_str())
                                                {
                                                    this.log_filter_tunnel_id = None;
                                                } else {
                                                    this.log_filter_tunnel_id = Some(id.clone());
                                                }
                                                cx.notify();
                                            }),
                                        )
                                    }))
                            }),
                    )
                    .child(
                        Button::new("clear-logs")
                            .ghost()
                            .xsmall()
                            .label("Clear")
                            .disabled(total_logs == 0)
                            .on_click(cx.listener(|this, _, _, _| {
                                this.manager.send(ManagerCommand::ClearLogs);
                            })),
                    ),
            )
            .when(self.logs_open, |drawer| {
                drawer.child(
                    v_flex()
                        .w_full()
                        .h(px(165.))
                        .border_t_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .overflow_y_scrollbar()
                        .id("live-logs-scroll")
                        .px_3()
                        .py_2()
                        .gap_0p5()
                        .when(filtered_logs.is_empty(), |list| {
                            list.child(
                                div()
                                    .py_4()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("No log entries yet."),
                            )
                        })
                        .children(filtered_logs.into_iter().map(|entry| {
                            let level_color = match entry.level {
                                LogLevel::Info => theme.blue,
                                LogLevel::Warn => theme.yellow,
                                LogLevel::Error => theme.red,
                            };
                            let ts = entry.timestamp.format("%H:%M:%S").to_string();

                            h_flex()
                                .w_full()
                                .items_start()
                                .gap_2()
                                .font_family(mono.clone())
                                .text_xs()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground)
                                        .child(ts),
                                )
                                .child(
                                    div()
                                        .w(px(34.))
                                        .flex_shrink_0()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(level_color)
                                        .child(entry.level.as_str()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("[{}]", entry.tunnel_name)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(theme.foreground)
                                        .child(entry.message.clone()),
                                )
                        })),
                )
            })
    }

    fn render_footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let path_str = self.config_path.display().to_string();
        let copied_path = self.is_copied(COPIED_CONFIG_KEY);

        h_flex()
            .w_full()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(theme.status_bar_border)
            .bg(theme.status_bar)
            .items_center()
            .justify_between()
            .gap_3()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                h_flex()
                    .id("copy-config-path")
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .cursor_pointer()
                    .hover(move |s| s.text_color(fg))
                    .on_click(cx.listener({
                        let text = path_str.clone();
                        move |this, _, _, cx| {
                            this.copy_with_feedback(
                                COPIED_CONFIG_KEY.to_string(),
                                text.clone(),
                                cx,
                            );
                        }
                    }))
                    .child(
                        Icon::new(if copied_path {
                            IconName::Check
                        } else {
                            IconName::Folder
                        })
                        .xsmall(),
                    )
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .truncate()
                            .child(if copied_path {
                                format!("Copied: {path_str}")
                            } else {
                                path_str
                            }),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_3()
                    .flex_shrink_0()
                    .when_some(
                        match &self.snapshot.update_status {
                            UpdateStatus::Disabled(reason) => Some(reason.clone()),
                            _ => None,
                        },
                        |el, reason| {
                            el.child(
                                div()
                                    .whitespace_nowrap()
                                    .child(format!("Updates off ({reason})")),
                            )
                        },
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .child(format!("v{CURRENT_VERSION} · Minimizes to tray on close")),
                    ),
            )
    }
}

impl Render for SishAppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.schedule_refresh(cx);
        let cx: &Context<Self> = cx;
        let theme = cx.theme();
        let tunnels = self.snapshot.config.tunnels.clone();

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family.clone())
            .child(self.render_header(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scrollbar()
                            .id("tunnel-list-scroll")
                            .p_4()
                            .gap_3()
                            .when(tunnels.is_empty(), |list| {
                                list.child(self.render_empty_state(cx))
                            })
                            .children(tunnels.iter().map(|tunnel| {
                                let rt = self.snapshot.runtimes.get(&tunnel.id);
                                self.render_tunnel_card(tunnel, rt, cx)
                            })),
                    )
                    .when_some(self.editing.as_ref(), |body, editor| {
                        body.child(self.render_editor_panel(editor, cx))
                    }),
            )
            .child(self.render_logs_drawer(cx))
            .child(self.render_footer(cx))
    }
}

fn form_field(label: &'static str, input: impl IntoElement, label_color: Hsla) -> impl IntoElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(label_color)
                .child(label),
        )
        .child(input)
}

fn format_uptime(since: DateTime<Utc>) -> String {
    let secs = (Utc::now() - since).num_seconds().max(0) as u64;
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem = secs % 60;
    if days > 0 {
        format!("{days}d {hours:02}h {mins:02}m")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m {rem:02}s")
    } else if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}
