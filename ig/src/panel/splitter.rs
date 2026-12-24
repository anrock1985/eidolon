//! Дополнительная ширина списка в диалоговых единицах. Запас справа зависит от размера окна.
use std::path::Path;

const FILE: &str = "character-list.extra-dlu";

#[derive(Default)]
pub(super) struct Splitter {
    preferred: i32,
    initial: i32,
    drag: Option<(i32, i32, i32)>,
}

impl Splitter {
    pub fn load(app: &Path) -> Self {
        let preferred = std::fs::read_to_string(app.join(FILE))
            .ok()
            .and_then(|value| value.trim().parse::<u16>().ok())
            .unwrap_or_default();
        Self {
            preferred: preferred.into(),
            initial: preferred.into(),
            drag: None,
        }
    }

    pub fn save(&self, app: &Path) -> std::io::Result<()> {
        if self.preferred != self.initial {
            std::fs::write(app.join(FILE), self.preferred.to_string())?;
        }
        Ok(())
    }

    pub fn visible(&self, limit: i32) -> i32 {
        self.preferred.min(limit.max(0))
    }

    pub fn begin(&mut self, x: i32, limit: i32) {
        self.drag = Some((x, self.visible(limit), self.preferred));
    }

    pub fn drag_to(&mut self, x: i32, limit: i32) {
        if let Some((origin, start, preferred)) = self.drag {
            // Щелчок по временному ограничителю не должен затирать ширину большого окна.
            self.preferred = if x == origin {
                preferred
            } else {
                (start + x - origin).clamp(0, limit.max(0))
            };
        }
    }

    pub fn end(&mut self) {
        self.drag = None;
    }

    pub fn step(&mut self, delta: i32, limit: i32) {
        let current = self.visible(limit);
        let next = (current + delta).clamp(0, limit.max(0));
        if next != current {
            self.preferred = next;
        }
    }

    pub fn reset(&mut self) {
        self.preferred = 0;
        self.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_preserves_grab_offset_and_stops_when_capture_is_lost() {
        let mut width = Splitter::default();
        width.begin(103, 30);
        width.drag_to(125, 30);
        assert_eq!(width.visible(30), 22);
        width.drag_to(450, 30);
        assert_eq!(width.visible(30), 30);
        width.drag_to(-80, 30);
        assert_eq!(width.visible(30), 0);
        width.end();
        width.drag_to(115, 30);
        assert_eq!(width.visible(30), 0);
    }

    #[test]
    fn shrinking_the_window_only_temporarily_clips_the_saved_width() {
        let mut width = Splitter::default();
        width.step(80, 130);
        assert_eq!(width.visible(30), 30);
        assert_eq!(width.visible(130), 80);
        width.begin(135, 30);
        width.drag_to(135, 30);
        width.end();
        width.step(4, 30);
        assert_eq!(width.visible(130), 80);
        width.begin(135, 30);
        width.drag_to(128, 30);
        assert_eq!(width.visible(130), 23);
        width.reset();
        assert_eq!(width.visible(130), 0);
    }

    #[test]
    fn preference_survives_restart_and_tolerates_invalid_data() {
        let app = std::env::temp_dir().join(format!("eidolon-divider-{}", std::process::id()));
        std::fs::create_dir(&app).unwrap();
        let mut width = Splitter::load(&app);
        width.step(20, 30);
        width.save(&app).unwrap();
        assert_eq!(Splitter::load(&app).visible(30), 20);
        std::fs::write(app.join(FILE), "-100").unwrap();
        assert_eq!(Splitter::load(&app).visible(30), 0);
        std::fs::remove_file(app.join(FILE)).unwrap();
        std::fs::remove_dir(app).unwrap();
    }
}
