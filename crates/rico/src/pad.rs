
pub const VK_BACK: u8 = 0x08;
pub const VK_TAB: u8 = 0x09;
pub const VK_RETURN: u8 = 0x0D;
pub const VK_ESCAPE: u8 = 0x1B;
pub const VK_LEFT: u8 = 0x25;
pub const VK_UP: u8 = 0x26;
pub const VK_RIGHT: u8 = 0x27;
pub const VK_DOWN: u8 = 0x28;

macro_rules! pad_controls {
    ($($control:ident),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum PadControl {
            $($control),*
        }

        impl PadControl {
            pub const ALL: &[Self] = &[$(Self::$control),*];
        }
    };
}

pad_controls!(
    Menu,
    View,
    A,
    B,
    X,
    Y,
    Up,
    Down,
    Left,
    Right,
    LeftShoulder,
    RightShoulder,
    LeftStick,
    RightStick,
    LeftTrigger,
    RightTrigger,
    LeftStickUp,
    LeftStickDown,
    LeftStickLeft,
    LeftStickRight,
    RightStickUp,
    RightStickDown,
    RightStickLeft,
    RightStickRight,
);

#[must_use]
pub const fn fallback_key(control: PadControl) -> u8 {
    match control {
        PadControl::Menu => VK_ESCAPE,
        PadControl::View => VK_TAB,
        PadControl::A => VK_RETURN,
        PadControl::B => VK_BACK,
        PadControl::X => b'X',
        PadControl::Y => b'Y',
        PadControl::Up => VK_UP,
        PadControl::Down => VK_DOWN,
        PadControl::Left => VK_LEFT,
        PadControl::Right => VK_RIGHT,
        PadControl::LeftShoulder => b'Q',
        PadControl::RightShoulder => b'E',
        PadControl::LeftStick => b'F',
        PadControl::RightStick => b'H',
        PadControl::LeftTrigger => b'Z',
        PadControl::RightTrigger => b'C',
        PadControl::LeftStickUp => b'W',
        PadControl::LeftStickDown => b'S',
        PadControl::LeftStickLeft => b'A',
        PadControl::LeftStickRight => b'D',
        PadControl::RightStickUp => b'I',
        PadControl::RightStickDown => b'K',
        PadControl::RightStickLeft => b'J',
        PadControl::RightStickRight => b'L',
    }
}

pub const VK_LBUTTON: u8 = 0x01;
pub const VK_RBUTTON: u8 = 0x02;
pub const VK_CAPITAL: u8 = 0x14;
pub const VK_SPACE: u8 = 0x20;
pub const VK_LSHIFT: u8 = 0xA0;
pub const VK_LCONTROL: u8 = 0xA2;

#[must_use]
pub fn rdr2_style() -> bool {
    crate::settings::settings().style == crate::settings::Style::Rdr2
}

pub const VK_NUMPAD4: u8 = 0x64;
pub const VK_NUMPAD5: u8 = 0x65;
pub const VK_NUMPAD6: u8 = 0x66;
pub const VK_NUMPAD8: u8 = 0x68;

/// Not a key: the mouse, named by the right stick's prompts while the title's own keyboard controls are on.
pub const MOUSE: u8 = 0xF0;

#[must_use]
pub const fn native_key(control: PadControl, rdr2: bool) -> u8 {
    match control {
        PadControl::Menu => VK_ESCAPE,
        PadControl::View => b'V',
        PadControl::A => {
            if rdr2 {
                VK_SPACE
            } else {
                VK_RETURN
            }
        }
        PadControl::B => VK_BACK,
        // X: melee light, taunt when locked on, the phone's options and reminders: F in the
        // RDR2 file (its first active action sends X); jump is A here, not X.
        PadControl::X => {
            if rdr2 {
                b'F'
            } else {
                VK_SPACE
            }
        }
        PadControl::Y => {
            if rdr2 {
                b'E'
            } else {
                b'F'
            }
        }
        PadControl::Up => {
            if rdr2 {
                b'B'
            } else {
                VK_UP
            }
        }
        PadControl::Down => b'Z',
        PadControl::Left => VK_LEFT,
        PadControl::Right => {
            if rdr2 {
                VK_RIGHT
            } else {
                b'E'
            }
        }
        PadControl::LeftShoulder => VK_TAB,
        PadControl::RightShoulder => b'Q',
        PadControl::LeftStick => VK_LCONTROL,
        PadControl::RightStick => b'C',
        PadControl::LeftTrigger => VK_RBUTTON,
        PadControl::RightTrigger => VK_LBUTTON,
        PadControl::LeftStickUp => b'W',
        PadControl::LeftStickDown => b'S',
        PadControl::LeftStickLeft => b'A',
        PadControl::LeftStickRight => b'D',
        PadControl::RightStickUp
        | PadControl::RightStickDown
        | PadControl::RightStickLeft
        | PadControl::RightStickRight => MOUSE,
    }
}

#[must_use]
pub fn prompt_key(control: PadControl) -> u8 {
    native_key(control, rdr2_style())
}
