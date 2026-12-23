use super::{client_info, client_path, credential_store, series, Acceptance, LoginMode};
use crate::console::{run_controlled, show, Control};
use crate::ig_api::{self, ActionPlan, Backend, LoginSettings};
use crate::run_log::{self, RunLog};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const LS_SERVER_ID: u8 = 1;
const LS_CHARACTER: &str = "Pawn";
const APPROACH_RADIUS: u32 = 80;
// Маршрут подтверждает подход только вплотную: в прошлых прогонах клиент
// останавливался в 15–19 единицах от цели, поэтому 30 оставляет запас.
const ROUTE_RADIUS: u32 = 30;
const ROUTE_STEP_PAUSE: Duration = Duration::from_secs(2);

pub(crate) fn start(
    release: &Path,
    log: &RunLog,
    mode: LoginMode,
    control: &Control,
) -> Result<(), String> {
    let legacy_doors = matches!(mode, LoginMode::CityTourLegacy);
    let (run_prefix, mode) = match mode {
        LoginMode::Acceptance(case) => ("stage1-login", case.code()),
        LoginMode::WithoutLogin => ("stage1-login", "without-login"),
        LoginMode::AgentDefault => ("stage1-login", "agent-default"),
        LoginMode::Approach => ("stage1-login", "engine-packet"),
        LoginMode::RouteAndChat => ("stage1-login", "route-and-chat"),
        LoginMode::CityTour | LoginMode::CityTourLegacy => ("stage1-login", "city-tour"),
        LoginMode::CitySeries => ("city-series", "city-series"),
        LoginMode::Capture => ("stage1-capture", "capture"),
    };
    let directory = run_log::create_run_directory(&release.join("logs"), run_prefix)
        .map_err(|error| format!("Не удалось создать журнал входа: {error}"))?;
    let startup = RunLog::create(&directory.join("startup.log"))
        .map_err(|error| format!("Не удалось открыть журнал входа: {error}"))?;
    let id = directory
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or("Некорректный ID прогона")?;
    let result = show(log, &format!("Журналы прогона: {}\n", directory.display())).and_then(|()| {
        startup.record(format_args!("event=login_process_requested mode={mode}"))?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let mut command = Command::new(executable);
        // Контрольный режим действует только на этот запуск из меню.
        if legacy_doors {
            command.env("EIDOLON_LEGACY_DOORS", "1");
        }
        command
            .current_dir(release)
            .args(["release-login", id, mode]);
        let _ = control
            .output
            .try_send(format!("Журналы прогона: {}\n", directory.display()));
        run_controlled(&mut command, log, Some(control))
    });
    match &result {
        Ok(()) => startup.finish("result=success")?,
        Err(error) => startup.finish(format_args!("result=failed error={error:?}"))?,
    }
    result
}

pub(crate) fn run(id: &OsStr, mode: &OsStr) -> Result<(), String> {
    let series_controller = mode == "city-series";
    let acceptance = mode.to_str().and_then(Acceptance::parse);
    let series_attempt = mode == "city-tour-auto";
    let (backend, actions) = match mode.to_str() {
        Some("agent-default") => (
            Backend::AgentDefault,
            Some(ActionPlan::ApproachOnMap(APPROACH_RADIUS)),
        ),
        Some("engine-packet") => (
            Backend::EnginePacket,
            Some(ActionPlan::Approach(APPROACH_RADIUS)),
        ),
        Some("without-login") => (Backend::EnginePacket, None),
        Some("route-and-chat") => (
            Backend::EnginePacket,
            Some(ActionPlan::RouteAndChat {
                radius: ROUTE_RADIUS,
                settle: ROUTE_STEP_PAUSE,
            }),
        ),
        Some("capture") => (Backend::EnginePacket, Some(ActionPlan::Capture)),
        Some("city-tour" | "city-tour-auto" | "city-series") => {
            (Backend::EnginePacket, Some(ActionPlan::CityTour))
        }
        _ => (
            Backend::EnginePacket,
            Some(ActionPlan::Acceptance(
                acceptance.ok_or("Неизвестный режим подключения сервиса IG")?,
            )),
        ),
    };
    let id = id
        .to_str()
        .filter(|value| {
            (if series_controller {
                value.starts_with("city-series-")
            } else {
                value.starts_with("stage1-login-") || value.starts_with("stage1-capture-")
            }) && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .ok_or("Некорректный ID прогона")?;
    let release = std::env::current_exe().map_err(|error| error.to_string())?;
    let release = release.parent().ok_or("Не найден каталог релиза")?;
    let directory = release.join("logs").join(id);
    if !directory.join("startup.log").is_file() {
        return Err("Меню не подготовило каталог живого входа".into());
    }
    if series_controller {
        return series::run(release, &directory);
    }
    let log = RunLog::create(&directory.join("launcher.log"))
        .map_err(|error| format!("Не удалось открыть журнал живого входа: {error}"))?;
    let log = Arc::new(log);
    let result = login(
        release,
        &directory,
        id,
        backend,
        actions,
        &log,
        series_attempt,
    );
    match &result {
        Ok(Completion::ReportedFailure(error)) => {
            log.finish(format_args!("result=failed error={error:?}"))?;
            return Err(crate::console::REPORTED_FAILURE.into());
        }
        Ok(Completion::Finished) => log.finish("result=success")?,
        Ok(Completion::Partial) => log.finish("result=partial")?,
        Ok(Completion::Stopped) => log.finish("result=cancelled reason=operator_stop")?,
        Err(error) => {
            log.finish(format_args!("result=failed error={error:?}"))?;
        }
    }
    result.map(|_| ())
}

enum Completion {
    ReportedFailure(String),
    Finished,
    Partial,
    Stopped,
}

fn login(
    release: &Path,
    directory: &Path,
    id: &str,
    backend: Backend,
    actions: Option<ActionPlan>,
    log: &Arc<RunLog>,
    series_attempt: bool,
) -> Result<Completion, String> {
    let automatic = actions.is_some();
    let chosen_name;
    let character = match actions {
        Some(ActionPlan::Acceptance(Acceptance::Create)) => {
            let mut input = String::new();
            io::stdin()
                .read_line(&mut input)
                .map_err(|e| format!("ERR-IG-001: имя персонажа: {e}"))?;
            let name = input.trim();
            if name.is_empty() {
                return Ok(Completion::Stopped);
            }
            if !Acceptance::Create.accepts(name) {
                return Err("ERR-IG-001: недопустимое имя для создания.".into());
            }
            log.record("event=input_submitted field=character")?;
            chosen_name = name.to_owned();
            chosen_name.as_str()
        }
        Some(ActionPlan::Acceptance(Acceptance::Recover | Acceptance::Repeat)) => {
            chosen_name = super::confirmed_character(directory)?.0;
            chosen_name.as_str()
        }
        _ => LS_CHARACTER,
    };
    show(log, &format!("Журналы: {}\n", directory.display()))?;
    if !series_attempt {
        show(log, "Закройте ранее открытый игровой клиент.\n")?;
    }
    let agent_path = release.join(super::AGENT_EXECUTABLE);
    if !agent_path.is_file() {
        return Err(format!(
            "Отсутствует файл комплекта: {}",
            agent_path.display()
        ));
    }
    let client = client_path::configured()?;
    let game_path = client
        .to_str()
        .ok_or("Путь к l2.exe не представим в UTF-8")?;
    // Снимок клиента пишем рядом с журналом: по нему видно, на какой сборке
    // получен результат, даже когда поля версии в ресурсах пусты.
    let client_snapshot_info = client_info::ClientInfo::capture(&client)?;
    let client_snapshot = client_snapshot_info.write(directory)?;
    log.record(format_args!(
        "event=client_checked profile=l2cat-ls-x10 server_id={LS_SERVER_ID} character={character} {}",
        client_snapshot_info.event()
    ))?;
    show(
        log,
        &format!(
            "Клиент: {}\nСведения о клиенте: {}\n",
            client.display(),
            client_snapshot.display()
        ),
    )?;
    let account = automatic.then(credential_store::load).transpose()?;
    let capture = matches!(actions, Some(ActionPlan::Capture));
    let acceptance_profile;
    let profile = if let Some(ActionPlan::Acceptance(case)) = actions {
        acceptance_profile = format!("Проверка {} · LS [x10] · {character}.", case.code());
        &acceptance_profile
    } else if capture {
        "Профиль: LS [x10], персонаж Pawn. Запись событий без игровых команд."
    } else if matches!(actions, Some(ActionPlan::CityTour)) {
        "Профиль: LS [x10], персонаж Pawn. Обход NPC и игроков в границах города."
    } else if automatic {
        "Профиль: LS [x10], персонаж Pawn. Проверка выбора цели и подхода."
    } else {
        "Профиль: LS [x10], запуск без входа и без передачи реквизитов."
    };
    show(log, &format!("{profile}\n"))?;
    bind_session_lifetime()
        .map_err(|error| format!("Не удалось привязать время жизни агента к запуску: {error}"))?;
    log.record("event=process_cleanup_armed")?;

    let pipe = format!(r"\\.\pipe\eidolon-{id}");
    let mut agent = Agent::start(&agent_path, release, directory, &pipe)
        .map_err(|error| format!("Не удалось запустить сервис IG: {error}"))?;
    log.record(format_args!(
        "event=agent_started pid={} pipe={pipe:?} game_dump=true",
        agent.child.id()
    ))?;
    if automatic {
        show(log, "Агент запущен. Ожидаем вход в мир…\n")?;
    } else {
        show(log, "Агент запущен. Ожидаем открытие игрового клиента…\n")?;
    }

    if !series_attempt {
        show(log, "Кнопка «Стоп» доступна и до подтверждения входа.\n")?;
    }
    let launched_session = Arc::clone(&agent.session);
    let title = crate::window_title::Session::new(log);
    monitor_login(
        &mut agent,
        log,
        capture,
        series_attempt.then_some(directory),
        |cancelled| {
            let settings = LoginSettings {
                game_path,
                backend,
                server_id: LS_SERVER_ID,
                character,
                credentials: account
                    .as_ref()
                    .map(|account| (account.user.as_str(), account.password.as_str())),
                actions,
                panel: None,
                pipe: &pipe,
                launched_session,
                title: Arc::downgrade(&title),
            };
            ig_api::login_from_release(directory, settings, cancelled)
        },
    )
}

pub(crate) fn run_profile(
    release: &Path,
    directory: &Path,
    profile: &crate::profiles::Profile,
    watch: Arc<crate::sessions::Watch>,
) -> Result<(), String> {
    ig_api::logged_login(directory, &watch.cancel, |log| {
        log.record(format_args!(
            "event=panel_launch profile_id={} profile_version={} world={}",
            profile.id, profile.version, profile.world
        ))?;
        let create = watch.create.load(Ordering::Acquire);
        log.record(format_args!(
            "event=panel_preflight create={create} agent_started=false \
             protocol_source=profile server_protocol=unknown"
        ))?;
        let client = client_path::configured()?;
        let info = client_info::ClientInfo::capture(&client)?;
        info.write(directory)?;
        log.record(format_args!("event=client_checked {}", info.event()))?;
        let account = credential_store::reserve_ls(&profile.key).map_err(|error| {
            if profile.key == crate::profiles::LEGACY {
                format!("ERR-IG-024: {error}")
            } else {
                "ERR-IG-024: запись профиля недоступна или аккаунт занят. \
                 Проверьте активные сессии и «Изменить» → «Сменить пароль»."
                    .to_owned()
            }
        })?;
        let game_path = client
            .to_str()
            .ok_or("ERR-IG-001: неверный путь клиента.")?;
        let id = directory
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("ERR-IG-024: нет ID попытки.")?;
        let pipe = format!(r"\\.\pipe\eidolon-{id}");
        if watch.cancel.load(Ordering::Acquire) {
            return Ok("cancelled_before_start".into());
        }

        // В отличие от дочернего процесса сценария панель живёт дольше одной попытки.
        static LIFETIME: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
        LIFETIME
            .get_or_init(|| {
                bind_session_lifetime().map_err(|e| format!("ERR-IG-023: контроль завершения: {e}"))
            })
            .clone()?;
        let mut agent = Agent::start(
            &release.join(super::AGENT_EXECUTABLE),
            release,
            directory,
            &pipe,
        )
        .map_err(|e| format!("ERR-IG-023: запуск сервиса IG: {e}"))?;
        log.record(format_args!(
            "event=agent_started pid={} game_dump=true",
            agent.child.id()
        ))?;
        let title = crate::window_title::Session::new(log);
        let settings = LoginSettings {
            title: Arc::downgrade(&title),
            game_path,
            backend: Backend::EnginePacket,
            server_id: LS_SERVER_ID,
            character: &profile.character,
            credentials: Some((&account.user, &account.password)),
            actions: None,
            panel: Some(watch.clone()),
            pipe: &pipe,
            launched_session: agent.session.clone(),
        };
        let result = ig_api::login_configured(directory, settings, log, &watch.cancel);
        drop(title);
        if result.is_err() && !watch.cancel.load(Ordering::Acquire) {
            watch.disconnected.store(true, Ordering::Release);
        }
        let session = agent.session.load(Ordering::Acquire);
        let close = if session == 0 {
            Err("ERR-IG-025: нет подтверждённого ID клиента.".to_owned())
        } else {
            ig_api::close_release_session(&pipe, session, log.clone()).and_then(|code| {
                if code == 0 {
                    Ok(())
                } else {
                    Err(format!("ERR-IG-022: закрытие клиента, код {code}."))
                }
            })
        };
        let stopped = agent
            .stop()
            .map_err(|e| format!("ERR-IG-023: не удалось остановить сервис: {e}"));
        let cleanup = close.and(stopped);
        watch.uncertain.store(cleanup.is_err(), Ordering::Release);
        log.record(format_args!(
            "event=panel_cleanup session={session} result={cleanup:?}"
        ))?;
        if let Err(error) = cleanup {
            let reason = result.err().unwrap_or_default();
            return Err(format!(
                "{reason} {error} Проверьте клиент перед повторным открытием панели."
            ));
        }
        if watch.cancel.load(Ordering::Acquire) {
            return Ok("operator_stop".into());
        }
        result
    })
    .map(|_| ())
}

enum LiveEvent {
    Stop(io::Result<usize>),
    Finished(Result<String, String>),
}

fn monitor_login(
    agent: &mut Agent,
    log: &Arc<RunLog>,
    capture: bool,
    series_directory: Option<&Path>,
    login: impl FnOnce(&Arc<AtomicBool>) -> Result<String, String> + Send,
) -> Result<Completion, String> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let (events, incoming) = mpsc::channel();
    thread::scope(|scope| {
        let input_events = events.clone();
        // Процесс входа одноразовый. При ошибке журнала он должен выйти
        // даже если управляющий канал серии всё ещё открыт.
        let read_stop = move || {
            let read = io::stdin().read_line(&mut String::new());
            let _ = input_events.send(LiveEvent::Stop(read));
        };
        if series_directory.is_some() {
            thread::spawn(read_stop);
        } else {
            scope.spawn(read_stop);
        }
        let state = &cancelled;
        scope.spawn(move || {
            let _ = events.send(LiveEvent::Finished(login(state)));
        });

        let first = incoming.recv().map_err(|error| error.to_string())?;
        let mut agent_stopped = false;
        let (input, outcome) = match first {
            LiveEvent::Stop(input) => {
                cancelled.store(true, Ordering::Release);
                if agent.session.load(Ordering::Acquire) == 0 {
                    // В серии 0.2.90 подтверждение занимало до 17,2 с от запуска.
                    let timeout = Duration::from_secs(20);
                    log.record("event=close_wait_launch timeout_ms=20000")?;
                    let result = super::wait_for_launch_on_stop(&agent.session, &incoming, timeout);
                    log.record(format_args!("event=close_wait_finished result={result}"))?;
                }
                (input, Completion::Stopped)
            }
            LiveEvent::Finished(result) => {
                let mut completion = Completion::Finished;
                match &result {
                    Ok(summary) => {
                        show(log, &format!("{summary}\n"))?;
                        let partial = summary.ends_with(" city_tour=partial");
                        if partial {
                            completion = Completion::Partial;
                        }
                        if let Some(directory) = series_directory {
                            series::signal(directory, if partial { "partial" } else { "success" })?;
                        } else if partial {
                            show(log, "Обход Gludin завершён с пропусками. Нажмите «Стоп», чтобы завершить прогон.\n")?;
                        } else if summary.contains("scenario=302 ")
                            && summary.contains("created=false")
                        {
                            show(log, "Персонаж уже был в списке. Повторный вход выполнен, новое создание не засчитано. Нажмите «Стоп» для выхода.\n")?;
                        } else if capture {
                            show(
                                log,
                                "Запись идёт. Играйте вручную; нажмите «Стоп», чтобы остановить запись и завершить прогон.\n",
                            )?;
                        } else {
                            show(
                                log,
                                "Проверка прошла. Нажмите «Стоп», чтобы завершить прогон.\n",
                            )?;
                        }
                    }
                    Err(error) if series_directory.is_some() => {
                        show(log, &format!("FAIL: {error}\n"))?;
                        series::signal(series_directory.unwrap(), "failed")?;
                    }
                    Err(error) if error.starts_with(crate::navigation::LEG_TIMEOUT_PREFIX) => {
                        log.record("event=route_capture_until_enter")?;
                        show(
                            log,
                            &format!("FAIL: {error}\nДвижение больше не запрашивается. Запись агента продолжается до нажатия «Стоп».\n"),
                        )?;
                    }
                    Err(error) => {
                        cancelled.store(true, Ordering::Release);
                        let stopped = stop_agent(agent, log);
                        agent_stopped = true;
                        show(
                            log,
                            &format!("FAIL: {error}\nНажмите «Стоп» для завершения проверки.\n"),
                        )?;
                        stopped?;
                    }
                }
                let LiveEvent::Stop(input) = incoming.recv().map_err(|error| error.to_string())?
                else {
                    return Err("Не получена команда остановки".into());
                };
                (
                    input,
                    match result {
                        Ok(_) => completion,
                        Err(error) => Completion::ReportedFailure(error),
                    },
                )
            }
        };
        cancelled.store(true, Ordering::Release);
        if !agent_stopped {
            stop_agent(agent, log)?;
        }
        let count = input.map_err(|error| error.to_string())?;
        log.record(format_args!(
            "event=stop_requested source={}",
            if series_directory.is_some() && count > 0 {
                "series_timer"
            } else if count == 0 {
                "input_closed"
            } else {
                "operator"
            }
        ))?;
        if capture && matches!(outcome, Completion::Finished) {
            show(
                log,
                "Запись остановлена. Дамп и трасса лежат в каталоге журналов этого прогона.\n",
            )?;
            log.record("event=capture_stopped")?;
        }
        if matches!(outcome, Completion::Stopped) {
            show(
                log,
                "Прогон остановлен по запросу до получения итогового результата.\n",
            )?;
        }
        Ok(outcome)
    })
}

fn stop_agent(agent: &mut Agent, log: &Arc<RunLog>) -> Result<(), String> {
    let session_id = agent.session.load(Ordering::Acquire);
    if session_id == 0 {
        log.record("event=close_skipped reason=no_launch_ack")?;
    } else {
        log.record(format_args!(
            "event=close_requested session_id={session_id}"
        ))?;
        match ig_api::close_release_session(&agent.pipe, session_id, Arc::clone(log)) {
            Ok(status) => log.record(format_args!(
                "event=close_ack session_id={session_id} status={status} summary_expected={}",
                status != 1
            ))?,
            Err(error) => log.record(format_args!(
                "event=close_unconfirmed session_id={session_id} error={error:?}"
            ))?,
        }
    }
    let result = agent
        .stop()
        .map_err(|error| format!("Не удалось остановить агент: {error}"));
    log.record(format_args!("event=agent_finished outcome={result:?}"))?;
    result
}

fn bind_session_lifetime() -> io::Result<()> {
    // Ненаследуемый дескриптор принадлежит только процессу живого входа.
    let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let configured = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    };
    if configured == 0
        || unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // При выходе Windows закрывает дескриптор и завершает дочерние процессы, даже без Rust Drop.
    std::mem::forget(job);
    Ok(())
}

struct Agent {
    child: Child,
    pipe: String,
    session: Arc<std::sync::atomic::AtomicU32>,
}

impl Agent {
    fn start(path: &Path, working_directory: &Path, logs: &Path, pipe: &str) -> io::Result<Self> {
        let stdout = File::create_new(logs.join("agent-stdout.log"))?;
        let stderr = File::create_new(logs.join("agent-stderr.log"))?;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        Command::new(path)
            .current_dir(working_directory)
            .env(super::GAME_DUMP_VARIABLE, "1")
            .args([
                OsString::from("--pipe"),
                pipe.into(),
                "--log-dir".into(),
                logs.into(),
            ])
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|child| Self {
                child,
                pipe: pipe.to_owned(),
                session: Arc::default(),
            })
    }

    fn stop(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
            self.child.wait()?;
        }
        Ok(())
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
