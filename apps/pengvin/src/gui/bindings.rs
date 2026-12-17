use std::io::Write;
use std::rc::Rc;

use pengvin_gui::{BindingRow, Page};
use rico::keyboard_events::{DEFAULT_KEY_BINDS, bindings};
use rico::settings::KeyBinds;

use super::{
    App, settings,
    view::{model, s, strings},
};

pub(super) struct Editor {
    original: String,
    text: String,
    query: String,
    inline: bool,
}

const KEYS: &str = "Space Enter Esc Tab Shift Ctrl Alt Backspace LeftClick RightClick MiddleClick Mouse4 Mouse5 WheelUp WheelDown A B C D E F G H I J K L M N O P Q R S T U V W X Y Z 0 1 2 3 4 5 6 7 8 9 F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 RightShift RightCtrl RightAlt CapsLock Insert Delete Home End PageUp PageDown ArrowUp ArrowDown ArrowLeft ArrowRight Comma Period Minus Equals LeftBracket RightBracket Semicolon Quote Slash Backslash Backquote Numpad0 Numpad1 Numpad2 Numpad3 Numpad4 Numpad5 Numpad6 Numpad7 Numpad8 Numpad9";

fn pressed(text: &str) -> Option<usize> {
    use pengvin_gui::slint::platform::Key;
    let mut chars = text.chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let names = [
        (Key::Space, "Space"),
        (Key::Return, "Enter"),
        (Key::Tab, "Tab"),
        (Key::Backspace, "Backspace"),
        (Key::Shift, "Shift"),
        (Key::ShiftR, "RightShift"),
        (Key::Control, "Ctrl"),
        (Key::ControlR, "RightCtrl"),
        (Key::Alt, "Alt"),
        (Key::AltGr, "RightAlt"),
        (Key::CapsLock, "CapsLock"),
        (Key::Delete, "Delete"),
        (Key::UpArrow, "ArrowUp"),
        (Key::DownArrow, "ArrowDown"),
        (Key::LeftArrow, "ArrowLeft"),
        (Key::RightArrow, "ArrowRight"),
        (Key::Insert, "Insert"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
    ];
    let name = if let Some((_, name)) = names.into_iter().find(|(key, _)| char::from(*key) == first)
    {
        name.to_owned()
    } else if (char::from(Key::F1)..=char::from(Key::F12)).contains(&first) {
        format!("F{}", first as u32 - char::from(Key::F1) as u32 + 1)
    } else {
        match first {
            ',' => "Comma",
            '.' => "Period",
            '-' => "Minus",
            '=' => "Equals",
            '[' => "LeftBracket",
            ']' => "RightBracket",
            ';' => "Semicolon",
            '\'' => "Quote",
            '/' => "Slash",
            '\\' => "Backslash",
            '`' => "Backquote",
            _ => {
                return KEYS
                    .split_whitespace()
                    .position(|key| key.eq_ignore_ascii_case(text));
            }
        }
        .to_owned()
    };
    KEYS.split_whitespace().position(|key| key == name)
}

fn readable(name: &str) -> String {
    let name = match name {
        "INPUT_ENTER" => "Enter vehicle",
        "INPUT_VEH_EXIT" => "Exit vehicle",
        "INPUT_NEXT_CAMERA" => "Change camera",
        "INPUT_FRONTEND_PAUSE" => "Pause",
        "INPUT_DUCK" => "Crouch",
        _ => name,
    };
    let mut label = name
        .replace("INPUT_", "")
        .replace("VEH_", "Vehicle ")
        .replace("FRONTEND_", "Menu ")
        .replace('_', " ")
        .to_ascii_lowercase();
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    label
}

impl App {
    fn show_bindings(&self) {
        let editor = self.bindings.borrow();
        let Some(edit) = editor.as_ref() else { return };
        let Ok(parsed) = bindings(&edit.text) else {
            return;
        };
        let mut parsed: Vec<_> = parsed.into_iter().enumerate().collect();
        let common = [
            "INPUT_SPRINT",
            "INPUT_JUMP",
            "INPUT_DUCK",
            "INPUT_COVER",
            "INPUT_ENTER",
            "INPUT_VEH_EXIT",
            "INPUT_VEH_HANDBRAKE",
            "INPUT_MAP",
            "INPUT_LOOK_BEHIND",
            "INPUT_NEXT_CAMERA",
        ];
        parsed.sort_by_key(|(_, b)| {
            common
                .iter()
                .position(|name| *name == b.action)
                .unwrap_or_else(|| {
                    if b.action.starts_with("0x") {
                        40
                    } else if b.action.starts_with("PAD_") {
                        30
                    } else if b.qualifier.is_empty() {
                        10
                    } else {
                        20
                    }
                })
        });
        let rows = parsed
            .into_iter()
            .filter_map(|(i, b)| {
                let action = readable(b.action);
                let context = if b.qualifier == "!" {
                    "Independent input".into()
                } else {
                    readable(b.qualifier)
                };
                if !edit.query.is_empty()
                    && ![&action, &context, b.key, b.action]
                        .iter()
                        .any(|v| v.to_lowercase().contains(&edit.query))
                {
                    return None;
                }
                Some(BindingRow {
                    action: s(action),
                    context: s(context),
                    key: s(b.key),
                    index: i as i32,
                    choice: KEYS
                        .split_whitespace()
                        .position(|key| key.eq_ignore_ascii_case(b.key))
                        .map_or(-1, |i| i as i32),
                })
            })
            .collect();
        self.app().set_binding_rows(model(rows));
        self.app().set_bindings_dirty(edit.text != edit.original);
    }

    fn save_bindings(&self) -> Result<(), String> {
        let state = self.state.borrow();
        let snapshot = state
            .snapshot
            .as_ref()
            .filter(|s| s.profile == state.profile)
            .ok_or("No active profile")?;
        let editor = self.bindings.borrow();
        let edit = editor.as_ref().ok_or("No bindings selected")?;
        let rows = bindings(&edit.text)?;
        let file = snapshot.file();
        if edit.inline {
            let spec = rows
                .iter()
                .map(|b| format!("{}={}", b.key, b.action))
                .collect::<Vec<_>>()
                .join(";");
            let binds = rico::settings::DeepBinds::parse(&spec)?;
            let value = toml::Value::try_from(KeyBinds::Keys(binds)).map_err(|e| e.to_string())?;
            return settings::write(
                &file,
                snapshot.profile.as_deref(),
                "input.key_binds",
                Some(&value),
            )
            .map_err(|e| e.to_string());
        }
        let folder = file
            .parent()
            .ok_or("Missing configuration folder")?
            .join("bindings");
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let mut tmp = tempfile::Builder::new()
            .prefix("keys-")
            .suffix(".txt")
            .tempfile_in(folder)
            .map_err(|e| e.to_string())?;
        tmp.write_all(edit.text.as_bytes())
            .map_err(|e| e.to_string())?;
        tmp.as_file().sync_all().map_err(|e| e.to_string())?;
        let value = toml::Value::String(
            tmp.path()
                .to_str()
                .ok_or("Invalid key bindings path")?
                .to_owned(),
        );
        let path = tmp.into_temp_path().keep().map_err(|e| e.to_string())?;
        if let Err(error) = settings::write(
            &file,
            snapshot.profile.as_deref(),
            "input.key_binds",
            Some(&value),
        ) {
            let _ = std::fs::remove_file(path);
            return Err(error.to_string());
        }
        Ok(())
    }

    pub(super) fn wire_bindings(self: &Rc<Self>) {
        let ui = self.app();
        ui.set_keys(strings(KEYS.split_whitespace()));
        let me = self.clone();
        ui.on_edit_bindings(move || {
            let state = me.state.borrow();
            let Some(loaded) = state.snapshot.as_ref().and_then(|s| s.loaded.as_ref().ok()) else {
                return;
            };
            let input = &loaded.resolved.settings.input;
            let inline = matches!(input.key_binds, KeyBinds::Keys(_));
            let text = match &input.key_binds {
                KeyBinds::BuiltIn => DEFAULT_KEY_BINDS.to_owned(),
                KeyBinds::File(file) => match settings::binding_file(file) {
                    Ok(text) => text,
                    Err(why) => return me.app().set_message(s(why)),
                },
                KeyBinds::Keys(binds) => binds.actions(),
            };
            if let Err(error) = bindings(&text) {
                return me.app().set_message(s(error));
            }
            *me.bindings.borrow_mut() = Some(Editor {
                original: text.clone(),
                text,
                inline,
                query: String::new(),
            });
            me.show_bindings();
            me.app().set_page(Page::Bindings);
        });
        let me = self.clone();
        ui.on_search_bindings(move |query| {
            if let Some(edit) = me.bindings.borrow_mut().as_mut() {
                edit.query = query.trim().to_lowercase();
            }
            me.show_bindings();
        });
        let me = self.clone();
        ui.on_capture_binding(move |index, text| {
            if let Some(choice) = pressed(&text) {
                me.app().invoke_rebind(index, choice as i32);
            } else {
                me.app()
                    .set_message(s("Choose this key from the list instead."));
            }
        });
        let me = self.clone();
        ui.on_rebind(move |index, choice| {
            if let Some(edit) = me.bindings.borrow_mut().as_mut()
                && let Ok(rows) = bindings(&edit.text)
                && let Some(row) = rows.get(index as usize)
                && let Some(key) = KEYS.split_whitespace().nth(choice as usize)
            {
                edit.text.replace_range(row.range.clone(), key);
                me.app().set_message(s(""));
            }
            me.show_bindings();
        });
        let me = self.clone();
        ui.on_discard_bindings(move || {
            me.app().set_bindings_dirty(false);
            me.app().set_message(s(""));
            me.app().invoke_navigate(Page::Settings);
        });
        let me = self.clone();
        ui.on_save_bindings(move || match me.save_bindings() {
            Ok(()) => {
                me.app().invoke_discard_bindings();
                me.success("Key bindings saved.".to_owned());
                me.refresh();
            }
            Err(error) => me.app().set_message(s(error)),
        });
    }
}
