use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pengvin_hle::settings::KeyScript;
use pengvin_loader::route::{Route, Scenes, Text};
use serde::{Deserialize, Serialize};

use super::bench::{ENTER_AT_THE_MENU, Verdict};
use super::channel::Message;
use super::child::Exit;
use crate::settings::{Flag, ScriptLayer, SettingsLayer};

/// A scene for `--scene`: `built-in:NAME` or a file, made absolute here since the title runs elsewhere.
pub fn parse(text: &str) -> Result<Text<Scenes>, String> {
    use serde::de::IntoDeserializer;
    let scene = Text::<Scenes>::deserialize(IntoDeserializer::<serde::de::value::Error>::into_deserializer(text))
        .map_err(|error| error.to_string())?;
    let scene = match scene {
        Text::File(file) => {
            let file = std::path::absolute(&*file).map_err(|error| format!("{text}: {error}"))?;
            if !file.is_file() {
                return Err(format!("{}: no such file", file.display()));
            }
            Text::File(pengvin_core::paths::Place::new(file))
        }
        built_in => built_in,
    };
    pengvin_loader::route::scene::validate(&scene)?;
    Ok(scene)
}

/// The title takes itself from its menu into the world, runs the scene, and closes when it ends.
pub fn flag(scene: &Text<Scenes>) -> Flag {
    let mut layer = SettingsLayer::default();
    layer.display.hud = Some(false);
    layer.dev.keys.menu = Some(Some(
        KeyScript::parse(ENTER_AT_THE_MENU).expect("the keys a scene presses at the menu"),
    ));
    layer.dev.script = ScriptLayer {
        route: Some(Some(Route::Scene(scene.clone()))),
        exit_at_end: Some(true),
        ..ScriptLayer::default()
    };
    Flag { name: format!("--scene {scene}"), layer }
}

/// The shots a run wrote, by name.
fn shots(folder: &Path) -> Vec<PathBuf> {
    let mut shots: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|entries| {
            entries
                .filter_map(|entry| Some(entry.ok()?.path()))
                .filter(|path| path.extension().is_some_and(|e| e == "png"))
                .collect()
        })
        .unwrap_or_default();
    shots.sort();
    shots
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Scened {
    pub scene: String,
    #[serde(flatten)]
    pub verdict: Verdict,
    pub shots: Vec<PathBuf>,
}

impl Scened {
    pub fn new(scene: &Text<Scenes>, said: &[Message], folder: &Path) -> Self {
        Self {
            scene: scene.to_string(),
            verdict: Verdict::heard(said),
            shots: shots(folder),
        }
    }

    pub fn exit(&self, title: Exit) -> ExitCode {
        self.verdict.exit(title)
    }
}

impl fmt::Display for Scened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "scene {}: {}", self.scene, self.verdict)?;
        for shot in &self.shots {
            write!(f, "\n  shot {}", shot.display())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scene_names_a_built_in_or_an_existing_file_made_absolute() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("dock.txt");
        std::fs::write(&file, "shot a\n").unwrap();
        assert_eq!(parse("built-in:downtown").unwrap(), Text::BuiltIn(Scenes::Downtown));
        assert_eq!(parse(file.to_str().unwrap()).unwrap(), Text::File(pengvin_core::paths::Place::new(&file)));
        for refused in ["built-in:nowhere", folder.path().join("missing.txt").to_str().unwrap()] {
            assert!(parse(refused).is_err(), "{refused}");
        }
        std::fs::write(&file, "shot a\nshot a\n").unwrap();
        assert!(parse(file.to_str().unwrap()).is_err());
    }

    #[test]
    fn a_scene_run_lists_only_its_pictures_and_fails_unless_the_scene_ended() {
        let folder = tempfile::tempdir().unwrap();
        for name in ["b.png", "a.png", "notes.txt"] {
            std::fs::write(folder.path().join(name), b"").unwrap();
        }
        let scene = Text::BuiltIn(Scenes::Downtown);
        let done = Scened::new(&scene, &[Message::RouteDone], folder.path());
        assert_eq!(done.shots, [folder.path().join("a.png"), folder.path().join("b.png")]);
        assert_eq!(done.exit(Exit::Code(0)), ExitCode::SUCCESS);
        let cases = [
            ("lost", vec![Message::RouteLost { why: "shot a: disk full".into() }]),
            ("closed first", vec![]),
        ];
        for (name, said) in cases {
            let scened = Scened::new(&scene, &said, folder.path());
            assert_ne!(scened.exit(Exit::Code(0)), ExitCode::SUCCESS, "case {name}");
        }
    }
}
