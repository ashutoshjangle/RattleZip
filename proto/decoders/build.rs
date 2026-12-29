fn main() {
    // ISA-L 2.30, built into tools/isa-l-2.30/out: the README says how.
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    println!("cargo:rustc-link-search=native={root}/tools/isa-l-2.30/out/lib");
    println!("cargo:rustc-link-lib=static=isal");
}
