#[cfg(any(
    windows,
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
))]
mod platform {
    use anyhow::{Context, Result};
    use auto_launch::{
        AutoLaunch, AutoLaunchBuilder, LinuxLaunchMode, MacOSLaunchMode, WindowsEnableMode,
    };

    fn launcher() -> Result<AutoLaunch> {
        let exe = std::env::current_exe()?;
        AutoLaunchBuilder::new()
            .set_app_name("sish-client")
            .set_app_path(exe.to_str().context("executable path is not valid UTF-8")?)
            .set_args(&["--minimized"])
            .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
            .set_macos_launch_mode(MacOSLaunchMode::LaunchAgent)
            .set_linux_launch_mode(LinuxLaunchMode::XdgAutostart)
            .build()
            .context("failed to construct AutoLaunch configuration")
    }

    pub fn is_enabled() -> bool {
        launcher()
            .and_then(|app| Ok(app.is_enabled()?))
            .unwrap_or(false)
    }

    pub fn set_enabled(enabled: bool) -> Result<()> {
        let app = launcher()?;
        if enabled {
            app.enable()?;
        } else {
            app.disable()?;
        }
        Ok(())
    }
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
)))]
mod platform {
    pub fn is_enabled() -> bool {
        false
    }

    pub fn set_enabled(_: bool) -> anyhow::Result<()> {
        anyhow::bail!("autostart is not supported on this platform")
    }
}

pub use platform::{is_enabled, set_enabled};
