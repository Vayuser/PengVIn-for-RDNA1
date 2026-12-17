use std::io::Write;
use std::path::{Path, PathBuf};

use pengvin_gui::Theme;
use serde::{Deserialize, Serialize};

use crate::install::Channel;
use crate::run::failure::{At, Failure};

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(default = "yes")]
    notify_updates: bool,
    #[serde(default)]
    update_channel: Channel,
    #[serde(default)]
    theme: String,
    #[serde(default)]
    profile: Option<String>,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            notify_updates: true,
            update_channel: Channel::Stable,
            theme: String::new(),
            profile: None,
        }
    }
}

fn yes() -> bool {
    true
}

pub fn file() -> PathBuf {
    pengvin_core::paths::config_home().join("gui.json")
}

/// The launcher's own choices, kept apart from config.toml: update notices and the theme.
pub struct Preferences {
    file: PathBuf,
    stored: Stored,
}

impl Preferences {
    pub fn load() -> Result<Self, Failure> {
        Self::load_from(file())
    }

    /// The defaults, saved to `file` on the first change.
    pub fn fresh(file: PathBuf) -> Self {
        Self {
            file,
            stored: Stored::default(),
        }
    }

    fn load_from(file: PathBuf) -> Result<Self, Failure> {
        let stored = read(&file)?;
        Ok(Self { file, stored })
    }

    pub fn profile(&self) -> Option<String> {
        self.stored.profile.clone()
    }

    pub fn set_profile(&mut self, profile: Option<String>) -> Result<(), Failure> {
        self.update(|stored| stored.profile = profile)
    }

    pub fn notify_updates(&self) -> bool {
        self.stored.notify_updates
    }

    pub fn update_channel(&self) -> Channel {
        self.stored.update_channel
    }

    pub fn set_update_channel(&mut self, channel: Channel) -> Result<(), Failure> {
        self.update(|stored| stored.update_channel = channel)
    }

    pub fn theme(&self) -> Theme {
        match self.stored.theme.as_str() {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::Original,
        }
    }

    pub fn set_notify_updates(&mut self, enabled: bool) -> Result<(), Failure> {
        self.update(|stored| stored.notify_updates = enabled)
    }

    pub fn set_theme(&mut self, theme: Theme) -> Result<(), Failure> {
        let name = match theme {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::Original => "original",
        };
        self.update(|stored| stored.theme = name.to_owned())
    }

    /// One change, made to what the file holds now rather than to what this window read before, so a change from
    /// another launcher window is kept. Windows take turns through a lock beside the file. This window takes the
    /// result only once it is written: a change that fails leaves nothing behind for a later save to write.
    fn update(&mut self, change: impl FnOnce(&mut Stored)) -> Result<(), Failure> {
        let folder = self.file.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder).at(folder.display())?;
        let lock_file = self.file.with_extension("json.lock");
        let lock = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_file)
            .at(lock_file.display())?;
        lock.lock().at(lock_file.display())?;
        let mut stored = read(&self.file)?;
        change(&mut stored);
        let mut temporary = tempfile::NamedTempFile::new_in(folder).at(folder.display())?;
        let text = serde_json::to_string_pretty(&stored).unwrap_or_default();
        writeln!(temporary, "{text}").at(self.file.display())?;
        temporary
            .persist(&self.file)
            .map_err(|error| error.error)
            .at(self.file.display())?;
        self.stored = stored;
        Ok(())
    }
}

/// What the file holds, or the defaults when there is no file yet.
fn read(file: &Path) -> Result<Stored, Failure> {
    match std::fs::read_to_string(file) {
        Ok(text) => serde_json::from_str::<Stored>(&text).map_err(|error| Failure::Config(format!("{}: {error}", file.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Stored::default()),
        Err(error) => Err(error).at(file.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_pref_round_trips_and_defaults_to_original() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("gui.json");

        let mut preferences = Preferences::load_from(file.clone()).unwrap();
        assert_eq!(preferences.theme(), Theme::Original, "no file");
        preferences.set_notify_updates(false).unwrap();
        preferences.set_theme(Theme::Light).unwrap();
        let reloaded = Preferences::load_from(file.clone()).unwrap();
        assert_eq!(reloaded.theme(), Theme::Light);
        assert!(
            !reloaded.notify_updates(),
            "saving the theme keeps the notice choice"
        );

        std::fs::write(&file, r#"{"notify_updates": false, "theme": "neon"}"#).unwrap();
        let unknown = Preferences::load_from(file).unwrap();
        assert_eq!(unknown.theme(), Theme::Original, "unknown value");
        assert!(!unknown.notify_updates());
    }

    #[test]
    fn a_change_that_fails_to_save_is_not_saved_by_a_later_one() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("gui.json");
        let mut preferences = Preferences::load_from(file.clone()).unwrap();
        preferences.set_theme(Theme::Light).unwrap();

        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let refused = preferences.set_notify_updates(false);
        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(refused.is_err(), "the folder takes no new file");
        assert!(preferences.notify_updates(), "the window keeps what is saved");

        preferences.set_theme(Theme::Dark).unwrap();
        let reloaded = Preferences::load_from(file).unwrap();
        assert_eq!(reloaded.theme(), Theme::Dark);
        assert!(reloaded.notify_updates(), "the refused change stays unsaved");
    }

    #[test]
    fn two_windows_keep_each_others_changes() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("gui.json");
        let mut first = Preferences::load_from(file.clone()).unwrap();
        let mut second = Preferences::load_from(file.clone()).unwrap();

        first.set_notify_updates(false).unwrap();
        second.set_theme(Theme::Dark).unwrap();

        let reloaded = Preferences::load_from(file).unwrap();
        assert!(!reloaded.notify_updates(), "the second window kept the first one's change");
        assert_eq!(reloaded.theme(), Theme::Dark);
        assert!(!second.notify_updates(), "the second window took what the file held");
    }
}
