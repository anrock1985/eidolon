//! Проверки смены дистанции после подхода к NPC в обходе города.
use super::tests::{hall_snapshot, movement_frames, Snapshots};
use super::*;
use crate::ig_api::protocol::write_frame;
use std::io::Cursor;

const START: Position = [152, 152, 0];
const NEAR: Position = [216, 152, 0];
const FAR: Position = [312, 152, 0];

fn setup() -> (ActionRun, ActorSummary) {
    let mut run = super::super::tests::flat_navigation();
    let bounds = CityBounds {
        center: [512, 512],
        radius: 800,
    };
    run.city = Some(Survey::new(bounds, vec![]));
    run.route_position = Some(START);
    let npc = ActorSummary {
        id: 2,
        kind: 2,
        dead: false,
        attackable: false,
        position: NEAR,
    };
    (run, npc)
}

fn snapshot(seq: u32, point: Position) -> Vec<u8> {
    let mut data = hall_snapshot(START, seq);
    let offset = data.len() - 2 - 51;
    data[offset - 6..offset - 2].copy_from_slice(&2u32.to_le_bytes());
    let (coordinates, _) = data[offset + 11..offset + 23].as_chunks_mut::<4>();
    for (field, value) in coordinates.iter_mut().zip(point) {
        field.copy_from_slice(&value.to_le_bytes());
    }
    data
}

fn ack(replies: &mut Vec<u8>, seq: u32) {
    let mut data = 1u32.to_le_bytes().to_vec();
    data.extend(seq.to_le_bytes());
    data.extend([0; 6]);
    write_frame(replies, 0x31, seq, &data).unwrap();
}

fn page(replies: &mut Vec<u8>, seq: u32) {
    let mut data = 1u32.to_le_bytes().to_vec();
    data.extend(seq.to_le_bytes());
    data.extend(2u16.to_le_bytes());
    data.extend(32u16.to_le_bytes());
    data.extend(2u32.to_le_bytes());
    data.extend([0; 6]);
    write_frame(replies, 0x40, 0, &data).unwrap();
}

#[test]
fn gludin_097_selection_is_not_a_pending_dialog_when_npc_moves() {
    let (mut run, npc) = setup();
    let mut replies = Vec::new();
    let mut initial = snapshot(6, NEAR);
    let offset = initial.len() - 2 - 51 - 6;
    initial[offset..offset + 4].copy_from_slice(&7u32.to_le_bytes());
    write_frame(&mut replies, 0x53, 6, &initial).unwrap();
    ack(&mut replies, 7);
    write_frame(&mut replies, 0x53, 8, &snapshot(8, FAR)).unwrap();
    for seq in [9, 10] {
        write_frame(&mut replies, 0x53, seq, &snapshot(seq, NEAR)).unwrap();
    }
    ack(&mut replies, 11);
    page(&mut replies, 12);
    write_frame(&mut replies, 0x53, 12, &snapshot(12, NEAR)).unwrap();
    let mut io = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.city_dialog(&mut io, npc, 80, Instant::now(), &mut |line| {
        events.push(line.to_owned());
        Ok(())
    });
    assert!(matches!(result, Ok(true)), "{result:?} {events:?}");
    assert!(events
        .iter()
        .any(|line| line.contains("requested=false phase=selection")));
    assert_eq!(io.1.len(), 2);
    assert_eq!(&io.1[0][..2], &6u16.to_le_bytes());
    assert_eq!(&io.1[1][..2], &3u16.to_le_bytes());
}

#[test]
fn delayed_page_after_npc_moves_prevents_another_command() {
    let (mut run, npc) = setup();
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &snapshot(6, NEAR)).unwrap();
    ack(&mut replies, 7);
    write_frame(&mut replies, 0x53, 8, &snapshot(8, FAR)).unwrap();
    page(&mut replies, 9);
    write_frame(&mut replies, 0x53, 9, &snapshot(9, FAR)).unwrap();
    let mut io = Snapshots(Cursor::new(replies), Vec::new());
    assert!(run
        .city_dialog(&mut io, npc, 80, Instant::now(), &mut |_| Ok(()))
        .unwrap());
    assert_eq!(io.1.len(), 1);
    assert_eq!(&io.1[0][..2], &3u16.to_le_bytes());
}

#[test]
fn correction_respects_the_original_deadline_and_does_not_block_the_next_target() {
    let (mut run, npc) = setup();
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &snapshot(6, FAR)).unwrap();
    let mut io = Snapshots(Cursor::new(replies), Vec::new());
    let start = Instant::now() - super::super::NAVIGATION_TIMEOUT;
    assert!(matches!(
        run.city_dialog(&mut io, npc, 80, start, &mut |_| Ok(())),
        Err(NavFailure::TargetTimeout)
    ));
    assert!(io.1.is_empty());
    let city = run.city.unwrap();
    assert!(city.dialog_deadline.is_none());
    assert!(city.moved_npcs.contains(&npc.id));
}

#[test]
fn correction_does_not_follow_a_different_target() {
    let (mut run, npc) = setup();
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &snapshot(6, FAR)).unwrap();
    let mut changed = snapshot(7, FAR);
    let offset = changed.len() - 2 - 51 - 6;
    changed[offset..offset + 4].copy_from_slice(&7u32.to_le_bytes());
    write_frame(&mut replies, 0x53, 7, &changed).unwrap();
    let mut io = Snapshots(Cursor::new(replies), Vec::new());
    assert!(matches!(
        run.city_dialog(&mut io, npc, 80, Instant::now(), &mut |_| Ok(())),
        Err(NavFailure::Lost)
    ));
    assert!(io.1.is_empty());
    assert!(run.city.unwrap().dialog_deadline.is_none());
}

#[test]
fn correction_does_not_restore_selection_when_npc_returns() {
    let (mut run, npc) = setup();
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &snapshot(6, FAR)).unwrap();
    write_frame(&mut replies, 0x53, 7, &snapshot(7, NEAR)).unwrap();
    let mut changed = snapshot(8, NEAR);
    let offset = changed.len() - 2 - 51 - 6;
    changed[offset..offset + 4].copy_from_slice(&7u32.to_le_bytes());
    write_frame(&mut replies, 0x53, 8, &changed).unwrap();
    let mut io = Snapshots(Cursor::new(replies), Vec::new());
    assert!(matches!(
        run.city_dialog(&mut io, npc, 80, Instant::now(), &mut |_| Ok(())),
        Err(NavFailure::Lost)
    ));
    assert!(io.1.is_empty());
}

#[test]
fn visible_npc_can_be_approached_once_before_dialog() {
    let (mut run, npc) = setup();
    let mut replies = Vec::new();
    for seq in [6, 7] {
        write_frame(&mut replies, 0x53, seq, &snapshot(seq, FAR)).unwrap();
    }
    let end = [248, 152, 0];
    movement_frames(&mut replies, 8, START, end, 100, &[(500, end)], Some(end));
    let scene = snapshot(9, FAR);
    let offset = replies.len() - scene.len();
    replies[offset..].copy_from_slice(&scene);
    write_frame(&mut replies, 0x53, 10, &snapshot(10, FAR)).unwrap();
    ack(&mut replies, 11);
    page(&mut replies, 12);
    write_frame(&mut replies, 0x53, 12, &snapshot(12, FAR)).unwrap();
    let mut io = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.city_dialog(&mut io, npc, 80, Instant::now(), &mut |line| {
        events.push(line.to_owned());
        Ok(())
    });
    assert!(matches!(result, Ok(true)), "{result:?} {events:?}");
    assert_eq!(io.1.len(), 2);
    assert_eq!(&io.1[0][..2], &24u16.to_le_bytes());
    assert_eq!(&io.1[1][..2], &3u16.to_le_bytes());
}
