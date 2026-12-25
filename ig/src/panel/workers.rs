//! Завершение сессий без ожидания занятого потока в обработчике окна.
use crate::profiles::Store;
use crate::run_log::RunLog;
use crate::sessions::Registry;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;

pub(super) type Jobs = HashMap<i64, JoinHandle<Result<(), String>>>;

/// Вызывается таймером, а при закрытии ещё и из цикла кадров egui.
/// Повторный вызов не обрабатывает уже снятые задачи.
pub(super) fn collect(
    jobs: &mut Jobs,
    registry: &mut Registry,
    store: &Store,
    log: &RunLog,
) -> Result<(), String> {
    let finished = jobs
        .iter()
        .filter(|(_, job)| job.is_finished())
        .map(|(&id, _)| id)
        .collect::<Vec<_>>();
    for id in finished {
        let entry = registry.0.get_mut(&id).unwrap();
        let result = jobs.remove(&id).unwrap().join().unwrap_or_else(|_| {
            entry.watch.uncertain.store(true, Ordering::Release);
            Err("ERR-IG-023: прерван поток сессии. Проверьте клиент.".into())
        });
        entry.result = Some(result);
        if !entry.watch.uncertain.load(Ordering::Acquire) {
            store.set_pending(id, None)?;
        }
        log.record(format_args!(
            "event=panel_finished profile_id={id} success={}",
            entry.result.as_ref().is_some_and(Result::is_ok)
        ))?;
    }

    Ok(())
}

#[test]
fn closing_without_timer_drains_three_workers_and_keeps_uncertain_attempt() {
    use std::path::Path;
    use std::time::{Duration, Instant};

    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let mut registry = Registry::default();
    let mut jobs = Jobs::new();
    let path = std::env::temp_dir().join(format!("eidolon-close-{}.log", std::process::id()));
    let log = RunLog::create(&path).unwrap();
    for name in ["First", "Second", "Third"] {
        let key = store.new_key().unwrap();
        store.save(None, &key, name).unwrap();
    }
    let profiles = store.list().unwrap();
    let mut senders = Vec::new();
    for (index, profile) in profiles.iter().enumerate() {
        let watch = registry.reserve(profile, Default::default()).unwrap();
        store
            .set_pending(profile.id, Some(&format!("attempt-{index}")))
            .unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        senders.push(send);
        jobs.insert(
            profile.id,
            std::thread::spawn(move || {
                receive.recv().unwrap();
                watch.uncertain.store(index == 1, Ordering::Release);
                Ok(())
            }),
        );
    }
    let mut collect_frame = |jobs: &mut Jobs| collect(jobs, &mut registry, &store, &log).unwrap();
    collect_frame(&mut jobs);
    assert_eq!(jobs.len(), 3);
    for index in [2, 0, 1] {
        let id = profiles[index].id;
        senders[index].send(()).unwrap();
        let limit = Instant::now() + Duration::from_secs(3);
        while jobs.contains_key(&id) {
            assert!(Instant::now() < limit);
            collect_frame(&mut jobs);
            std::thread::yield_now();
        }
    }
    collect_frame(&mut jobs);
    assert!(jobs.is_empty());
    assert_eq!(store.pending().unwrap(), ["attempt-1"]);
    log.finish("event=panel_closed").unwrap();
    let events = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(events.matches("event=panel_finished ").count(), 3);
}
