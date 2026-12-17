use amice_build_support::LlvmProbe;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(LLVM_NOT_FOUND)");

    let probe = LlvmProbe::detect();
    println!("cargo:rustc-env=LLVM_VERSION_MAJOR={}", probe.version_tag());
    println!("cargo:rerun-if-env-changed={}", probe.env_prefix_var());

    if !probe.is_found() {
        println!("cargo:rustc-cfg=LLVM_NOT_FOUND");
        return;
    }

    let mut build = amice_build_support::cxx_build(&probe);
    build.file("cpp/ffi.cc");
    build.compile("amice-plugin-cpp");

    amice_build_support::emit_llvm_link(&probe);
    // When this crate itself is the test binary, GNU ld can discard the
    // earlier -lLLVM under --as-needed before it encounters Inkwell's rlib.
    // A trailing link argument is local to this crate, not its consumers.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-lLLVM");
    }

    println!("cargo:rerun-if-changed=cpp");
}
