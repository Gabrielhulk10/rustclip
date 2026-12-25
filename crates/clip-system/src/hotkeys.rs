//! Global keys through `RegisterHotKey`: Windows tells us about our combinations only, so the app never sees what
//! the person types.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

use clip_core::{Command, HotkeySource, Result};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};

use crate::keys::{self, Combo};
use crate::pump::INPUT;

pub fn hotkeys() -> Box<dyn HotkeySource> {
    Box::new(Hotkeys)
}

struct Hotkeys;

#[derive(Default)]
struct Bound {
    /// The hotkey's id is its position here.
    commands: Vec<Command>,
    on_press: Option<Rc<dyn Fn(Command)>>,
}

thread_local! {
    static BOUND: RefCell<Bound> = RefCell::default();
}

/// Combinations in use, for the labels in the tray menu and in the notification.
static LABELS: Mutex<Vec<(Command, String)>> = Mutex::new(Vec::new());

impl HotkeySource for Hotkeys {
    /// Replaces all earlier bindings.
    fn bind(
        &mut self,
        bindings: &[(String, Command)],
        on_press: Box<dyn Fn(Command) + Send>,
    ) -> Result<Vec<String>> {
        let bindings = bindings.to_vec();
        INPUT.call(move || {
            clear();
            let refused = register(&bindings);
            BOUND.with_borrow_mut(|b| b.on_press = Some(Rc::new(on_press)));
            refused
        })
    }

    fn unbind_all(&mut self) {
        let _ = INPUT.call(clear);
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        self.unbind_all();
    }
}

pub fn label(command: &Command) -> Option<String> {
    let labels = LABELS.lock().unwrap_or_else(|e| e.into_inner());
    labels
        .iter()
        .find(|(c, _)| c == command)
        .map(|(_, l)| l.clone())
}

fn clear() {
    let old = BOUND.take();
    for id in 0..old.commands.len() {
        unsafe {
            let _ = UnregisterHotKey(None, id as i32);
        }
    }
    LABELS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Returns the combinations that are not valid, are repeated, or belong to another program.
fn register(bindings: &[(String, Command)]) -> Vec<String> {
    let mut refused = Vec::new();
    let mut taken: Vec<(Combo, &Command)> = Vec::new();
    let mut labels = Vec::new();
    for (text, command) in bindings {
        match keys::parse(text) {
            Some(combo) if !taken.iter().any(|(c, _)| *c == combo) && add(combo, command) => {
                taken.push((combo, command));
                labels.push((command.clone(), text.clone()));
            }
            _ => refused.push(text.clone()),
        }
    }
    // Windows wants exactly the chosen keys, but Shift is often held down to run. Only a help: a refusal is fine.
    for (combo, command) in &taken {
        let running = Combo {
            mods: combo.mods | keys::SHIFT,
            ..*combo
        };
        if !taken.iter().any(|(c, _)| *c == running) {
            add(running, command);
        }
    }
    *LABELS.lock().unwrap_or_else(|e| e.into_inner()) = labels;
    refused
}

fn add(combo: Combo, command: &Command) -> bool {
    BOUND.with_borrow_mut(|b| {
        let id = b.commands.len() as i32;
        let mods = HOT_KEY_MODIFIERS(combo.mods) | MOD_NOREPEAT;
        let ok = unsafe { RegisterHotKey(None, id, mods, combo.vk) }.is_ok();
        if ok {
            b.commands.push(command.clone());
        }
        ok
    })
}

/// Called by the message loop.
pub fn pressed(id: usize) {
    // The callback runs after the borrow ends, because it may bind again.
    let hit = BOUND.with_borrow(|b| Some((b.commands.get(id)?.clone(), b.on_press.clone()?)));
    if let Some((command, on_press)) = hit {
        on_press(command);
    }
}
