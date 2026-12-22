//! Один читатель сохраняет порядок ответов и событий даже во время поиска пути.
use super::protocol;
use std::io::{self, Read};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Instant;

const MAX_QUEUE_BYTES: usize = 8 * 1024 * 1024;
struct Reservation(Arc<AtomicUsize>, usize);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

pub(super) struct Frame {
    pub bytes: io::Cursor<Vec<u8>>,
    pub received: Instant,
    _budget: Reservation,
}

type Item = io::Result<Frame>;
pub(super) fn queue() -> (SyncSender<Item>, Receiver<Item>) {
    mpsc::sync_channel(256)
}

pub(super) fn pump(mut input: impl Read, tx: SyncSender<Item>) -> io::Result<()> {
    let budget = Arc::new(AtomicUsize::new(0));
    loop {
        let result = match read_one(&mut input, &budget) {
            Err(error) if error.kind() == io::ErrorKind::OutOfMemory => return Err(error),
            other => other,
        };
        let done = result.is_err();
        tx.try_send(result)
            .map_err(|_| io::Error::other("очередь IG заполнена или закрыта"))?;
        if done {
            return Ok(());
        }
    }
}

fn read_one(input: &mut impl Read, budget: &Arc<AtomicUsize>) -> Item {
    let mut header = [0; 16];
    input.read_exact(&mut header)?;
    let (_, _, size) = protocol::parse_header(&header)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let len = header.len() + size;
    let used = budget.fetch_add(len, Ordering::Relaxed);
    let reservation = Reservation(budget.clone(), len);
    if used + len > MAX_QUEUE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::OutOfMemory,
            "превышен объём очереди IG",
        ));
    }
    let mut frame = vec![0; len];
    frame[..16].copy_from_slice(&header);
    input.read_exact(&mut frame[16..])?;
    Ok(Frame {
        _budget: reservation,
        bytes: io::Cursor::new(frame),
        received: Instant::now(),
    })
}

#[derive(Default)]
pub(super) struct Metrics {
    pending: Option<(u16, u32, Instant)>,
    requests: u64,
    events: u64,
    samples: [Vec<u64>; 3],
}

impl Metrics {
    pub fn request(&mut self, data: &[u8]) {
        let kind = u16::from_le_bytes(data[4..6].try_into().unwrap());
        let seq = u32::from_le_bytes(data[8..12].try_into().unwrap());
        self.requests += 1;
        self.pending = Some((kind, seq, Instant::now()));
    }

    pub fn received(&mut self, frame: &Frame) {
        let data = frame.bytes.get_ref();
        let kind = u16::from_le_bytes(data[4..6].try_into().unwrap());
        let seq = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if matches!(
            kind,
            protocol::SESSION_EVENT | protocol::DOOR_EVENT | super::party::EVENT
        ) {
            self.events += 1;
            return;
        }
        let Some((request, expected, start)) = self.pending.take() else {
            return;
        };
        if seq != expected || Some(kind) != request.checked_add(1) {
            return;
        }
        let index = match request {
            0x52 => 0,
            0x56 => 1,
            0x30 => 2,
            _ => return,
        };
        self.samples[index]
            .push(frame.received.saturating_duration_since(start).as_micros() as u64);
    }

    pub fn summary(&mut self) -> String {
        let mut line = format!(
            "event=ig_transport requests={} events={}",
            self.requests, self.events
        );
        for (name, values) in ["world", "doors", "command"]
            .into_iter()
            .zip(&mut self.samples)
        {
            append_latency(&mut line, name, values);
        }
        line
    }
}

pub(super) fn append_latency(line: &mut String, name: &str, values: &mut [u64]) {
    values.sort_unstable();
    let n = values.len();
    if n > 0 {
        let percentile = |p: usize| values[(n * p).div_ceil(100) - 1];
        line.push_str(&format!(
            " {name}_count={n} {name}_p50_us={} {name}_p95_us={} {name}_max_us={}",
            percentile(50),
            percentile(95),
            values[n - 1]
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interleaved_events_keep_order_and_do_not_complete_requests() {
        let mut stream = Vec::new();
        let mut metrics = Metrics::default();
        for (kind, seq) in [(0x52, 7), (0x56, 8), (0x30, 9)] {
            let mut request = Vec::new();
            protocol::write_frame(&mut request, kind, seq, &[]).unwrap();
            metrics.request(&request);
            for (reply, id) in [(0x58, seq), (0x40, 0), (kind + 1, seq)] {
                protocol::write_frame(&mut stream, reply, id, &[1]).unwrap();
            }
            let (tx, rx) = queue();
            pump(stream.as_slice(), tx).unwrap();
            for expected in [0x58, 0x40, kind + 1] {
                let mut frame = rx.recv().unwrap().unwrap();
                metrics.received(&frame);
                assert_eq!(protocol::read_frame(&mut frame.bytes).unwrap().0, expected);
            }
            assert!(rx.recv().unwrap().is_err());
            stream.clear();
        }
        let summary = metrics.summary();
        for key in [
            "requests=3 events=6",
            "doors_count=1",
            "world_count=1",
            "command_count=1",
        ] {
            assert!(summary.contains(key));
        }
    }

    #[test]
    fn overflow_and_oversized_frames_stop_the_reader() {
        let mut frame = Vec::new();
        protocol::write_frame(&mut frame, 0x40, 0, &[]).unwrap();
        let (tx, _rx) = queue();
        assert!(pump(frame.repeat(257).as_slice(), tx).is_err());
        frame[12..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            read_one(&mut frame.as_slice(), &Arc::default())
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );
        let mut large = Vec::new();
        protocol::write_frame(&mut large, 0x40, 0, &vec![0; MAX_QUEUE_BYTES / 2]).unwrap();
        let (tx, _rx) = queue();
        assert_eq!(
            pump(large.repeat(2).as_slice(), tx).unwrap_err().kind(),
            io::ErrorKind::OutOfMemory
        );
    }
}
