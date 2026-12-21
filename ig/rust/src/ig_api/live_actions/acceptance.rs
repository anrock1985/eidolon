//! Приёмка на свободном участке. Условия расстановки не меняют выбор ближайшей цели.
use super::{
    check_distance, current_target, distance_squared, ActionRun, Evidence, Session, WorldSnapshot,
    DIRECT_DISTANCE, POLL_INTERVAL,
};
use crate::release_login::Acceptance;
use std::io::{Read, Write};
use std::thread;
use std::time::{Duration, Instant};

const RADIUS: u128 = 80;

pub(in crate::ig_api) fn server_approach(
    io: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    case: Acceptance,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<&'static str, String> {
    let mut run = ActionRun::new(session, initial, None, &mut record)?;
    let mut evidence = Evidence::Idle;
    let (scene, target) = loop {
        thread::sleep(POLL_INTERVAL);
        let mut scene = run.snapshot(io, &mut evidence)?;
        // snapshot подставляет клиентские координаты для обычного навигатора.
        scene.own.position = run.steering.world_position;
        if let Some(target) = nearest(&scene) {
            break (scene, target);
        }
    };
    let origin = scene.own.position;
    let initial_distance = distance_squared(origin, target.position);
    record(&format!(
        "event=acceptance_candidate scenario={} generation={} revision={} own_id={} origin={origin:?} target_id={} kind={} target={:?} distance_squared={initial_distance} radius={RADIUS}",
        case.code(), scene.generation, scene.revision, run.own_id, target.id, target.kind, target.position
    ))?;
    if (case == Acceptance::Npc && target.kind != 2)
        || (case == Acceptance::Player && target.kind != 1)
    {
        return Err("ERR-IG-022: ближайшая цель другого типа, расстановка не проверена".into());
    }
    check_distance(initial_distance, DIRECT_DISTANCE)?;
    if initial_distance <= RADIUS.pow(2) || scene.target_id == target.id {
        return Err("ERR-IG-022: цель уже рядом или выделена, нужна новая расстановка".into());
    }
    let selection_revision = scene.revision;
    run.command(io, 6, &target.id.to_le_bytes(), &mut evidence)?;
    let (selected_revision, destination) = loop {
        let scene = run.snapshot(io, &mut evidence)?;
        let current = current_target(&scene, target.id)?;
        if current.kind != target.kind
            || run.steering.world_resyncs != 0
            || run.steering.manual.active()
        {
            return Err("ERR-IG-023: прервана цепочка выбора цели".into());
        }
        if scene.target_id == target.id && scene.revision > selection_revision {
            break (scene.revision, current.position);
        }
        thread::sleep(POLL_INTERVAL);
    };
    let before = run.steering.world_position;
    let distance = distance_squared(before, destination);
    check_distance(distance, DIRECT_DISTANCE)?;
    if distance <= RADIUS.pow(2) {
        return Err("ERR-IG-022: цель уже внутри радиуса до движения".into());
    }
    record(&format!(
        "event=server_target_confirmed revision={selected_revision} target_id={} origin={before:?} destination={destination:?}",
        target.id
    ))?;
    let fields = destination
        .into_iter()
        .flat_map(i32::to_le_bytes)
        .collect::<Vec<_>>();
    run.command(io, 1, &fields, &mut evidence)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let scene = run.snapshot(io, &mut evidence)?;
        let current = current_target(&scene, target.id)?;
        if scene.target_id != target.id
            || current.kind != target.kind
            || run.steering.world_resyncs != 0
            || run.steering.manual.active()
        {
            return Err("ERR-IG-023: подтверждение цели потеряно".into());
        }
        let position = run.steering.world_position;
        let squared = distance_squared(position, current.position);
        if scene.revision > selected_revision
            && position != before
            && position != origin
            && squared <= RADIUS.pow(2)
        {
            record(&format!("event=server_arrival generation={} revision={} own_id={} position={position:?} target_id={} target={:?} distance_squared={squared} position_source=server_snapshot",
                scene.generation, scene.revision, run.own_id, target.id, current.position))?;
            return Ok("approach=confirmed position_source=server_snapshot");
        }
        if Instant::now() >= deadline {
            record(&format!("event=server_arrival_missing position={position:?} client={:?} distance_squared={squared}", run.route_position))?;
            return Err("ERR-IG-025: сервер не подтвердил изменение позиции и прибытие".into());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn nearest(scene: &WorldSnapshot) -> Option<super::ActorSummary> {
    scene
        .actors
        .iter()
        .copied()
        .filter(|actor| {
            actor.id != 0 && actor.id != scene.own.id && !actor.dead && matches!(actor.kind, 1 | 2)
        })
        .min_by_key(|actor| {
            (
                distance_squared(scene.own.position, actor.position),
                actor.id,
            )
        })
}
