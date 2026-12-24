//! What a terminal sends for keys and the mouse, as written down in
//! "XTerm Control Sequences".

use alacritty_terminal::term::TermMode;
use gpui_kit::{Keystroke, Modifiers};

/// Whether these keys belong to the app even while a terminal has the focus.
/// Everything else goes to the program: the shell needs `ctrl-w` more than we
/// do.
pub fn belongs_to_app(keys: &Keystroke) -> bool {
    let Modifiers {
        control,
        alt,
        shift,
        platform,
        ..
    } = keys.modifiers;
    let is_letter = keys.key.chars().count() == 1;
    platform
        || control && (alt || shift && is_letter)
        || control && matches!(keys.key.as_str(), "tab" | "pageup" | "pagedown")
        || shift && keys.key == "escape"
}

/// The bytes for a key. `None` if it only types text, which arrives in another
/// way, or if it means nothing to a terminal.
pub fn encode(keys: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let Modifiers {
        control,
        alt,
        shift,
        ..
    } = keys.modifiers;
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let letter = |last: char| match modifier {
        1 if mode.contains(TermMode::APP_CURSOR) => format!("\x1bO{last}"),
        1 => format!("\x1b[{last}"),
        _ => format!("\x1b[1;{modifier}{last}"),
    };
    let function = |last: char| match modifier {
        1 => format!("\x1bO{last}"),
        _ => format!("\x1b[1;{modifier}{last}"),
    };
    let number = |number: u8| match modifier {
        1 => format!("\x1b[{number}~"),
        _ => format!("\x1b[{number};{modifier}~"),
    };
    let with_alt = |text: &str| match alt {
        true => format!("\x1b{text}"),
        false => text.to_owned(),
    };
    let text = match keys.key.as_str() {
        "up" => letter('A'),
        "down" => letter('B'),
        "right" => letter('C'),
        "left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "insert" => number(2),
        "delete" => number(3),
        "pageup" => number(5),
        "pagedown" => number(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => number(15),
        "f6" => number(17),
        "f7" => number(18),
        "f8" => number(19),
        "f9" => number(20),
        "f10" => number(21),
        "f11" => number(23),
        "f12" => number(24),
        "enter" => with_alt("\r"),
        "escape" => with_alt("\x1b"),
        "tab" if shift => "\x1b[Z".into(),
        "tab" => with_alt("\t"),
        "backspace" if control => with_alt("\x08"),
        "backspace" => with_alt("\x7f"),
        "space" if control => with_alt("\0"),
        "space" if alt => "\x1b ".into(),
        key => {
            let mut chars = key.chars();
            let (Some(char), None) = (chars.next(), chars.next()) else {
                return None;
            };
            if control {
                with_alt(&control_code(char)?.to_string())
            } else if alt {
                let typed = keys.key_char.as_deref().filter(|text| !text.is_empty());
                // There, the option key is for typing special characters.
                if cfg!(target_os = "macos") && typed.is_some_and(|text| !text.is_ascii()) {
                    return None;
                }
                match (typed, shift) {
                    (Some(typed), _) => format!("\x1b{typed}"),
                    (None, true) => format!("\x1b{}", char.to_uppercase()),
                    (None, false) => format!("\x1b{char}"),
                }
            } else {
                return None;
            }
        }
    };
    Some(text.into_bytes())
}

fn control_code(char: char) -> Option<char> {
    let code = match char.to_ascii_lowercase() {
        char @ 'a'..='z' => char as u8 - b'a' + 1,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    };
    Some(char::from(code))
}

/// What the program should get for pasted text.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    // Control characters could end the paste early, and run the rest.
    let text = text.replace("\r\n", "\n");
    let text: String = text
        .chars()
        .filter(|char| !char.is_control() || matches!(char, '\n' | '\r' | '\t'))
        .collect();
    match mode.contains(TermMode::BRACKETED_PASTE) {
        true => format!("\x1b[200~{text}\x1b[201~").into_bytes(),
        false => text.replace('\n', "\r").into_bytes(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mouse {
    Down(Button),
    Up(Button),
    /// With the button that is held, if any.
    Move(Option<Button>),
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

/// The bytes for something the mouse did at a column and line, both from 0.
/// `None` if the program doesn't want to know.
pub fn mouse(
    event: Mouse,
    column: usize,
    line: usize,
    modifiers: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let wanted = match event {
        Mouse::Move(None) => mode.contains(TermMode::MOUSE_MOTION),
        Mouse::Move(Some(_)) => mode.intersects(TermMode::MOUSE_MOTION | TermMode::MOUSE_DRAG),
        _ => mode.intersects(TermMode::MOUSE_MODE),
    };
    if !wanted {
        return None;
    }
    let number = |button| match button {
        Button::Left => 0,
        Button::Middle => 1,
        Button::Right => 2,
    };
    let is_sgr = mode.contains(TermMode::SGR_MOUSE);
    let mut code: u8 = match event {
        Mouse::Down(button) => number(button),
        Mouse::Up(button) if is_sgr => number(button),
        Mouse::Up(_) => 3,
        Mouse::Move(button) => 32 + button.map_or(3, number),
        Mouse::WheelUp => 64,
        Mouse::WheelDown => 65,
    };
    code += 4 * u8::from(modifiers.shift)
        + 8 * u8::from(modifiers.alt)
        + 16 * u8::from(modifiers.control);
    if is_sgr {
        let last = match event {
            Mouse::Up(_) => 'm',
            _ => 'M',
        };
        let text = format!("\x1b[<{code};{};{}{last}", column + 1, line + 1);
        return Some(text.into_bytes());
    }
    let mut bytes = vec![0x1b, b'[', b'M', 32 + code];
    for position in [column, line] {
        let position = position + 33;
        if mode.contains(TermMode::UTF8_MOUSE) {
            let char = char::from_u32(u32::try_from(position).ok()?)?;
            // Two bytes are the most there can be.
            if position > 0x7ff {
                return None;
            }
            bytes.extend(char.to_string().into_bytes());
        } else {
            bytes.push(u8::try_from(position).ok()?);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(keys: &'static str, mode: TermMode) -> Option<String> {
        let keys = Keystroke::parse(keys).unwrap();
        encode(&keys, mode).map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn keys_are_sent_like_xterm_does() {
        for (keys, wanted) in [
            ("up", "\x1b[A"),
            ("ctrl-left", "\x1b[1;5D"),
            ("shift-end", "\x1b[1;2F"),
            ("delete", "\x1b[3~"),
            ("ctrl-delete", "\x1b[3;5~"),
            ("f1", "\x1bOP"),
            ("shift-f1", "\x1b[1;2P"),
            ("f12", "\x1b[24~"),
            ("enter", "\r"),
            ("shift-tab", "\x1b[Z"),
            ("backspace", "\x7f"),
            ("alt-backspace", "\x1b\x7f"),
            ("ctrl-w", "\x17"),
            ("ctrl-c", "\x03"),
            ("ctrl-space", "\0"),
            ("ctrl-\\", "\x1c"),
            ("ctrl-/", "\x1f"),
            ("alt-b", "\x1bb"),
            ("alt-shift-b", "\x1bB"),
        ] {
            assert_eq!(
                sent(keys, TermMode::empty()).as_deref(),
                Some(wanted),
                "{keys}"
            );
        }
        assert_eq!(sent("a", TermMode::empty()), None);
        assert_eq!(sent("shift-a", TermMode::empty()), None);
        assert_eq!(sent("up", TermMode::APP_CURSOR).unwrap(), "\x1bOA");
    }

    #[test]
    fn the_app_keeps_few_keys() {
        let keeps = |keys: &'static str| belongs_to_app(&Keystroke::parse(keys).unwrap());
        for keys in [
            "ctrl-w", "ctrl-p", "ctrl-e", "ctrl-q", "ctrl-t", "f5", "alt-f7", "escape",
        ] {
            assert!(!keeps(keys), "{keys}");
        }
        for keys in [
            "ctrl-shift-p",
            "ctrl-shift-c",
            "ctrl-alt-n",
            "ctrl-pageup",
            "ctrl-tab",
        ] {
            assert!(keeps(keys), "{keys}");
        }
    }

    #[test]
    fn a_paste_cannot_break_out() {
        let text = "a\x1b[201~\r\nrm";
        let mode = TermMode::BRACKETED_PASTE;
        assert_eq!(paste(text, mode), b"\x1b[200~a[201~\nrm\x1b[201~");
        assert_eq!(paste("a\nb\r\nc", TermMode::empty()), b"a\rb\rc");
    }

    #[test]
    fn the_mouse_is_reported_as_asked_for() {
        let none = Modifiers::default();
        let click = TermMode::MOUSE_REPORT_CLICK;
        let sgr = click | TermMode::SGR_MOUSE;
        let down = Mouse::Down(Button::Left);
        assert_eq!(mouse(down, 0, 0, none, TermMode::empty()), None);
        assert_eq!(mouse(down, 0, 1, none, click).unwrap(), b"\x1b[M !\"");
        assert_eq!(mouse(down, 300, 0, none, click), None);
        assert_eq!(mouse(down, 300, 0, none, sgr).unwrap(), b"\x1b[<0;301;1M");
        let up = Mouse::Up(Button::Right);
        assert_eq!(mouse(up, 1, 1, none, sgr).unwrap(), b"\x1b[<2;2;2m");
        assert_eq!(
            mouse(Mouse::WheelDown, 0, 0, none, sgr).unwrap(),
            b"\x1b[<65;1;1M"
        );
        assert_eq!(mouse(Mouse::Move(None), 0, 0, none, sgr), None);
        let drag = sgr | TermMode::MOUSE_DRAG;
        let held = Mouse::Move(Some(Button::Left));
        assert_eq!(mouse(held, 0, 0, none, drag).unwrap(), b"\x1b[<32;1;1M");
    }
}
