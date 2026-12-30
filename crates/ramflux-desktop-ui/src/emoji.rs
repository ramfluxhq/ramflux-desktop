// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Bundled offline Unicode emoji catalog (~260 common emojis across 6 categories)
//! and quick-reaction presets for messages.

/// Quick reaction emojis offered in the message context menu (`CONVERSATION-AND-MESSAGE-CONTROLS-SPEC-01`).
pub const QUICK_REACTIONS: &[&str] = &[
    "\u{1F44D}",        // thumbs up
    "\u{2764}\u{FE0F}", // red heart
    "\u{1F602}",        // joy
    "\u{1F389}",        // party popper
    "\u{1F440}",        // eyes
    "\u{1F525}",        // fire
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
            &["\u{1F44D}", "\u{2764}\u{FE0F}", "\u{1F602}", "\u{1F389}", "\u{1F440}", "\u{1F525}"]
        );
    }
}
