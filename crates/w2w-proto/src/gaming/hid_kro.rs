//! USB HID Usage Page `0x07` (Keyboard/Keypad) <-> Windows VK / PS/2 Set 1 scancode tables
//! and zero-allocation 6-KRO self-healing keyboard state reconciler.

/// Convert a Windows Virtual-Key code (`VK_*`) to its USB HID Usage Page `0x07` usage ID.
/// Returns `0` for unmapped keys.
pub const fn win_vk_to_hid_usage(vk: u16) -> u8 {
    match vk {
        // Letters A..=Z -> HID 0x04..=0x1D
        0x41..=0x5A => (vk - 0x41 + 0x04) as u8,
        // Digits 1..=9 -> HID 0x1E..=0x26; Digit 0 -> HID 0x27
        0x31..=0x39 => (vk - 0x31 + 0x1E) as u8,
        0x30 => 0x27,
        // Control & editing
        0x0D => 0x28, // VK_RETURN -> Enter
        0x1B => 0x29, // VK_ESCAPE -> Escape
        0x08 => 0x2A, // VK_BACK -> Backspace
        0x09 => 0x2B, // VK_TAB -> Tab
        0x20 => 0x2C, // VK_SPACE -> Space
        0xBD => 0x2D, // VK_OEM_MINUS -> -
        0xBB => 0x2E, // VK_OEM_PLUS -> =
        0xDB => 0x2F, // VK_OEM_4 -> [
        0xDD => 0x30, // VK_OEM_6 -> ]
        0xDC => 0x31, // VK_OEM_5 -> \
        0xBA => 0x33, // VK_OEM_1 -> ;
        0xDE => 0x34, // VK_OEM_7 -> '
        0xC0 => 0x35, // VK_OEM_3 -> `
        0xBC => 0x36, // VK_OEM_COMMA -> ,
        0xBE => 0x37, // VK_OEM_PERIOD -> .
        0xBF => 0x38, // VK_OEM_2 -> /
        0x14 => 0x39, // VK_CAPITAL -> CapsLock
        // Function keys F1..=F12 -> HID 0x3A..=0x45
        0x70..=0x7B => (vk - 0x70 + 0x3A) as u8,
        // Navigation & system
        0x2C => 0x46, // VK_SNAPSHOT -> PrintScreen
        0x91 => 0x47, // VK_SCROLL -> ScrollLock
        0x13 => 0x48, // VK_PAUSE -> Pause
        0x2D => 0x49, // VK_INSERT -> Insert
        0x24 => 0x4A, // VK_HOME -> Home
        0x21 => 0x4B, // VK_PRIOR -> PageUp
        0x2E => 0x4C, // VK_DELETE -> Delete
        0x23 => 0x4D, // VK_END -> End
        0x22 => 0x4E, // VK_NEXT -> PageDown
        0x27 => 0x4F, // VK_RIGHT -> RightArrow
        0x25 => 0x50, // VK_LEFT -> LeftArrow
        0x28 => 0x51, // VK_DOWN -> DownArrow
        0x26 => 0x52, // VK_UP -> UpArrow
        // Numpad
        0x90 => 0x53,                            // VK_NUMLOCK
        0x6F => 0x54,                            // VK_DIVIDE -> KP /
        0x6A => 0x55,                            // VK_MULTIPLY -> KP *
        0x6D => 0x56,                            // VK_SUBTRACT -> KP -
        0x6B => 0x57,                            // VK_ADD -> KP +
        0x61..=0x69 => (vk - 0x61 + 0x59) as u8, // VK_NUMPAD1..=9 -> 0x59..=0x61
        0x60 => 0x62,                            // VK_NUMPAD0
        0x6E => 0x63,                            // VK_DECIMAL -> KP .
        // Modifiers (left/right & generic)
        0x11 | 0xA2 => 0xE0, // VK_CONTROL / VK_LCONTROL -> LeftCtrl
        0x10 | 0xA0 => 0xE1, // VK_SHIFT / VK_LSHIFT -> LeftShift
        0x12 | 0xA4 => 0xE2, // VK_MENU / VK_LMENU -> LeftAlt
        0x5B => 0xE3,        // VK_LWIN -> LeftGUI
        0xA3 => 0xE4,        // VK_RCONTROL -> RightCtrl
        0xA1 => 0xE5,        // VK_RSHIFT -> RightShift
        0xA5 => 0xE6,        // VK_RMENU -> RightAlt
        0x5C => 0xE7,        // VK_RWIN -> RightGUI
        _ => 0,
    }
}

/// Convert a USB HID Usage Page `0x07` usage ID to a Windows Virtual-Key code (`VK_*`).
/// Returns `0` for unmapped usages.
pub const fn hid_usage_to_win_vk(usage: u8) -> u16 {
    match usage {
        // Letters A..=Z
        0x04..=0x1D => (usage - 0x04) as u16 + 0x41,
        // Digits 1..=9, 0
        0x1E..=0x26 => (usage - 0x1E) as u16 + 0x31,
        0x27 => 0x30,
        // Control & editing
        0x28 => 0x0D,        // Enter
        0x29 => 0x1B,        // Escape
        0x2A => 0x08,        // Backspace
        0x2B => 0x09,        // Tab
        0x2C => 0x20,        // Space
        0x2D => 0xBD,        // -
        0x2E => 0xBB,        // =
        0x2F => 0xDB,        // [
        0x30 => 0xDD,        // ]
        0x31 | 0x32 => 0xDC, // \ (US & non-US #)
        0x33 => 0xBA,        // ;
        0x34 => 0xDE,        // '
        0x35 => 0xC0,        // `
        0x36 => 0xBC,        // ,
        0x37 => 0xBE,        // .
        0x38 => 0xBF,        // /
        0x39 => 0x14,        // CapsLock
        // Function keys F1..=F12
        0x3A..=0x45 => (usage - 0x3A) as u16 + 0x70,
        // Navigation & system
        0x46 => 0x2C, // PrintScreen
        0x47 => 0x91, // ScrollLock
        0x48 => 0x13, // Pause
        0x49 => 0x2D, // Insert
        0x4A => 0x24, // Home
        0x4B => 0x21, // PageUp
        0x4C => 0x2E, // Delete
        0x4D => 0x23, // End
        0x4E => 0x22, // PageDown
        0x4F => 0x27, // Right
        0x50 => 0x25, // Left
        0x51 => 0x28, // Down
        0x52 => 0x26, // Up
        // Numpad
        0x53 => 0x90,                                // NumLock
        0x54 => 0x6F,                                // KP /
        0x55 => 0x6A,                                // KP *
        0x56 => 0x6D,                                // KP -
        0x57 => 0x6B,                                // KP +
        0x58 => 0x0D,                                // KP Enter
        0x59..=0x61 => (usage - 0x59) as u16 + 0x61, // KP 1..=9
        0x62 => 0x60,                                // KP 0
        0x63 => 0x6E,                                // KP .
        // Modifiers
        0xE0 => 0xA2, // LeftCtrl
        0xE1 => 0xA0, // LeftShift
        0xE2 => 0xA4, // LeftAlt
        0xE3 => 0x5B, // LeftGUI
        0xE4 => 0xA3, // RightCtrl
        0xE5 => 0xA1, // RightShift
        0xE6 => 0xA5, // RightAlt
        0xE7 => 0x5C, // RightGUI
        _ => 0,
    }
}

/// Convert a USB HID Usage Page `0x07` usage ID to a Windows PS/2 Set 1 make scancode `(scancode, extended)`.
/// Suitable for `SendInput` with `KEYEVENTF_SCANCODE` (and `KEYEVENTF_EXTENDEDKEY` when `extended == true`).
/// Returns `(0, false)` for unmapped usages.
pub const fn hid_usage_to_win_scancode(usage: u8) -> (u16, bool) {
    match usage {
        // Letters A..=Z
        0x04 => (0x1E, false), // A
        0x05 => (0x30, false), // B
        0x06 => (0x2E, false), // C
        0x07 => (0x20, false), // D
        0x08 => (0x12, false), // E
        0x09 => (0x21, false), // F
        0x0A => (0x22, false), // G
        0x0B => (0x23, false), // H
        0x0C => (0x17, false), // I
        0x0D => (0x24, false), // J
        0x0E => (0x25, false), // K
        0x0F => (0x26, false), // L
        0x10 => (0x32, false), // M
        0x11 => (0x31, false), // N
        0x12 => (0x18, false), // O
        0x13 => (0x19, false), // P
        0x14 => (0x10, false), // Q
        0x15 => (0x13, false), // R
        0x16 => (0x1F, false), // S
        0x17 => (0x14, false), // T
        0x18 => (0x16, false), // U
        0x19 => (0x2F, false), // V
        0x1A => (0x11, false), // W
        0x1B => (0x2D, false), // X
        0x1C => (0x15, false), // Y
        0x1D => (0x2C, false), // Z
        // Digits 1..=9, 0
        0x1E => (0x02, false), // 1
        0x1F => (0x03, false), // 2
        0x20 => (0x04, false), // 3
        0x21 => (0x05, false), // 4
        0x22 => (0x06, false), // 5
        0x23 => (0x07, false), // 6
        0x24 => (0x08, false), // 7
        0x25 => (0x09, false), // 8
        0x26 => (0x0A, false), // 9
        0x27 => (0x0B, false), // 0
        // Control & editing
        0x28 => (0x1C, false),        // Enter
        0x29 => (0x01, false),        // Escape
        0x2A => (0x0E, false),        // Backspace
        0x2B => (0x0F, false),        // Tab
        0x2C => (0x39, false),        // Space
        0x2D => (0x0C, false),        // -
        0x2E => (0x0D, false),        // =
        0x2F => (0x1A, false),        // [
        0x30 => (0x1B, false),        // ]
        0x31 | 0x32 => (0x2B, false), // \
        0x33 => (0x27, false),        // ;
        0x34 => (0x28, false),        // '
        0x35 => (0x29, false),        // `
        0x36 => (0x33, false),        // ,
        0x37 => (0x34, false),        // .
        0x38 => (0x35, false),        // /
        0x39 => (0x3A, false),        // CapsLock
        // Function keys F1..=F12
        0x3A => (0x3B, false), // F1
        0x3B => (0x3C, false), // F2
        0x3C => (0x3D, false), // F3
        0x3D => (0x3E, false), // F4
        0x3E => (0x3F, false), // F5
        0x3F => (0x40, false), // F6
        0x40 => (0x41, false), // F7
        0x41 => (0x42, false), // F8
        0x42 => (0x43, false), // F9
        0x43 => (0x44, false), // F10
        0x44 => (0x57, false), // F11
        0x45 => (0x58, false), // F12
        // Navigation & system
        0x46 => (0x37, true),  // PrintScreen
        0x47 => (0x46, false), // ScrollLock
        0x48 => (0x45, false), // Pause
        0x49 => (0x52, true),  // Insert
        0x4A => (0x47, true),  // Home
        0x4B => (0x49, true),  // PageUp
        0x4C => (0x53, true),  // Delete
        0x4D => (0x4F, true),  // End
        0x4E => (0x51, true),  // PageDown
        0x4F => (0x4D, true),  // RightArrow
        0x50 => (0x4B, true),  // LeftArrow
        0x51 => (0x50, true),  // DownArrow
        0x52 => (0x48, true),  // UpArrow
        // Numpad
        0x53 => (0x45, true),  // NumLock
        0x54 => (0x35, true),  // KP /
        0x55 => (0x37, false), // KP *
        0x56 => (0x4A, false), // KP -
        0x57 => (0x4E, false), // KP +
        0x58 => (0x1C, true),  // KP Enter
        0x59 => (0x4F, false), // KP 1
        0x5A => (0x50, false), // KP 2
        0x5B => (0x51, false), // KP 3
        0x5C => (0x4B, false), // KP 4
        0x5D => (0x4C, false), // KP 5
        0x5E => (0x4D, false), // KP 6
        0x5F => (0x47, false), // KP 7
        0x60 => (0x48, false), // KP 8
        0x61 => (0x49, false), // KP 9
        0x62 => (0x52, false), // KP 0
        0x63 => (0x53, false), // KP .
        // Modifiers
        0xE0 => (0x1D, false), // LeftCtrl
        0xE1 => (0x2A, false), // LeftShift
        0xE2 => (0x38, false), // LeftAlt
        0xE3 => (0x5B, true),  // LeftGUI
        0xE4 => (0x1D, true),  // RightCtrl
        0xE5 => (0x36, false), // RightShift
        0xE6 => (0x38, true),  // RightAlt
        0xE7 => (0x5C, true),  // RightGUI
        _ => (0, false),
    }
}

/// A synthesized key press or release emitted by [`KeyState6Kro`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyChange {
    pub hid_usage: u8,
    pub pressed: bool,
}

/// Fixed-capacity zero-allocation buffer of key transitions (up to 6 releases + 6 presses = 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyDelta6Kro {
    events: [KeyChange; 12],
    len: u8,
}

impl KeyDelta6Kro {
    /// Slice of emitted key transitions (releases first, then presses).
    pub fn as_slice(&self) -> &[KeyChange] {
        &self.events[..(self.len as usize).min(12)]
    }

    /// Number of emitted key transitions.
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// True if no key transitions were emitted.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, change: KeyChange) {
        let idx = self.len as usize;
        if idx < self.events.len() {
            self.events[idx] = change;
            self.len += 1;
        }
    }
}

/// Zero-allocation 6-Key Rollover (6-KRO) state tracker that reconciles remote `active_keys`
/// snapshots against locally injected held keys, self-healing any dropped UDP key-up/key-down
/// datagrams on the very next packet without heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyState6Kro {
    held: [u8; 6],
    held_len: u8,
}

impl KeyState6Kro {
    /// Create an empty tracker with no held keys.
    pub const fn new() -> Self {
        Self {
            held: [0u8; 6],
            held_len: 0,
        }
    }

    /// Currently held HID usages.
    pub fn held_keys(&self) -> &[u8] {
        &self.held[..(self.held_len as usize).min(6)]
    }

    /// Returns `true` if `hid_usage` is currently tracked as held.
    pub fn is_held(&self, hid_usage: u8) -> bool {
        hid_usage != 0 && self.held_keys().contains(&hid_usage)
    }

    /// Reconcile a remote 6-KRO `active_keys[0..active_count]` snapshot against locally held keys.
    ///
    /// Emits:
    /// 1. `KeyChange { hid_usage, pressed: false }` for every locally held key absent from the remote snapshot.
    /// 2. `KeyChange { hid_usage, pressed: true }` for every key present in the remote snapshot not yet held locally.
    pub fn reconcile(&mut self, active_count: u8, active_keys: &[u8; 6]) -> KeyDelta6Kro {
        let mut delta = KeyDelta6Kro::default();

        // Deduplicate non-zero keys in remote snapshot into a fixed stack array.
        let mut remote = [0u8; 6];
        let mut remote_len = 0usize;
        let count = (active_count as usize).min(6);
        for &k in &active_keys[..count] {
            if k != 0 && !remote[..remote_len].contains(&k) {
                remote[remote_len] = k;
                remote_len += 1;
            }
        }

        // 1. Emit key-up for any locally held key no longer in remote snapshot.
        let prev_len = (self.held_len as usize).min(6);
        for &k in &self.held[..prev_len] {
            if !remote[..remote_len].contains(&k) {
                delta.push(KeyChange {
                    hid_usage: k,
                    pressed: false,
                });
            }
        }

        // 2. Emit key-down for any newly active remote key not yet held locally.
        for &k in &remote[..remote_len] {
            if !self.held[..prev_len].contains(&k) {
                delta.push(KeyChange {
                    hid_usage: k,
                    pressed: true,
                });
            }
        }

        // 3. Commit reconciled state.
        self.held = remote;
        self.held_len = remote_len as u8;
        delta
    }

    /// Release all currently held keys (e.g., on disconnect or focus loss) without heap allocation.
    pub fn release_all(&mut self) -> KeyDelta6Kro {
        self.reconcile(0, &[0u8; 6])
    }
}
