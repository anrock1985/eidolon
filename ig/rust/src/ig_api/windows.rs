use super::{live_actions, live_state, protocol, ActionPlan};
use crate::run_log::RunLog;
use std::fs::{File, OpenOptions};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

pub(super) struct WorldCheck {
    pub directory: std::path::PathBuf,
    pub server_id: u8,
    pub character: String,
    pub actions: Option<ActionPlan>,
}

pub(super) fn login(
    pipe: &str,
    world_check: Option<WorldCheck>,
    payload: Vec<u8>,
    log: Arc<RunLog>,
) -> Result<String, String> {
    let mapped = matches!(
        world_check.as_ref().and_then(|check| check.actions),
        Some(ActionPlan::ApproachOnMap(_) | ActionPlan::CityTour | ActionPlan::RouteAndChat { .. })
    );
    let (mut stream, agent) = connect_and_handshake(pipe, mapped, &log)?;
    let doors = mapped && agent.capabilities & protocol::AGENT_CAP_DOORS != 0;
    let worker_log = Arc::clone(&log);
    let automatic = world_check.is_some();
    let actions = world_check.as_ref().and_then(|check| check.actions);
    if matches!(
        actions,
        Some(ActionPlan::RouteAndChat { .. } | ActionPlan::CityTour)
    ) && agent.capabilities & live_actions::CLIENT_MOVEMENT_CAPABILITY == 0
    {
        return Err("ERR-IG-032: сервис IG не поддерживает AGENT_CAP_CLIENT_MOVEMENT".into());
    }
    let (result_sender, result_receiver) = mpsc::channel();
    // Канал блокирующий. Дедлайн сохраняется даже при остановке ответов после LaunchClient.
    thread::Builder::new()
        .spawn(move || {
            let result =
                protocol::launch_and_login(&mut stream, agent, payload, automatic, |event| {
                    worker_log.record(event)
                })
                .and_then(|(agent, session)| {
                    let snapshot = world_check
                        .map(|check| {
                            live_state::verify_in_game(
                                &mut stream,
                                &session,
                                check.server_id,
                                &check.character,
                                |event| worker_log.record(event),
                            )
                            .map(|mut snapshot| {
                                snapshot.run_dir = Some((check.directory, doors));
                                snapshot
                            })
                        })
                        .transpose()?;
                    Ok((stream, agent, session, snapshot))
                });
            let _ = result_sender.send(result);
        })
        .map_err(|error| format!("ERR-IG-023: не удалось начать вход: {error}"))?;

    let (mut stream, hello, session, snapshot) = result_receiver
        .recv_timeout(Duration::from_secs(360))
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => {
                "ERR-IG-025: истёк срок входа; исход запуска неизвестен"
            }
            mpsc::RecvTimeoutError::Disconnected => "ERR-IG-023: вход прерван",
        })??;

    let outcome = if automatic {
        "in_game"
    } else {
        "client_launched_without_login"
    };
    let summary = format!(
        "{outcome} session_id={} pid={} agent_version={:?} capabilities=0x{:08x} sessions_before_launch={}",
        session.id, session.pid, hello.version, hello.capabilities, hello.session_count
    );
    if matches!(actions, Some(ActionPlan::Capture)) {
        // Управляющий канал закрывается: запись пакетов идёт в агенте и не
        // зависит от подписок, а простаивающая очередь событий не переполняется.
        log.record(format_args!(
            "event=capture_ready dump=decrypted/session-{}-{}.log control_channel=closed",
            session.id, session.pid
        ))?;
        return Ok(format!(
            "{summary} capture=ready dump=decrypted\\session-{}-{}.log",
            session.id, session.pid
        ));
    }
    if let (Some(actions), Some(snapshot)) = (actions, snapshot) {
        println!("{summary}");
        let (description, timeout, outcome) = match actions {
            ActionPlan::Approach(_) => (
                "Eidolon проверяет ближайшую цель и подход.",
                live_actions::ACTION_TIMEOUT,
                "approach=confirmed",
            ),
            ActionPlan::ApproachOnMap(_) => (
                "Eidolon ищет ближайшего доступного NPC и проверяет диалог или подход.",
                live_actions::ACTION_TIMEOUT
                    + live_actions::NAVIGATION_TIMEOUT
                    + live_actions::DIALOG_WAIT,
                "approach=confirmed",
            ),
            ActionPlan::RouteAndChat { settle, .. } => (
                "Eidolon проверяет маршрут к трём целям и сообщение в общем чате.",
                live_actions::route_timeout(settle),
                "route=confirmed chat=confirmed position_source=client",
            ),
            ActionPlan::CityTour => (
                "Eidolon обследует районы города и посещает доступных NPC и игроков. Для остановки нажмите Enter.",
                live_actions::city::TOUR_TIMEOUT + live_actions::NAVIGATION_TIMEOUT,
                "city_tour=completed",
            ),
            // Режим записи завершается выше и до игрового сценария не доходит.
            ActionPlan::Capture => unreachable!("режим записи обработан до игрового сценария"),
        };
        println!("{description}");
        let release = match actions {
            ActionPlan::ApproachOnMap(_)
            | ActionPlan::RouteAndChat { .. }
            | ActionPlan::CityTour => {
                let executable = std::env::current_exe().map_err(|error| {
                    format!("ERR-IG-034: не удалось определить путь программы: {error}")
                })?;
                let directory = executable
                    .parent()
                    .ok_or("ERR-IG-034: не найден каталог программы")?;
                Some(directory.to_owned())
            }
            _ => None,
        };
        let (result_sender, result_receiver) = mpsc::channel();
        thread::Builder::new()
            .spawn(move || {
                let result = match actions {
                    ActionPlan::Approach(radius) => live_actions::approach_nearest(
                        &mut stream,
                        &session,
                        snapshot,
                        radius,
                        release,
                        |event| log.record(event),
                    )
                    .map(|()| outcome),
                    ActionPlan::ApproachOnMap(radius) => live_actions::visit_npc(
                        &mut stream,
                        &session,
                        snapshot,
                        radius,
                        release,
                        |event| log.record(event),
                    ),
                    ActionPlan::RouteAndChat { radius, settle } => live_actions::route_then_chat(
                        &mut stream,
                        &session,
                        snapshot,
                        radius,
                        settle,
                        release,
                        |event| log.record(event),
                    )
                    .map(|()| outcome),
                    ActionPlan::CityTour => live_actions::city::tour(
                        &mut stream,
                        &session,
                        snapshot,
                        release,
                        |event| log.record(event),
                    ),
                    ActionPlan::Capture => {
                        unreachable!("режим записи обработан до игрового сценария")
                    }
                };
                let _ = result_sender.send(result);
            })
            .map_err(|error| format!("ERR-IG-023: не удалось начать игровой сценарий: {error}"))?;
        let outcome = result_receiver
            .recv_timeout(timeout + Duration::from_secs(1))
            .map_err(|_| "ERR-IG-025: истёк срок игрового сценария")??;
        return Ok(format!("{summary} {outcome}"));
    }
    Ok(summary)
}

fn connect_and_handshake(
    pipe: &str,
    mapped: bool,
    log: &Arc<RunLog>,
) -> Result<(File, protocol::HelloAck), String> {
    let pipe = pipe.to_owned();
    let (result_sender, result_receiver) = mpsc::channel();
    log.record(format_args!("event=connect_started pipe={pipe:?}"))?;
    let log = Arc::clone(log);
    thread::Builder::new()
        .spawn(move || {
            let result = connect(&pipe)
                .map_err(|error| format!("ERR-IG-023: не удалось открыть канал агента: {error}"))
                .and_then(|mut stream| {
                    log.record("event=connected")?;
                    let agent =
                        protocol::handshake(&mut stream, mapped, |event| log.record(event))?;
                    // После дедлайна получателя нет. Поток не отправляет LaunchClient сам.
                    Ok((stream, agent))
                });
            let _ = result_sender.send(result);
        })
        .map_err(|error| format!("ERR-IG-023: не удалось начать рукопожатие: {error}"))?;

    result_receiver
        .recv_timeout(Duration::from_secs(15))
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => {
                "ERR-IG-033: сервис IG не подтвердил Hello за 15 с; запуск игры не запрашивался"
            }
            mpsc::RecvTimeoutError::Disconnected => "ERR-IG-023: рукопожатие прервано",
        })?
}

fn connect(pipe: &str) -> std::io::Result<File> {
    let start = Instant::now();
    loop {
        match OpenOptions::new().read(true).write(true).open(pipe) {
            // Агент из комплекта может ещё создавать канал или обслуживать другое подключение.
            Err(error)
                if matches!(error.raw_os_error(), Some(2 | 231))
                    && start.elapsed() < Duration::from_secs(10) =>
            {
                thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}
