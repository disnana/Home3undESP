//! Shared-mode endpoint setup. Every failed initialization is retried on a fresh
//! COM client. No route, device volume, exclusive mode, or codec settings are set.
use crate::{buffering::legal_period, settings::OutputProfile};
use h3_audio::RATE;
use std::ptr;
use windows::{
    core::{w, Interface, Result},
    Win32::{
        Foundation::HANDLE,
        Media::{
            Audio::*,
            KernelStreaming::WAVE_FORMAT_EXTENSIBLE,
            Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT},
        },
        System::{
            Com::{CoTaskMemFree, CLSCTX_ALL},
            Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW},
        },
    },
};

const CONVERT: u32 = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

pub struct AudioTask(HANDLE);
impl AudioTask {
    pub fn register() -> Option<Self> {
        // The audio worker owns this MMCSS registration for its own lifetime.
        unsafe {
            AvSetMmThreadCharacteristicsW(w!("Audio"), &mut 0)
                .ok()
                .map(Self)
        }
    }
}
impl Drop for AudioTask {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

struct Format(*mut WAVEFORMATEX);
impl Drop for Format {
    fn drop(&mut self) {
        unsafe {
            CoTaskMemFree(Some(self.0.cast()));
        }
    }
}
impl Format {
    fn stereo_rate(&self) -> Option<usize> {
        // WASAPI owns the description until the caller frees its CoTaskMem block.
        // An extensible description includes cbSize bytes beyond WAVEFORMATEX.
        let f = unsafe { self.0.as_ref()? };
        let rate = f.nSamplesPerSec;
        if !matches!(rate, 44100 | 48000)
            || f.nChannels != 2
            || f.wBitsPerSample != 32
            || f.nBlockAlign != 8
            || f.nAvgBytesPerSec != rate * 8
        {
            return None;
        }
        if u32::from(f.wFormatTag) == WAVE_FORMAT_EXTENSIBLE && f.cbSize >= 22 {
            let ext = unsafe { self.0.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && matches!(ext.dwChannelMask, 0 | 3) {
                return Some(rate as usize);
            }
        }
        (u32::from(f.wFormatTag) == WAVE_FORMAT_IEEE_FLOAT).then_some(rate as usize)
    }
}
pub fn format48() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: 2,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: (RATE * 8) as u32,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}
pub fn device_period(client: &IAudioClient, rate: usize) -> Result<usize> {
    let mut hns = 0;
    unsafe {
        client.GetDevicePeriod(Some(&mut hns), None)?;
    }
    let frames = (hns.clamp(1, 2_500_000) as u64 * rate as u64).div_ceil(10_000_000);
    Ok((frames as usize).clamp(1, rate / 4))
}
fn current_period(client: &IAudioClient3, rate: usize) -> Option<u32> {
    let mut fmt = Format(ptr::null_mut());
    let mut frames = 0;
    unsafe {
        client
            .GetCurrentSharedModeEnginePeriod(&mut fmt.0, &mut frames)
            .ok()?;
    }
    (fmt.stereo_rate() == Some(rate) && (1..=rate as u32 / 4).contains(&frames)).then_some(frames)
}
#[repr(u32)]
#[derive(Clone, Copy)]
pub enum Path {
    Standard = 1,
    ShortPeriod,
    NativeShared,
    ConvertedShared,
}
pub struct Render {
    pub client: IAudioClient,
    pub rate: usize,
    pub period: usize,
    pub path: Path,
}
fn render_client(device: &IMMDevice, media: bool) -> Result<IAudioClient> {
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
    if media {
        if let Ok(c) = client.cast::<IAudioClient2>() {
            let props = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                eCategory: AudioCategory_Media,
                ..Default::default()
            };
            // This is a stereo media session. Voice processing and microphone
            // capture can cause Windows to select the hands-free profile.
            unsafe {
                let _ = c.SetClientProperties(&props);
            }
        }
    }
    Ok(client)
}

impl Render {
    fn short_period(
        device: &IMMDevice,
        probe: &IAudioClient,
        format: &Format,
        rate: usize,
        event: HANDLE,
        period_ms: u32,
    ) -> Option<Self> {
        let api = probe.cast::<IAudioClient3>().ok()?;
        let (mut default, mut quantum, mut min, mut max) = (0, 0, 0, 0);
        unsafe {
            api.GetSharedModeEnginePeriod(format.0, &mut default, &mut quantum, &mut min, &mut max)
                .ok()?;
        }
        let wanted = legal_period(quantum, min, max, rate as u32, period_ms)?;
        let current = current_period(&api, rate).filter(|p| *p != wanted);
        for period in [Some(wanted), current].into_iter().flatten() {
            let client = render_client(device, true).ok()?;
            let fresh = client.cast::<IAudioClient3>().ok()?;
            unsafe {
                if fresh
                    .InitializeSharedAudioStream(
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        period,
                        format.0,
                        None,
                    )
                    .is_err()
                    || client.SetEventHandle(event).is_err()
                {
                    continue;
                }
            }
            // InitializeSharedAudioStream accepted this callback period. Some
            // drivers report the default mix period even for the shorter stream.
            return Some(Self {
                client,
                rate,
                period: period as usize,
                path: Path::ShortPeriod,
            });
        }
        None
    }
    fn native(device: &IMMDevice, event: HANDLE, period_ms: u32) -> Option<Self> {
        let client = render_client(device, true).ok()?;
        let format = Format(unsafe { client.GetMixFormat().ok()? });
        let rate = format.stereo_rate()?;
        if let Some(stream) = Self::short_period(device, &client, &format, rate, event, period_ms) {
            return Some(stream);
        }
        // The probe has never been initialized. The large allocation is space
        // for recovery; the buffering policy limits how many frames are submitted.
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    300_000,
                    0,
                    format.0,
                    None,
                )
                .ok()?;
            client.SetEventHandle(event).ok()?;
        }
        let current = client
            .cast::<IAudioClient3>()
            .ok()
            .and_then(|c| current_period(&c, rate));
        let period = match current {
            Some(n) => n as usize,
            None => device_period(&client, rate).ok()?,
        };
        Some(Self {
            client,
            rate,
            period,
            path: Path::NativeShared,
        })
    }
    pub fn open(device: &IMMDevice, profile: OutputProfile, event: HANDLE) -> Result<Self> {
        if let Some(period_ms) = profile.period_ms() {
            if let Some(stream) = Self::native(device, event, period_ms) {
                return Ok(stream);
            }
        }
        let client = render_client(device, profile != OutputProfile::Standard)?;
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                CONVERT | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                300_000,
                0,
                &format48(),
                None,
            )?;
            client.SetEventHandle(event)?;
        }
        let period = device_period(&client, RATE)?;
        let path = if profile != OutputProfile::Standard {
            Path::ConvertedShared
        } else {
            Path::Standard
        };
        Ok(Self {
            client,
            rate: RATE,
            period,
            path,
        })
    }
}
pub fn capture(device: &IMMDevice, event: Option<HANDLE>) -> Result<(IAudioClient, bool)> {
    unsafe {
        let flags = CONVERT | AUDCLNT_STREAMFLAGS_LOOPBACK;
        if let Some(h) = event {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            if client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    300_000,
                    0,
                    &format48(),
                    None,
                )
                .is_ok()
                && client.SetEventHandle(h).is_ok()
            {
                return Ok((client, true));
            }
        }
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            300_000,
            0,
            &format48(),
            None,
        )?;
        Ok((client, false))
    }
}
