use std::{fs, io, path::Path};

use eframe::egui::ThemePreference;

pub const THEMES: [(ThemePreference, &str); 3] = [
    (ThemePreference::System, "Sistema"),
    (ThemePreference::Light, "Claro"),
    (ThemePreference::Dark, "Escuro"),
];

pub fn load_theme(path: &Path) -> io::Result<ThemePreference> {
    match fs::read_to_string(path) {
        Ok(contents) => match contents.trim() {
            "system" => Ok(ThemePreference::System),
            "light" => Ok(ThemePreference::Light),
            "dark" => Ok(ThemePreference::Dark),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tema desconhecido",
            )),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ThemePreference::System),
        Err(error) => Err(error),
    }
}

pub fn save_theme(path: &Path, theme: ThemePreference) -> io::Result<()> {
    let value = match theme {
        ThemePreference::System => "system\n",
        ThemePreference::Light => "light\n",
        ThemePreference::Dark => "dark\n",
    };
    regulus_core::write_atomic(path, value.as_bytes(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_defaults_to_system_and_round_trips_each_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("theme");
        assert_eq!(load_theme(&path).unwrap(), ThemePreference::System);
        for (theme, _) in THEMES {
            save_theme(&path, theme).unwrap();
            assert_eq!(load_theme(&path).unwrap(), theme);
        }
    }
}
