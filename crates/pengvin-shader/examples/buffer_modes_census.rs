use std::collections::BTreeMap;
use std::path::PathBuf;

use pengvin_shader::harness::corpus::stages;
use pengvin_shader::spirv::buffer_modes_census;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dump = args.iter().find(|a| !a.starts_with("--")).map_or_else(|| PathBuf::from("local/pso-dump"), PathBuf::from);
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dump).expect("dump").flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    // stage -> (programs, accesses, OOB_SELECT known, stride known, both, raw view, programs with a raw view)
    let mut modes: BTreeMap<&'static str, [usize; 7]> = BTreeMap::new();
    for dir in &dirs {
        for st in stages(dir) {
            let m = modes.entry(st.label).or_default();
            m[0] += 1;
            if let Some(c) = buffer_modes_census(&st.code, st.options.wave64, st.options.vgprs) {
                for i in 0..5 {
                    m[i + 1] += c[i];
                }
                m[6] += usize::from(c[4] > 0);
            }
        }
    }
    println!("stage  programs  accesses  oob-known  stride-known  both  raw-view(oob3,stride0)  programs-with-raw-view");
    let mut t = [0usize; 7];
    for (k, m) in &modes {
        println!("{k:5} {:9} {:9} {:10} {:13} {:7} {:9} {:7}", m[0], m[1], m[2], m[3], m[4], m[5], m[6]);
        for i in 0..7 {
            t[i] += m[i];
        }
    }
    println!("all   {:9} {:9} {:10} {:13} {:7} {:9} {:7}", t[0], t[1], t[2], t[3], t[4], t[5], t[6]);
}
