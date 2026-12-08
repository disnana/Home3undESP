use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use windows::{
    core::{implement, Result, PCWSTR},
    Win32::{Media::Audio::*, UI::Shell::PropertiesSystem::PROPERTYKEY},
};

#[implement(IMMNotificationClient)]
struct Callback {
    devices: [Vec<u16>; 2],
    defaults: [Vec<u16>; 2],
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
        if flow == eRender && (role == eConsole || role == eMultimedia) {
            let i = usize::from(role == eMultimedia);
            if id.is_null() || unsafe { id.as_wide() } != self.defaults[i] {
                self.stop();
            }
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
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
        devices: [&str; 2],
        defaults: &[String; 2],
    ) -> Result<Self> {
        let changed = Arc::new(AtomicBool::new(false));
        let callback: IMMNotificationClient = Callback {
            devices: devices.map(|s| s.encode_utf16().collect()),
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
