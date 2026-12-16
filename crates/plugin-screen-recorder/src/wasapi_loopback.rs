//! Zero-dependency native Windows WASAPI Loopback system audio capture!
//! Captures the default Windows speaker/playback audio directly into a Windows Named Pipe
//! as raw `f32le` PCM so FFmpeg can mux or `amix` it with the microphone in real time —
//! no Stereo Mix or Virtual Audio Cable driver required!

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, eConsole, eRender,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, PIPE_ACCESS_OUTBOUND, WriteFile,
};
use windows_sys::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::core::{GUID, HRESULT};

// COM GUIDs for MMDeviceEnumerator / IMMDeviceEnumerator / IAudioClient / IAudioCaptureClient
const CLSID_MM_DEVICE_ENUMERATOR: GUID =
    GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);
const IID_IMM_DEVICE_ENUMERATOR: GUID =
    GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
const IID_IAUDIO_CLIENT: GUID = GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
const IID_IAUDIO_CAPTURE_CLIENT: GUID =
    GUID::from_u128(0xc8adbd64_e71e_48a0_a4de_185c395cd317);

const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

// Minimal COM vtable wrappers matching Windows SDK ABI exactly
#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    base: IUnknownVtbl,
    enum_audio_endpoints: *const c_void,
    get_default_audio_endpoint:
        unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IMMDeviceVtbl {
    base: IUnknownVtbl,
    activate: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        u32,
        *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT,
}

#[repr(C)]
struct IAudioClientVtbl {
    base: IUnknownVtbl,
    initialize: unsafe extern "system" fn(
        *mut c_void,
        i32,
        u32,
        i64,
        i64,
        *const WAVEFORMATEX,
        *const GUID,
    ) -> HRESULT,
    get_buffer_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    get_stream_latency: *const c_void,
    get_current_padding: *const c_void,
    is_format_supported: *const c_void,
    get_mix_format: unsafe extern "system" fn(*mut c_void, *mut *mut WAVEFORMATEX) -> HRESULT,
    get_device_period: *const c_void,
    start: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    stop: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    reset: *const c_void,
    set_event_handle: *const c_void,
    get_service:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IAudioCaptureClientVtbl {
    base: IUnknownVtbl,
    get_buffer: unsafe extern "system" fn(
        *mut c_void,
        *mut *mut u8,
        *mut u32,
        *mut u32,
        *mut u64,
        *mut u64,
    ) -> HRESULT,
    release_buffer: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    get_next_packet_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
}

unsafe fn com_release(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe {
            let vtbl = *(ptr as *const *const IUnknownVtbl);
            ((*vtbl).release)(ptr);
        }
    }
}

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct LoopbackSession {
    pub pipe_path: String,
    pub sample_rate: u32,
    pub channels: u16,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl LoopbackSession {
    /// Starts a native WASAPI loopback audio stream on a background thread and exposes
    /// an outbound Windows Named Pipe producing continuous `f32le` PCM samples.
    pub fn start() -> Result<Self, String> {
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe_path = format!(r"\\.\pipe\rtools_wasapi_{}_{}", std::process::id(), seq);

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(u32, u16), String>>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let pipe_bg = pipe_path.clone();

        let join = std::thread::spawn(move || {
            run_loopback_thread(&pipe_bg, stop_bg, ready_tx);
        });

        match ready_rx.recv_timeout(Duration::from_secs(4)) {
            Ok(Ok((sample_rate, channels))) => Ok(Self {
                pipe_path,
                sample_rate,
                channels,
                stop,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                stop.store(true, Ordering::SeqCst);
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err("初始化系统扬声器 WASAPI 采集超时".to_string())
            }
        }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Unblock ConnectNamedPipe if FFmpeg never connected
        wake_pending_pipe(&self.pipe_path);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LoopbackSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        wake_pending_pipe(&self.pipe_path);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

fn wake_pending_pipe(pipe_path: &str) {
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
    };
    let wide: Vec<u16> = OsStr::new(pipe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let h = CreateFileW(
            wide.as_ptr(),
            0,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE {
            CloseHandle(h);
        }
    }
}

fn run_loopback_thread(
    pipe_path: &str,
    stop: Arc<AtomicBool>,
    ready_tx: std::sync::mpsc::Sender<Result<(u32, u16), String>>,
) {
    unsafe {
        let hr_co = CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32);
        let should_uninit = hr_co >= 0;

        let mut enumerator: *mut c_void = std::ptr::null_mut();
        let hr = CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            std::ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enumerator,
        );
        if hr < 0 || enumerator.is_null() {
            let _ = ready_tx.send(Err(format!("创建音频枚举器失败 (HR=0x{hr:08x})")));
            if should_uninit {
                CoUninitialize();
            }
            return;
        }

        let enum_vtbl = *(enumerator as *const *const IMMDeviceEnumeratorVtbl);
        let mut device: *mut c_void = std::ptr::null_mut();
        let hr = ((*enum_vtbl).get_default_audio_endpoint)(enumerator, eRender, eConsole, &mut device);
        if hr < 0 || device.is_null() {
            com_release(enumerator);
            let _ = ready_tx.send(Err(
                "未找到默认扬声器输出设备，无法录制系统声音".to_string(),
            ));
            if should_uninit {
                CoUninitialize();
            }
            return;
        }

        let dev_vtbl = *(device as *const *const IMMDeviceVtbl);
        let mut audio_client: *mut c_void = std::ptr::null_mut();
        let hr = ((*dev_vtbl).activate)(
            device,
            &IID_IAUDIO_CLIENT,
            CLSCTX_ALL,
            std::ptr::null_mut(),
            &mut audio_client,
        );
        if hr < 0 || audio_client.is_null() {
            com_release(device);
            com_release(enumerator);
            let _ = ready_tx.send(Err(format!("激活 IAudioClient 失败 (HR=0x{hr:08x})")));
            if should_uninit {
                CoUninitialize();
            }
            return;
        }

        let ac_vtbl = *(audio_client as *const *const IAudioClientVtbl);
        let mut mix_fmt: *mut WAVEFORMATEX = std::ptr::null_mut();
        let hr = ((*ac_vtbl).get_mix_format)(audio_client, &mut mix_fmt);
        if hr < 0 || mix_fmt.is_null() {
            com_release(audio_client);
            com_release(device);
            com_release(enumerator);
            let _ = ready_tx.send(Err(format!("读取扬声器音频格式失败 (HR=0x{hr:08x})")));
            if should_uninit {
                CoUninitialize();
            }
            return;
        }

        let fmt = *mix_fmt;
        let sample_rate = fmt.nSamplesPerSec.max(8000);
        let channels = fmt.nChannels.max(1);
        let bits = fmt.wBitsPerSample;
        let format_tag = fmt.wFormatTag;
        let is_float = format_tag == WAVE_FORMAT_IEEE_FLOAT
            || (format_tag == WAVE_FORMAT_EXTENSIBLE && bits == 32);

        // 100ms shared-mode loopback buffer
        let hns_duration: i64 = 1_000_000;
        let hr = ((*ac_vtbl).initialize)(
            audio_client,
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            hns_duration,
            0,
            mix_fmt,
            std::ptr::null(),
        );
        CoTaskMemFree(mix_fmt as *const _);
        if hr < 0 {
            com_release(audio_client);
            com_release(device);
            com_release(enumerator);
            let _ = ready_tx.send(Err(format!("初始化 WASAPI Loopback 失败 (HR=0x{hr:08x})")));
            if should_uninit {
                CoUninitialize();
            }
            return;
        }

        let mut capture_client: *mut c_void = std::ptr::null_mut();
        let hr = ((*ac_vtbl).get_service)(
            audio_client,
            &IID_IAUDIO_CAPTURE_CLIENT,
            &mut capture_client,
        );
        if hr < 0 || capture_client.is_null() {
            com_release(audio_client);
            com_release(device);
            com_release(enumerator);
            let _ = ready_tx.send(Err(format!("获取 IAudioCaptureClient 失败 (HR=0x{hr:08x})")));
            if should_uninit {
                CoUninitialize();
            }
            return;
        }

        // Create outbound named pipe before signalling FFmpeg to spawn
        let wide_pipe: Vec<u16> = OsStr::new(pipe_path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let pipe: HANDLE = CreateNamedPipeW(
            wide_pipe.as_ptr(),
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED * 0,
            PIPE_TYPE_BYTE | PIPE_WAIT,
            1,
            256 * 1024,
            0,
            0,
            std::ptr::null(),
        );
        if pipe == INVALID_HANDLE_VALUE {
            com_release(capture_client);
            com_release(audio_client);
            com_release(device);
            com_release(enumerator);
            let _ = ready_tx.send(Err("创建系统声音管道失败".to_string()));
            if should_uninit {
                CoUninitialize();
            }
            return;
        }

        let _ = ((*ac_vtbl).start)(audio_client);
        let _ = ready_tx.send(Ok((sample_rate, channels)));

        // Wait for FFmpeg to connect to the pipe
        let _ = ConnectNamedPipe(pipe, std::ptr::null_mut());

        let cap_vtbl = *(capture_client as *const *const IAudioCaptureClientVtbl);
        let bytes_per_f32_frame = (channels as usize) * 4;
        let mut f32_buf: Vec<u8> = Vec::with_capacity(sample_rate as usize / 20 * bytes_per_f32_frame);
        let mut last_packet_at = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            let mut packet_len: u32 = 0;
            let hr = ((*cap_vtbl).get_next_packet_size)(capture_client, &mut packet_len);
            if hr < 0 {
                break;
            }

            if packet_len == 0 {
                // When Windows audio engine is completely idle (no app playing sound),
                // WASAPI loopback emits 0 packets. Feed exact-rate silence frames so
                // FFmpeg stays in perfect A/V sync instead of stalling!
                let idle_ms = last_packet_at.elapsed().as_millis();
                if idle_ms >= 20 {
                    let frames = ((sample_rate as u128 * idle_ms) / 1000).min(sample_rate as u128 / 5) as usize;
                    if frames > 0 {
                        f32_buf.clear();
                        f32_buf.resize(frames * bytes_per_f32_frame, 0u8);
                        if !write_all_pipe(pipe, &f32_buf) {
                            break;
                        }
                        last_packet_at = Instant::now();
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
                continue;
            }

            while packet_len > 0 && !stop.load(Ordering::Relaxed) {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut frames_avail: u32 = 0;
                let mut flags: u32 = 0;
                let hr = ((*cap_vtbl).get_buffer)(
                    capture_client,
                    &mut data_ptr,
                    &mut frames_avail,
                    &mut flags,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                if hr < 0 {
                    break;
                }

                let frame_count = frames_avail as usize;
                f32_buf.clear();
                if (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 || data_ptr.is_null() {
                    f32_buf.resize(frame_count * bytes_per_f32_frame, 0u8);
                } else if is_float && bits == 32 {
                    let total_bytes = frame_count * bytes_per_f32_frame;
                    let src = std::slice::from_raw_parts(data_ptr, total_bytes);
                    f32_buf.extend_from_slice(src);
                } else if (format_tag == WAVE_FORMAT_PCM || format_tag == WAVE_FORMAT_EXTENSIBLE)
                    && bits == 16
                {
                    let samples = frame_count * (channels as usize);
                    let src = std::slice::from_raw_parts(data_ptr as *const i16, samples);
                    f32_buf.reserve(samples * 4);
                    for &s in src {
                        let f = (s as f32) / 32768.0;
                        f32_buf.extend_from_slice(&f.to_le_bytes());
                    }
                } else {
                    f32_buf.resize(frame_count * bytes_per_f32_frame, 0u8);
                }

                let _ = ((*cap_vtbl).release_buffer)(capture_client, frames_avail);
                last_packet_at = Instant::now();

                if !f32_buf.is_empty() && !write_all_pipe(pipe, &f32_buf) {
                    stop.store(true, Ordering::SeqCst);
                    break;
                }

                let hr_next = ((*cap_vtbl).get_next_packet_size)(capture_client, &mut packet_len);
                if hr_next < 0 {
                    break;
                }
            }
        }

        let _ = ((*ac_vtbl).stop)(audio_client);
        let _ = DisconnectNamedPipe(pipe);
        CloseHandle(pipe);
        com_release(capture_client);
        com_release(audio_client);
        com_release(device);
        com_release(enumerator);
        if should_uninit {
            CoUninitialize();
        }
    }
}

unsafe fn write_all_pipe(pipe: HANDLE, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                pipe,
                data.as_ptr(),
                data.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            return false;
        }
        data = &data[written as usize..];
    }
    true
}
