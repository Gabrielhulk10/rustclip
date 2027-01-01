//! Decides whether a window is a game. No Windows calls, so the rules are tested on any system.
//!
//! Adapted from Rewind (`src/game_detector.rs`), GPL-3.0-only. Differences: programs are compared by file name and
//! not by looking for a word in the title, and the folder of the big stores counts as a clue.
#![cfg_attr(not(windows), allow(dead_code))]

use clip_lang::t;

/// What Windows tells about a window.
#[derive(Debug, Clone, Default)]
pub struct Window {
    /// Full path of the program; empty if Windows does not say.
    pub path: String,
    pub class: String,
    pub title: String,
    /// Covers its whole monitor and has no title bar.
    pub fullscreen: bool,
    pub width: i32,
    pub height: i32,
}

/// Programs chosen by the person, as `game.exe` or as a full path.
#[derive(Debug, Clone, Default)]
pub struct Lists {
    pub games: Vec<String>,
    pub ignored: Vec<String>,
}

impl Lists {
    pub fn ignores(&self, path: &str) -> bool {
        listed(&self.ignored, path)
    }
}

/// Compares file names only, because the person may move or update the game.
fn listed(list: &[String], path: &str) -> bool {
    let exe = file_name(path).to_lowercase();
    !exe.is_empty()
        && list
            .iter()
            .any(|e| file_name(e.trim()).to_lowercase() == exe)
}

/// File name (or its beginning, with `*`) and the name to show.
const KNOWN: &[(&str, &str)] = &[
    ("valorant-win64-shipping.exe", "VALORANT"),
    ("cs2.exe", "Counter-Strike 2"),
    ("league of legends.exe", "League of Legends"),
    ("fortniteclient-win64-shipping*", "Fortnite"),
    ("r5apex*", "Apex Legends"),
    ("rocketleague.exe", "Rocket League"),
    ("overwatch.exe", "Overwatch 2"),
    ("robloxplayerbeta.exe", "Roblox"),
    ("robloxplayer.exe", "Roblox"),
    ("minecraft.windows.exe", "Minecraft"),
    ("fivem*", "FiveM"),
    ("gta5*", "GTA V"),
    ("eldenring.exe", "Elden Ring"),
    ("cyberpunk2077.exe", "Cyberpunk 2077"),
    ("genshinimpact.exe", "Genshin Impact"),
];

/// Never games, even in full screen or inside a store's folder.
const NOT_GAMES: &[&str] = &[
    // Windows
    "explorer.exe",
    "applicationframehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "lockapp.exe",
    "logonui.exe",
    "systemsettings.exe",
    "taskmgr.exe",
    "gamebar.exe",
    "windowsterminal.exe",
    "mstsc.exe",
    "photos.exe",
    "microsoft.media.player.exe",
    // Browsers
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "opera.exe",
    "brave.exe",
    "vivaldi.exe",
    "zen.exe",
    // Video, music, work
    "vlc.exe",
    "mpc-hc64.exe",
    "mpc-be64.exe",
    "mpv.exe",
    "potplayermini64.exe",
    "spotify.exe",
    "powerpnt.exe",
    "obs64.exe",
    "discord.exe",
    "code.exe",
    "blender.exe",
    "unity.exe",
    "unrealeditor.exe",
    // Stores and launchers
    "steam.exe",
    "steamwebhelper.exe",
    "epicgameslauncher.exe",
    "riotclientservices.exe",
    "riotclientux.exe",
    "riot client.exe",
    "leagueclient.exe",
    "leagueclientux.exe",
    "battle.net.exe",
    "eadesktop.exe",
    "upc.exe",
    "ubisoftconnect.exe",
    "galaxyclient.exe",
    "robloxstudiobeta.exe",
    "minecraftlauncher.exe",
    "unitycrashhandler64.exe",
    "crashreportclient.exe",
    // Always on, but not a game
    "wallpaper32.exe",
    "wallpaper64.exe",
];

const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "ForegroundStaging",
    "XamlExplorerHostIslandWindow",
];

const ENGINE_CLASSES: &[&str] = &[
    "UnrealWindow",
    "UnityWndClass",
    "RiotWindowClass",
    "Valve001",
    "SDL_app",
    "CryENGINE",
    "LWJGL",
    "grcWindow",
];

const STORE_FOLDERS: &[&str] = &[
    "\\steamapps\\common\\",
    "\\epic games\\",
    "\\riot games\\",
    "\\xboxgames\\",
    "\\gog galaxy\\games\\",
    "\\gog games\\",
    "\\ubisoft game launcher\\games\\",
    "\\ea games\\",
];

/// Splash screens and launchers are smaller than this.
const MIN_SIZE: (i32, i32) = (640, 400);

/// The name to show, or `None` if it is not a game.
pub fn classify(w: &Window, lists: &Lists) -> Option<String> {
    let exe = file_name(&w.path).to_lowercase();
    if SHELL_CLASSES.contains(&w.class.as_str()) || lists.ignores(&w.path) {
        return None;
    }
    if listed(&lists.games, &w.path) {
        return Some(display_name(w));
    }
    let small = w.width < MIN_SIZE.0 || w.height < MIN_SIZE.1;
    if small || NOT_GAMES.contains(&exe.as_str()) {
        return None;
    }
    if let Some(name) = known(&exe) {
        return Some(name.to_owned());
    }
    if minecraft_java(&exe, w) {
        return Some("Minecraft".to_owned());
    }
    let path = w.path.to_lowercase();
    let store = STORE_FOLDERS.iter().any(|f| path.contains(f));
    // Store apps share one frame, and films and photos fill the screen as games do.
    if w.class == "ApplicationFrameWindow" {
        return store.then(|| display_name(w));
    }
    let engine = ENGINE_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(&w.class));
    (store || engine || w.fullscreen).then(|| display_name(w))
}

fn known(exe: &str) -> Option<&'static str> {
    KNOWN
        .iter()
        .find(|(pattern, _)| match pattern.strip_suffix('*') {
            Some(start) => exe.starts_with(start),
            None => exe == *pattern,
        })
        .map(|(_, name)| *name)
}

/// The Java edition runs in the general Java program. Clients such as Lunar, Badlion or Feather put their own name in
/// the title, so the window tells: the game opens it with GLFW, or with LWJGL in the old versions, and ordinary Java
/// programs do not. A Java game from Steam does too, but its folder has its name.
fn minecraft_java(exe: &str, w: &Window) -> bool {
    matches!(exe, "javaw.exe" | "java.exe")
        && steam_folder(&w.path).is_none()
        && (matches!(w.class.as_str(), "GLFW30" | "LWJGL")
            || w.title.to_lowercase().starts_with("minecraft"))
}

/// Steam's folder first, because titles can hold a version, a server or a player's name.
fn display_name(w: &Window) -> String {
    let exe = file_name(&w.path);
    if let Some(name) = known(&exe.to_lowercase()) {
        return name.to_owned();
    }
    let candidates = [
        steam_folder(&w.path).unwrap_or_default(),
        w.title.as_str(),
        exe.rsplit_once('.').map_or(exe, |(stem, _)| stem),
    ];
    candidates
        .into_iter()
        .map(clean)
        .find(|n| !n.is_empty())
        .unwrap_or_else(|| t("Gioco").to_owned())
}

fn steam_folder(path: &str) -> Option<&str> {
    const MARK: &str = "\\steamapps\\common\\";
    // ASCII lowercase keeps every byte where it was, so the position is valid in `path` too.
    let start = path.to_ascii_lowercase().find(MARK)? + MARK.len();
    let (folder, _) = path[start..].split_once('\\')?;
    Some(folder)
}

fn clean(raw: &str) -> String {
    let name: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !matches!(c, '®' | '™' | '©'))
        .collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    name.chars().take(48).collect::<String>().trim().to_owned()
}

pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(path: &str, class: &str, title: &str) -> Window {
        Window {
            path: path.into(),
            class: class.into(),
            title: title.into(),
            fullscreen: false,
            width: 1920,
            height: 1080,
        }
    }

    fn name(w: &Window) -> Option<String> {
        classify(w, &Lists::default())
    }

    #[test]
    fn known_games_in_a_window() {
        let w = window(
            "C:\\Riot Games\\VALORANT\\live\\VALORANT-Win64-Shipping.exe",
            "VALORANTUnrealWindow",
            "VALORANT  ",
        );
        assert_eq!(name(&w).as_deref(), Some("VALORANT"));
        let w = window(
            "C:\\x\\FiveM_b3095_GTAProcess.exe",
            "grcWindow",
            "FiveM® by Cfx.re - Server di Anna",
        );
        assert_eq!(name(&w).as_deref(), Some("FiveM"));
    }

    #[test]
    fn minecraft_java_but_not_other_java_programs() {
        let java = "C:\\jre\\bin\\javaw.exe";
        assert_eq!(
            name(&window(java, "GLFW30", "Minecraft* 1.21.4 - Singleplayer")).as_deref(),
            Some("Minecraft")
        );
        assert_eq!(name(&window(java, "SunAwtFrame", "Contabilità")), None);
    }

    #[test]
    fn minecraft_clients_with_their_own_title() {
        // Maximised, with its title bar, on a real PC.
        let lunar = "C:\\Users\\x\\.lunarclient\\jre\\zulu\\bin\\javaw.exe";
        for (class, title) in [
            ("GLFW30", "Lunar Client 1.21.11 (v26.108)"),
            ("LWJGL", "Lunar Client 1.8.9 (v26.108)"),
            ("GLFW30", ""),
        ] {
            assert_eq!(
                name(&window(lunar, class, title)).as_deref(),
                Some("Minecraft"),
                "{title}"
            );
        }
        // The launcher is not the game.
        let launcher = window(
            "C:\\Users\\x\\AppData\\Local\\Programs\\lunarclient\\Lunar Client.exe",
            "Chrome_WidgetWin_1",
            "Lunar Client",
        );
        assert_eq!(name(&launcher), None);
        // Other programs use GLFW too, and other games use Java.
        assert_eq!(name(&window("C:\\x\\tool.exe", "GLFW30", "Tool")), None);
        let steam = "D:\\steamapps\\common\\SlayTheSpire\\jre\\bin\\javaw.exe";
        assert_eq!(
            name(&window(steam, "LWJGL", "Slay the Spire")).as_deref(),
            Some("SlayTheSpire")
        );
    }

    #[test]
    fn a_video_about_a_game_is_not_a_game() {
        let mut w = window(
            "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            "Chrome_WidgetWin_1",
            "Minecraft ma è difficile - YouTube",
        );
        w.fullscreen = true;
        assert_eq!(name(&w), None);
    }

    #[test]
    fn steam_games_take_the_name_of_the_folder() {
        let w = window(
            "D:\\SteamLibrary\\steamapps\\common\\Hollow Knight\\hk.exe",
            "Whatever",
            "hk v1.5",
        );
        assert_eq!(name(&w).as_deref(), Some("Hollow Knight"));
        let w = window("D:\\È\\SteamApps\\Common\\Pokémon È\\a.exe", "Whatever", "");
        assert_eq!(name(&w).as_deref(), Some("Pokémon È"));
        let w = window(
            "D:\\steamapps\\common\\wallpaper_engine\\wallpaper64.exe",
            "X",
            "Y",
        );
        assert_eq!(name(&w), None);
    }

    #[test]
    fn unknown_programs_only_in_full_screen() {
        let mut w = window("C:\\Giochi\\strano.exe", "MyClass", "Strano™  Gioco");
        assert_eq!(name(&w), None);
        w.fullscreen = true;
        assert_eq!(name(&w).as_deref(), Some("Strano Gioco"));
        w.title.clear();
        assert_eq!(name(&w).as_deref(), Some("strano"));
    }

    #[test]
    fn splash_screens_wait() {
        let mut w = window("C:\\g\\a.exe", "UnrealWindow", "A");
        (w.width, w.height) = (600, 300);
        assert_eq!(name(&w), None);
    }

    #[test]
    fn full_screen_films_in_store_apps() {
        let mut w = window(
            "C:\\Program Files\\WindowsApps\\Film\\film.exe",
            "ApplicationFrameWindow",
            "Film",
        );
        w.fullscreen = true;
        assert_eq!(name(&w), None);
        w.path = "C:\\XboxGames\\Forza\\Content\\forza.exe".into();
        assert!(name(&w).is_some());
    }

    #[test]
    fn the_persons_lists_win() {
        let lists = Lists {
            games: vec!["C:\\Apps\\Chrome.exe".into(), "emu.exe".into()],
            ignored: vec!["cs2.exe".into()],
        };
        let chrome = window("D:\\altro\\chrome.exe", "Chrome_WidgetWin_1", "Gioco web");
        assert_eq!(classify(&chrome, &lists).as_deref(), Some("Gioco web"));
        assert_eq!(
            classify(
                &window("C:\\cs2.exe", "SDL_app", "Counter-Strike 2"),
                &lists
            ),
            None
        );
        // Only the exact file name counts.
        assert_eq!(
            classify(&window("C:\\myemu.exe", "X", "emu.exe"), &lists),
            None
        );
    }

    #[test]
    fn a_program_without_a_path_is_never_in_the_lists() {
        let lists = Lists {
            games: vec!["".into(), "C:\\cartella\\".into()],
            ignored: vec![],
        };
        assert_eq!(classify(&window("", "X", "Y"), &lists), None);
    }
}
