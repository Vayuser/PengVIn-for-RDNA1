use std::collections::BTreeSet;

fn main() {
    let Some(game) = std::env::args_os().nth(1) else {
        eprintln!("usage: translation_keys GAME_DIR");
        std::process::exit(2);
    };
    let mut keys = BTreeSet::new();
    let mut requests = 0usize;
    let jobs = pengvin_gpu::d3d12x::precompile::translation_requests(game.as_ref(), false, |_, key, _| {
        requests += 1;
        keys.insert(key);
    });
    match jobs {
        Ok(jobs) => {
            for key in &keys {
                println!("{}", key.iter().map(|b| format!("{b:02x}")).collect::<String>());
            }
            eprintln!("{jobs} jobs, {requests} stage requests, {} distinct keys", keys.len());
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
