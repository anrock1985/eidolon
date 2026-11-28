use std::{env, fs, hint::black_box, time::Instant};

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

fn main() {
    let input = fs::read_to_string(env::args().nth(1).expect("укажите файл HEX")).unwrap();
    let input = input.trim();
    assert!(input.is_ascii() && input.len() % 2 == 0);
    let bytes: Vec<u8> = (0..input.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&input[i..i + 2], 16).unwrap())
        .collect();
    let mut durations = Vec::with_capacity(20000);
    for round in 0..22000 {
        let start = Instant::now();
        let mut totals = (0, 0, 0);
        for _ in 0..36 {
            let target = Target {
                id: 42,
                hp: None,
                max_hp: 1000,
            };
            let (events, heals, cleared) = replay(black_box(&bytes), target).unwrap();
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
