use std::collections::HashMap;
use std::io::{BufRead, Write};

type Position = [i32; 3];

struct Object {
    targetable: bool,
    position: Position,
}

#[derive(Default)]
struct Scene {
    own_position: Option<Position>,
    objects: HashMap<u32, Object>,
    pending: Option<u32>,
}

pub fn replay(input: impl BufRead, mut output: impl Write) -> Result<(), String> {
    let mut scene = Scene::default();
    for (index, line) in input.lines().enumerate() {
        let line = line.map_err(|error| format!("ERR-IG-005: чтение записи: {error}"))?;
        let fields: Vec<_> = line.split(',').collect();
        scene
            .apply(&fields, &mut output)
            .map_err(|error| format!("ERR-IG-005: строка {}: {error}", index + 1))?;
    }
    if scene.pending.is_some() {
        return Err("ERR-IG-005: выбор цели остался без подтверждения".into());
    }
    Ok(())
}

impl Scene {
    fn apply(&mut self, fields: &[&str], output: &mut impl Write) -> Result<(), String> {
        match fields {
            ["self", x, y, z] => self.own_position = Some(position([x, y, z])?),
            ["upsert", identifier, kind, x, y, z] => {
                let targetable = match *kind {
                    "player" | "npc" => true,
                    "item" => false,
                    _ => return Err("неизвестный тип объекта".into()),
                };
                self.objects.insert(
                    object_id(identifier)?,
                    Object {
                        targetable,
                        position: position([x, y, z])?,
                    },
                );
            }
            ["remove", identifier] => {
                let identifier = object_id(identifier)?;
                self.objects.remove(&identifier);
                if self.pending == Some(identifier) {
                    self.pending = None;
                }
            }
            ["disconnect"] => {
                self.own_position = None;
                self.objects.clear();
                self.pending = None;
            }
            ["choose"] => {
                self.pending = self.nearest();
                writeln!(output, "candidate id={}", self.pending.unwrap_or(0))
                    .map_err(|error| error.to_string())?;
            }
            ["confirm", identifier] => {
                let identifier = object_id(identifier)?;
                if self.pending != Some(identifier) {
                    return Err("подтверждение не совпадает с ожидаемой целью".into());
                }
                self.pending = None;
                writeln!(output, "confirmed id={identifier}").map_err(|error| error.to_string())?;
            }
            _ => return Err("неизвестная запись или число полей".into()),
        }
        Ok(())
    }

    fn nearest(&self) -> Option<u32> {
        let origin = self.own_position?;
        self.objects
            .iter()
            .filter(|(_, object)| object.targetable)
            .map(|(&identifier, object)| {
                let distance: f64 = origin
                    .iter()
                    .zip(object.position)
                    .map(|(&own, other)| {
                        let difference = f64::from(own) - f64::from(other);
                        difference * difference
                    })
                    .sum();
                (distance, identifier)
            })
            .min_by(|first, second| first.0.total_cmp(&second.0).then(first.1.cmp(&second.1)))
            .map(|(_, identifier)| identifier)
    }
}

fn object_id(field: &str) -> Result<u32, String> {
    field
        .parse::<std::num::NonZeroU32>()
        .map(std::num::NonZeroU32::get)
        .map_err(|_| "ожидается ненулевой идентификатор объекта".into())
}

fn position(fields: [&str; 3]) -> Result<Position, String> {
    let mut coordinates = [0; 3];
    for (coordinate, field) in coordinates.iter_mut().zip(fields) {
        *coordinate = field.parse().map_err(|_| "некорректная координата")?;
    }
    Ok(coordinates)
}
