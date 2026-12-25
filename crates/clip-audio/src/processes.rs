//! Finds the programs that belong on the voice and music tracks.

/// One running process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub exe: String,
}

/// Programs such as Discord or a browser are many processes with one name. Windows captures a whole tree, so only the
/// top process of each is needed: capturing two of the same tree would double the sound.
pub fn tree_roots(processes: &[Process], apps: &[String]) -> Vec<u32> {
    let matches = |p: &Process| apps.iter().any(|app| same_program(&p.exe, app));
    let mut roots: Vec<u32> = processes
        .iter()
        .filter(|p| matches(p) && !has_matching_ancestor(processes, p, &matches))
        .map(|p| p.pid)
        .collect();
    roots.sort_unstable();
    roots
}

fn has_matching_ancestor(processes: &[Process], process: &Process, matches: &impl Fn(&Process) -> bool) -> bool {
    let mut parent = process.parent;
    // Windows reuses process numbers, so the chain of parents can contain a loop.
    for _ in 0..16 {
        match processes.iter().find(|p| p.pid == parent) {
            Some(p) if p.pid == process.pid || p.pid == 0 => return false,
            Some(p) if matches(p) => return true,
            Some(p) => parent = p.parent,
            None => return false,
        }
    }
    false
}

fn same_program(exe: &str, app: &str) -> bool {
    fn stem(name: &str) -> &str {
        let name = name.trim();
        match name.len().checked_sub(4) {
            Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".exe") => &name[..at],
            _ => name,
        }
    }
    !stem(app).is_empty() && stem(exe).to_lowercase() == stem(app).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32, exe: &str) -> Process {
        Process { pid, parent, exe: exe.into() }
    }

    fn apps(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn one_root_for_each_tree() {
        let all = [
            process(4, 0, "System"),
            process(10, 4, "explorer.exe"),
            process(20, 10, "Discord.exe"),
            process(21, 20, "Discord.exe"),
            process(22, 21, "helper.exe"),
            process(23, 22, "Discord.exe"),
            process(30, 10, "Spotify.exe"),
            process(40, 999, "discord.EXE"),
        ];
        assert_eq!(tree_roots(&all, &apps(&["discord"])), [20, 40]);
        assert_eq!(tree_roots(&all, &apps(&["Discord.exe", "spotify.exe"])), [20, 30, 40]);
        assert!(tree_roots(&all, &apps(&["", " ", ".exe"])).is_empty());
    }

    #[test]
    fn a_loop_of_parents_ends() {
        let all = [process(1, 2, "a.exe"), process(2, 1, "b.exe")];
        assert_eq!(tree_roots(&all, &apps(&["a"])), [1]);
    }

    #[test]
    fn names_with_accents_do_not_crash() {
        assert!(same_program("Però.exe", "PERÒ"));
        assert!(!same_program("è", "x.exe"));
    }
}
