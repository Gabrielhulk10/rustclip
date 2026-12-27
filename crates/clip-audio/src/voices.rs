//! Decides how the voices of a chat program reach the mix, so that they are there once, at the chosen volume.
//!
//! If the program plays on the default output, its voices are already in the sound we copy from there. If it plays on
//! another one, as programs that split the sound arrange, they are missing. Copying every output is not the answer:
//! those same programs play everything a second time on the headset.

use std::collections::HashSet;

use crate::processes::Process;

/// Who is playing where at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Playing {
    /// The chat program plays on the default output.
    pub voices_on_default: bool,
    pub voices_elsewhere: bool,
    /// Any other program plays on an output that is not the default.
    pub others_elsewhere: bool,
}

/// What the mix takes besides the microphone and the voices added apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rest {
    /// The default output.
    Output,
    /// Every program on every output, without the chat program.
    AllButVoices,
    /// Only the game. When the voices cannot be taken out of the rest.
    Game,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recipe {
    pub rest: Rest,
    /// The voices are added from their own capture.
    pub add_voices: bool,
}

/// `volume` is from 0 to 100. `can_exclude` is false once Windows has refused, or with more than one chat program.
pub fn recipe(volume: u8, playing: Playing, can_exclude: bool, has_game: bool) -> Recipe {
    let Playing { voices_on_default, voices_elsewhere, others_elsewhere } = playing;
    let output = |add_voices| Recipe { rest: Rest::Output, add_voices };
    // At full volume the voices of the default output are right as they are.
    if volume >= 100 && !(voices_on_default && voices_elsewhere) {
        return output(voices_elsewhere);
    }
    // Another program that plays elsewhere may be repeating what it took from the default output.
    if can_exclude && !others_elsewhere {
        return Recipe { rest: Rest::AllButVoices, add_voices: volume > 0 };
    }
    if !voices_on_default {
        return output(voices_elsewhere && volume > 0);
    }
    if volume < 100 && has_game {
        return Recipe { rest: Rest::Game, add_voices: volume > 0 };
    }
    output(false)
}

/// A program that is playing on an output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sound {
    pub on_default: bool,
    pub pid: u32,
    /// Id of the output.
    pub output: String,
}

fn tree(processes: &[Process], roots: &[u32]) -> HashSet<u32> {
    let mut tree: HashSet<u32> = roots.iter().copied().collect();
    loop {
        let children = processes.iter().filter(|p| tree.contains(&p.parent) && !tree.contains(&p.pid));
        let children: Vec<u32> = children.map(|p| p.pid).collect();
        if children.is_empty() {
            break;
        }
        tree.extend(children);
    }
    tree
}

/// The output where the chat program plays. The default one comes last, because other programs are heard there too.
pub fn output_of(processes: &[Process], roots: &[u32], sounds: &[Sound]) -> Option<String> {
    let tree = tree(processes, roots);
    let own = sounds.iter().filter(|s| tree.contains(&s.pid));
    own.min_by_key(|s| s.on_default).map(|s| s.output.clone())
}

/// Sorts the sounds being played.
pub fn playing(processes: &[Process], roots: &[u32], sounds: &[Sound]) -> Playing {
    let tree = tree(processes, roots);
    let any =
        |default: bool, voice: bool| sounds.iter().any(|s| s.on_default == default && tree.contains(&s.pid) == voice);
    Playing {
        voices_on_default: any(true, true),
        voices_elsewhere: any(false, true),
        others_elsewhere: any(false, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOWHERE: Playing = Playing { voices_on_default: false, voices_elsewhere: false, others_elsewhere: false };
    const DEFAULT: Playing = Playing { voices_on_default: true, ..NOWHERE };
    /// Discord on its own virtual output, and the program that plays everything again on the headset.
    const SPLIT: Playing = Playing { voices_elsewhere: true, others_elsewhere: true, ..NOWHERE };

    #[test]
    fn voices_on_another_output_are_added() {
        for volume in [100, 40] {
            assert_eq!(recipe(volume, SPLIT, true, true), Recipe { rest: Rest::Output, add_voices: true });
        }
        assert_eq!(recipe(0, SPLIT, true, true), Recipe { rest: Rest::Output, add_voices: false });
    }

    #[test]
    fn voices_on_the_default_output_are_not_added_again() {
        assert_eq!(recipe(100, DEFAULT, true, true), Recipe { rest: Rest::Output, add_voices: false });
        assert_eq!(recipe(0, DEFAULT, true, true), Recipe { rest: Rest::AllButVoices, add_voices: false });
        assert_eq!(recipe(40, DEFAULT, true, true), Recipe { rest: Rest::AllButVoices, add_voices: true });
        assert_eq!(recipe(0, DEFAULT, false, true), Recipe { rest: Rest::Game, add_voices: false });
    }

    /// Every case, by counting how loud a voice is in the end.
    #[test]
    fn a_voice_is_never_there_twice_nor_when_switched_off() {
        for case in 0..64_usize {
            let bit = |n: usize| (case >> n) & 1 == 1;
            let playing = Playing { voices_on_default: bit(0), voices_elsewhere: bit(1), others_elsewhere: bit(2) };
            let (can_exclude, volume) = (bit(3), [0, 40, 100, 100][case >> 4]);
            let Recipe { rest, add_voices } = recipe(volume, playing, can_exclude, true);
            let heard_there = rest == Rest::Output && playing.voices_on_default;
            assert!(!(heard_there && add_voices), "{playing:?}");
            assert!(volume == 100 || !heard_there, "{playing:?} {volume}");
            assert!(volume > 0 || !add_voices);
            // What is played again elsewhere must not come along.
            assert!(rest != Rest::AllButVoices || !playing.others_elsewhere);
        }
    }

    fn sound(on_default: bool, pid: u32) -> Sound {
        Sound { on_default, pid, output: if on_default { "default" } else { "other" }.into() }
    }

    #[test]
    fn the_output_of_the_voices_is_the_one_with_fewer_other_sounds() {
        let all = [Process { pid: 11, parent: 10, exe: String::new() }];
        let output = |sounds: &[Sound]| output_of(&all, &[10], sounds);
        assert_eq!(output(&[sound(true, 11), sound(false, 11)]).as_deref(), Some("other"));
        assert_eq!(output(&[sound(false, 20), sound(true, 10)]).as_deref(), Some("default"));
        assert_eq!(output(&[sound(false, 20)]), None);
    }

    #[test]
    fn the_whole_tree_of_the_program_counts() {
        let process = |pid, parent| Process { pid, parent, exe: String::new() };
        // 30 and 31 are each other's parent: Windows reuses the numbers.
        let all = [process(12, 11), process(11, 10), process(10, 1), process(20, 1), process(30, 31), process(31, 30)];
        let playing = |sounds: &[Sound]| playing(&all, &[10], sounds);
        let (split, together) = ([sound(false, 12), sound(true, 20)], [sound(true, 10), sound(false, 20)]);
        assert_eq!(playing(&split), Playing { voices_elsewhere: true, ..NOWHERE });
        assert_eq!(playing(&together), Playing { others_elsewhere: true, ..DEFAULT });
    }
}
