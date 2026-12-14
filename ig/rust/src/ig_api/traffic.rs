//! Из журнала сессии читаем только начало строк. Пауза между записями
//! не доказывает сетевую задержку и не влияет на решение о движении.
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

pub(super) struct Traffic {
    path: PathBuf,
    reader: Option<BufReader<std::fs::File>>,
    header: String,
    ready: bool,
    prefix: Vec<u8>,
    last: Option<u64>,
}

impl Traffic {
    pub(super) fn new(run: &std::path::Path, session: u32, pid: u32) -> Self {
        Self {
            path: run
                .join("decrypted")
                .join(format!("session-{session}-{pid}.log")),
            reader: None,
            header: format!("# session={session} client_pid={pid} "),
            ready: false,
            prefix: Vec::with_capacity(80),
            last: None,
        }
    }

    pub(super) fn poll(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.reader.is_none() {
            let Ok(file) = std::fs::File::open(&self.path) else {
                return Ok(());
            };
            self.reader = Some(BufReader::new(file));
        }
        let reader = self.reader.as_mut().unwrap();
        // Не задерживаем движение при отставании записи или большом дампе.
        let mut budget = 65536;
        while budget > 0 {
            let Ok(data) = reader.fill_buf() else { break };
            if data.is_empty() {
                break;
            }
            let data = &data[..data.len().min(budget)];
            let newline = data.iter().position(|&b| b == b'\n');
            let size = newline.map_or(data.len(), |i| i + 1);
            self.prefix
                .extend_from_slice(&data[..size.min(80 - self.prefix.len())]);
            reader.consume(size);
            budget -= size;
            if newline.is_none() {
                continue;
            }
            if !self.ready {
                if !self.prefix.starts_with(self.header.as_bytes()) {
                    return Ok(());
                }
                self.ready = true;
            } else if let Some(tick) = incoming(&self.prefix) {
                if let Some(last) = self.last {
                    let gap = tick.saturating_sub(last);
                    if gap >= 1500 {
                        record(&format!(
                            "event=route_input_gap from_tick={last} to_tick={tick} gap_ms={gap}"
                        ))?;
                    }
                }
                self.last = Some(tick);
            }
            self.prefix.clear();
        }
        Ok(())
    }
}

fn incoming(line: &[u8]) -> Option<u64> {
    let line = std::str::from_utf8(line).ok()?.strip_prefix("t=")?;
    let (tick, fields) = line.split_once(' ')?;
    fields
        .starts_with("IN stream=game ")
        .then(|| tick.parse().ok())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_complete_incoming_records_measure_silence() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "input-gap").unwrap();
        std::fs::create_dir(root.join("decrypted")).unwrap();
        let mut traffic = Traffic::new(&root, 1, 42);
        let mut file = std::fs::File::create(&traffic.path).unwrap();
        write!(file, "# session=1 client_pid=42 first_adapter_tick=5\nt=5 IN stream=game {}\nt=5000 OUT stream=game x\nt=6302 IN stream=game x", "x".repeat(9000)).unwrap();
        traffic
            .poll(&mut |_| panic!("Строка ещё не закончена"))
            .unwrap();
        writeln!(file).unwrap();
        let mut events = Vec::new();
        traffic
            .poll(&mut |s| {
                events.push(s.to_owned());
                Ok(())
            })
            .unwrap();
        assert_eq!(
            events,
            ["event=route_input_gap from_tick=5 to_tick=6302 gap_ms=6297"]
        );
        drop((file, traffic));
        std::fs::remove_dir_all(root).unwrap();
    }
}
