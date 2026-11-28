use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::thread;
use std::time::{Duration, Instant};

const VERSION: u32 = 1;
const HELLO: u32 = 1;
const SET_MARKER: u32 = 2;
const SNAPSHOT: u32 = 3;
const WINDOW_STATE: u32 = 4;
const RESPONSE: u32 = 100;
const WINDOW_EVENT: u32 = 101;
const ERROR_RESPONSE: u32 = 102;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetNamedPipeServerProcessId(pipe: RawHandle, pid: *mut u32) -> i32;
}

fn connect(pid: u32) -> io::Result<File> {
    let name = format!(r"\\.\pipe\lineage2-stage0-{pid}");
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        match OpenOptions::new().read(true).write(true).open(&name) {
            Ok(file) => {
                let mut actual = 0;
                // The open file keeps the handle valid, and actual is a writable DWORD.
                if unsafe { GetNamedPipeServerProcessId(file.as_raw_handle(), &mut actual) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                if actual != pid {
                    return Err(io::Error::other(format!(
                        "pipe server PID mismatch expected={pid} actual={actual}"
                    )));
                }
                return Ok(file);
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(25)),
        }
    }
}

struct Session {
    pipe: File,
    sequence: u32,
}

impl Session {
    fn read(&mut self) -> io::Result<[u32; 4]> {
        let mut data = [0_u8; 16];
        self.pipe.read_exact(&mut data)?;
        let mut fields = [0_u32; 4];
        for (field, bytes) in fields.iter_mut().zip(data.chunks_exact(4)) {
            *field = u32::from_le_bytes(bytes.try_into().unwrap());
        }
        let [version, kind, sequence, value] = fields;
        if version != VERSION {
            return Err(io::Error::other("unexpected protocol version"));
        }
        if kind == WINDOW_EVENT {
            if sequence != self.sequence + 1 || value > 1 {
                return Err(io::Error::other("invalid event sequence or value"));
            }
            self.sequence = sequence;
            println!("ig event=window_state sequence={sequence} minimized={value}");
        }
        Ok(fields)
    }

    fn request(&mut self, operation: u32, id: u32, value: u32) -> io::Result<u32> {
        self.exchange(VERSION, operation, id, value, RESPONSE)
    }

    fn exchange(
        &mut self,
        version: u32,
        operation: u32,
        id: u32,
        value: u32,
        expected_reply: u32,
    ) -> io::Result<u32> {
        let mut data = [0_u8; 16];
        for (bytes, field) in data
            .chunks_exact_mut(4)
            .zip([version, operation, id, value])
        {
            bytes.copy_from_slice(&field.to_le_bytes());
        }
        let start = Instant::now();
        if self.pipe.write(&data)? != data.len() {
            return Err(io::Error::other("short pipe write"));
        }
        loop {
            let [_, kind, reply_id, result] = self.read()?;
            if kind == WINDOW_EVENT {
                continue;
            }
            if kind != expected_reply || reply_id != id {
                return Err(io::Error::other(format!(
                    "unexpected reply kind={kind} id={reply_id} result={result}"
                )));
            }
            println!(
                "ig phase=response operation={operation} id={id} value={result} rtt_us={}",
                start.elapsed().as_micros()
            );
            return Ok(result);
        }
    }

    fn verify(&mut self, operation: u32, id: u32, value: u32, expected: u32) -> io::Result<()> {
        let actual = self.request(operation, id, value)?;
        if actual == expected {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "operation {operation} returned {actual}, expected {expected}"
        )))
    }
}

fn run(pid: u32, samples: u32, watch: bool) -> io::Result<()> {
    {
        let mut session = Session {
            pipe: connect(pid)?,
            sequence: 0,
        };
        println!("ig phase=connected generation=1 host_pid={pid}");
        session.verify(HELLO, 1, 0, pid)?;
        for (version, operation, expected) in [(VERSION + 1, HELLO, 12), (VERSION, 99, 13)] {
            let result =
                session.exchange(version, operation, 20_000 + expected, 0, ERROR_RESPONSE)?;
            if result != expected {
                return Err(io::Error::other(format!(
                    "wrong diagnostic code: got {result} expected {expected}"
                )));
            }
        }
        session.verify(SET_MARKER, 2, 731, 731)?;
        for index in 0..samples {
            session.verify(SNAPSHOT, index + 3, 0, 731)?;
        }
    }
    let mut session = Session {
        pipe: connect(pid)?,
        sequence: 0,
    };
    println!("ig phase=connected generation=2 host_pid={pid}");
    session.verify(HELLO, 1, 0, pid)?;
    session.verify(SNAPSHOT, 2, 0, 731)?;
    session.request(WINDOW_STATE, 3, 0)?;
    if watch {
        println!("ig phase=watch_ready action=minimize_then_restore_host");
        let mut minimized = false;
        loop {
            let [_, kind, _, value] = session.read()?;
            if kind == WINDOW_EVENT {
                if minimized && value == 0 {
                    break;
                }
                minimized |= value == 1;
            }
        }
    }
    session.verify(SET_MARKER, 4, 0, 0)
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let [_, pid, samples, mode] = args.as_slice() else {
        eprintln!("Usage: stage0-ig.exe HOST_PID SAMPLES auto|watch");
        std::process::exit(2);
    };
    let valid_args = match (pid.parse::<u32>(), samples.parse::<u32>(), mode.as_str()) {
        (Ok(pid), Ok(samples), "auto" | "watch") if pid != 0 && samples <= 10_000 => {
            Some((pid, samples))
        }
        _ => None,
    };
    let Some((pid, samples)) = valid_args else {
        eprintln!("ERR-STAGE0-020 invalid PID, sample count or mode");
        std::process::exit(2);
    };
    println!(
        "ig phase=start language=rust pid={} samples={samples}",
        std::process::id()
    );
    if let Err(error) = run(pid, samples, mode == "watch") {
        eprintln!("ERR-STAGE0-021 {error}");
        std::process::exit(21);
    }
    println!("ig phase=passed");
}
