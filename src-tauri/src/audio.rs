use base64::{engine::general_purpose, Engine as _};
use serde::Serialize;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use windows::core::{ComInterface, Result, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, E_INVALIDARG};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{
    ExtractIconExW, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, PrivateExtractIconsW, HICON, ICONINFO,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Serialize, Clone, Debug)]
pub struct AppVolume {
    pub id: String,
    pub name: String,
    pub volume: f32,
    pub is_muted: bool,
    pub icon_path: String,
}
#[derive(Serialize, Clone, Debug)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub enum AudioMutation {
    MasterVolume(f32),
    MicVolume(f32),
    MasterMute(bool),
    MicMute(bool),
    AppVolume(String, f32),
    AppMute(String, bool),
}
impl AudioMutation {
    fn validate(&self) -> Result<()> {
        if let Self::MasterVolume(v) | Self::MicVolume(v) | Self::AppVolume(_, v) = self {
            if !v.is_finite() || !(0.0..=1.0).contains(v) {
                return Err(E_INVALIDARG.into());
            }
        }
        Ok(())
    }
}
pub enum AudioRequest {
    GetMasterVolume(oneshot::Sender<Result<(f32, bool)>>),
    GetMicVolume(oneshot::Sender<Result<(f32, bool)>>),
    GetAppVolumes(oneshot::Sender<Result<Vec<AppVolume>>>),
    GetPlaybackDevices(oneshot::Sender<Result<Vec<AudioDevice>>>),
    GetCaptureDevices(oneshot::Sender<Result<Vec<AudioDevice>>>),
    Mutate(AudioMutation, oneshot::Sender<Result<()>>),
}
struct Envelope {
    request: AudioRequest,
    deadline: Instant,
}
pub struct AudioState {
    tx: SyncSender<Envelope>,
}
struct Apartment;
impl Apartment {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

impl AudioState {
    pub fn new() -> Self {
        let (tx, rx) = sync_channel::<Envelope>(64);
        thread::spawn(move || {
            let Ok(_apartment) = Apartment::new() else {
                return;
            };
            // Icons are keyed by executable path, never by recyclable process IDs.
            let mut icons = HashMap::<String, String>::new();
            while let Ok(envelope) = rx.recv() {
                if Instant::now() >= envelope.deadline {
                    continue;
                }
                let enumerator: Result<IMMDeviceEnumerator> =
                    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
                match envelope.request {
                    AudioRequest::GetMasterVolume(tx) => {
                        let _ = tx.send(enumerator.and_then(|e| endpoint_state(&e, eRender)));
                    }
                    AudioRequest::GetMicVolume(tx) => {
                        let _ = tx.send(enumerator.and_then(|e| endpoint_state(&e, eCapture)));
                    }
                    AudioRequest::GetAppVolumes(tx) => {
                        let _ = tx.send(enumerator.and_then(|e| app_volumes(&e, &mut icons)));
                    }
                    AudioRequest::GetPlaybackDevices(tx) => {
                        let _ = tx.send(
                            enumerator.and_then(|e| unsafe { get_audio_endpoints(&e, eRender) }),
                        );
                    }
                    AudioRequest::GetCaptureDevices(tx) => {
                        let _ = tx.send(
                            enumerator.and_then(|e| unsafe { get_audio_endpoints(&e, eCapture) }),
                        );
                    }
                    AudioRequest::Mutate(action, tx) => {
                        if !tx.is_closed() {
                            let _ = tx.send(enumerator.and_then(|e| mutate(&e, action)));
                        }
                    }
                }
            }
        });
        Self { tx }
    }
    pub async fn request<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T>>) -> AudioRequest,
    ) -> std::result::Result<T, String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Envelope {
                request: build(tx),
                deadline: Instant::now() + REQUEST_TIMEOUT,
            })
            .map_err(|_| "音频服务忙或不可用，请稍后重试".to_string())?;
        tokio::time::timeout(REQUEST_TIMEOUT, rx)
            .await
            .map_err(|_| "音频操作超时".to_string())?
            .map_err(|_| "音频请求已取消".to_string())?
            .map_err(|e| e.to_string())
    }
    pub async fn mutate(&self, action: AudioMutation) -> std::result::Result<(), String> {
        action.validate().map_err(|e| e.to_string())?;
        self.request(|tx| AudioRequest::Mutate(action, tx)).await
    }
}
fn endpoint(e: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<IAudioEndpointVolume> {
    unsafe {
        e.GetDefaultAudioEndpoint(flow, eMultimedia)?
            .Activate(CLSCTX_ALL, None::<*const PROPVARIANT>)
    }
}
fn endpoint_state(e: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<(f32, bool)> {
    let v = endpoint(e, flow)?;
    unsafe { Ok((v.GetMasterVolumeLevelScalar()?, v.GetMute()?.as_bool())) }
}

#[derive(Clone)]
struct Session {
    id: String,
    name: String,
    path: String,
    active: bool,
    volume: f32,
    muted: bool,
    control: ISimpleAudioVolume,
}
fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = vec![0u16; 32768];
        let mut size = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        Some(String::from_utf16_lossy(&buffer[..size as usize]))
    }
}
fn identity(path: Option<&str>, session_id: &str) -> String {
    path.map(|p| format!("exe:{}", p.to_lowercase()))
        .unwrap_or_else(|| format!("session:{session_id}"))
}
fn sessions(e: &IMMDeviceEnumerator) -> Result<Vec<Session>> {
    unsafe {
        let device = e.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let manager: IAudioSessionManager2 =
            device.Activate(CLSCTX_ALL, None::<*const PROPVARIANT>)?;
        let list = manager.GetSessionEnumerator()?;
        let mut result = Vec::new();
        for i in 0..list.GetCount()? {
            // A session may disappear while enumerating; do not discard healthy rows.
            let read = (|| -> Result<Option<Session>> {
                let control = list.GetSession(i)?;
                let state = control.GetState()?;
                if state == AudioSessionStateExpired {
                    return Ok(None);
                }
                let info = control.cast::<IAudioSessionControl2>()?;
                let pid = info.GetProcessId()?;
                if pid == 0 {
                    return Ok(None);
                }
                let raw = info.GetSessionInstanceIdentifier()?;
                let session_id = raw.to_string();
                CoTaskMemFree(Some(raw.as_ptr().cast()));
                let session_id = session_id?;
                let path = process_path(pid);
                let id = identity(path.as_deref(), &session_id);
                let name = path
                    .as_deref()
                    .and_then(|p| p.rsplit('\\').next())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("应用 {pid}"));
                let volume = control.cast::<ISimpleAudioVolume>()?;
                Ok(Some(Session {
                    id,
                    name,
                    path: path.unwrap_or_default(),
                    active: state == AudioSessionStateActive,
                    volume: volume.GetMasterVolume()?,
                    muted: volume.GetMute()?.as_bool(),
                    control: volume,
                }))
            })();
            if let Ok(Some(session)) = read {
                result.push(session);
            }
        }
        Ok(result)
    }
}
fn aggregate(values: impl Iterator<Item = (f32, bool)>) -> (f32, bool) {
    values.fold((0.0_f32, true), |(v, m), (next_v, next_m)| {
        (v.max(next_v), m && next_m)
    })
}

fn apply_group<T>(
    items: &[T],
    id: &str,
    identity: impl Fn(&T) -> &str,
    mut write: impl FnMut(&T) -> Result<()>,
) -> Result<()> {
    let mut found = false;
    let mut error = None;
    for item in items.iter().filter(|item| identity(item) == id) {
        found = true;
        // Keep applying the operation after one session disappears/fails.
        if let Err(e) = write(item) {
            error = Some(e);
        }
    }
    if !found {
        return Err(E_FAIL.into());
    }
    error.map_or(Ok(()), Err)
}
fn app_volumes(
    e: &IMMDeviceEnumerator,
    icons: &mut HashMap<String, String>,
) -> Result<Vec<AppVolume>> {
    let sessions = sessions(e)?;
    icons.retain(|path, _| sessions.iter().any(|s| &s.path == path));
    let mut grouped = HashMap::<String, Vec<&Session>>::new();
    for session in &sessions {
        grouped.entry(session.id.clone()).or_default().push(session);
    }
    let mut apps = Vec::new();
    for (id, group) in grouped {
        let first = group[0];
        let has_active = group.iter().any(|s| s.active);
        let (volume, is_muted) = aggregate(
            group
                .iter()
                .filter(|s| !has_active || s.active)
                .map(|s| (s.volume, s.muted)),
        );
        let icon = if first.path.is_empty() {
            String::new()
        } else {
            icons
                .entry(first.path.clone())
                .or_insert_with(|| get_icon_as_base64(&first.path))
                .clone()
        };
        apps.push(AppVolume {
            id,
            name: first.name.clone(),
            volume,
            is_muted,
            icon_path: icon,
        });
    }
    apps.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    Ok(apps)
}
fn mutate(e: &IMMDeviceEnumerator, action: AudioMutation) -> Result<()> {
    action.validate()?;
    unsafe {
        match action {
            AudioMutation::MasterVolume(v) | AudioMutation::MicVolume(v) => {
                let flow = if matches!(action, AudioMutation::MasterVolume(_)) {
                    eRender
                } else {
                    eCapture
                };
                let endpoint = endpoint(e, flow)?;
                endpoint.SetMasterVolumeLevelScalar(v, std::ptr::null())?;
                endpoint.SetMute(false, std::ptr::null())
            }
            AudioMutation::MasterMute(m) | AudioMutation::MicMute(m) => {
                let flow = if matches!(action, AudioMutation::MasterMute(_)) {
                    eRender
                } else {
                    eCapture
                };
                endpoint(e, flow)?.SetMute(m, std::ptr::null())
            }
            AudioMutation::AppVolume(ref id, _) | AudioMutation::AppMute(ref id, _) => apply_group(
                &sessions(e)?,
                id,
                |session| &session.id,
                |session| match action {
                    AudioMutation::AppVolume(_, v) => {
                        session.control.SetMasterVolume(v, std::ptr::null())
                    }
                    AudioMutation::AppMute(_, m) => session.control.SetMute(m, std::ptr::null()),
                    _ => unreachable!(),
                },
            ),
        }
    }
}

#[derive(Default)]
pub struct DeviceSwitch {
    busy: tokio::sync::Mutex<()>,
}
impl DeviceSwitch {
    pub async fn set_default(&self, id: String, capture: bool) -> std::result::Result<(), String> {
        let _guard = self
            .busy
            .try_lock()
            .map_err(|_| "正在切换设备，请稍候".to_string())?;
        tokio::task::spawn_blocking(move || switch_device(&id, capture))
            .await
            .map_err(|e| e.to_string())?
    }
}
fn switch_device(id: &str, capture: bool) -> std::result::Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let _apartment = Apartment::new().map_err(|e| e.to_string())?;
    let flow = if capture { eCapture } else { eRender };
    let e: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|e| e.to_string())?;
    if !unsafe { get_audio_endpoints(&e, flow) }
        .map_err(|e| e.to_string())?
        .iter()
        .any(|d| d.id == id)
    {
        return Err("所选设备已断开或方向不匹配".into());
    }
    // Single-quoted PowerShell literals escape apostrophes by doubling them.
    // EncodedCommand avoids shared temporary scripts and file replacement races.
    let script = format!(
        "$DeviceId = '{}'\n{}",
        id.replace('\'', "''"),
        POWERSHELL_SWITCH_SCRIPT
    );
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let powershell =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("找不到 Windows 目录")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(powershell)
        .creation_flags(0x08000000)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &general_purpose::STANDARD.encode(bytes),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => return Err(format!("设备切换失败（退出码 {:?}）", status.code())),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "设备切换超时，请重试".into()));
            }
        }
    }
    for _ in 0..10 {
        if unsafe { verify_default_device(&e, id, flow) } {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err("Windows 未确认默认设备已切换".into())
}
unsafe fn verify_default_device(e: &IMMDeviceEnumerator, id: &str, flow: EDataFlow) -> bool {
    [eMultimedia, eConsole, eCommunications]
        .into_iter()
        .all(|role| {
            let Ok(device) = e.GetDefaultAudioEndpoint(flow, role) else {
                return false;
            };
            let Ok(raw) = device.GetId() else {
                return false;
            };
            let matches = raw
                .to_string()
                .is_ok_and(|value| value.eq_ignore_ascii_case(id));
            CoTaskMemFree(Some(raw.as_ptr().cast()));
            matches
        })
}

const POWERSHELL_SWITCH_SCRIPT: &str = r#"
$ErrorActionPreference = "Stop"

$Source = @"
using System;
using System.Runtime.InteropServices;

[ComImport, Guid("870af99c-171d-4f9e-af0d-e63df40c2bc9")]
public class PolicyConfigClient { }

[ComImport, Guid("f8679f50-850a-41cf-9c72-430f290290c8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IPolicyConfig {
    [PreserveSig] int GetMixFormat(string PCWSTR_id, out IntPtr __WAVEFORMATEX_ppFormat);
    [PreserveSig] int GetDeviceFormat(string PCWSTR_id, int INT_bDefault, out IntPtr __WAVEFORMATEX_ppFormat);
    [PreserveSig] int ResetDeviceFormat(string PCWSTR_id);
    [PreserveSig] int SetDeviceFormat(string PCWSTR_id, IntPtr __WAVEFORMATEX_pEndpointFormat, IntPtr __WAVEFORMATEX_pMixFormat);
    [PreserveSig] int GetProcessingPeriod(string PCWSTR_id, int INT_bDefault, out long __PINT64_pmftDefaultPeriod, out long __PINT64_pmftMinimumPeriod);
    [PreserveSig] int SetProcessingPeriod(string PCWSTR_id, long __PINT64_pmftPeriod);
    [PreserveSig] int GetShareMode(string PCWSTR_id, out IntPtr __DeviceShareMode_pMode);
    [PreserveSig] int SetShareMode(string PCWSTR_id, IntPtr __DeviceShareMode_mode);
    [PreserveSig] int GetPropertyValue(string PCWSTR_id, IntPtr __PROPERTYKEY_pKey, out IntPtr __PROPVARIANT_pv);
    [PreserveSig] int SetPropertyValue(string PCWSTR_id, IntPtr __PROPERTYKEY_pKey, IntPtr __PROPVARIANT_pv);
    [PreserveSig] int SetDefaultEndpoint([MarshalAs(UnmanagedType.LPWStr)] string PCWSTR_id, int INT_role);
    [PreserveSig] int SetEndpointVisibility(string PCWSTR_id, int INT_bVisible);
}

public class AudioSwitcher {
    public static int SetDefault(string deviceId) {
        try {
            var policyConfig = new PolicyConfigClient();
            var policyInterface = (IPolicyConfig)policyConfig;
            // Role: 0=eConsole, 1=eMultimedia, 2=eCommunications
            Marshal.ThrowExceptionForHR(policyInterface.SetDefaultEndpoint(deviceId, 0));
            Marshal.ThrowExceptionForHR(policyInterface.SetDefaultEndpoint(deviceId, 1));
            Marshal.ThrowExceptionForHR(policyInterface.SetDefaultEndpoint(deviceId, 2));
            return 0;
        } catch (Exception e) {
            Console.WriteLine("Error: " + e.Message);
            return 1;
        }
    }
}
"@

Add-Type -TypeDefinition $Source -Language CSharp
exit [AudioSwitcher]::SetDefault($DeviceId)
"#;

pub unsafe fn get_audio_endpoints(
    enumerator: &IMMDeviceEnumerator,
    data_flow: EDataFlow,
) -> Result<Vec<AudioDevice>> {
    let mut devices = Vec::new();
    let collection = enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE)?;
    let count = collection.GetCount()?;
    for i in 0..count {
        let device = collection.Item(i)?;
        if let Ok(id_ptr) = device.GetId() {
            let id = id_ptr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id_ptr.as_ptr() as *const c_void));
            let props = device.OpenPropertyStore(STGM_READ)?;
            let mut name = String::new();
            if let Ok(mut val) = props.GetValue(&PKEY_Device_FriendlyName) {
                if val.Anonymous.Anonymous.vt == windows::Win32::System::Variant::VT_LPWSTR
                    && !val.Anonymous.Anonymous.Anonymous.pwszVal.is_null()
                {
                    name = val
                        .Anonymous
                        .Anonymous
                        .Anonymous
                        .pwszVal
                        .to_string()
                        .unwrap_or_default();
                }
                let _ = PropVariantClear(&mut val as *mut _);
            }
            devices.push(AudioDevice {
                id: id.clone(),
                name: if name.is_empty() {
                    id.clone()
                } else {
                    name.clone()
                },
                is_default: false,
            });
        }
    }
    if let Ok(def_dev) = enumerator.GetDefaultAudioEndpoint(data_flow, eMultimedia) {
        if let Ok(def_id) = def_dev.GetId() {
            let s = def_id.to_string().unwrap_or_default();
            for d in &mut devices {
                if d.id == s {
                    d.is_default = true;
                }
            }
            CoTaskMemFree(Some(def_id.as_ptr() as *const c_void));
        }
    }
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(devices)
}

fn get_icon_as_base64(path: &str) -> String {
    unsafe {
        let path_v16: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut h_icons = [HICON::default(); 1];
        let count = if let Some(path) = fixed_icon_path(&path_v16) {
            PrivateExtractIconsW(&path, 0, 48, 48, Some(&mut h_icons), None, 0)
        } else {
            0
        };
        if count == 0 || h_icons[0].0 == 0 {
            // Fallback 1: ExtractIconExW
            let mut h_large = [HICON::default(); 1];
            if ExtractIconExW(
                windows::core::PCWSTR(path_v16.as_ptr()),
                0,
                Some(h_large.as_mut_ptr()),
                None,
                1,
            ) > 0
            {
                h_icons[0] = h_large[0];
            }
        }

        if h_icons[0].0 == 0 {
            // Fallback 2: SHGetFileInfoW (Shell Icon - most robust for system apps)
            let mut shfi = SHFILEINFOW::default();
            if SHGetFileInfoW(
                windows::core::PCWSTR(path_v16.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut shfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            ) != 0
            {
                h_icons[0] = shfi.hIcon;
            }
        }

        if h_icons[0].0 != 0 {
            let h_icon = h_icons[0];
            let mut icon_info = ICONINFO::default();
            if GetIconInfo(h_icon, &mut icon_info).is_ok() {
                let h_bm = if icon_info.hbmColor.0 != 0 {
                    icon_info.hbmColor
                } else {
                    icon_info.hbmMask
                };
                let mut bm = BITMAP::default();
                if GetObjectW(
                    h_bm,
                    std::mem::size_of::<BITMAP>() as i32,
                    Some(&mut bm as *mut _ as *mut _),
                ) > 0
                {
                    let width = bm.bmWidth;
                    let height = bm.bmHeight;
                    let hdc_screen = windows::Win32::Graphics::Gdi::GetDC(None);
                    let hdc_mem = CreateCompatibleDC(hdc_screen);
                    let mut bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: width,
                            biHeight: -height,
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: 0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let mut buffer: Vec<u8> = vec![0; (width * height * 4) as usize];
                    let ret = GetDIBits(
                        hdc_mem,
                        h_bm,
                        0,
                        height as u32,
                        Some(buffer.as_mut_ptr() as *mut _),
                        &mut bmi,
                        DIB_RGB_COLORS,
                    );
                    let _ = DeleteDC(hdc_mem);
                    let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, hdc_screen);
                    if ret > 0 {
                        for chunk in buffer.as_chunks_mut::<4>().0 {
                            chunk.swap(0, 2);
                        }
                        let mut png_data = Vec::new();
                        use image::ImageEncoder;
                        let encoder = image::codecs::png::PngEncoder::new(&mut png_data);
                        if encoder
                            .write_image(
                                &buffer,
                                width as u32,
                                height as u32,
                                image::ColorType::Rgba8.into(),
                            )
                            .is_ok()
                        {
                            let b64 = general_purpose::STANDARD.encode(png_data);
                            if icon_info.hbmColor.0 != 0 {
                                let _ = DeleteObject(icon_info.hbmColor);
                            }
                            if icon_info.hbmMask.0 != 0 {
                                let _ = DeleteObject(icon_info.hbmMask);
                            }
                            let _ = DestroyIcon(h_icon);
                            return format!("data:image/png;base64,{}", b64);
                        }
                    }
                }
                if icon_info.hbmColor.0 != 0 {
                    let _ = DeleteObject(icon_info.hbmColor);
                }
                if icon_info.hbmMask.0 != 0 {
                    let _ = DeleteObject(icon_info.hbmMask);
                }
            }
            let _ = DestroyIcon(h_icon);
        }
    }
    String::new()
}

fn fixed_icon_path(path: &[u16]) -> Option<[u16; 260]> {
    if path.is_empty() || path.len() > 260 || path.last() != Some(&0) {
        return None;
    }
    let mut fixed = [0; 260];
    fixed[..path.len()].copy_from_slice(path);
    Some(fixed)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_icon_paths_use_dynamic_fallback() {
        for len in [258, 259, 260, 400] {
            let mut path = vec![65; len];
            path.push(0);
            let fixed = fixed_icon_path(&path);
            assert_eq!(fixed.is_some(), len < 260);
            if let Some(fixed) = fixed {
                assert!(fixed.contains(&0));
            }
        }
        assert!(fixed_icon_path(&[65; 260]).is_none());
    }
    #[test]
    fn application_identity_uses_path_not_basename_or_pid() {
        assert_eq!(
            identity(Some(r"C:\Apps\Player.exe"), "one"),
            identity(Some(r"c:\apps\player.exe"), "two")
        );
        assert_ne!(
            identity(Some(r"C:\Apps\Player.exe"), "one"),
            identity(Some(r"D:\Apps\Player.exe"), "two")
        );
        assert_ne!(identity(None, "old-session"), identity(None, "new-session"));
    }
    #[test]
    fn mixed_mute_and_volume_are_deterministic() {
        assert_eq!(
            aggregate([(0.8, true), (0.6, false)].into_iter()),
            (0.8, false)
        );
        assert_eq!(
            aggregate([(0.2, true), (0.2, true)].into_iter()),
            (0.2, true)
        );
    }
    #[test]
    fn invalid_volume_never_reaches_windows() {
        for value in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            assert!(AudioMutation::MasterVolume(value).validate().is_err());
        }
    }
    #[test]
    fn writes_reach_all_group_members_even_after_one_fails() {
        let sessions = [("a", 101), ("b", 102), ("a", 103)];
        let mut written = Vec::new();
        let result = apply_group(
            &sessions,
            "a",
            |s| s.0,
            |s| {
                written.push(s.1);
                if s.1 == 101 {
                    Err(E_FAIL.into())
                } else {
                    Ok(())
                }
            },
        );
        assert!(result.is_err());
        assert_eq!(written, [101, 103]);
        assert!(apply_group(&sessions, "disconnected", |s| s.0, |_| Ok(())).is_err());
    }
}
