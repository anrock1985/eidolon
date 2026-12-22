//! Профессии Interlude. Значок создаётся при компиляции и не зависит от файлов игры.

pub(super) struct Profession {
    pub name: &'static str,
    pub pixels: [u32; 256],
}

pub(super) fn find(id: u32) -> Option<&'static Profession> {
    match id {
        0..=57 => Some(&BASE[id as usize]),
        88..=118 => Some(&THIRD[(id - 88) as usize]),
        _ => None,
    }
}

// Маски 12 × 12. Старший из 12 бит строки соответствует левому пикселю.
type Symbol = [u16; 12];

const SWORD: Symbol = [
    0x003, 0x007, 0x00f, 0x01e, 0x03c, 0x478, 0x6f0, 0x3e0, 0x1c0, 0x360, 0x630, 0xc00,
];
const DUAL: Symbol = [
    0x801, 0xc03, 0xe07, 0x70e, 0x39c, 0x1f8, 0xcff, 0x7fe, 0x39c, 0x7fe, 0xe07, 0x801,
];
const SPEAR: Symbol = [
    0x00f, 0x01f, 0x03f, 0x03e, 0x03c, 0x078, 0x0c0, 0x180, 0x300, 0x600, 0xc00, 0x800,
];
const SHIELD: Symbol = [
    0x060, 0x1f8, 0x7fe, 0x622, 0x622, 0x622, 0x622, 0x324, 0x324, 0x1a8, 0x0f0, 0x060,
];
const DAGGER: Symbol = [
    0x000, 0x007, 0x00e, 0x01e, 0x03c, 0x078, 0x4f0, 0x3e0, 0x1e0, 0x360, 0x600, 0x000,
];
const BOW: Symbol = [
    0x0c7, 0x03f, 0x00f, 0x017, 0x02b, 0x043, 0x081, 0x101, 0x203, 0x403, 0xc0c, 0xff0,
];
const STAFF: Symbol = [
    0x078, 0x0cc, 0x186, 0x1b6, 0x0fc, 0x078, 0x030, 0x060, 0x0c0, 0x180, 0x300, 0x600,
];
const FLAME: Symbol = [
    0x020, 0x030, 0x078, 0x07c, 0x0fc, 0x1fc, 0x3de, 0x39e, 0x30e, 0x30c, 0x198, 0x0f0,
];
const SKULL: Symbol = [
    0x1f8, 0x3fc, 0x7fe, 0x7fe, 0x492, 0x492, 0x7fe, 0x39c, 0x1f8, 0x168, 0x168, 0x000,
];
const PAW: Symbol = [
    0x000, 0x198, 0x3dc, 0x198, 0xc03, 0xe67, 0xcfb, 0x1f8, 0x3fc, 0x3fc, 0x39c, 0x000,
];
const CROSS: Symbol = [
    0x000, 0x060, 0x060, 0x060, 0x7fe, 0x7fe, 0x7fe, 0x060, 0x060, 0x060, 0x060, 0x000,
];
const STAR: Symbol = [
    0x060, 0x060, 0x0f0, 0x6f6, 0x39c, 0xf0f, 0xf0f, 0x39c, 0x6f6, 0x0f0, 0x060, 0x060,
];
const NOTE: Symbol = [
    0x00e, 0x07e, 0x1fe, 0x186, 0x186, 0x186, 0x186, 0x19e, 0x79e, 0xf8c, 0xf80, 0x700,
];
const WAVE: Symbol = [
    0x000, 0x03c, 0x07e, 0x0e2, 0x1c0, 0x398, 0x7bf, 0xfff, 0xe67, 0x800, 0x399, 0x7fe,
];
const BOLT: Symbol = [
    0x03e, 0x07c, 0x078, 0x0f0, 0x1e0, 0x3fe, 0x0fc, 0x038, 0x070, 0x0e0, 0x0c0, 0x180,
];
const AXE: Symbol = [
    0x020, 0x070, 0x0f9, 0x1ff, 0x0ff, 0x07e, 0x0ff, 0x19f, 0x307, 0x603, 0xc00, 0x800,
];
const FIST: Symbol = [
    0x000, 0x0d8, 0x6db, 0x6db, 0x6db, 0x7ff, 0x783, 0x37e, 0x3fc, 0x1f8, 0x1f8, 0x000,
];
const TOTEM: Symbol = [
    0x060, 0x0f0, 0xc63, 0xfff, 0x7fe, 0x294, 0x3fc, 0x0f0, 0x7fe, 0x3fc, 0x060, 0x060,
];
const PICK: Symbol = [
    0x0e0, 0x07a, 0x03e, 0x01f, 0x03f, 0x079, 0x0c1, 0x181, 0x300, 0x600, 0xc00, 0x800,
];
const HAMMER: Symbol = [
    0x1c0, 0x3e0, 0x7f0, 0x3f8, 0x1fc, 0x0fe, 0x0df, 0x18e, 0x304, 0x600, 0xc00, 0x800,
];

const STEEL: u32 = 0xc6d6e5;
const GOLD: u32 = 0xffca55;
const RED: u32 = 0xff7554;
const VIOLET: u32 = 0xcf91ff;
const CYAN: u32 = 0x6ff3ed;
const BLUE: u32 = 0x71adff;
const PINK: u32 = 0xff86c0;
const GREEN: u32 = 0x98e86e;

// Верхние грани подсвечены. У третьей профессии золотая рамка.
const fn tile(name: &'static str, symbol: Symbol, color: u32, third: bool) -> Profession {
    let border = if third { 0xffd47a } else { 0x141820 };
    let mut pixels = [border; 256];
    let mut y = 1;
    while y < 15 {
        let mut x = 1;
        while x < 15 {
            let mut pixel = match (x, y) {
                (_, 1) | (1, _) => 0x8894a8,
                (_, 14) | (14, _) => 0x0d111a,
                _ => 0x141d2a + (14 - y) as u32 * 0x030303,
            };
            if x >= 2 && x < 14 && y >= 2 && y < 14 {
                let bit = 1 << (13 - x);
                if symbol[y - 2] & bit != 0 {
                    let highlight = y < 9 && (y == 2 || symbol[y - 3] & bit == 0);
                    pixel = if highlight { 0xfff9e0 } else { color };
                }
            }
            pixels[y * 16 + x] = pixel;
            x += 1;
        }
        y += 1;
    }
    Profession { name, pixels }
}

static BASE: [Profession; 58] = [
    tile("Human Fighter", SWORD, STEEL, false),   // 0
    tile("Warrior", SWORD, GOLD, false),          // 1
    tile("Gladiator", DUAL, RED, false),          // 2
    tile("Warlord", SPEAR, RED, false),           // 3
    tile("Knight", SHIELD, STEEL, false),         // 4
    tile("Paladin", SHIELD, GOLD, false),         // 5
    tile("Dark Avenger", SHIELD, VIOLET, false),  // 6
    tile("Rogue", DAGGER, STEEL, false),          // 7
    tile("Treasure Hunter", DAGGER, GOLD, false), // 8
    tile("Hawkeye", BOW, GOLD, false),            // 9
    tile("Human Mystic", STAFF, STEEL, false),    // 10
    tile("Wizard", STAFF, RED, false),            // 11
    tile("Sorcerer", FLAME, RED, false),          // 12
    tile("Necromancer", SKULL, VIOLET, false),    // 13
    tile("Warlock", PAW, GOLD, false),            // 14
    tile("Cleric", CROSS, STEEL, false),          // 15
    tile("Bishop", CROSS, GOLD, false),           // 16
    tile("Prophet", STAR, GOLD, false),           // 17
    tile("Elven Fighter", SWORD, CYAN, false),    // 18
    tile("Elven Knight", SHIELD, CYAN, false),    // 19
    tile("Temple Knight", SHIELD, BLUE, false),   // 20
    tile("Swordsinger", NOTE, CYAN, false),       // 21
    tile("Elven Scout", BOW, CYAN, false),        // 22
    tile("Plains Walker", DAGGER, CYAN, false),   // 23
    tile("Silver Ranger", BOW, BLUE, false),      // 24
    tile("Elven Mystic", STAFF, CYAN, false),     // 25
    tile("Elven Wizard", STAFF, BLUE, false),     // 26
    tile("Spellsinger", WAVE, CYAN, false),       // 27
    tile("Elemental Summoner", PAW, CYAN, false), // 28
    tile("Elven Oracle", STAR, CYAN, false),      // 29
    tile("Elven Elder", CROSS, CYAN, false),      // 30
    tile("Dark Fighter", SWORD, VIOLET, false),   // 31
    tile("Palus Knight", SHIELD, PINK, false),    // 32
    tile("Shillien Knight", SHIELD, RED, false),  // 33
    tile("Bladedancer", DUAL, VIOLET, false),     // 34
    tile("Assassin", DAGGER, PINK, false),        // 35
    tile("Abyss Walker", DAGGER, VIOLET, false),  // 36
    tile("Phantom Ranger", BOW, VIOLET, false),   // 37
    tile("Dark Mystic", STAFF, VIOLET, false),    // 38
    tile("Dark Wizard", STAFF, PINK, false),      // 39
    tile("Spellhowler", BOLT, VIOLET, false),     // 40
    tile("Phantom Summoner", PAW, VIOLET, false), // 41
    tile("Shillien Oracle", STAR, VIOLET, false), // 42
    tile("Shillien Elder", CROSS, VIOLET, false), // 43
    tile("Orc Fighter", SWORD, GREEN, false),     // 44
    tile("Orc Raider", AXE, GREEN, false),        // 45
    tile("Destroyer", AXE, RED, false),           // 46
    tile("Orc Monk", FIST, GREEN, false),         // 47
    tile("Tyrant", FIST, RED, false),             // 48
    tile("Orc Mystic", STAFF, GREEN, false),      // 49
    tile("Orc Shaman", TOTEM, GREEN, false),      // 50
    tile("Overlord", TOTEM, RED, false),          // 51
    tile("Warcryer", TOTEM, GOLD, false),         // 52
    tile("Dwarven Fighter", AXE, STEEL, false),   // 53
    tile("Scavenger", PICK, STEEL, false),        // 54
    tile("Bounty Hunter", PICK, GOLD, false),     // 55
    tile("Artisan", HAMMER, STEEL, false),        // 56
    tile("Warsmith", HAMMER, GOLD, false),        // 57
];

static THIRD: [Profession; 31] = [
    tile("Duelist", DUAL, RED, true),            // 88
    tile("Dreadnought", SPEAR, RED, true),       // 89
    tile("Phoenix Knight", SHIELD, GOLD, true),  // 90
    tile("Hell Knight", SHIELD, VIOLET, true),   // 91
    tile("Sagittarius", BOW, GOLD, true),        // 92
    tile("Adventurer", DAGGER, GOLD, true),      // 93
    tile("Archmage", FLAME, RED, true),          // 94
    tile("Soultaker", SKULL, VIOLET, true),      // 95
    tile("Arcana Lord", PAW, GOLD, true),        // 96
    tile("Cardinal", CROSS, GOLD, true),         // 97
    tile("Hierophant", STAR, GOLD, true),        // 98
    tile("Eva's Templar", SHIELD, BLUE, true),   // 99
    tile("Sword Muse", NOTE, CYAN, true),        // 100
    tile("Wind Rider", DAGGER, CYAN, true),      // 101
    tile("Moonlight Sentinel", BOW, BLUE, true), // 102
    tile("Mystic Muse", WAVE, CYAN, true),       // 103
    tile("Elemental Master", PAW, CYAN, true),   // 104
    tile("Eva's Saint", CROSS, CYAN, true),      // 105
    tile("Shillien Templar", SHIELD, RED, true), // 106
    tile("Spectral Dancer", DUAL, VIOLET, true), // 107
    tile("Ghost Hunter", DAGGER, VIOLET, true),  // 108
    tile("Ghost Sentinel", BOW, VIOLET, true),   // 109
    tile("Storm Screamer", BOLT, VIOLET, true),  // 110
    tile("Spectral Master", PAW, VIOLET, true),  // 111
    tile("Shillien Saint", CROSS, VIOLET, true), // 112
    tile("Titan", AXE, RED, true),               // 113
    tile("Grand Khavatari", FIST, RED, true),    // 114
    tile("Dominator", TOTEM, RED, true),         // 115
    tile("Doomcryer", TOTEM, GOLD, true),        // 116
    tile("Fortune Seeker", PICK, GOLD, true),    // 117
    tile("Maestro", HAMMER, GOLD, true),         // 118
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interlude_classes_have_distinct_tiles_and_no_placeholders_in_the_reserved_range() {
        let mut tiles = std::collections::BTreeSet::new();
        for id in (0..=57).chain(88..=118) {
            assert!(tiles.insert(&find(id).unwrap().pixels), "ID {id}");
        }
        assert_eq!(find(0).unwrap().name, "Human Fighter");
        assert_eq!(find(57).unwrap().name, "Warsmith");
        assert_eq!(find(88).unwrap().name, "Duelist");
        assert_eq!(find(118).unwrap().name, "Maestro");
        assert!((58..=87).all(|id| find(id).is_none()));
        assert!(find(119).is_none());
        assert!(find(u32::MAX).is_none());
    }
}
