use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use windows::{
    core::{implement, Result, PCWSTR},
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_ContainerId, Media::Audio::*,
        UI::Shell::PropertiesSystem::PROPERTYKEY,
    },
};

#[implement(IMMNotificationClient)]
struct Callback {
    devices: Vec<Vec<u16>>,
    defaults: [Vec<u16>; 3],
    changed: Arc<AtomicBool>,
}

impl Callback {
    fn selected(&self, id: &PCWSTR) -> bool {
        !id.is_null()
            && self
                .devices
                .iter()
                .any(|d| d.as_slice() == unsafe { id.as_wide() })
    }
    fn stop(&self) {
        self.changed.store(true, Ordering::Release);
    }
}

#[allow(non_snake_case)]
impl IMMNotificationClient_Impl for Callback_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, state: DEVICE_STATE) -> Result<()> {
        if state != DEVICE_STATE_ACTIVE && self.selected(id) {
            self.stop();
        }
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, id: &PCWSTR) -> Result<()> {
        if self.selected(id) {
            self.stop();
        }
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, id: &PCWSTR) -> Result<()> {
        if flow == eRender && (role == eConsole || role == eMultimedia || role == eCommunications) {
            let i = if role == eCommunications {
                2
            } else {
                usize::from(role == eMultimedia)
            };
            if id.is_null() || unsafe { id.as_wide() } != self.defaults[i] {
                self.stop();
            }
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, id: &PCWSTR, key: &PROPERTYKEY) -> Result<()> {
        // A mode/profile switch can change the format of an active endpoint.
        // Gain or friendly-name updates do not require an audio restart.
        if (*key == PKEY_AudioEngine_DeviceFormat || *key == PKEY_Device_ContainerId)
            && self.selected(id)
        {
            self.stop();
        }
        Ok(())
    }
}

pub struct Watch {
    enumerator: IMMDeviceEnumerator,
    callback: IMMNotificationClient,
    changed: Arc<AtomicBool>,
}
impl Watch {
    pub fn register(
        e: &IMMDeviceEnumerator,
        devices: &[&str],
        defaults: &[String; 3],
    ) -> Result<Self> {
        let changed = Arc::new(AtomicBool::new(false));
        let callback: IMMNotificationClient = Callback {
            devices: devices.iter().map(|s| s.encode_utf16().collect()).collect(),
            defaults: std::array::from_fn(|i| defaults[i].encode_utf16().collect()),
            changed: changed.clone(),
        }
        .into();
        unsafe {
            e.RegisterEndpointNotificationCallback(&callback)?;
        }
        Ok(Self {
            enumerator: e.clone(),
            callback,
            changed,
        })
    }
    pub fn changed(&self) -> bool {
        self.changed.load(Ordering::Acquire)
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.callback);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HSTRING;
    #[test]
    fn unrelated_removal_is_ignored_and_default_change_latches_stop() {
        let changed = Arc::new(AtomicBool::new(false));
        let cb: IMMNotificationClient = Callback {
            devices: ["source", "front", "rear"]
                .iter()
                .map(|s| s.encode_utf16().collect())
                .collect(),
            defaults: ["front", "front", "front"].map(|s| s.encode_utf16().collect()),
            changed: changed.clone(),
        }
        .into();
        unsafe {
            cb.OnDeviceRemoved(&HSTRING::from("unrelated")).unwrap();
            cb.OnDefaultDeviceChanged(eRender, eConsole, &HSTRING::from("front"))
                .unwrap();
            assert!(!changed.load(Ordering::Acquire));
            cb.OnDefaultDeviceChanged(eRender, eConsole, &HSTRING::from("rear"))
                .unwrap();
            assert!(changed.load(Ordering::Acquire));
            changed.store(false, Ordering::Release);
            cb.OnDeviceRemoved(&HSTRING::from("source")).unwrap();
            assert!(changed.load(Ordering::Acquire));
            changed.store(false, Ordering::Release);
            cb.OnDeviceStateChanged(&HSTRING::from("rear"), DEVICE_STATE_UNPLUGGED)
                .unwrap();
            assert!(changed.load(Ordering::Acquire));
            // A reconnect never clears this latch or silently restarts.
            cb.OnDeviceAdded(&HSTRING::from("rear")).unwrap();
            cb.OnDeviceStateChanged(&HSTRING::from("rear"), DEVICE_STATE_ACTIVE)
                .unwrap();
            assert!(changed.load(Ordering::Acquire));
            changed.store(false, Ordering::Release);
            cb.OnPropertyValueChanged(&HSTRING::from("unrelated"), PKEY_AudioEngine_DeviceFormat)
                .unwrap();
            cb.OnPropertyValueChanged(
                &HSTRING::from("front"),
                windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
            )
            .unwrap();
            assert!(!changed.load(Ordering::Acquire));
            cb.OnPropertyValueChanged(&HSTRING::from("front"), PKEY_AudioEngine_DeviceFormat)
                .unwrap();
            assert!(changed.load(Ordering::Acquire));
        }
    }
}
