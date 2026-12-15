#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
))]
use anyhow::Context;
use anyhow::Result;
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
))]
use auto_launch::{
    AutoLaunch, AutoLaunchBuilder, LinuxLaunchMode, MacOSLaunchMode, WindowsEnableMode,
};

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
))]
const APP_NAME: &str = "sish-client";
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
))]
const LAUNCH_ARGS: &[&str] = &["--minimized"];

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
))]
fn build_auto_launch() -> Result<AutoLaunch> {
    let exe = std::env::current_exe().context("failed to determine current executable path")?;
    let exe_str = exe
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("executable path is not valid UTF-8: {}", exe.display()))?;

    AutoLaunchBuilder::new()
        .set_app_name(APP_NAME)
        .set_app_path(exe_str)
        .set_args(LAUNCH_ARGS)
        .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
        .set_macos_launch_mode(MacOSLaunchMode::LaunchAgent)
        .set_linux_launch_mode(LinuxLaunchMode::XdgAutostart)
        .build()
        .context("failed to construct AutoLaunch configuration")
}

/// Returns whether OS login autostart is currently enabled for `sish-client`.
pub fn is_enabled() -> bool {
    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    ))]
    {
        build_auto_launch()
            .and_then(|al| al.is_enabled().context("failed to query autostart state"))
            .unwrap_or(false)
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    )))]
    {
        false
    }
}

/// Enables or disables OS login autostart for `sish-client` (launching with `--minimized`).
pub fn set_enabled(enabled: bool) -> Result<()> {
    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    ))]
    {
        let al = build_auto_launch()?;
        if enabled {
            al.enable().context("failed to enable autostart")?;
        } else {
            al.disable().context("failed to disable autostart")?;
        }
        Ok(())
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    )))]
    {
        let _ = enabled;
        anyhow::bail!("autostart is not supported on this platform")
    }
}

#[cfg(all(
    test,
    any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux",
        target_os = "freebsd"
    )
))]
mod tests {
    use super::*;

    #[test]
    fn builder_configures_expected_name_and_args() {
        let al = build_auto_launch().expect("build_auto_launch should succeed");
        assert_eq!(al.get_app_name(), APP_NAME);
        assert_eq!(al.get_args(), &["--minimized".to_string()]);
        assert!(!al.get_app_path().is_empty());
    }
}
