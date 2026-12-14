use std::collections::BTreeMap;

fn main() {
    let Some(game) = std::env::args_os().nth(1) else {
        eprintln!("usage: translation_outputs GAME_DIR");
        std::process::exit(2);
    };
    let started = std::time::Instant::now();
    let mut outputs: BTreeMap<[u8; 32], Option<blake3::Hash>> = BTreeMap::new();
    let mut requests = 0usize;
    let jobs = pengvin_gpu::d3d12x::precompile::translation_requests(game.as_ref(), false, |_, key, translate| {
        requests += 1;
        outputs.entry(key).or_insert_with(|| {
            let (_, words) = translate();
            (!words.is_empty()).then(|| {
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                blake3::hash(&bytes)
            })
        });
    });
    let jobs = match jobs {
        Ok(jobs) => jobs,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut refused = 0usize;
    for (key, spirv) in &outputs {
        match spirv {
            Some(h) => println!("{} {}", hex(key), h.to_hex()),
            None => {
                refused += 1;
                println!("{} -", hex(key));
            }
        }
    }
    eprintln!(
        "{jobs} jobs, {requests} stage requests, {} distinct keys, {refused} refused ({:.0} s)",
        outputs.len(),
        started.elapsed().as_secs_f64()
    );
}
