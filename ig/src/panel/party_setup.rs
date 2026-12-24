//! Черновик одного участника. Сохранение не начинает движение и не меняет игровой состав.
use super::following::{DELAYS, RADII, RANGES};
use crate::profiles::party::Settings;
use crate::profiles::routes::{Link, Route};
use crate::sessions::movement::{DEFAULT_RADIUS, DEFAULT_RECOVERY};
use crate::sessions::Party;

pub(super) fn blank_route() -> Route {
    Route {
        offset: None,
        loss_seconds: 0,
        recovery_seconds: None,
        radius: DEFAULT_RADIUS,
        reserve: false,
        links: Vec::new(),
    }
}

pub(super) fn add_leader(route: &mut Route, owner: i64, leader: i64) -> Result<(), String> {
    if leader == owner || route.links.iter().any(|link| link.leader == leader) {
        return Err("ERR-IG-022: выберите другого ведущего без повторов.".into());
    }
    if route.offset.is_some() {
        return Err("ERR-IG-022: сначала удалите место в строю кнопкой ×.".into());
    }
    route.links.push(Link {
        leader,
        range: None,
    });
    Ok(())
}

pub(super) fn apply_choices(
    settings: &mut Settings,
    mut route: Route,
    radius: usize,
    reserve: bool,
    loss: usize,
    recovery: usize,
) -> Result<(), String> {
    let invalid = "ERR-IG-024: проверьте радиус и задержки следования.";
    if route.offset.is_none() {
        route.radius = *RADII.get(radius).ok_or(invalid)?;
        route.reserve = reserve;
        route.loss_seconds = *DELAYS.get(loss).ok_or(invalid)?;
        let seconds = *DELAYS.get(recovery).ok_or(invalid)?;
        route.recovery_seconds = (seconds != DEFAULT_RECOVERY).then_some(seconds);
        if route.links.iter().any(|link| !RANGES.contains(&link.range)) {
            return Err("ERR-IG-024: недоступная дистанция следования.".into());
        }
    }
    settings.route = (!route.links.is_empty()).then_some(route);
    Ok(())
}

/// Сравнение имеет смысл только по наблюдению организатора. Неизвестный состав не равен пустому.
pub(super) fn assembly_status(organizer: &str, invited: &[&str], party: Option<&Party>) -> String {
    let present = match party {
        Some(Party::Solo) => &[][..],
        Some(Party::Active { members, .. }) => members.as_slice(),
        _ => return format!("Сбор · {organizer} · состав неизвестен"),
    };
    let missing = invited
        .iter()
        .copied()
        .filter(|name| {
            !present
                .iter()
                .any(|member| member.name.eq_ignore_ascii_case(name))
        })
        .collect::<Vec<_>>();
    if invited.is_empty() {
        format!("Сбор · {organizer} · нет назначений")
    } else if missing.is_empty() {
        format!("Сбор · {organizer} · все в группе")
    } else {
        format!("Сбор · {organizer} · вне группы: {}", missing.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::Member;

    #[test]
    fn settings_preserve_order_and_each_leaders_range() {
        let mut route = blank_route();
        assert!(add_leader(&mut route, 1, 1).is_err());
        add_leader(&mut route, 1, 2).unwrap();
        assert!(add_leader(&mut route, 1, 2).is_err());
        route.links[0].range = Some((60, 180));
        add_leader(&mut route, 1, 3).unwrap();
        route.links.swap(0, 1);
        let mut settings = Settings::default();
        apply_choices(&mut settings, route, 2, true, 1, 3).unwrap();
        let saved = settings.route.as_ref().unwrap();
        assert_eq!(saved.links[0].leader, 3);
        assert_eq!(saved.links[1].range, Some((60, 180)));
        assert!(saved.reserve);
        assert_eq!(
            (saved.radius, saved.loss_seconds, saved.recovery_seconds),
            (180, 1, Some(5))
        );
        let old = settings.clone();
        assert!(apply_choices(&mut settings, blank_route(), usize::MAX, true, 0, 0).is_err());
        assert_eq!(settings, old);
        apply_choices(&mut settings, blank_route(), 2, false, 0, 2).unwrap();
        assert!(settings.route.is_none());
    }

    #[test]
    fn roster_distinguishes_missing_unknown_and_external_members() {
        let invited = ["B", "C"];
        assert!(assembly_status("A", &invited, None).contains("неизвестен"));
        assert!(assembly_status("A", &invited, Some(&Party::Solo)).ends_with("B, C"));
        let party = Party::Active {
            leader: 1,
            distribution: 0,
            members: [(2, "b"), (4, "D")]
                .into_iter()
                .map(|(id, name)| Member {
                    id,
                    name: name.into(),
                    dead: Some(false),
                    class_id: None,
                    level: 1,
                    vitals: Default::default(),
                })
                .collect(),
        };
        assert_eq!(
            assembly_status("A", &invited, Some(&party)),
            "Сбор · A · вне группы: C"
        );
    }
}
