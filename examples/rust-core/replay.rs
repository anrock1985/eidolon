use std::{env, hint::black_box, thread, time::Instant};

#[derive(Default)]
struct Target {
    id: u32,
    hp: Option<u32>,
    max_hp: u32,
}

impl Target {
    fn low(&self) -> bool {
        self.hp
            .is_some_and(|hp| hp > 0 && u64::from(hp) * 5 < u64::from(self.max_hp) * 2)
    }
}

fn field(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}

fn replay(mut data: &[u8], mut target: Target) -> Result<(usize, usize, bool), &'static str> {
    let mut events = 0;
    let mut heals = 0;
    while !data.is_empty() {
        let header = data.get(..2).ok_or("неполный заголовок")?;
        let size = usize::from(u16::from_le_bytes(header.try_into().unwrap()));
        let body = data.get(2..size).ok_or("неверная длина")?;
        match body.first() {
            Some(0x18) if body.len() >= 9 => {
                let fields = &body[9..];
                if fields.len() % 8 != 0 || fields.len() / 8 != field(&body[5..]) as usize {
                    return Err("неверное число атрибутов");
                }
                let mut hp = None;
                for pair in fields.chunks_exact(8) {
                    if field(pair) == 9 {
                        hp = Some(field(&pair[4..]));
                    }
                }
                if target.id != 0 && field(&body[1..]) == target.id && hp.is_some() {
                    let was_low = target.low();
                    target.hp = hp;
                    heals += usize::from(!was_low && target.low());
                }
            }
            Some(0x08) if body.len() == 9 => {
                if field(&body[1..]) == target.id {
                    target = Target::default();
                }
            }
            _ => return Err("неподдерживаемое сообщение"),
        }
        data = &data[size..];
        events += 1;
    }
    Ok((events, heals, target.id == 0))
}

fn training_data() -> Vec<u8> {
    let input = include_str!("training-h5.hex");
    let input = input.trim();
    assert!(input.is_ascii() && input.len() % 2 == 0);
    (0..input.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&input[i..i + 2], 16).unwrap())
        .collect()
}

fn initial_target() -> Target {
    Target {
        id: 42,
        hp: None,
        max_hp: 1000,
    }
}

fn main() -> Result<(), &'static str> {
    let bytes = training_data();
    let mut args = env::args().skip(1);
    let count = match args.next().as_deref() {
        Some("--measure") if args.next().is_none() => {
            measure(&bytes);
            return Ok(());
        }
        None => 1,
        Some("--sessions") => args
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|number| (1..=36).contains(number))
            .ok_or("укажите от 1 до 36 сессий")?,
        _ => return Err("используйте --sessions 1..36 или --measure"),
    };
    if args.next().is_some() {
        return Err("лишний аргумент");
    }

    let (events, heals, cleared) = thread::scope(|scope| {
        let sessions: Vec<_> = (0..count)
            .map(|_| scope.spawn(|| replay(&bytes, initial_target())))
            .collect();
        let mut totals = (0, 0, 0);
        for session in sessions {
            let (events, heals, cleared) = session.join().map_err(|_| "сессия прервана")??;
            totals.0 += events;
            totals.1 += heals;
            totals.2 += usize::from(cleared);
        }
        Ok::<_, &'static str>(totals)
    })?;
    println!("Сессий {count}, событий {events}, намерений лечения {heals}, снятых целей {cleared}");
    Ok(())
}

fn measure(bytes: &[u8]) {
    let mut durations = Vec::with_capacity(20000);
    for round in 0..22000 {
        let start = Instant::now();
        let mut totals = (0, 0, 0);
        for _ in 0..36 {
            let (events, heals, cleared) = replay(black_box(bytes), initial_target()).unwrap();
            totals.0 += events;
            totals.1 += heals;
            totals.2 += usize::from(cleared);
        }
        let elapsed = start.elapsed().as_nanos();
        assert_eq!(totals, (72, 36, 36));
        if round >= 2000 {
            durations.push(elapsed);
        }
    }
    durations.sort_unstable();
    println!("p50={} p99={} ns", durations[9999], durations[19799]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_low_hp_only_requests_healing_once() {
        let data = training_data();
        assert_eq!(replay(&data, initial_target()), Ok((2, 1, true)));
        let repeated = [&data[..19], &data].concat();
        assert_eq!(replay(&repeated, initial_target()), Ok((3, 1, true)));
    }

    #[test]
    fn truncated_frame_cannot_clear_target() {
        let data = training_data();
        assert_eq!(replay(&data[..19], initial_target()), Ok((1, 1, false)));
        assert!(replay(&data[..20], initial_target()).is_err());
    }

    #[test]
    fn healing_requires_positive_hp_strictly_below_threshold() {
        for (hp, expected) in [
            (None, false),
            (Some(0), false),
            (Some(399), true),
            (Some(400), false),
        ] {
            let target = Target {
                hp,
                ..initial_target()
            };
            assert_eq!(target.low(), expected);
        }
    }
}
