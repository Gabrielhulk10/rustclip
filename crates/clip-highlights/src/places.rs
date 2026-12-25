//! Where the games keep their files.

use std::path::{Path, PathBuf};

/// Folders of this PC. An empty path stands for one that is not there.
#[derive(Debug, Clone, Default)]
pub struct Places {
    /// The folder of Steam itself.
    pub steam: PathBuf,
    pub documents: PathBuf,
    pub program_data: PathBuf,
    /// `%APPDATA%`
    pub roaming: PathBuf,
    /// `%LOCALAPPDATA%`
    pub local: PathBuf,
    pub home: PathBuf,
}

impl Places {
    pub fn of_this_pc() -> Self {
        let var = |name| std::env::var_os(name).map(PathBuf::from).unwrap_or_default();
        #[cfg(windows)]
        let (steam, documents) = (crate::win::steam_dir(), crate::win::documents_dir());
        #[cfg(not(windows))]
        let (steam, documents) = (None, None);
        Self {
            steam: steam.unwrap_or_default(),
            documents: documents.unwrap_or_default(),
            program_data: var("ProgramData"),
            roaming: var("APPDATA"),
            local: var("LOCALAPPDATA"),
            home: var("USERPROFILE"),
        }
    }

    /// Folders of a Steam game, in any library on any disk. Normally none or one.
    pub fn steam_game(&self, folder: &str) -> Vec<PathBuf> {
        if self.steam.as_os_str().is_empty() {
            return Vec::new();
        }
        let mut libraries = vec![self.steam.clone()];
        let list = std::fs::read_to_string(self.steam.join("steamapps").join("libraryfolders.vdf")).unwrap_or_default();
        for library in vdf_values(&list, "path").map(PathBuf::from) {
            if !libraries.contains(&library) {
                libraries.push(library);
            }
        }
        let games = libraries.into_iter().map(|l| l.join("steamapps").join("common").join(folder));
        let mut found: Vec<PathBuf> = Vec::new();
        for game in games.filter_map(|g| g.canonicalize().ok()) {
            // Steam writes its own folder in the list too, often with other capitals.
            if !found.contains(&game) {
                found.push(game);
            }
        }
        found
    }

    /// Folders of every game of the Epic launcher.
    pub fn epic_games(&self) -> Vec<PathBuf> {
        #[derive(serde::Deserialize)]
        struct Item {
            #[serde(rename = "InstallLocation")]
            folder: PathBuf,
        }
        let manifests = self.program_data.join("Epic/EpicGamesLauncher/Data/Manifests");
        entries(&manifests)
            .filter(|p| p.extension().is_some_and(|e| e == "item"))
            .filter_map(|p| serde_json::from_slice::<Item>(&std::fs::read(p).ok()?).ok())
            .map(|i| i.folder)
            .collect()
    }

    pub fn rocket_league_documents(&self) -> PathBuf {
        self.documents.join("My Games/Rocket League/TAGame")
    }
}

pub fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    // An empty path would be the current folder.
    let dir = (!dir.as_os_str().is_empty()).then(|| std::fs::read_dir(dir).ok()).flatten();
    dir.into_iter().flatten().flatten().map(|e| e.path())
}

/// Values of one key in Valve's text format, which has one `"key" "value"` pair on each line.
fn vdf_values<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = String> + 'a {
    text.lines().filter_map(move |line| {
        let mut parts = line.split('"').skip(1).step_by(2);
        (parts.next()? == key).then(|| parts.next().map(|v| v.replace("\\\\", "\\")))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_libraries() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t\t\"label\"\t\t\"\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\Giochi\"\n\t}\n}";
        assert_eq!(vdf_values(text, "path").collect::<Vec<_>>(), ["C:\\Program Files (x86)\\Steam", "D:\\Giochi"]);
    }
}
