//! Нагрузка процесса Eidolon в пределах одного запуска IG.
use crate::run_log::RunLog;
use std::io;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub(super) struct Sample {
    time: Instant,
    cpu_ticks: u64,
    processors: u32,
    working_set: usize,
    private: usize,
    handles: u32,
    read: u64,
    written: u64,
}

#[cfg(windows)]
pub(super) fn sample() -> io::Result<Sample> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{
        GetActiveProcessorCount, GetCurrentProcess, GetProcessHandleCount, GetProcessIoCounters,
        GetProcessTimes, ALL_PROCESSOR_GROUPS, IO_COUNTERS,
    };

    let ticks =
        |value: FILETIME| (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
    let mut created = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let mut counters = IO_COUNTERS::default();
    let mut handles = 0;
    // Все выходные буферы живут до возврата синхронных функций.
    // Псевдодескриптор текущего процесса закрывать не требуется.
    let processors = unsafe {
        let process = GetCurrentProcess();
        if GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) == 0
            || K32GetProcessMemoryInfo(process, (&raw mut memory).cast(), memory.cb) == 0
            || GetProcessIoCounters(process, &mut counters) == 0
            || GetProcessHandleCount(process, &mut handles) == 0
        {
            return Err(io::Error::last_os_error());
        }
        GetActiveProcessorCount(ALL_PROCESSOR_GROUPS)
    };
    if processors == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Sample {
        time: Instant::now(),
        cpu_ticks: ticks(kernel) + ticks(user),
        processors,
        working_set: memory.WorkingSetSize,
        private: memory.PrivateUsage,
        handles,
        read: counters.ReadTransferCount,
        written: counters.WriteTransferCount,
    })
}

impl Sample {
    fn cpu_percent(self, previous: Self) -> f64 {
        // Один логический процессор за весь интервал даёт 100 процентов.
        let seconds = self.time.duration_since(previous.time).as_secs_f64();
        if seconds == 0.0 {
            return 0.0;
        }
        self.cpu_ticks.saturating_sub(previous.cpu_ticks) as f64 / (100_000.0 * seconds)
    }
}

#[derive(Default)]
struct Metrics {
    first: Option<Sample>,
    last: Option<Sample>,
    samples: u64,
    errors: u64,
    peak_cpu: f64,
    full_intervals: u64,
    peak_working_set: usize,
    peak_private: usize,
    peak_handles: u32,
}

impl Metrics {
    fn observe(&mut self, log: &RunLog, phase: &str, result: io::Result<Sample>) {
        let current = match result {
            Ok(value) => value,
            Err(error) => {
                self.errors += 1;
                if self.errors == 1 {
                    let _ = log.record(format_args!(
                        "event=resource_unavailable phase={phase} code=ERR-IG-037 message=\"Нет замера ресурсов\" os_error={error:?}"
                    ));
                }
                return;
            }
        };
        let previous = self.last.unwrap_or(current);
        let interval = current.time.duration_since(previous.time);
        let cpu = current.cpu_percent(previous);
        self.first.get_or_insert(current);
        self.last = Some(current);
        self.samples += 1;
        // Короткий хвост при остановке искажает максимум из-за дискретности счётчика.
        if interval >= INTERVAL {
            self.full_intervals += 1;
            self.peak_cpu = self.peak_cpu.max(cpu);
        }
        self.peak_working_set = self.peak_working_set.max(current.working_set);
        self.peak_private = self.peak_private.max(current.private);
        self.peak_handles = self.peak_handles.max(current.handles);
        let _ = log.record(format_args!(
            concat!(
                "event=resource_sample phase={} pid={} interval_ms={} logical_cpu={} ",
                "cpu_pct={:.2} machine_pct={:.2} working_set_bytes={} private_bytes={} ",
                "handles={} read_bytes={} write_bytes={}"
            ),
            phase,
            std::process::id(),
            interval.as_millis(),
            current.processors,
            cpu,
            cpu / f64::from(current.processors),
            current.working_set,
            current.private,
            current.handles,
            current.read.saturating_sub(previous.read),
            current.written.saturating_sub(previous.written)
        ));
    }

    fn finish(&self, log: &RunLog) {
        let (Some(first), Some(last)) = (self.first, self.last) else {
            let _ = log.record(format_args!(
                "event=resource_summary samples=0 errors={}",
                self.errors
            ));
            return;
        };
        let _ = log.record(format_args!(
            concat!(
                "event=resource_summary samples={} errors={} duration_ms={} ",
                "cpu_ms={} cpu_avg_pct={:.2} cpu_peak_pct={:.2} full_intervals={} ",
                "working_set_peak_bytes={} private_peak_bytes={} private_delta_bytes={} ",
                "handles_peak={} handles_delta={} read_bytes={} write_bytes={}"
            ),
            self.samples,
            self.errors,
            last.time.duration_since(first.time).as_millis(),
            last.cpu_ticks.saturating_sub(first.cpu_ticks) / 10_000,
            last.cpu_percent(first),
            self.peak_cpu,
            self.full_intervals,
            self.peak_working_set,
            self.peak_private,
            last.private as i128 - first.private as i128,
            self.peak_handles,
            i64::from(last.handles) - i64::from(first.handles),
            last.read.saturating_sub(first.read),
            last.written.saturating_sub(first.written)
        ));
    }
}

// Ожидание канала и расчёт пути не должны останавливать замеры.
// Поток завершается до закрытия журнала, включая отмену оператором.
pub(super) fn monitor<T>(
    log: &RunLog,
    mut read: impl FnMut() -> io::Result<Sample> + Send,
    action: impl FnOnce() -> T,
) -> T {
    let mut metrics = Metrics::default();
    metrics.observe(log, "start", read());
    let result = thread::scope(|scope| {
        let (stop, receiver) = mpsc::channel::<()>();
        let worker = thread::Builder::new()
            .name("eidolon-metrics".into())
            .spawn_scoped(scope, {
                let metrics = &mut metrics;
                let read = &mut read;
                move || {
                    while let Err(RecvTimeoutError::Timeout) = receiver.recv_timeout(INTERVAL) {
                        metrics.observe(log, "periodic", read());
                    }
                }
            });
        if let Err(error) = worker {
            let _ = log.record(format_args!(
                "event=resource_unavailable phase=worker code=ERR-IG-037 message=\"Нет замера ресурсов\" os_error={error:?}"
            ));
        }
        let result = action();
        drop(stop);
        result
    });
    metrics.observe(log, "end", read());
    metrics.finish(log);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_log::create_run_directory;
    use std::fs;

    fn point(time: Instant) -> Sample {
        Sample {
            time,
            cpu_ticks: 2_000_000,
            processors: 8,
            working_set: 100,
            private: 200,
            handles: 20,
            read: 15,
            written: 30,
        }
    }

    fn trace(run: impl FnOnce(&RunLog)) -> String {
        let directory = create_run_directory(&std::env::temp_dir(), "resource-test").unwrap();
        let path = directory.join("debug.log");
        let log = RunLog::create(&path).unwrap();
        run(&log);
        log.finish("result=cancelled").unwrap();
        let text = fs::read_to_string(path).unwrap();
        fs::remove_dir_all(directory).unwrap();
        assert!(text.lines().last().unwrap().ends_with("result=cancelled"));
        text
    }

    #[test]
    fn intervals_use_real_time_and_totals_use_the_first_sample() {
        let first = point(Instant::now());
        let next = Sample {
            time: first.time + Duration::from_secs(3),
            cpu_ticks: 47_000_000,
            working_set: 900,
            private: 400,
            handles: 24,
            read: 45,
            written: 42,
            ..first
        };
        let last = Sample {
            time: next.time + Duration::from_secs(1),
            cpu_ticks: 67_000_000,
            private: 150,
            handles: 18,
            read: 55,
            written: 62,
            ..first
        };
        let text = trace(|log| {
            let mut metrics = Metrics::default();
            metrics.observe(log, "start", Ok(first));
            metrics.observe(log, "periodic", Ok(next));
            metrics.observe(log, "end", Ok(last));
            metrics.finish(log);
        });
        assert!(text.contains("cpu_pct=150.00 machine_pct=18.75"));
        assert!(
            text.contains("cpu_ms=6500 cpu_avg_pct=162.50 cpu_peak_pct=150.00 full_intervals=1")
        );
        assert!(text
            .contains("working_set_peak_bytes=900 private_peak_bytes=400 private_delta_bytes=-50"));
        assert!(text.contains("handles_peak=24 handles_delta=-2 read_bytes=40 write_bytes=32"));
        assert!(!text.contains("NaN"));
    }

    #[test]
    fn failed_action_keeps_its_result_and_summary() {
        let text = trace(|log| {
            let result = monitor(
                log,
                || Ok(point(Instant::now())),
                || Err::<(), _>("cancelled"),
            );
            assert_eq!(result, Err("cancelled"));
        });
        assert!(text.contains("resource_sample phase=start"));
        assert!(text.contains("resource_sample phase=end"));
        assert!(text.contains("resource_summary samples="));
    }

    #[test]
    fn sampler_runs_while_action_waits_and_stops_before_finish() {
        let text = trace(|log| {
            let (sender, receiver) = mpsc::channel();
            let mut calls = 0;
            monitor(
                log,
                move || {
                    calls += 1;
                    if calls == 2 {
                        sender.send(()).unwrap();
                    }
                    Ok(point(Instant::now()))
                },
                || receiver.recv_timeout(INTERVAL * 4).unwrap(),
            );
        });
        let phases: Vec<_> = text
            .lines()
            .filter_map(|line| {
                line.split_once("resource_sample phase=")?
                    .1
                    .split_whitespace()
                    .next()
            })
            .collect();
        assert_eq!(phases.first(), Some(&"start"));
        assert!(phases.contains(&"periodic"));
        assert_eq!(phases.last(), Some(&"end"));
        assert_eq!(text.matches("event=resource_summary").count(), 1);
    }

    #[test]
    fn unavailable_counters_do_not_interrupt_the_scenario() {
        let text = trace(|log| {
            let result = monitor(log, || Err(io::Error::other("test")), || 42);
            assert_eq!(result, 42);
        });
        assert_eq!(text.matches("code=ERR-IG-037").count(), 1);
        assert!(text.contains("event=resource_summary samples=0 errors="));
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_the_current_process() {
        let value = sample().unwrap();
        assert!(value.processors > 0 && value.working_set > 0 && value.handles > 0);
    }
}
