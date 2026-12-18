#[cfg(target_os = "macos")]
mod platform {
    use objc2_core_services::{
        kAEOpenApplication, kCoreEventClass, keyAELaunchedAsLogInItem, keyAEPropData,
    };
    use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSBundle};
    pub use smappservice_rs::ServiceStatus;
    use smappservice_rs::{AppService, ServiceManagementError, ServiceType};

    pub fn status() -> ServiceStatus {
        // A bare executable (e.g. cargo run) has no app bundle to register.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return ServiceStatus::NotFound;
        }
        AppService::new(ServiceType::MainApp).status()
    }

    pub fn is_enabled() -> bool {
        status() == ServiceStatus::Enabled
    }

    pub fn set_enabled(enabled: bool) -> Result<(), ServiceManagementError> {
        let service = AppService::new(ServiceType::MainApp);
        match (enabled, service.status()) {
            (true, ServiceStatus::NotRegistered) => service.register(),
            (false, ServiceStatus::Enabled) => service.unregister(),
            // Consent can change in System Settings while the window is open.
            // Never re-register an item that is already awaiting approval.
            _ => Ok(()),
        }
    }

    pub fn open_login_items() {
        AppService::open_system_settings_login_items();
    }

    pub fn launched_at_login() -> bool {
        NSAppleEventManager::sharedAppleEventManager()
            .currentAppleEvent()
            .as_deref()
            .is_some_and(is_login_event)
    }

    fn is_login_event(event: &NSAppleEventDescriptor) -> bool {
        event.eventClass() == kCoreEventClass
            && event.eventID() == kAEOpenApplication
            && event
                .paramDescriptorForKeyword(keyAEPropData)
                .is_some_and(|value| value.enumCodeValue() == keyAELaunchedAsLogInItem)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use objc2_core_services::{kAEReopenApplication, keyAELaunchedAsServiceItem};

        #[test]
        fn only_open_application_with_login_property_is_silent() {
            let event = |id| {
                NSAppleEventDescriptor::appleEventWithEventClass_eventID_targetDescriptor_returnID_transactionID(
                    kCoreEventClass, id, None, -1, 0,
                )
            };
            let open = event(kAEOpenApplication);
            assert!(!is_login_event(&open));

            let service =
                NSAppleEventDescriptor::descriptorWithEnumCode(keyAELaunchedAsServiceItem);
            open.setParamDescriptor_forKeyword(&service, keyAEPropData);
            assert!(!is_login_event(&open));

            let login = NSAppleEventDescriptor::descriptorWithEnumCode(keyAELaunchedAsLogInItem);
            open.setParamDescriptor_forKeyword(&login, keyAEPropData);
            assert!(is_login_event(&open));

            let reopen = event(kAEReopenApplication);
            reopen.setParamDescriptor_forKeyword(&login, keyAEPropData);
            assert!(!is_login_event(&reopen));
        }
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "freebsd"))]
mod platform {
    use anyhow::{Context, Result};
    use auto_launch::{AutoLaunch, AutoLaunchBuilder, LinuxLaunchMode, WindowsEnableMode};

    fn launcher() -> Result<AutoLaunch> {
        let exe = std::env::current_exe()?;
        AutoLaunchBuilder::new()
            .set_app_name("sish-client")
            .set_app_path(exe.to_str().context("executable path is not valid UTF-8")?)
            .set_args(&["--minimized"])
            .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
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

pub use platform::*;
