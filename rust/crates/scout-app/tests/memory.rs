//! Alone in its process: it measures that, and the settings are the process's.
#![cfg(target_env = "gnu")]

use std::sync::mpsc::channel;

/// Memory of the process that no file backs, in MiB.
fn anonymous() -> u64 {
    let rollup = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
    let line = rollup.lines().find(|line| line.starts_with("Anonymous:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() / 1024
}

/// Folders and pictures as scout handles them: made by short-lived threads, freed by this one, with something
/// small and lasting in between.
fn browse(kept: &mut Vec<Vec<u8>>) {
    for round in 1..=8 {
        let (made, received) = channel();
        let workers: Vec<_> = (0..4)
            .map(|worker| {
                let made = made.clone();
                std::thread::spawn(move || {
                    let names: Vec<Vec<u8>> = (0..25_000).map(|i| vec![1; 40 + i % 60]).collect();
                    let picture = vec![1_u8; (2 + round * 2 + worker) << 20];
                    made.send((names, vec![1; 100], picture)).unwrap();
                })
            })
            .collect();
        drop(made);
        let all: Vec<_> = received.iter().collect();
        workers.into_iter().for_each(|worker| worker.join().unwrap());
        kept.extend(all.into_iter().map(|(_, small, _)| small));
    }
}

#[test]
fn freed_memory_goes_back_to_the_system() {
    scout_app::memory::configure();
    let before = anonymous();
    let mut kept = Vec::new();
    browse(&mut kept);
    scout_app::memory::give_back();
    let after = anonymous();
    assert!(after < before + 6, "{before} MiB became {after} MiB");
    let settings = std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("MALLOC_"));
    assert_eq!(settings.count(), 0, "programs would inherit them");
}
