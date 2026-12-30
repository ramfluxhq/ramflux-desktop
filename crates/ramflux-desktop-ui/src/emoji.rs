// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Bundled offline Unicode emoji catalog (~260 common emojis across 6 categories)
//! and quick-reaction presets for messages.

/// Default quick reaction emojis offered in the floating reaction pill
/// and message context menu.
pub const QUICK_REACTIONS: &[&str] = &[
    "\u{1F44D}",        // thumbs up
    "\u{2764}\u{FE0F}", // red heart
    "\u{1F602}",        // joy
    "\u{1F62E}",        // open mouth
    "\u{1F622}",        // crying face
    "\u{1F64F}",        // folded hands
    "\u{1F389}",        // party popper
];

/// Emoji category in the composer Expression Popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmojiCategory {
    /// Smileys and emotions.
    Smileys,
    /// Hand gestures and people.
    Gestures,
    /// Animals and nature.
    Nature,
    /// Food and drink.
    Food,
    /// Activities and travel.
    Activities,
    /// Objects and symbols.
    Objects,
}

impl EmojiCategory {
    /// All categories in display order.
    pub const ALL: [Self; 6] =
        [Self::Smileys, Self::Gestures, Self::Nature, Self::Food, Self::Activities, Self::Objects];

    /// Translation key of this category's localized name.
    #[must_use]
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::Smileys => "composer.expression.cat.smileys",
            Self::Gestures => "composer.expression.cat.gestures",
            Self::Nature => "composer.expression.cat.nature",
            Self::Food => "composer.expression.cat.food",
            Self::Activities => "composer.expression.cat.activities",
            Self::Objects => "composer.expression.cat.objects",
        }
    }

    /// Representative Unicode emoji shown on the category tab button.
    #[must_use]
    pub const fn icon_emoji(self) -> &'static str {
        match self {
            Self::Smileys => "\u{1F600}",
            Self::Gestures => "\u{1F44B}",
            Self::Nature => "\u{1F436}",
            Self::Food => "\u{2615}",
            Self::Activities => "\u{26BD}",
            Self::Objects => "\u{1F4A1}",
        }
    }

    /// Emojis in this category.
    #[must_use]
    pub const fn emojis(self) -> &'static [&'static str] {
        match self {
            Self::Smileys => SMILEYS,
            Self::Gestures => GESTURES,
            Self::Nature => NATURE,
            Self::Food => FOOD,
            Self::Activities => ACTIVITIES,
            Self::Objects => OBJECTS,
        }
    }
}

/// Total number of bundled emojis across all categories.
#[must_use]
pub fn total_emojis() -> usize {
    EmojiCategory::ALL.iter().map(|c| c.emojis().len()).sum()
}

const SMILEYS: &[&str] = &[
    "😀", "😃", "😄", "😁", "😆", "😅", "🤣", "😂", "🙂", "🙃", "😉", "😊", "😇", "🥰", "😍", "🤩",
    "😘", "😗", "😚", "😙", "🥲", "😋", "😛", "😜", "🤪", "😝", "🤑", "🤗", "🤭", "🫢", "🤫", "🤔",
    "🫡", "🤐", "🤨", "😐", "😑", "😶", "😏", "😒", "🙄", "😬", "😌", "😔", "😪", "🤤", "😴", "😷",
    "🤒", "🤕", "🤢", "🤮", "🤧", "🥵", "🥶", "🥴", "😵", "🤯", "🤠", "🥳", "🥸", "😎", "🤓", "🧐",
    "😕", "🫤", "😟", "🙁", "😮", "😯", "😲", "😳", "🥺", "🥹", "😦", "😧", "😨", "😰", "😥", "😢",
    "😭", "😱", "😖", "😣", "😞", "😓", "😩", "😫", "🥱", "😤", "😡", "😠", "🤬", "😈", "👿", "💀",
    "💩", "🤡", "👻", "👽", "🤖", "🫠",
];

const GESTURES: &[&str] = &[
    "👋", "🤚", "🖐️", "✋", "🖖", "👌", "🤌", "🤏", "✌️", "🤞", "🫰", "🤟", "🤘", "🤙", "👈", "👉",
    "👆", "👇", "☝️", "🫵", "👍", "👎", "✊", "👊", "🤛", "🤜", "👏", "🙌", "🫶", "👐", "🤲", "🤝",
    "🙏", "✍️", "💅", "💪", "👀", "🧠", "🫂", "🤷",
];

const NATURE: &[&str] = &[
    "🐶", "🐱", "🐭", "🐹", "🐰", "🦊", "🐻", "🐼", "🐨", "🐯", "🦁", "🐮", "🐷", "🐸", "🐵", "🙈",
    "🙉", "🙊", "🐔", "🐧", "🐦", "🦆", "🦉", "🦅", "🦋", "🐝", "🐞", "🐢", "🐙", "🐳", "🐬", "🐟",
    "🌸", "🌹", "🌺", "🌻", "🌼", "🌷", "🌱", "🌿", "🍀", "🍁", "🍂", "🌳", "🌵", "🌈", "☀️", "⛅",
    "🌧️", "⛈️", "❄️", "🔥", "💧", "🌊", "⭐", "🌟", "✨", "⚡", "🌙",
];

const FOOD: &[&str] = &[
    "🍎", "🍐", "🍊", "🍋", "🍌", "🍉", "🍇", "🍓", "🫐", "🍒", "🍑", "🥭", "🍍", "🥥", "🥝", "🍅",
    "🥑", "🌽", "🌶️", "🍞", "🥐", "🧀", "🥚", "🍳", "🥞", "🍔", "🍟", "🍕", "🌭", "🌮", "🌯", "🥗",
    "🍜", "🍝", "🍣", "🍱", "🥟", "🍤", "🍦", "🍩", "🍪", "🎂", "🍰", "🧁", "🍫", "🍿", "☕", "🍵",
    "🧋", "🍺", "🍻", "🥂", "🍷", "🍹",
];

const ACTIVITIES: &[&str] = &[
    "⚽", "🏀", "🏈", "⚾", "🎾", "🏐", "🏓", "🏸", "🥊", "🎯", "🎳", "🎮", "🎲", "🧩", "🎭", "🎨",
    "🎬", "🎤", "🎧", "🎼", "🎹", "🎸", "🎺", "🎻", "🏆", "🥇", "🥈", "🥉", "🏅", "🎪", "🚀", "✈️",
    "🚗", "🚲", "⛵", "🏠", "🏔️", "🏖️", "🏝️", "🗽",
];

const OBJECTS: &[&str] = &[
    "❤️", "🧡", "💛", "💚", "💙", "💜", "🖤", "🤍", "🤎", "💔", "❣️", "💕", "💞", "💓", "💗", "💖",
    "💘", "💝", "💯", "💢", "💥", "💫", "💦", "💨", "💬", "💭", "💤", "📱", "💻", "⌨️", "🖥️", "📷",
    "🎥", "💡", "🔦", "📚", "📖", "📝", "✏️", "📌", "📎", "🔒", "🔓", "🔑", "🔨", "🔧", "⚙️", "💎",
    "🎁", "🎈", "🎉", "🎊", "🔔", "📢", "✅", "❌", "❓", "❗", "⚠️", "🆕",
];

/// Returns `true` when `emoji` matches a normalized lowercase search `query`
/// by literal emoji glyph, localized category label, or common keyword tags.
#[must_use]
pub fn emoji_matches_query(emoji: &str, category_label: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    if emoji.contains(&q) || category_label.to_lowercase().contains(&q) {
        return true;
    }
    emoji_keywords(emoji).iter().any(|kw| kw.contains(&q))
}

fn emoji_keywords(emoji: &str) -> &'static [&'static str] {
    match emoji {
        "\u{1F44D}" => &["thumbs", "up", "like", "approve", "yes", "ok", "+1"],
        "\u{1F44E}" => &["thumbs", "down", "dislike", "no", "-1"],
        "\u{2764}\u{FE0F}" | "\u{1F9E1}" | "\u{1F49B}" | "\u{1F49A}" | "\u{1F499}"
        | "\u{1F49C}" | "\u{1F5A4}" | "\u{1F90D}" | "\u{1F496}" | "\u{1F497}" | "\u{1F495}" => {
            &["heart", "love"]
        }
        "\u{1F602}" | "\u{1F923}" | "\u{1F606}" => &["joy", "laugh", "lol", "haha", "funny"],
        "\u{1F62E}" | "\u{1F632}" | "\u{1F92F}" => &["wow", "open", "surprised", "shock", "omg"],
        "\u{1F622}" | "\u{1F62D}" | "\u{1F972}" => &["sad", "cry", "tear"],
        "\u{1F64F}" => &["pray", "thanks", "thank", "please", "folded", "namaste"],
        "\u{1F389}" | "\u{1F38A}" | "\u{1F973}" => &["party", "tada", "celebrate", "congrats"],
        "\u{1F680}" => &["rocket", "ship", "launch", "fast"],
        "\u{1F525}" => &["fire", "lit", "hot", "flame"],
        "\u{1F4AF}" => &["100", "hundred", "perfect", "score"],
        "\u{1F440}" => &["eyes", "look", "see", "watch"],
        "\u{1F44F}" | "\u{1F64C}" => &["clap", "applause", "bravo", "hooray"],
        "\u{1FAE1}" => &["salute", "respect", "aye"],
        "\u{1F914}" => &["think", "thinking", "hmm"],
        "\u{2705}" => &["check", "done", "verified", "green", "yes"],
        "\u{274C}" => &["cross", "close", "no", "error", "cancel"],
        "\u{2B50}" | "\u{1F31F}" | "\u{2728}" => &["star", "sparkles", "shine"],
        "\u{26A1}" => &["zap", "bolt", "lightning", "fast"],
        "\u{1F4A1}" => &["idea", "bulb", "light"],
        "\u{1F4CC}" => &["pin", "pushpin"],
        "\u{1F4CE}" => &["paperclip", "attach"],
        "\u{1F4DD}" => &["memo", "note", "notepad", "write"],
        "\u{1F512}" => &["lock", "encrypted", "secure"],
        "\u{1F916}" => &["robot", "bot", "agent", "ai"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_catalog_covers_six_categories_with_at_least_250_emojis() {
        assert_eq!(EmojiCategory::ALL.len(), 6);
        assert!(total_emojis() >= 250, "expected >= 250 emojis, got {}", total_emojis());
        for category in EmojiCategory::ALL {
            assert!(!category.emojis().is_empty());
            assert!(!category.icon_emoji().is_empty());
            assert!(category.label_key().starts_with("composer.expression.cat."));
        }
        assert_eq!(
            QUICK_REACTIONS,
            &[
                "\u{1F44D}",
                "\u{2764}\u{FE0F}",
                "\u{1F602}",
                "\u{1F62E}",
                "\u{1F622}",
                "\u{1F64F}",
                "\u{1F389}",
            ]
        );
        assert!(emoji_matches_query("\u{1F680}", "Activities", "rocket"));
        assert!(emoji_matches_query("\u{1F4AF}", "Objects", "100"));
    }
}
