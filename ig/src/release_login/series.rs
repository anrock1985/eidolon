//! Пункт 99. Только процесс серии получает команду остановки от панели. Каждому входу принадлежит
//! отдельный канал ввода и отдельная группа процессов Windows.
use crate::console::show;
use crate::run_log::{create_run_directory, RunLog};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

const RUNS: usize = 101;
const PAUSE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);
const RESULT: &str = "series.result";

pub(super) fn signal(directory: &Path, outcome: &str) -> Result<(), String> {
    let temp = directory.join("series.tmp");
    fs::write(&temp, outcome)
        .and_then(|()| fs::rename(temp, directory.join(RESULT)))
        .map_err(|e| format!("Не удалось передать итог прогона: {e}"))
}

fn stopped(input: &Receiver<()>, wait: Duration) -> bool {
    !matches!(input.recv_timeout(wait), Err(RecvTimeoutError::Timeout))
}

pub(super) fn run(release: &Path, directory: &Path) -> Result<(), String> {
    let log = RunLog::create(&directory.join("series.log")).map_err(|e| e.to_string())?;
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let (sender, input) = mpsc::channel();
    thread::spawn(move || {
        let _ = std::io::stdin().read_line(&mut String::new());
        let _ = sender.send(());
    });
    let result = repeat(&log, &input, PAUSE, |index| {
        let attempt = create_run_directory(&release.join("logs"), "stage1-login")
            .map_err(|e| e.to_string())?;
        let id = attempt
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Некорректный ID прогона")?;
        let startup = RunLog::create(&attempt.join("startup.log")).map_err(|e| e.to_string())?;
        startup.record(format_args!(
            "event=login_process_requested series={:?} index={index}",
            directory.file_name().unwrap()
        ))?;
        show(
            &log,
            &format!("Прогон {index}/{RUNS}. Журналы: {}\n", attempt.display()),
        )?;
        log.record(format_args!("event=series_attempt index={index} run={id}"))?;
        let mut child = Command::new(&executable)
            .current_dir(release)
            .args(["release-login", id, "city-tour-auto"])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Не удалось запустить процесс входа: {e}"))?;
        let result = supervise(&mut child, &attempt, &log, &input, PAUSE);
        // Закрытый канал останавливает текущую попытку и при ошибке журнала.
        drop(child.stdin.take());
        let status = child.wait().map_err(|e| e.to_string())?;
        let observed = result?;
        let stop = observed == "cancelled";
        let mut outcome = if stop {
            stopped_result(&attempt)?
        } else {
            observed
        };
        if !status.success() && outcome != "cancelled" {
            outcome = "failed";
        }
        startup.finish(format_args!("result={outcome} status={status}"))?;
        Ok((outcome, stop))
    });
    if let Err(error) = &result {
        log.finish(format_args!("event=series_aborted error={error:?}"))?;
    }
    result
}

fn stopped_result(directory: &Path) -> Result<&'static str, String> {
    match fs::read_to_string(directory.join(RESULT)) {
        Ok(value) => parse_result(&value),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("cancelled"),
        Err(error) => Err(error.to_string()),
    }
}

fn parse_result(value: &str) -> Result<&'static str, String> {
    match value {
        "success" => Ok("success"),
        "partial" => Ok("partial"),
        "failed" => Ok("failed"),
        _ => Err("Неизвестный итог прогона".into()),
    }
}

fn supervise(
    child: &mut Child,
    directory: &Path,
    log: &RunLog,
    input: &Receiver<()>,
    pause: Duration,
) -> Result<&'static str, String> {
    let marker = directory.join(RESULT);
    loop {
        if stopped(input, POLL) {
            return Ok("cancelled");
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            show(log, "Процесс входа завершился до сообщения об итоге.\n")?;
            return Ok("failed");
        }
        if marker.try_exists().map_err(|e| e.to_string())? {
            break;
        }
    }
    let outcome = parse_result(&fs::read_to_string(marker).map_err(|e| e.to_string())?)?;
    show(
        log,
        &format!(
            "Итог {outcome}. Закрытие клиента через {} с.\n",
            pause.as_secs()
        ),
    )?;
    if stopped(input, pause) {
        return Ok("cancelled");
    }
    if child
        .stdin
        .take()
        .ok_or("Нет канала остановки")?
        .write_all(b"\n")
        .is_err()
    {
        return Ok("failed");
    }
    Ok(outcome)
}

fn repeat(
    log: &RunLog,
    input: &Receiver<()>,
    pause: Duration,
    mut attempt: impl FnMut(usize) -> Result<(&'static str, bool), String>,
) -> Result<(), String> {
    let (mut success, mut partial, mut failed) = (0, 0, 0);
    let mut reason = "limit";
    show(
        log,
        "Серия обходов Gludin. Кнопка «Стоп» завершает всю серию.\n",
    )?;
    for index in 1..=RUNS {
        if stopped(input, Duration::ZERO) {
            reason = "operator";
            break;
        }
        let (result, stop) = attempt(index)?;
        log.record(format_args!(
            "event=series_result index={index} result={result} operator_stop={stop}"
        ))?;
        match result {
            "success" => success += 1,
            "partial" => partial += 1,
            "cancelled" => {
                reason = "operator";
                break;
            }
            _ => failed += 1,
        }
        if stop {
            reason = "operator";
            break;
        }
        if index < RUNS {
            show(
                log,
                &format!(
                    "Следующий запуск через {} с. Кнопка «Стоп» завершает серию.\n",
                    pause.as_secs()
                ),
            )?;
            if stopped(input, pause) {
                reason = "operator";
                break;
            }
        }
    }
    show(
        log,
        &format!("Серия завершена. Успешно {success}, с пропусками {partial}, ошибок {failed}.\n"),
    )?;
    log.finish(format_args!(
        "event=series_finished reason={reason} success={success} partial={partial} failed={failed}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn check_log(test: impl FnOnce(&Path, &RunLog)) {
        let root = create_run_directory(&std::env::temp_dir(), "series-test").unwrap();
        let log = RunLog::create(&root.join("series.log")).unwrap();
        test(&root, &log);
        drop(log);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn one_launch_and_a_hundred_repeats_include_all_outcomes() {
        check_log(|root, log| {
            let (_sender, input) = mpsc::channel();
            let mut attempts = 0;
            repeat(log, &input, Duration::ZERO, |index| {
                attempts += 1;
                assert_eq!(index, attempts);
                Ok((
                    match index % 3 {
                        1 => "failed",
                        2 => "partial",
                        _ => "success",
                    },
                    false,
                ))
            })
            .unwrap();
            assert_eq!(attempts, 101);
            let text = fs::read_to_string(root.join("series.log")).unwrap();
            assert_eq!(text.matches("event=series_result ").count(), 101);
            assert_eq!(text.matches("Следующий запуск").count(), 100);
            assert!(text.contains("reason=limit success=33 partial=34 failed=34"));
        });
    }

    #[test]
    fn stop_preserves_published_outcome_without_restarting() {
        for outcome in ["success", "partial", "failed"] {
            check_log(|root, log| {
                let (_sender, input) = mpsc::channel();
                assert_eq!(stopped_result(root).unwrap(), "cancelled");
                fs::write(root.join(RESULT), outcome).unwrap();
                repeat(log, &input, Duration::ZERO, |index| {
                    assert_eq!(index, 1);
                    Ok((stopped_result(root)?, true))
                })
                .unwrap();
                let text = fs::read_to_string(root.join("series.log")).unwrap();
                assert!(text.contains(&format!("result={outcome} operator_stop=true")));
                assert!(text.contains("reason=operator"));
            });
        }
    }

    #[test]
    fn enter_during_run_or_between_runs_stops_the_series() {
        for during_run in [false, true] {
            check_log(|root, log| {
                let (sender, input) = mpsc::channel();
                repeat(log, &input, PAUSE, |index| {
                    assert_eq!(index, 1);
                    if during_run {
                        return Ok(("cancelled", true));
                    }
                    sender.send(()).unwrap();
                    Ok(("failed", false))
                })
                .unwrap();
                let text = fs::read_to_string(root.join("series.log")).unwrap();
                assert!(text.contains("reason=operator"));
            });
        }
    }

    #[test]
    fn child_waits_for_enter_after_reporting_result() {
        const CHILD: &str = "EIDOLON_TEST_SERIES_DIR";
        if let Some(directory) = std::env::var_os(CHILD) {
            signal(Path::new(&directory), "partial").unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            let cancelled = std::env::var_os("EIDOLON_TEST_CANCEL").is_some();
            assert_eq!(line, if cancelled { "" } else { "\n" });
            return;
        }
        for cancel in [false, true] {
            check_log(|root, log| {
                let (sender, input) = mpsc::channel();
                let mut command = Command::new(std::env::current_exe().unwrap());
                if cancel {
                    command.env("EIDOLON_TEST_CANCEL", "1");
                }
                let mut child = command
                .args([
                    "--exact",
                    "release_login::series::tests::child_waits_for_enter_after_reporting_result",
                ])
                .env(CHILD, root)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
                let pause = if cancel {
                    PAUSE
                } else {
                    Duration::from_millis(150)
                };
                let cancel_worker = cancel.then(|| {
                    let path = root.join("series.log");
                    let stop = sender.clone();
                    thread::spawn(move || {
                        for _ in 0..500 {
                            if fs::read_to_string(&path)
                                .unwrap()
                                .contains("Закрытие клиента")
                            {
                                stop.send(()).unwrap();
                                return;
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                        panic!("Нет сообщения о паузе перед закрытием");
                    })
                });
                let start = Instant::now();
                let outcome = supervise(&mut child, root, log, &input, pause).unwrap();
                drop(sender);
                drop(child.stdin.take());
                assert!(child.wait().unwrap().success());
                if let Some(worker) = cancel_worker {
                    worker.join().unwrap();
                    assert_eq!(outcome, "cancelled");
                } else {
                    assert_eq!(outcome, "partial");
                    assert!(start.elapsed() >= pause);
                }
            });
        }
    }
}
