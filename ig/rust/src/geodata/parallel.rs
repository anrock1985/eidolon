//! Общий бюджет вычислительных потоков для одного запуска кодировщика.
use super::Result;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(windows)]
fn available_mib() -> Option<usize> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut info = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // Windows записывает результат в локальную структуру заданного размера.
    if unsafe { GlobalMemoryStatusEx(&mut info) } == 0 {
        return None;
    }
    Some((info.ullAvailPhys.min(info.ullAvailPageFile) >> 20) as usize)
}

#[cfg(not(windows))]
fn available_mib() -> Option<usize> {
    None
}

pub(super) struct Budget {
    pub threads: usize,
    pub regions: usize,
    pub memory: Option<usize>,
    remaining: AtomicUsize,
}

impl Budget {
    pub fn new(client: bool, jobs: usize) -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        Self::plan(client, jobs, cpus, available_mib())
    }

    fn plan(client: bool, jobs: usize, cpus: usize, memory: Option<usize>) -> Self {
        // Оценки для одновременных сеток и пакетов UE2, буферов L2J и
        // контекстов Zstd. Оставляем четверть свободной памяти системе.
        let usable = memory.unwrap_or(4096) / 4 * 3;
        let per_region = if client { 512 } else { 160 };
        // Сначала резервируем один регион и рабочие буферы для всех доступных
        // ядер. Остаток определяет, сколько ещё карт можно держать в памяти.
        const BUFFER: usize = 48;
        let threads = cpus.min(1 + usable.saturating_sub(per_region) / BUFFER);
        let capacity = usable.saturating_sub(threads * BUFFER) / (per_region - BUFFER);
        let regions = jobs.min(threads).min(capacity.max(1));
        let threads = threads.min(regions * 64);
        Self {
            threads,
            regions,
            memory,
            remaining: AtomicUsize::new(jobs),
        }
    }

    pub fn finish_region(&self) {
        self.remaining.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn width(&self, slot: usize) -> usize {
        // Число оставшихся заданий только убывает. Занятые ранее потоки
        // используют прежнюю (меньшую) долю, вложенные пулы не перемножаются.
        let active = self
            .regions
            .min(self.remaining.load(Ordering::Relaxed))
            .max(1);
        let initial = self.threads / self.regions + usize::from(slot < self.threads % self.regions);
        initial.max(self.threads / active)
    }
}

// Главный поток обрабатывает первую полосу. Собираем полосы в порядке X,
// чтобы планирование ОС не меняло порядок блоков и контрольные суммы.
pub(super) fn ranges<T: Send>(
    total: usize,
    width: usize,
    work: impl Fn(Range<usize>) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let n = width.min(total);
    if n <= 1 {
        return Ok(vec![work(0..total)?]);
    }
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(n - 1);
        let work = &work;
        for i in 1..n {
            let range = i * total / n..(i + 1) * total / n;
            handles.push(
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || work(range))
                    .map_err(super::error)?,
            );
        }
        let mut results = Vec::with_capacity(n);
        results.push(work(0..total / n)?);
        for handle in handles {
            results.push(
                handle
                    .join()
                    .map_err(|_| "Сбой потока обработки региона")??,
            );
        }
        Ok(results)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_limits_regions_and_idle_cores_help_last_job() {
        let budget = Budget::plan(true, 20, 16, Some(8192));
        assert_eq!(budget.regions, 11);
        assert_eq!(budget.threads, 16);
        assert_eq!(budget.width(0), 2);
        assert_eq!(
            (0..budget.regions).map(|i| budget.width(i)).sum::<usize>(),
            16
        );
        for _ in 1..20 {
            budget.finish_region();
        }
        assert_eq!(budget.width(0), 16);
        let small = Budget::plan(false, 5, 16, Some(128));
        assert_eq!((small.regions, small.width(0)), (1, 1));
        assert_eq!(Budget::plan(false, 1, 8, Some(8192)).width(0), 8);
    }

    #[test]
    fn uneven_ranges_keep_order_and_report_failure() {
        let parts = ranges(64, 7, Ok).unwrap();
        assert!(parts.into_iter().flatten().eq(0..64));
        assert!(ranges(64, 3, |r| if r.contains(&40) {
            Err("ошибка".into())
        } else {
            Ok(())
        })
        .is_err());
    }
}
