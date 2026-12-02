use crate::scenario::Failure;
use crate::session::SessionKey;

pub(crate) const BINDING: Failure = Failure(
    "ERR-IG-031",
    "данные запуска и подключённого экземпляра клиента не совпадают или неполны",
);

// Имена описывают потребности Eidolon. Адаптер преобразует в них сведения своего источника.
const REQUIRED: [&str; 8] = [
    "begin_login",
    "enter_game",
    "login_in",
    "login_out",
    "login_send",
    "game_in",
    "game_out",
    "game_send",
];

pub(crate) struct ClientIdentity<'a> {
    pub pid: u32,
    pub window: u64,
    pub sha256: &'a str,
}

pub(crate) enum Incompatibility {
    Binding,
    MissingCapability(&'static str),
}

impl<'a> ClientIdentity<'a> {
    pub fn from_launch(line: &'a str) -> Result<Self, Failure> {
        let fields: Vec<_> = line.split(',').collect();
        let ["launch", pid, window, sha256] = fields.as_slice() else {
            return Err(BINDING);
        };
        Self::parse(pid, window, sha256)
    }

    fn parse(pid: &str, window: &str, sha256: &'a str) -> Result<Self, Failure> {
        let pid = pid.parse().map_err(|_| BINDING)?;
        let window = window.parse().map_err(|_| BINDING)?;
        if pid == 0
            || window == 0
            || sha256.len() != 64
            || !sha256.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(BINDING);
        }
        Ok(Self {
            pid,
            window,
            sha256,
        })
    }

    pub fn verify(&self, ready: &str, key: SessionKey) -> Result<(), Incompatibility> {
        let fields: Vec<_> = ready.split(',').collect();
        let ["ready", pid, window, sha256, session, generation, capabilities] = fields.as_slice()
        else {
            return Err(Incompatibility::Binding);
        };
        let observed =
            ClientIdentity::parse(pid, window, sha256).map_err(|_| Incompatibility::Binding)?;
        if self.pid != observed.pid
            || self.window != observed.window
            || !self.sha256.eq_ignore_ascii_case(observed.sha256)
            || session.parse::<u32>().ok() != Some(key.id)
            || generation.parse::<u32>().ok() != Some(key.generation)
        {
            return Err(Incompatibility::Binding);
        }
        for required in REQUIRED {
            if !capabilities.split(':').any(|value| value == required) {
                return Err(Incompatibility::MissingCapability(required));
            }
        }
        Ok(())
    }
}
