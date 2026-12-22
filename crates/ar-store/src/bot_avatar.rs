//! A bot's avatar: a tile with a mirrored 3×3 pattern in one of the theme's
//! colors, drawn from its id, or a picture the user or the bot chose. This is
//! what's stored and which look an id gets; drawing it is the app's.

use serde::{Deserialize, Serialize};

/// What a bot chose for its avatar; none is its own look ([`look`], variant 0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BotAvatar {
    /// Another of the generated looks.
    Generated { variant: u32 },
    /// A picture, as the name of its file in the `avatar` folder of the bot's home.
    Picture { file: String },
}

/// The folder of a bot's home its picture is in.
pub const PICTURE_DIR: &str = "avatar";
/// How many colors the looks come in.
pub const COLORS: u32 = 6;
/// How many looks there are: [`COLORS`] times the patterns.
pub const LOOKS: u32 = 240;
/// How far apart two variants of an id are. It shares no factor with
/// [`LOOKS`], so the variants go through every look, and it isn't a multiple of
/// [`COLORS`], so each changes the color.
const STEP: u32 = 97;

/// A generated look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    /// Which of the [`COLORS`].
    pub color: u32,
    /// The pattern's filled cells, by row then column; the left and right columns mirror each other.
    pub cells: [[bool; 3]; 3],
}

/// The look number (below [`LOOKS`]) variant `variant` of the bot `id` has.
pub fn index(id: &str, variant: u32) -> u32 {
    let base = u32::try_from(fnv1a(id.as_bytes()) % u64::from(LOOKS)).unwrap_or_default();
    (base + (variant % LOOKS) * STEP) % LOOKS
}

/// The look of variant `variant` of the bot `id`.
pub fn look(id: &str, variant: u32) -> Look {
    let index = index(id, variant);
    Look { color: index % COLORS, cells: pattern(index / COLORS) }
}

/// The variant a bot's avatar shows as generated: a picture's stands in as its own look.
pub fn variant(avatar: Option<&BotAvatar>) -> u32 {
    match avatar {
        Some(BotAvatar::Generated { variant }) => *variant,
        Some(BotAvatar::Picture { .. }) | None => 0,
    }
}

/// The variant after the one `avatar` shows.
pub fn next_variant(avatar: Option<&BotAvatar>) -> u32 {
    (variant(avatar) + 1) % LOOKS
}

/// The first variant of `id` whose look isn't in `taken`; its own when every look is.
pub fn free_variant(id: &str, taken: &[u32]) -> u32 {
    (0..LOOKS).find(|variant| !taken.contains(&index(id, *variant))).unwrap_or(0)
}

/// The side of a pattern cell on a tile `size` device pixels wide: the largest
/// whole number whose three cells fit in three quarters of it and leave the
/// same margin on each side.
pub fn cell_size(size: u32) -> u32 {
    let mut cell = size / 4;
    // Three cells have the parity of one.
    if cell % 2 != size % 2 {
        cell = cell.saturating_sub(1);
    }
    cell
}

/// The patterns kept: each row has a switch for its sides and one for its
/// centre, and those with 4 to 7 filled cells read well small.
fn patterns() -> impl Iterator<Item = [[bool; 3]; 3]> {
    (0..64_u32)
        .map(|bits| {
            std::array::from_fn(|row| {
                let (sides, centre) = (bits >> (2 * row) & 1 == 1, bits >> (2 * row + 1) & 1 == 1);
                [sides, centre, sides]
            })
        })
        .filter(|cells: &[[bool; 3]; 3]| (4..=7).contains(&cells.iter().flatten().filter(|cell| **cell).count()))
}

fn pattern(number: u32) -> [[bool; 3]; 3] {
    patterns().nth(number as usize).unwrap_or_default()
}

/// FNV-1a, 64 bit: written here because the standard library's hashes may
/// change between Rust versions, and a bot's look mustn't.
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn there_are_forty_mirrored_patterns() {
        let all: HashSet<[[bool; 3]; 3]> = patterns().collect();
        assert_eq!(all.len(), 40);
        assert_eq!(u32::try_from(all.len()).unwrap() * COLORS, LOOKS);
        assert!(all.iter().all(|cells| cells.iter().all(|row| row[0] == row[2])));
    }

    #[test]
    fn an_id_keeps_its_look() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        // Changing these changes the faces of bots people know.
        assert_eq!(["hubie", "genie", "docs-keeper"].map(|id| index(id, 0)), [190, 3, 23]);
        assert_eq!(index("hubie", 1), (index("hubie", 0) + 97) % LOOKS);
    }

    #[test]
    fn shuffling_visits_every_look_and_changes_color_each_time() {
        let mut avatar = None;
        let mut seen = HashSet::new();
        for _ in 0..LOOKS {
            let before = look("hubie", variant(avatar.as_ref()));
            seen.insert(index("hubie", variant(avatar.as_ref())));
            avatar = Some(BotAvatar::Generated { variant: next_variant(avatar.as_ref()) });
            assert_ne!(before.color, look("hubie", variant(avatar.as_ref())).color);
        }
        assert_eq!(seen.len(), LOOKS as usize);
        assert_eq!(index("hubie", variant(avatar.as_ref())), index("hubie", 0));
    }

    #[test]
    fn a_taken_look_gets_the_next_free_one() {
        assert_eq!(free_variant("hubie", &[]), 0);
        assert_eq!(free_variant("hubie", &[index("hubie", 0), index("hubie", 1)]), 2);
        let every: Vec<u32> = (0..LOOKS).collect();
        assert_eq!(free_variant("hubie", &every), 0);
    }

    #[test]
    fn cells_fit_with_equal_whole_margins_at_every_size_and_scale() {
        assert_eq!([16, 20, 24, 40].map(cell_size), [4, 4, 6, 10]);
        for size in [16.0_f32, 20., 24., 40.] {
            for scale in [1.0_f32, 1.25, 1.5, 2.] {
                // Sizes of the interface at any scale are far inside u32.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let device = (size * scale).round() as u32;
                let cells = 3 * cell_size(device);
                assert!(cells > 0 && cells <= device * 3 / 4, "{device}");
                assert_eq!((device - cells) % 2, 0, "{device}");
            }
        }
    }
}
