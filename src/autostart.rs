#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Disabled,
    Enabled,
    Unavailable(&'static str),
    #[cfg(target_os = "macos")]
    RequiresApproval,
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Status;
    use objc2_core_services::{
        kAEOpenApplication, kCoreEventClass, keyAELaunchedAsLogInItem, keyAEPropData,
    };
    use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSBundle};
    use smappservice_rs::{AppService, ServiceManagementError, ServiceStatus, ServiceType};

    fn login_status(service: Option<ServiceStatus>) -> Status {
        match service {
            None => Status::Unavailable("Open sish-client.app to manage login items"),
            // A fresh app can report NotFound until its first registration.
            Some(ServiceStatus::NotFound | ServiceStatus::NotRegistered) => Status::Disabled,
            Some(ServiceStatus::Enabled) => Status::Enabled,
            Some(ServiceStatus::RequiresApproval) => Status::RequiresApproval,
        }
    }

    pub fn status() -> Status {
        login_status(
            NSBundle::mainBundle()
                .bundleIdentifier()
                .map(|_| AppService::new(ServiceType::MainApp).status()),
        )
    }

    pub fn set_enabled(enabled: bool) -> Result<(), ServiceManagementError> {
        // Recheck consent at click time, even if the window hasn't regained focus.
        match (enabled, status()) {
            (true, Status::Disabled) => AppService::new(ServiceType::MainApp).register(),
            (false, Status::Enabled) => AppService::new(ServiceType::MainApp).unregister(),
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
        fn first_registration_requires_a_bundle_but_no_existing_item() {
            use ServiceStatus::*;
            assert!(matches!(login_status(None), Status::Unavailable(_)));
            assert_eq!(login_status(Some(NotFound)), Status::Disabled);
            assert_eq!(login_status(Some(NotRegistered)), Status::Disabled);
            assert_eq!(login_status(Some(Enabled)), Status::Enabled);
            assert_eq!(
                login_status(Some(RequiresApproval)),
                Status::RequiresApproval
            );
        }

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
    use super::Status;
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

    pub fn status() -> Status {
        match launcher().and_then(|app| Ok(app.is_enabled()?)) {
            Ok(true) => Status::Enabled,
            Ok(false) => Status::Disabled,
            Err(err) => {
                tracing::warn!("Failed to read autostart status: {err:#}");
                Status::Unavailable("Could not read the system autostart setting")
            }
        }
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
    use super::Status;

    pub fn status() -> Status {
        Status::Unavailable("Autostart is not supported on this platform")
    }

    pub fn set_enabled(_: bool) -> anyhow::Result<()> {
        anyhow::bail!("autostart is not supported on this platform")
    }
}

pub use platform::*;
