use super::channel::{self, Frame, Metrics};
use super::{live_actions, live_state, protocol, ActionPlan};
use crate::release_login::Acceptance;
use crate::run_log::RunLog;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Mutex;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{ERROR_IO_PENDING, WAIT_OBJECT_0},
    Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_OVERLAPPED},
    System::{
        Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE},
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    },
};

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
    cancelled: &Arc<std::sync::atomic::AtomicBool>,
    launched_session: Arc<std::sync::atomic::AtomicU32>,
) -> Result<String, String> {
    let mapped = matches!(
        world_check.as_ref().and_then(|check| check.actions),
        Some(ActionPlan::ApproachOnMap(_) | ActionPlan::CityTour | ActionPlan::RouteAndChat { .. })
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let open = |flags| {
        let stop =
            Arc::new(Stop::new().map_err(|e| format!("ERR-IG-023: событие остановки IG: {e}"))?);
        let guard = CancelOnDrop(stop.clone());
        let (stream, agent) = connect_and_handshake(pipe, flags, &log, stop, deadline)?;
        Ok(((guard, stream), agent))
    };
    let legacy = std::env::var("EIDOLON_LEGACY_DOORS").as_deref() == Ok("1");
    let ((_guard, mut stream), agent, extended) = protocol::negotiate_doors(mapped, legacy, open)?;
    let doors = mapped && agent.capabilities & protocol::AGENT_CAP_DOORS != 0;
    let format = live_state::WorldFormat::negotiated(extended, agent.capabilities);
    log.record(format_args!(
        "event=world_format summon_kind={} doors_revision={extended}",
        format.summon_kind
    ))?;
    if mapped {
        let mode = if extended {
            "extended"
        } else if doors {
            "legacy"
        } else {
            "unavailable"
        };
        log.record(format_args!(
            "event=door_mode mode={mode} forced_legacy={legacy} capabilities=0x{:08x}",
            agent.capabilities
        ))?;
    }
    let worker_log = Arc::clone(&log);
    let automatic = world_check.is_some();
    let server = world_check.as_ref().map(|check| check.server_id);
    let actions = world_check.as_ref().and_then(|check| check.actions);
    let acceptance = match actions {
        Some(ActionPlan::Acceptance(case)) => Some(case),
        _ => None,
    };
    if let Some(case) = acceptance {
        log.record(format_args!(
            "event=acceptance_started scenario={} mode=live",
            case.code()
        ))?;
        if agent.capabilities & 0x0040 == 0 {
            return Err("ERR-IG-032: нет AGENT_CAP_CREATE_CHARACTER для выбора слота".into());
        }
    }
    if actions.is_some_and(|plan| !matches!(plan, ActionPlan::Capture))
        && agent.capabilities & live_actions::CLIENT_MOVEMENT_CAPABILITY == 0
    {
        return Err("ERR-IG-032: сервис IG не поддерживает AGENT_CAP_CLIENT_MOVEMENT".into());
    }
    let expected_id = match (&world_check, acceptance) {
        (Some(check), Some(Acceptance::Recover | Acceptance::Repeat)) => {
            Some(read_identity(&check.directory)?)
        }
        _ => None,
    };
    let session_for_stop = Arc::clone(&launched_session);
    let worker_cancelled = Arc::clone(cancelled);
    let recovery_pipe = pipe.to_owned();
    let recovery_stop =
        Arc::new(Stop::new().map_err(|e| format!("ERR-IG-023: восстановление IG: {e}"))?);
    let _recovery_guard = CancelOnDrop(Arc::clone(&recovery_stop));
    let (result_sender, result_receiver) = mpsc::channel();
    if cancelled.load(std::sync::atomic::Ordering::Acquire) {
        return Err("ERR-IG-025: запуск отменён оператором".into());
    }
    // При выходе по дедлайну отменяем обе операции канала.
    thread::Builder::new()
        .spawn(move || {
            let result = protocol::launch_and_login(
                &mut stream,
                agent,
                payload,
                automatic && acceptance.is_none(),
                |id| {
                    launched_session.store(id, std::sync::atomic::Ordering::Release);
                },
                |event| worker_log.record(event),
            )
            .and_then(|(agent, session)| {
                let mut selection = None;
                let mut stream = if let (Some(case), Some(check)) = (acceptance, &world_check) {
                    let (restored, chosen) = super::characters::enter(
                        stream,
                        super::characters::EntryRequest {
                            session: &session,
                            server: check.server_id,
                            case,
                            expected_id,
                        },
                        &worker_cancelled,
                        || {
                            let (channel, hello) = connect_and_handshake(
                                &recovery_pipe,
                                0,
                                &worker_log,
                                recovery_stop,
                                Instant::now() + Duration::from_secs(15),
                            )?;
                            if hello.version != agent.version
                                || hello.capabilities != agent.capabilities
                            {
                                return Err("ERR-IG-027: изменился профиль API IG после обрыва".into());
                            }
                            Ok(channel)
                        },
                        |event| worker_log.record(event),
                    )?;
                    selection = Some(chosen);
                    restored
                } else {
                    stream
                };
                let snapshot = world_check
                    .map(|check| {
                        live_state::verify_in_game(
                            &mut stream,
                            &session,
                            check.server_id,
                            &check.character,
                            format,
                            |event| worker_log.record(event),
                        )
                        .and_then(|mut snapshot| {
                            if let Some(chosen) = &selection {
                                if chosen.created {
                                    let path = identity_path(&check.directory)?;
                                    std::fs::write(path, chosen.id.to_string()).map_err(|error| {
                                        format!("ERR-IG-024: не сохранён ID персонажа: {error}")
                                    })?;
                                }
                                worker_log.record(format_args!(
                                    "event=verified_character character_id={} actor_id={} created={} recovered={}",
                                    chosen.id, snapshot.own.id, chosen.created, chosen.recovered
                                ))?;
                            }
                            snapshot.run_dir = Some((check.directory, doors));
                            Ok::<_, String>(snapshot)
                        })
                    })
                    .transpose()?;
                Ok((stream, agent, session, snapshot, selection))
            });
            let _ = result_sender.send(result);
        })
        .map_err(|error| format!("ERR-IG-023: не удалось начать вход: {error}"))?;

    let login_deadline = Instant::now() + Duration::from_secs(360);
    let (mut stream, hello, session, snapshot, selection) = loop {
        if cancelled.load(std::sync::atomic::Ordering::Acquire)
            && acceptance.is_some()
            && session_for_stop.load(std::sync::atomic::Ordering::Acquire) != 0
        {
            return Err("ERR-IG-025: отмена проверки этапа 1".into());
        }
        match result_receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => break result?,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < login_deadline => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err("ERR-IG-025: истёк срок входа; исход запуска неизвестен".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("ERR-IG-023: вход прерван".into())
            }
        }
    };

    // Позднее подтверждение запуска нужно для закрытия сессии, а не для старта действий.
    if cancelled.load(std::sync::atomic::Ordering::Acquire) {
        return Err("ERR-IG-025: вход отменён оператором".into());
    }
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
        if let (Some(case), Some(choice)) = (acceptance, &selection) {
            if matches!(case, Acceptance::Recover | Acceptance::Repeat) {
                return Ok(format!(
                    "{summary} scenario={} character_id={} recovered={} create_requested=false",
                    case.code(),
                    choice.id,
                    choice.recovered
                ));
            }
        }
        let (description, timeout, outcome) = match actions {
            ActionPlan::Acceptance(Acceptance::Npc | Acceptance::Player) => (
                "Eidolon проверяет выбор ближайшей цели и координаты сервера.",
                live_actions::ACTION_TIMEOUT, "approach=confirmed position_source=server_snapshot"
            ),
            ActionPlan::Approach(_) | ActionPlan::Acceptance(_) => (
                "Eidolon проверяет ближайшую цель и подход.",
                live_actions::ACTION_TIMEOUT,
                "approach=confirmed",
            ),
            ActionPlan::ApproachOnMap(_) => (
                "Eidolon ищет ближайшего доступного NPC и проверяет диалог или подход.",
                live_actions::visit_timeout(),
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
                    ActionPlan::Acceptance(case @ (Acceptance::Npc | Acceptance::Player)) => {
                        live_actions::server_approach(
                            &mut stream,
                            &session,
                            snapshot,
                            case,
                            |event| log.record(event),
                        )
                    }
                    ActionPlan::Acceptance(_) => live_actions::approach_nearest(
                        &mut stream,
                        &session,
                        snapshot,
                        80,
                        release,
                        |event| log.record(event),
                    )
                    .map(|()| "approach=confirmed position_source=client"),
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
                        server.expect("городской обход после проверки мира"),
                        snapshot,
                        release,
                        |event| log.record(event),
                    ),
                    ActionPlan::Capture => {
                        unreachable!("режим записи обработан до игрового сценария")
                    }
                };
                drop(stream);
                let _ = result_sender.send(result);
            })
            .map_err(|error| format!("ERR-IG-023: не удалось начать игровой сценарий: {error}"))?;
        let outcome =
            super::wait_for_action(result_receiver, timeout + Duration::from_secs(1), cancelled)?;
        let detail = selection
            .zip(acceptance)
            .map(|(choice, case)| {
                format!(
                    " scenario={} character_id={} created={} recovered={}",
                    case.code(),
                    choice.id,
                    choice.created,
                    choice.recovered
                )
            })
            .unwrap_or_default();
        return Ok(format!("{summary} {outcome}{detail}"));
    }
    Ok(summary)
}

fn identity_path(directory: &Path) -> Result<std::path::PathBuf, String> {
    Ok(directory
        .parent()
        .ok_or("ERR-IG-024: нет каталога журналов")?
        .join(format!("ls-{}.id", Acceptance::Create.character())))
}

fn read_identity(directory: &Path) -> Result<u32, String> {
    std::fs::read_to_string(identity_path(directory)?)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&id| id != 0)
        .ok_or_else(|| "ERR-IG-022: нет подтверждённого ID создания в этом комплекте".into())
}

// Сценарий может уже освободить канал или ждать на нём ответ.
// Закрытие имеет отдельный канал без подписок и единый срок на весь обмен.
pub(crate) fn close_release_session(
    pipe: &str,
    session_id: u32,
    log: Arc<RunLog>,
) -> Result<u32, String> {
    let stop = Arc::new(Stop::new().map_err(|e| format!("ERR-IG-023: событие закрытия IG: {e}"))?);
    let _guard = CancelOnDrop(Arc::clone(&stop));
    let pipe = pipe.to_owned();
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("ig-close".into())
        .spawn(move || {
            let result = connect(&pipe)
                .and_then(|file| Pipe::new(file, stop, log.clone()))
                .map_err(|e| format!("ERR-IG-023: канал закрытия IG: {e}"))
                .and_then(|mut stream| {
                    protocol::handshake(&mut stream, 0, |_| Ok(()))?;
                    protocol::close_session(&mut stream, session_id)
                });
            let _ = sender.send(result);
        })
        .map_err(|e| format!("ERR-IG-023: поток закрытия IG: {e}"))?;
    receiver
        .recv_timeout(Duration::from_secs(10))
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => "ERR-IG-025: нет подтверждения закрытия IG за 10 с",
            mpsc::RecvTimeoutError::Disconnected => "ERR-IG-023: ожидание закрытия IG прервано",
        })?
}

fn connect_and_handshake(
    pipe: &str,
    flags: u32,
    log: &Arc<RunLog>,
    stop: Arc<Stop>,
    deadline: Instant,
) -> Result<(Pipe, protocol::HelloAck), String> {
    let pipe = pipe.to_owned();
    let (result_sender, result_receiver) = mpsc::channel();
    log.record(format_args!("event=connect_started pipe={pipe:?}"))?;
    let log = Arc::clone(log);
    thread::Builder::new()
        .spawn(move || {
            let result = connect(&pipe)
                .and_then(|file| Pipe::new(file, stop, log.clone()))
                .map_err(|error| format!("ERR-IG-023: не удалось открыть канал агента: {error}"))
                .and_then(|mut stream| {
                    log.record("event=connected")?;
                    let agent =
                        live_state::negotiate_world(&mut stream, flags, |event| log.record(event))?;
                    // После дедлайна получателя нет. Поток не отправляет LaunchClient сам.
                    Ok((stream, agent))
                });
            let _ = result_sender.send(result);
        })
        .map_err(|error| format!("ERR-IG-023: не удалось начать рукопожатие: {error}"))?;

    result_receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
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
        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(pipe)
        {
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

fn event() -> io::Result<OwnedHandle> {
    // Новый дескриптор принадлежит ровно одному OwnedHandle.
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

struct Stop {
    signal: OwnedHandle,
    stopped: Mutex<bool>,
}
impl Stop {
    fn new() -> io::Result<Self> {
        Ok(Self {
            signal: event()?,
            stopped: Mutex::new(false),
        })
    }
    fn cancel(&self) {
        let mut stopped = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        *stopped = true;
        unsafe {
            SetEvent(self.signal.as_raw_handle());
        }
    }
    fn check(&self) -> io::Result<std::sync::MutexGuard<'_, bool>> {
        let guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            return Err(io::Error::other("канал IG остановлен"));
        }
        Ok(guard)
    }
}
struct CancelOnDrop(Arc<Stop>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct Endpoint {
    file: Arc<File>,
    stop: Arc<Stop>,
    ready: OwnedHandle,
}

impl Endpoint {
    fn transfer(&self, issue: impl FnOnce(*mut OVERLAPPED) -> i32) -> io::Result<usize> {
        let file = self.file.as_raw_handle();
        let mut op = OVERLAPPED {
            hEvent: self.ready.as_raw_handle(),
            ..Default::default()
        };
        // Отмена и начало операции синхронизированы. Ожидание не держит блокировку.
        let guard = self.stop.check()?;
        let started = issue(&mut op);
        let pending = started == 0;
        if pending {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        drop(guard);
        let mut count = 0;
        // События живут до завершения операции. Даже после CancelIoEx нельзя
        // освобождать буфер и OVERLAPPED до получения результата.
        unsafe {
            if pending {
                let handles = [self.stop.signal.as_raw_handle(), op.hEvent];
                if WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) != WAIT_OBJECT_0 + 1 {
                    CancelIoEx(file, &op);
                    GetOverlappedResult(file, &op, &mut count, 1);
                    return Err(io::Error::other("операция IG отменена"));
                }
            }
            if GetOverlappedResult(file, &op, &mut count, 1) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(count as usize)
    }
}
impl Read for Endpoint {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.transfer(|op| unsafe {
            ReadFile(
                self.file.as_raw_handle(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                std::ptr::null_mut(),
                op,
            )
        })
    }
}
struct Pipe {
    writer: Endpoint,
    reader: Option<thread::JoinHandle<()>>,
    queue: mpsc::Receiver<io::Result<Frame>>,
    current: io::Cursor<Vec<u8>>,
    metrics: Metrics,
    log: Arc<RunLog>,
}
impl Pipe {
    fn new(file: File, stop: Arc<Stop>, log: Arc<RunLog>) -> io::Result<Self> {
        let file = Arc::new(file);
        let input = Endpoint {
            file: file.clone(),
            stop: stop.clone(),
            ready: event()?,
        };
        let writer = Endpoint {
            file,
            stop: stop.clone(),
            ready: event()?,
        };
        let (tx, queue) = channel::queue();
        let logger = log.clone();
        let reader = thread::Builder::new()
            .name("ig-reader".into())
            .spawn(move || {
                if channel::pump(BufReader::with_capacity(32768, input), tx).is_err() {
                    stop.cancel();
                    let _ = logger.record("event=ig_queue_overflow");
                }
            })?;
        Ok(Self {
            writer,
            reader: Some(reader),
            queue,
            current: io::Cursor::default(),
            metrics: Metrics::default(),
            log,
        })
    }
}
impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.current.position() as usize == self.current.get_ref().len() {
            let frame = self
                .queue
                .recv()
                .map_err(|_| io::Error::other("читатель IG остановлен"))??;
            drop(self.writer.stop.check()?);
            self.metrics.received(&frame);
            self.current = frame.bytes;
        }
        self.current.read(buf)
    }
}
impl Write for Pipe {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        let len = buf.len();
        if len == 0 {
            return Ok(0);
        }
        if len < 16 {
            return Err(io::Error::other("неполный заголовок IG"));
        }
        if self
            .reader
            .as_ref()
            .is_none_or(|reader| reader.is_finished())
        {
            return Err(io::Error::other("читатель IG остановлен"));
        }
        self.metrics.request(buf);
        while !buf.is_empty() {
            let n = self.writer.transfer(|op| unsafe {
                WriteFile(
                    self.writer.file.as_raw_handle(),
                    buf.as_ptr(),
                    buf.len() as u32,
                    std::ptr::null_mut(),
                    op,
                )
            })?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            buf = &buf[n..];
        }
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Drop for Pipe {
    fn drop(&mut self) {
        self.writer.stop.cancel();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = self.log.record(self.metrics.summary());
    }
}
