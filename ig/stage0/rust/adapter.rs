use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

static MINIMIZED: AtomicU32 = AtomicU32::new(0);
static MARKER: AtomicU32 = AtomicU32::new(0);

const VERSION: u32 = 1;
const HELLO: u32 = 1;
const SET_MARKER: u32 = 2;
const SNAPSHOT: u32 = 3;
const WINDOW_STATE: u32 = 4;
const RESPONSE: u32 = 100;
const WINDOW_EVENT: u32 = 101;
const ERROR_REPLY: u32 = 102;

#[repr(C)]
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: i32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(
        lp_name: *const u16,
        dw_open_mode: u32,
        dw_pipe_mode: u32,
        n_max_instances: u32,
        n_out_buffer_size: u32,
        n_in_buffer_size: u32,
        n_default_time_out: u32,
        lp_security_attributes: *mut c_void,
    ) -> *mut c_void;

    fn ConnectNamedPipe(h_named_pipe: *mut c_void, lp_overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(h_named_pipe: *mut c_void) -> i32;

    fn ReadFile(
        h_file: *mut c_void,
        lp_buffer: *mut c_void,
        n_number_of_bytes_to_read: u32,
        lp_number_of_bytes_read: *mut u32,
        lp_overlapped: *mut c_void,
    ) -> i32;

    fn WriteFile(
        h_file: *mut c_void,
        lp_buffer: *const c_void,
        n_number_of_bytes_to_write: u32,
        lp_number_of_bytes_written: *mut u32,
        lp_overlapped: *mut c_void,
    ) -> i32;

    fn GetCurrentProcessId() -> u32;
    fn Sleep(dw_milliseconds: u32);
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: u32,
        security_descriptor: *mut *mut c_void,
        security_descriptor_size: *mut u32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn SetWindowTextW(hwnd: *mut c_void, lp_string: *const u16) -> i32;
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0Version() -> u32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0SetMarker(marker: u32) -> u32 {
    MARKER.swap(marker, Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0Marker() -> u32 {
    MARKER.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0ObserveWindow(state: u32) -> u32 {
    MINIMIZED.store(state, Ordering::Relaxed);
    state
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0Snapshot() -> u32 {
    MINIMIZED.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub extern "C" fn Stage0Init(hwnd: *mut c_void) -> u32 {
    let hwnd_val = hwnd as usize;
    let (tx, rx) = mpsc::channel();

    thread::spawn(move || run_pipe_server(hwnd_val, rx));
    thread::spawn(move || poll_window_state(hwnd_val, tx));

    0
}

fn run_pipe_server(hwnd: usize, rx: mpsc::Receiver<[u32; 4]>) {
    let pid = unsafe { GetCurrentProcessId() };
    let name = format!(r"\\.\pipe\lineage2-stage0-{}", pid);
    let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    let sd = r"D:P(A;;GA;;;OW)(A;;GA;;;SY)";
    let sd_w: Vec<u16> = sd.encode_utf16().chain(std::iter::once(0)).collect();

    let mut sec_desc: *mut c_void = ptr::null_mut();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sd_w.as_ptr(),
            1,
            &mut sec_desc,
            ptr::null_mut(),
        );
    }

    let mut sa = SecurityAttributes {
        n_length: std::mem::size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: sec_desc,
        b_inherit_handle: 0,
    };

    let mut pipe: *mut c_void;
    loop {
        pipe = unsafe {
            CreateNamedPipeW(
                name_w.as_ptr(),
                3 | 0x00080000, // PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
                4 | 2 | 1 | 8,  // PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS
                1,
                4096,
                4096,
                0,
                &mut sa as *mut _ as *mut c_void,
            )
        };
        if pipe as isize != -1 {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let mut connected = false;
    let mut handshake_done = false;

    loop {
        if !connected {
            let res = unsafe { ConnectNamedPipe(pipe, ptr::null_mut()) };
            if res != 0 {
                connected = true;
                handshake_done = false;
            } else {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
        }

        while let Ok(event) = rx.try_recv() {
            write_msg(pipe, event[0], event[1], event[2], event[3]);
        }

        let mut buf = [0u8; 16];
        let mut bytes_read = 0u32;
        let res = unsafe {
            ReadFile(
                pipe,
                buf.as_mut_ptr() as *mut c_void,
                16,
                &mut bytes_read,
                ptr::null_mut(),
            )
        };

        if res == 0 || bytes_read != 16 {
            if !connected {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            let zero = [0u8; 16];
            let zero_res = unsafe {
                WriteFile(pipe, zero.as_ptr() as *const c_void, 0, &mut bytes_read, ptr::null_mut())
            };
            if zero_res == 0 {
                unsafe { DisconnectNamedPipe(pipe) };
                connected = false;
            }
            thread::sleep(Duration::from_millis(10));
            continue;
        }

        let ver = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        let kind = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        let id = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        let value = u32::from_le_bytes(buf[12..16].try_into().unwrap());

        if ver != VERSION || (!handshake_done && kind != HELLO) {
            write_msg(pipe, ERROR_REPLY, id, 12, 0);
            continue;
        }

        if kind == HELLO {
            handshake_done = true;
            write_msg(pipe, RESPONSE, id, pid, 0);
        } else if kind == SNAPSHOT {
            write_msg(pipe, RESPONSE, id, MARKER.load(Ordering::Relaxed), 0);
        } else if kind == WINDOW_STATE {
            write_msg(pipe, RESPONSE, id, MINIMIZED.load(Ordering::Relaxed), 0);
        } else if kind == SET_MARKER {
            let prev = MARKER.swap(value, Ordering::Relaxed);
            update_window_title(hwnd);
            write_msg(pipe, RESPONSE, id, prev, 0);
        } else {
            write_msg(pipe, ERROR_REPLY, id, 13, 0);
        }
    }
}

fn write_msg(pipe: *mut c_void, kind: u32, id: u32, value: u32, extra: u32) {
    let mut data = [0u8; 16];
    data[0..4].copy_from_slice(&VERSION.to_le_bytes());
    data[4..8].copy_from_slice(&kind.to_le_bytes());
    data[8..12].copy_from_slice(&id.to_le_bytes());
    data[12..16].copy_from_slice(&value.to_le_bytes());
    let mut written = 0u32;
    unsafe {
        WriteFile(
            pipe,
            data.as_ptr() as *const c_void,
            16,
            &mut written,
            ptr::null_mut(),
        );
    }
}

fn update_window_title(hwnd: usize) {
    let m = MARKER.load(Ordering::Relaxed);
    let title = if m == 0 {
        format!("PID {} | Marker cleared", unsafe { GetCurrentProcessId() })
    } else {
        format!("PID {} | Marker {}", unsafe { GetCurrentProcessId() }, m)
    };
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        SetWindowTextW(hwnd as *mut c_void, title_w.as_ptr());
    }
}

fn poll_window_state(hwnd: usize, tx: mpsc::Sender<[u32; 4]>) {
    let mut last_state = 2u32;
    let mut seq = 0u32;
    loop {
        let is_iconic = unsafe { IsIconic(hwnd as *mut c_void) };
        let state = if is_iconic != 0 { 1 } else { 0 };
        if state != last_state {
            last_state = state;
            MINIMIZED.store(state, Ordering::Relaxed);
            seq += 1;
            let _ = tx.send([WINDOW_EVENT, seq, state, 0]);
        }
        thread::sleep(Duration::from_millis(50));
    }
}