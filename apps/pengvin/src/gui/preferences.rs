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
    /// The card Play last ran on, as `vendor:device` in hex.
    #[serde(default)]
    gpu: Option<String>,
    #[serde(default)]
    experiments_seen: bool,
    #[serde(default)]
    fluxer_dismissed: bool,
    /// Off until it has been tried: updates remove cargo's earlier builds of PengVIn's crates
    /// before building (`install.sh --clean-builds`). Set only by editing gui.json for now.
    #[serde(default)]
    clean_builds: bool,
    /// The graphics card warning last dismissed: a different one shows again.
    #[serde(default)]
    card_dismissed: Option<String>,
}

impl Default for Stored {
    fn default() -> Self {
        Self {
            notify_updates: true,
            update_channel: Channel::Stable,
            theme: String::new(),
            profile: None,
            gpu: None,
            experiments_seen: false,
            fluxer_dismissed: false,
            clean_builds: false,
            card_dismissed: None,
        }
    }
}

fn yes() -> bool {
    true
}

impl Stored {
    /// Unsupported choices from earlier builds load as the GitHub installer's supported defaults.
    fn downgrade_legacy(&mut self) {
        if self.update_channel == Channel::Unstable {
            self.update_channel = Channel::Stable;
        }
        self.clean_builds = false;
    }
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

    pub fn gpu(&self) -> Option<String> {
        self.stored.gpu.clone()
    }

    pub fn set_gpu(&mut self, gpu: String) -> Result<(), Failure> {
        self.update(|stored| stored.gpu = Some(gpu))
    }

    pub fn experiments_seen(&self) -> bool {
        self.stored.experiments_seen
    }

    pub fn mark_experiments_seen(&mut self) -> Result<(), Failure> {
        self.update(|stored| stored.experiments_seen = true)
    }

    pub fn fluxer_dismissed(&self) -> bool {
        self.stored.fluxer_dismissed
    }

    pub fn dismiss_fluxer(&mut self) -> Result<(), Failure> {
        self.update(|stored| stored.fluxer_dismissed = true)
    }

    pub fn clean_builds(&self) -> bool {
        self.stored.clean_builds
    }

    pub fn card_dismissed(&self) -> Option<&str> {
        self.stored.card_dismissed.as_deref()
    }

    pub fn dismiss_card(&mut self, warning: &str) -> Result<(), Failure> {
        self.update(|stored| stored.card_dismissed = Some(warning.to_owned()))
    }

    pub fn notify_updates(&self) -> bool {
        self.stored.notify_updates
    }

    pub fn update_channel(&self) -> Channel {
        self.stored.update_channel
    }

    pub fn set_update_channel(&mut self, channel: Channel) -> Result<(), Failure> {
        if channel == Channel::Unstable {
            return Err(Failure::Requirement(
                "Unstable updates are not supported by the GitHub installer. Use Stable.".into(),
            ));
        }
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
    let mut stored = match std::fs::read_to_string(file) {
        Ok(text) => serde_json::from_str::<Stored>(&text).map_err(|error| Failure::Config(format!("{}: {error}", file.display())))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Stored::default(),
        Err(error) => return Err(error).at(file.display()),
    };
    stored.downgrade_legacy();
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_unstable_channel_and_clean_builds_load_as_supported_defaults() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("gui.json");
        std::fs::write(&file, r#"{"update_channel": "unstable", "clean_builds": true, "theme": "dark"}"#).unwrap();
        let mut preferences = Preferences::load_from(file.clone()).unwrap();
        assert_eq!(preferences.update_channel(), Channel::Stable);
        assert!(!preferences.clean_builds());
        assert!(preferences.set_update_channel(Channel::Unstable).is_err());
        preferences.set_theme(Theme::Light).unwrap();
        let reloaded = Preferences::load_from(file).unwrap();
        assert_eq!(reloaded.update_channel(), Channel::Stable);
        assert!(!reloaded.clean_builds());
        assert_eq!(reloaded.theme(), Theme::Light);
    }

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

    #[test]
    fn fluxer_dismissal_defaults_false_for_legacy_file_and_persists() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("gui.json");
        std::fs::write(&file, r#"{"notify_updates": false, "theme": "dark"}"#).unwrap();

        let mut preferences = Preferences::load_from(file.clone()).unwrap();
        assert!(!preferences.fluxer_dismissed(), "absent field defaults to false");

        preferences.dismiss_fluxer().unwrap();
        assert!(preferences.fluxer_dismissed());

        let reloaded = Preferences::load_from(file).unwrap();
        assert!(reloaded.fluxer_dismissed());
        assert_eq!(reloaded.theme(), Theme::Dark, "dismissing Fluxer keeps other preferences");
        assert!(!reloaded.notify_updates());
    }

    #[test]
    fn card_dismissal_keeps_the_warning_dismissed_and_persists() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("gui.json");
        std::fs::write(&file, r#"{"theme": "dark"}"#).unwrap();

        let mut preferences = Preferences::load_from(file.clone()).unwrap();
        assert_eq!(preferences.card_dismissed(), None, "absent field: nothing dismissed");

        preferences.dismiss_card("Resizable BAR is off").unwrap();
        preferences.dismiss_card("The card runs on PCIe x8 of x16").unwrap();

        let reloaded = Preferences::load_from(file).unwrap();
        assert_eq!(reloaded.card_dismissed(), Some("The card runs on PCIe x8 of x16"), "the last one dismissed replaces the first");
        assert_eq!(reloaded.theme(), Theme::Dark, "dismissing the card warning keeps other preferences");
    }
}
