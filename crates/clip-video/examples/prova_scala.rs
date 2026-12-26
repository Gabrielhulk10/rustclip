//! Finds out how the graphics card shrinks the picture. It uses a picture of its own, captures nothing, takes a few
//! seconds and only prints. The messages are in Italian, for the person who runs it.

#[cfg(not(windows))]
fn main() {
    eprintln!("Questa prova funziona solo su Windows.");
}

#[cfg(windows)]
fn main() {
    use clip_video::scaling::{difference, shrink, squares, FILTERS};
    println!("Differenza media dai metodi noti, in toni di grigio. Il numero piu' basso dice quale si usa.");
    for (from, to) in [((3440, 1440), (2580, 1080)), ((3440, 1368), (2580, 1026)), ((3440, 1440), (3440, 1440))] {
        let source = squares(from);
        let line = match clip_video::shrink_on_gpu(&source, to) {
            Ok(made) => {
                let all = FILTERS.map(|f| format!("{f:?} {:.2}", difference(&made, &shrink(&source, to, f))));
                all.join(", ")
            }
            Err(e) => format!("errore: {e}"),
        };
        println!("{}x{} -> {}x{}: {line}", from.0, from.1, to.0, to.1);
    }
}
