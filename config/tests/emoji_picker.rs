// SPDX-License-Identifier: MPL-2.0

use cosmic_settings_config::shortcuts::action::System;
use std::collections::BTreeMap;

/// The Emoji shortcut opens Kora's picker, which types into the focused field.
#[test]
fn the_emoji_picker_opens_the_panels_picker() {
    let shipped = include_str!("../../data/system_actions.ron");
    let actions: BTreeMap<System, String> = ron::from_str(shipped).unwrap();
    assert_eq!(actions[&System::EmojiPicker], "kora-panel emoji");

    let named: System = ron::from_str("EmojiPicker").unwrap();
    assert_eq!(named, System::EmojiPicker);
}
