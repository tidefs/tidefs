// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
fn main() {
    println!("cargo:rerun-if-changed=src/provider.c");
    if std::env::var_os("CARGO_FEATURE_VERBS").is_some() {
        let lib = match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
            Ok("linux") => "ibverbs",
            Ok("macos") => "rdma",
            _ => panic!("no native verbs binding for target"),
        };
        cc::Build::new()
            .file("src/provider.c")
            .flag("-std=c11")
            .warnings_into_errors(true)
            .compile("tidefs_stage_verbs");
        println!("cargo:rustc-link-lib={lib}");
    }
}
