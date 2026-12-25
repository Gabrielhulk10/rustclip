//! Misura la memoria di ogni pezzo dell'audio, uno alla volta.
//!
//! Senza argomenti accende solo i codificatori, con un tono generato: non apre nessun dispositivo e non registra
//! niente. Con `--dispositivi` apre anche l'audio del PC, un programma e il microfono per circa un secondo ciascuno;
//! quello che sentono viene buttato subito, ma Windows mostra il microfono in uso.
//!
//! Scrive `misura-memoria.txt` accanto al programma, oppure `misura-memoria-dispositivi.txt`.

#[cfg(not(windows))]
fn main() {
    eprintln!("Questo programma funziona solo su Windows.");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let devices = std::env::args().any(|a| a == "--dispositivi");
    let name = if devices { "misura-memoria-dispositivi.txt" } else { "misura-memoria.txt" };
    let mut report = misura::Report::default();
    let result = clip_audio::memory_steps(devices, &mut |step| report.add(step));
    let mut text = report.text();
    if let Err(e) = &result {
        text.push_str(&format!("\nFERMATA: {e}\n"));
    }
    println!("{text}");
    std::fs::write(std::env::current_exe()?.with_file_name(name), text)?;
    Ok(result?)
}

#[cfg(windows)]
mod misura {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::fmt::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::Memory::{
        VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE, MEM_PRIVATE, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_READWRITE, PAGE_WRITECOPY,
    };
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;

    /// Counts what our own code asks for. The rest belongs to Windows.
    struct Counting;

    static OURS: AtomicUsize = AtomicUsize::new(0);

    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    // SAFETY: passes every request on unchanged.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            OURS.fetch_add(layout.size(), Ordering::Relaxed);
            System.alloc(layout)
        }

        unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
            OURS.fetch_sub(layout.size(), Ordering::Relaxed);
            System.dealloc(p, layout)
        }
    }

    #[derive(Default)]
    pub struct Report {
        lines: Vec<(String, Sample)>,
    }

    #[derive(Default)]
    struct Sample {
        /// What the goal is measured on.
        private: usize,
        working_set: usize,
        ours: usize,
        /// Committed memory that is not a file: heaps, stacks and blocks asked for directly.
        regions: usize,
        /// Largest private blocks.
        largest: Vec<usize>,
        /// Writable data of each library.
        libraries: BTreeMap<String, usize>,
    }

    impl Report {
        pub fn add(&mut self, step: &str) {
            // Windows finishes some of its work on other threads.
            std::thread::sleep(std::time::Duration::from_millis(500));
            self.lines.push((step.to_owned(), sample()));
        }

        pub fn text(&self) -> String {
            let mut out = String::from("MB: privata = obiettivo; nostra = chiesta dal nostro codice\n\n");
            let _ = writeln!(
                out,
                "{:<24}{:>9}{:>9}{:>9}{:>9}{:>9}{:>9}",
                "passo", "privata", "aumento", "nostra", "blocchi", "librerie", "w. set"
            );
            let mut before: Option<&Sample> = None;
            for (step, s) in &self.lines {
                let more = s.private as f64 - before.map_or(s.private, |b| b.private) as f64;
                let _ = writeln!(
                    out,
                    "{step:<24}{:>9.2}{:>+9.2}{:>9.2}{:>9.2}{:>9.2}{:>9.2}",
                    mb(s.private),
                    more / 1e6,
                    mb(s.ours),
                    mb(s.regions),
                    mb(s.libraries.values().sum()),
                    mb(s.working_set),
                );
                before = Some(s);
            }
            let mut known = &BTreeMap::new();
            for (step, s) in &self.lines {
                let _ = write!(out, "\n[{step}] blocchi più grandi:");
                for size in &s.largest {
                    let _ = write!(out, " {:.2}", mb(*size));
                }
                let _ = write!(out, "\n  librerie nuove (dati scrivibili in kB):");
                for (name, size) in s.libraries.iter().filter(|(name, _)| !known.contains_key(*name)) {
                    let _ = write!(out, " {name} {}", size / 1000);
                }
                known = &s.libraries;
                out.push('\n');
            }
            out
        }
    }

    fn mb(bytes: usize) -> f64 {
        bytes as f64 / 1e6
    }

    fn sample() -> Sample {
        let mut s = Sample { ours: OURS.load(Ordering::Relaxed), ..Default::default() };
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let mut address = 0_usize;
        let mut blocks: BTreeMap<usize, usize> = BTreeMap::new();
        // SAFETY: the structures outlive the calls, and `VirtualQuery` only describes addresses.
        unsafe {
            let size = size_of_val(&counters) as u32;
            let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size);
            let mut info = MEMORY_BASIC_INFORMATION::default();
            while VirtualQuery(Some(address as *const c_void), &mut info, size_of_val(&info)) != 0 {
                if info.State == MEM_COMMIT {
                    let base = info.AllocationBase as usize;
                    let writable = PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
                    if info.Type == MEM_PRIVATE {
                        *blocks.entry(base).or_default() += info.RegionSize;
                    } else if info.Type == MEM_IMAGE {
                        let size = if info.Protect.0 & writable.0 != 0 { info.RegionSize } else { 0 };
                        *s.libraries.entry(library(base)).or_default() += size;
                    }
                }
                address = info.BaseAddress as usize + info.RegionSize;
            }
        }
        s.private = counters.PagefileUsage;
        s.working_set = counters.WorkingSetSize;
        s.regions = blocks.values().sum();
        s.largest = blocks.into_values().collect();
        s.largest.sort_unstable_by(|a, b| b.cmp(a));
        s.largest.truncate(8);
        s
    }

    /// Name of the library loaded at this address.
    fn library(base: usize) -> String {
        let mut path = [0_u16; 512];
        // SAFETY: Windows checks the handle and writes at most the length of the buffer.
        let len = unsafe { GetModuleFileNameW(HMODULE(base as *mut c_void), &mut path) } as usize;
        let path = String::from_utf16_lossy(&path[..len]);
        path.rsplit('\\').next().unwrap_or_default().to_lowercase()
    }
}
