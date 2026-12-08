//! What the editor needs around `core::vim`: key presses turned into the
//! names it reads, the name of the mode, and the block cursor of Normal mode.

use gpui_kit::base::input::RopeExt as _;
use gpui_kit::component::input::EditorState;
use gpui_kit::*;
use wercode_core::i18n::t;
use wercode_core::vim::Mode;

/// The name Vim reads for a key press, or `None` for one it leaves alone.
/// `literal` is for the character after `f`, `t`, `r` and on the `:` line,
/// which is taken as typed; elsewhere a letter typed in another keyboard
/// layout counts as the Latin letter on that key.
pub fn key_name(keystroke: &Keystroke, literal: bool) -> Option<String> {
    let m = &keystroke.modifiers;
    if m.platform || m.function || m.alt {
        return None;
    }
    let key = keystroke.key.as_str();
    if m.control {
        return (!m.shift && key.chars().count() == 1).then(|| format!("ctrl-{key}"));
    }
    match key {
        "escape" | "enter" | "backspace" | "delete" | "tab" | "left" | "right" | "up" | "down" | "home" | "end" => {
            return Some(key.to_string());
        }
        "space" => return Some(" ".into()),
        _ => {}
    }
    let typed = keystroke
        .key_char
        .clone()
        .or_else(|| (key.chars().count() == 1).then(|| if m.shift { key.to_uppercase() } else { key.to_string() }))?;
    let mut chars = typed.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() {
        return None;
    }
    let latin = key.len() == 1 && key.bytes().all(|b| b.is_ascii_alphabetic());
    if !literal && !ch.is_ascii() && ch.is_alphabetic() && latin {
        return Some(if m.shift { key.to_uppercase() } else { key.to_string() });
    }
    Some(ch.to_string())
}

/// The name of a mode, as Vim shows it.
pub fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Normal => t("NORMAL"),
        Mode::Insert => t("INSERT"),
        Mode::Visual => t("VISUAL"),
        Mode::VisualLine => t("VISUAL LINE"),
    }
}

/// The start of the character before `at`.
pub fn char_before(text: &str, at: usize) -> usize {
    text[..at].chars().next_back().map_or(at, |c| at - c.len_utf8())
}

/// Normal mode's block over the character at the caret, drawn after the
/// editor has laid out this frame.
pub fn block_cursor(state: &Entity<EditorState>, color: Hsla) -> impl IntoElement {
    let state = state.clone();
    canvas(
        |_, _, _| {},
        move |_, _, window, cx| {
            let editor = state.read(cx);
            if !editor.selected_range().is_empty() {
                return;
            }
            let at = editor.cursor();
            let Some(start) = editor.range_to_bounds(&(at..at)) else { return };
            let height = start.size.height;
            let width = match editor.text().char_at(at) {
                Some(c) if c != '\n' && c != '\r' => {
                    editor.range_to_bounds(&(at..at + c.len_utf8())).map_or(px(0.), |b| b.size.width)
                }
                _ => px(0.),
            };
            let width = if width < px(1.) { height * 0.5 } else { width };
            window.paint_quad(fill(Bounds::new(start.origin, size(width, height)), color));
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::key_name;
    use gpui_kit::Keystroke;

    fn key(text: &'static str, key_char: Option<&str>) -> Keystroke {
        let mut keystroke = Keystroke::parse(text).unwrap();
        keystroke.key_char = key_char.map(Into::into);
        keystroke
    }

    #[test]
    fn key_presses_get_vim_names() {
        assert_eq!(key_name(&key("a", Some("a")), false).as_deref(), Some("a"));
        assert_eq!(key_name(&key("shift-a", Some("A")), false).as_deref(), Some("A"));
        assert_eq!(key_name(&key("shift-4", Some("$")), false).as_deref(), Some("$"));
        assert_eq!(key_name(&key("space", Some(" ")), false).as_deref(), Some(" "));
        assert_eq!(key_name(&key("escape", None), false).as_deref(), Some("escape"));
        assert_eq!(key_name(&key("ctrl-d", None), false).as_deref(), Some("ctrl-d"));
        assert_eq!(key_name(&key("alt-a", None), false), None);
        assert_eq!(key_name(&key("ctrl-shift-k", None), false), None);
        // A Russian layout: the key of `a` types `ф`, which counts as `a`,
        // but after `f` it is the letter looked for.
        assert_eq!(key_name(&key("a", Some("ф")), false).as_deref(), Some("a"));
        assert_eq!(key_name(&key("shift-a", Some("Ф")), false).as_deref(), Some("A"));
        assert_eq!(key_name(&key("a", Some("ф")), true).as_deref(), Some("ф"));
    }
}
