// Compile the block reader against the casacore that rubbl_casatables bundles.
fn main() {
    cc::Build::new()
        .cpp(true)
        .flag_if_supported("-std=c++11")
        .flag_if_supported("-Wno-deprecated-declarations")
        // rubbl renames its casacore namespace so it can coexist with a system casacore.
        .define("casacore", "rubbl_casacore")
        .include(std::env::var_os("DEP_CASA_INCLUDE").expect("rubbl_casatables_impl exports its include dir"))
        .file("src/blockread.cc")
        .compile("rustyms_blockread");
    println!("cargo:rerun-if-changed=src/blockread.cc");
}
