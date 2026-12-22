//! Compiles fortling's helper binaries (egress proxy and preview relay, static
//! Linux builds) into this binary when `FORTLING_HELPER_BINARIES` names a
//! directory holding `linux_<arch>/fortling-proxy` and
//! `linux_<arch>/fortling-relay` (scripts/build-helpers.sh makes it). Releases
//! set it; development builds leave it unset and build the helper image from
//! the source tree instead (D66).

use std::path::PathBuf;

const ARCHES: [&str; 2] = ["amd64", "arm64"];
const BINARIES: [&str; 2] = ["fortling-proxy", "fortling-relay"];

fn main() {
    println!("cargo:rerun-if-env-changed=FORTLING_HELPER_BINARIES");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let mut code = String::from("&[\n");
    if let Some(dir) = std::env::var_os("FORTLING_HELPER_BINARIES").filter(|d| !d.is_empty()) {
        let dir = PathBuf::from(dir)
            .canonicalize()
            .unwrap_or_else(|e| panic!("FORTLING_HELPER_BINARIES: {e}"));
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut found = 0;
        for arch in ARCHES {
            let sub = dir.join(format!("linux_{arch}"));
            if !sub.exists() {
                continue;
            }
            let mut paths = vec![];
            for bin in BINARIES {
                let p = sub.join(bin);
                assert!(
                    p.is_file(),
                    "FORTLING_HELPER_BINARIES: {} is missing",
                    p.display()
                );
                println!("cargo:rerun-if-changed={}", p.display());
                paths.push(p.to_str().expect("UTF-8 path").to_string());
            }
            code += &format!(
                "    Arch {{ arch: {arch:?}, proxy: include_bytes!({:?}), relay: include_bytes!({:?}) }},\n",
                paths[0], paths[1]
            );
            found += 1;
        }
        assert!(
            found > 0,
            "FORTLING_HELPER_BINARIES: {} has no linux_amd64/ or linux_arm64/",
            dir.display()
        );
    }
    code += "]\n";
    std::fs::write(out.join("helper_binaries.rs"), code).expect("writing helper_binaries.rs");
}
