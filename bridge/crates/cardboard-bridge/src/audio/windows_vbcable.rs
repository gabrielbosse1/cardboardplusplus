//! Windows phone microphone: WASAPI shared-mode playback into VB-CABLE.
//!
//! VB-CABLE (VB-Audio Software, donationware, <https://vb-audio.com/Cable/>) is a
//! signed virtual audio driver the user installs from VB-Audio's own
//! package. Whatever is played into its "CABLE Input" playback device comes
//! out of its "CABLE Output" recording device, which any application can
//! select as a microphone. The bridge is an ordinary playback client:
//!
//! ```text
//! phone AudioRecord -> Opus -> UDP 42077 -> bridge decode (48 kHz mono)
//!   -> this backend: jitter buffer -> resample/channel-map to the mix format
//!   -> IAudioClient (shared mode) on "CABLE Input" -> VB-CABLE
//!   -> "CABLE Output" -> Discord / OBS / games / Audacity ...
//! ```
//!
//! Rules this backend keeps:
//! - The render target is opened by the endpoint ID that discovery just
//!   produced from metadata (`vbcable::identify`); IDs are never stored, so a
//!   reinstall that renumbers the endpoints is picked up on the next open.
//! - Never the default device: `IMMDeviceEnumerator::GetDefaultAudioEndpoint`
//!   is not used for rendering, and nothing here changes default devices
//!   (Windows offers no public API for that anyway).
//! - Shared mode in the endpoint's own mix format (`GetMixFormat`): rate and
//!   channel count are whatever the user configured for "CABLE Input"; the
//!   conversion happens in `render_pcm`, so no format is forced on the device
//!   and other applications can keep using the cable.
//! - A dedicated thread owns every COM object (they are apartment-bound) and
//!   paces itself on `GetCurrentPadding`; the network thread only pushes
//!   PCM into a bounded jitter buffer and never blocks on the device.
//! - Failures end the stream and are reported through `check_alive`/
//!   `write_frame`: endpoint invalidated (cable disabled/removed, format
//!   changed), Windows Audio service stopped, or the "CABLE Output" side
//!   becoming unavailable. The uplink then reopens, which re-runs discovery.
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_DeviceInterface_FriendlyName, PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, EDataFlow, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_SHAREMODE_SHARED,
    DEVICE_STATE, DEVICE_STATEMASK_ALL,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};

use crate::audio::render_pcm::{parse_wave_format, JitterBuffer, MixFormat, Renderer, SOURCE_RATE};
use crate::audio::vbcable::{self, CablePair, DiscoveryError, Endpoint, EndpointState, Flow};
use crate::audio::virtual_mic::{self, Availability, MissingDependency, PcmFormat, VirtualMicBackend, WriteOutcome};

/// Short backend identifier for logs and the REST status.
pub const BACKEND: &str = "vb-cable";
/// Jitter buffer: playback starts once 60 ms are queued (three phone
/// frames, so one late datagram does not starve the device)...
const PRIME_SAMPLES: usize = SOURCE_RATE as usize * 3 / 50;
/// ...and never holds more than 200 ms.
const CAPACITY_SAMPLES: usize = SOURCE_RATE as usize / 5;
/// Shared-mode buffer requested from the engine (100 ns units): 100 ms.
const DEVICE_BUFFER_HNS: i64 = 1_000_000;
/// Audio kept queued in the device buffer; covers a 15.6 ms default timer
/// tick between refills with margin.
const DEVICE_TARGET_MS: u64 = 40;
const POLL: Duration = Duration::from_millis(5);
/// How often the render thread re-checks that both cable endpoints are
/// still present and active.
const ENDPOINT_CHECK: Duration = Duration::from_secs(1);
/// `open` gives the render thread this long to report a started stream.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// `PKEY_AudioEndpoint_FormFactor` {1da5d803-d492-4edd-8c23-e0c0ffee7f0e},0.
const PKEY_AUDIOENDPOINT_FORMFACTOR: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
    pid: 0,
};
const RPC_E_CHANGED_MODE: HRESULT = HRESULT(0x8001_0106_u32 as i32);

/// COM for the calling thread, released on drop when this guard initialized
/// it. A thread already in a single-threaded apartment (a UI thread) keeps
/// it: the MMDevice API works from either apartment.
struct Com {
    uninit: bool,
}

impl Com {
    fn init() -> io::Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { uninit: false })
        } else {
            Err(win_error("CoInitializeEx", &windows::core::Error::from(hr)))
        }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// Converts a Windows error into an `io::Error` with an actionable message
/// for the cases a user can hit.
fn win_error(what: &str, e: &windows::core::Error) -> io::Error {
    let code = e.code();
    let hint = if code == AUDCLNT_E_DEVICE_INVALIDATED {
        " (VB-CABLE was disabled, removed or reconfigured)"
    } else if code == AUDCLNT_E_SERVICE_NOT_RUNNING {
        " (the Windows Audio service is not running)"
    } else {
        ""
    };
    let kind = if code == AUDCLNT_E_DEVICE_INVALIDATED { io::ErrorKind::BrokenPipe } else { io::ErrorKind::Other };
    io::Error::new(kind, format!("{what} failed: {e} [{:#010x}]{hint}", code.0 as u32))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn prop_string(store: &IPropertyStore, key: &PROPERTYKEY) -> String {
    unsafe { store.GetValue(key) }.map(|v| v.to_string()).unwrap_or_default()
}

fn prop_u32(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<u32> {
    unsafe { store.GetValue(key) }.ok().and_then(|v| u32::try_from(&v).ok())
}

fn device_id(dev: &IMMDevice) -> io::Result<String> {
    unsafe {
        let raw = dev.GetId().map_err(|e| win_error("IMMDevice::GetId", &e))?;
        let id = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as *const _));
        Ok(id)
    }
}

fn device_state(dev: &IMMDevice) -> EndpointState {
    let mut state = 0u32;
    // windows 0.54 types the HRESULT this returns as DEVICE_STATE.
    let hr = unsafe { dev.GetState(&mut state) };
    if hr.0 == 0 { EndpointState::from_device_state(state) } else { EndpointState::NotPresent }
}

fn read_endpoint(dev: &IMMDevice, flow: Flow) -> io::Result<Endpoint> {
    let id = device_id(dev)?;
    let state = device_state(dev);
    let store = unsafe { dev.OpenPropertyStore(STGM_READ) }.ok();
    let (friendly_name, device_desc, adapter, form_factor) = match &store {
        Some(s) => (
            prop_string(s, &PKEY_Device_FriendlyName),
            prop_string(s, &PKEY_Device_DeviceDesc),
            prop_string(s, &PKEY_DeviceInterface_FriendlyName),
            prop_u32(s, &PKEY_AUDIOENDPOINT_FORMFACTOR),
        ),
        None => Default::default(),
    };
    Ok(Endpoint { id, flow, state, friendly_name, device_desc, adapter, form_factor })
}

fn enumerator() -> io::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|e| win_error("creating the audio device enumerator", &e))
}

fn enumerate_with(en: &IMMDeviceEnumerator) -> io::Result<Vec<Endpoint>> {
    let mut out = Vec::new();
    for (flow, data_flow) in [(Flow::Render, eRender), (Flow::Capture, eCapture)] {
        let collection = unsafe { en.EnumAudioEndpoints(data_flow, DEVICE_STATE(DEVICE_STATEMASK_ALL)) }
            .map_err(|e| win_error("EnumAudioEndpoints", &e))?;
        let count = unsafe { collection.GetCount() }.map_err(|e| win_error("IMMDeviceCollection::GetCount", &e))?;
        for i in 0..count {
            let dev = unsafe { collection.Item(i) }.map_err(|e| win_error("IMMDeviceCollection::Item", &e))?;
            out.push(read_endpoint(&dev, flow)?);
        }
    }
    Ok(out)
}

fn open_device(en: &IMMDeviceEnumerator, id: &str) -> io::Result<IMMDevice> {
    let w = wide(id);
    unsafe { en.GetDevice(PCWSTR(w.as_ptr())) }.map_err(|e| win_error("IMMDeviceEnumerator::GetDevice", &e))
}

fn discovery_error(e: DiscoveryError) -> io::Error {
    match e {
        DiscoveryError::NotInstalled => MissingDependency {
            product: vbcable::PRODUCT,
            vendor: vbcable::VENDOR,
            url: vbcable::DOWNLOAD_URL,
            detail: e.to_string(),
        }
        .into_io_error(),
        other => io::Error::new(io::ErrorKind::Other, other.to_string()),
    }
}

/// Every audio endpoint the OS lists (both flows, every state), with the
/// metadata discovery uses. Exposed for diagnostics and the CI evidence.
pub fn list_endpoints() -> io::Result<Vec<Endpoint>> {
    let _com = Com::init()?;
    // A named local: it must be released before `_com` uninitializes COM
    // (a tail-expression temporary would outlive it).
    let en = enumerator()?;
    let endpoints = enumerate_with(&en);
    drop(en);
    endpoints
}

/// Locates the VB-CABLE playback/recording pair. `NotInstalled` comes back
/// as a [`MissingDependency`] error carrying the official download page.
pub fn discover() -> io::Result<CablePair> {
    let endpoints = list_endpoints()?;
    vbcable::identify(&endpoints).map_err(discovery_error)
}

/// IDs of the current default playback and recording endpoints (console
/// role). Read-only; used to prove the bridge never changes them.
pub fn default_endpoint_ids() -> io::Result<(Option<String>, Option<String>)> {
    let _com = Com::init()?;
    let en = enumerator()?;
    let get = |flow: EDataFlow| unsafe { en.GetDefaultAudioEndpoint(flow, eConsole) }.ok().and_then(|d| device_id(&d).ok());
    Ok((get(eRender), get(eCapture)))
}

pub fn detect() -> Availability {
    match discover() {
        Ok(pair) => Availability::Ready(pair.capture.friendly_name),
        Err(e) if virtual_mic::missing_dependency(&e).is_some() => Availability::NotInstalled(e.to_string()),
        Err(e) => Availability::Unavailable(e.to_string()),
    }
}

/// What the render thread opened.
#[derive(Debug, Clone)]
pub struct RenderInfo {
    pub render: Endpoint,
    pub capture: Endpoint,
    pub mix: MixFormat,
    /// Engine buffer size in frames.
    pub buffer_frames: u32,
}

/// Counters for diagnostics and the integration tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderStats {
    /// Device frames handed to the engine (silence included).
    pub frames_rendered: u64,
    /// Phone samples (48 kHz) that reached the device.
    pub source_samples: u64,
    pub underruns: u64,
    pub overflows: u64,
    pub queued_samples: usize,
}

struct Shared {
    buffer: Mutex<JitterBuffer>,
    stop: AtomicBool,
    discard: AtomicBool,
    failure: Mutex<Option<String>>,
    frames_rendered: AtomicU64,
    source_samples: AtomicU64,
}

impl Shared {
    fn buffer(&self) -> MutexGuard<'_, JitterBuffer> {
        self.buffer.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn fail(&self, msg: String) {
        let mut f = self.failure.lock().unwrap_or_else(|p| p.into_inner());
        if f.is_none() {
            *f = Some(msg);
        }
    }
}

/// The COM side, confined to the render thread.
struct Stream {
    enumerator: IMMDeviceEnumerator,
    client: IAudioClient,
    render: IAudioRenderClient,
    info: RenderInfo,
}

impl Stream {
    fn start() -> io::Result<Self> {
        let enumerator = enumerator()?;
        let pair = vbcable::identify(&enumerate_with(&enumerator)?).map_err(discovery_error)?;
        let device = open_device(&enumerator, &pair.render.id)?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| win_error("activating an audio client on CABLE Input", &e))?;
        let mix = unsafe {
            let ptr = client.GetMixFormat().map_err(|e| win_error("IAudioClient::GetMixFormat", &e))?;
            let head = std::slice::from_raw_parts(ptr as *const u8, 18);
            let len = 18 + usize::from(u16::from_le_bytes([head[16], head[17]]));
            let parsed = parse_wave_format(std::slice::from_raw_parts(ptr as *const u8, len));
            let init = match &parsed {
                Ok(_) => client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, DEVICE_BUFFER_HNS, 0, ptr, None)
                    .map_err(|e| win_error("IAudioClient::Initialize (shared mode, mix format)", &e)),
                Err(_) => Ok(()),
            };
            CoTaskMemFree(Some(ptr as *const _));
            let mix = parsed.map_err(|e| {
                io::Error::new(io::ErrorKind::Unsupported, format!("CABLE Input mix format: {e}"))
            })?;
            init?;
            mix
        };
        let buffer_frames = unsafe { client.GetBufferSize() }.map_err(|e| win_error("IAudioClient::GetBufferSize", &e))?;
        let render: IAudioRenderClient = unsafe { client.GetService() }
            .map_err(|e| win_error("IAudioClient::GetService(IAudioRenderClient)", &e))?;
        unsafe { client.Start() }.map_err(|e| win_error("IAudioClient::Start", &e))?;
        let info = RenderInfo { render: pair.render, capture: pair.capture, mix, buffer_frames };
        Ok(Self { enumerator, client, render, info })
    }

    fn verify_endpoints(&self) -> io::Result<()> {
        for (ep, pin) in [(&self.info.render, vbcable::RENDER_PIN), (&self.info.capture, vbcable::CAPTURE_PIN)] {
            let state = open_device(&self.enumerator, &ep.id).map(|d| device_state(&d)).unwrap_or(EndpointState::NotPresent);
            if state != EndpointState::Active {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("VB-CABLE \"{pin}\" is no longer active ({state:?})"),
                ));
            }
        }
        Ok(())
    }

    fn run(&self, shared: &Shared) -> io::Result<()> {
        let mut renderer = Renderer::new(self.info.mix);
        let rate = u64::from(self.info.mix.sample_rate);
        let target = ((rate * DEVICE_TARGET_MS / 1000) as u32).min(self.info.buffer_frames);
        let block = self.info.mix.block_align();
        let mut bytes = Vec::with_capacity(target as usize * block);
        let mut last_check = Instant::now();
        while !shared.stop.load(Ordering::Acquire) {
            if shared.discard.swap(false, Ordering::AcqRel) {
                renderer.reset();
            }
            let padding = unsafe { self.client.GetCurrentPadding() }
                .map_err(|e| win_error("IAudioClient::GetCurrentPadding", &e))?;
            if padding < target {
                let frames = target - padding;
                let real = renderer.render(frames as usize, &mut shared.buffer(), &mut bytes);
                debug_assert_eq!(bytes.len(), frames as usize * block);
                unsafe {
                    let dst = self.render.GetBuffer(frames).map_err(|e| win_error("IAudioRenderClient::GetBuffer", &e))?;
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                    self.render.ReleaseBuffer(frames, 0).map_err(|e| win_error("IAudioRenderClient::ReleaseBuffer", &e))?;
                }
                shared.frames_rendered.fetch_add(u64::from(frames), Ordering::Relaxed);
                shared.source_samples.fetch_add(real as u64, Ordering::Relaxed);
            }
            if last_check.elapsed() >= ENDPOINT_CHECK {
                last_check = Instant::now();
                self.verify_endpoints()?;
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

fn render_thread(shared: Arc<Shared>, ready: mpsc::SyncSender<io::Result<RenderInfo>>) {
    let _com = match Com::init() {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let stream = match Stream::start() {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    if ready.send(Ok(stream.info.clone())).is_err() {
        return;
    }
    if let Err(e) = stream.run(&shared) {
        shared.fail(e.to_string());
    }
}

/// A started VB-CABLE playback stream.
pub struct VbCable {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    info: RenderInfo,
    samples: Vec<i16>,
}

impl VbCable {
    /// Discovers the cable, opens "CABLE Input" in shared mode and starts
    /// rendering (silence until phone audio is queued).
    pub fn open() -> io::Result<Self> {
        let shared = Arc::new(Shared {
            buffer: Mutex::new(JitterBuffer::new(PRIME_SAMPLES, CAPACITY_SAMPLES)),
            stop: AtomicBool::new(false),
            discard: AtomicBool::new(false),
            failure: Mutex::new(None),
            frames_rendered: AtomicU64::new(0),
            source_samples: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("cbpp-vbcable-render".into())
            .spawn(move || render_thread(worker, tx))?;
        match rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(info)) => Ok(Self { shared, thread: Some(thread), info, samples: Vec::with_capacity(960) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                // The thread is stuck in the audio stack; let it finish on
                // its own (it sees `stop` once it gets there).
                shared.stop.store(true, Ordering::Release);
                Err(io::Error::new(io::ErrorKind::TimedOut, "VB-CABLE playback stream did not start within 10 s"))
            }
        }
    }

    pub fn info(&self) -> &RenderInfo {
        &self.info
    }

    pub fn stats(&self) -> RenderStats {
        let b = self.shared.buffer();
        RenderStats {
            frames_rendered: self.shared.frames_rendered.load(Ordering::Relaxed),
            source_samples: self.shared.source_samples.load(Ordering::Relaxed),
            underruns: b.underruns,
            overflows: b.overflows,
            queued_samples: b.len(),
        }
    }

    fn alive(&self) -> io::Result<()> {
        if let Some(f) = self.shared.failure() {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, f));
        }
        if self.thread.as_ref().map_or(true, |t| t.is_finished()) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "VB-CABLE render thread ended"));
        }
        Ok(())
    }
}

impl VirtualMicBackend for VbCable {
    fn backend(&self) -> &'static str {
        BACKEND
    }

    /// The device applications record from.
    fn endpoint_name(&self) -> String {
        self.info.capture.friendly_name.clone()
    }

    fn format(&self) -> PcmFormat {
        PcmFormat::PHONE_MIC
    }

    fn write_frame(&mut self, pcm: &[u8]) -> io::Result<WriteOutcome> {
        virtual_mic::validate_frame(PcmFormat::PHONE_MIC, pcm)?;
        self.alive()?;
        self.samples.clear();
        self.samples.extend(pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        self.shared.buffer().push(&self.samples);
        Ok(WriteOutcome::Accepted)
    }

    fn discard_queued(&mut self) -> io::Result<()> {
        self.shared.buffer().clear();
        self.shared.discard.store(true, Ordering::Release);
        Ok(())
    }

    fn check_alive(&mut self) -> io::Result<()> {
        self.alive()
    }
}

impl Drop for VbCable {
    fn drop(&mut self) {
        self.shared.buffer().clear();
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
