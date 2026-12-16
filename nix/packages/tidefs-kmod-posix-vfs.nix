{
  pkgs,
  lib,
  linuxKernelStable,
  rustToolchain,
  bindgen,
}:

let
  kernel = linuxKernelStable;
  clang = kernel.stdenv.cc.cc;
  kernelSource = "${kernel.dev}/lib/modules/${kernel.modDirVersion}/source";
  kernelBuild = "${kernel.dev}/lib/modules/${kernel.modDirVersion}/build";
in
kernel.stdenv.mkDerivation rec {
  pname = "tidefs-posix-vfs-kmod";
  version = "0.1.0-${kernel.modDirVersion}";

  src = lib.cleanSourceWith {
    src = ../..;
    filter = path: type:
      let
        root = toString ../..;
        rel = lib.removePrefix (root + "/") (toString path);
      in
      rel == ""
      || rel == "kmod"
      || lib.hasPrefix "kmod/" rel
      || rel == "crates"
      # The canonical mount includes shared Rust modules (and their
      # generated .inc files) directly via #[path], outside the kmod crate.
      || rel == "crates/tidefs-canonical-frame"
      || lib.hasPrefix "crates/tidefs-canonical-frame/" rel
      || rel == "crates/tidefs-dataset-catalog"
      || rel == "crates/tidefs-dataset-catalog/src"
      || rel == "crates/tidefs-dataset-catalog/src/catalog_wire.rs"
      || rel == "crates/tidefs-local-filesystem"
      || rel == "crates/tidefs-local-filesystem/src"
      || rel == "crates/tidefs-local-filesystem/src/root_authentication_wire.rs"
      || rel == "crates/tidefs-local-filesystem/src/extent_map_group_wire.rs"
      || rel == "crates/tidefs-local-object-store"
      || rel == "crates/tidefs-local-object-store/src"
      || rel == "crates/tidefs-local-object-store/src/store"
      || rel == "crates/tidefs-local-object-store/src/placement_receipt_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/pool_keys_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/record_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/store/raw_inventory_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/store/raw_member_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/store/raw_receipt_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/store/raw_span_wire.rs"
      || rel == "crates/tidefs-placement-planner"
      || rel == "crates/tidefs-placement-planner/src"
      || rel == "crates/tidefs-placement-planner/src/replay_seal_wire.rs"
      || rel == "crates/tidefs-pool-runtime"
      || rel == "crates/tidefs-pool-runtime/src"
      || rel == "crates/tidefs-pool-runtime/src/pool_root_wire.rs"
      || rel == "crates/tidefs-pool-runtime/src/volume_keys_wire.rs"
      || rel == "crates/tidefs-types-pool-label-core"
      || rel == "crates/tidefs-types-pool-label-core/src"
      || rel == "crates/tidefs-types-pool-label-core/src/label_wire.rs"
      || rel == "crates/tidefs-types-pool-label-core/src/pool_label_signature.rs"
      || rel == "crates/tidefs-kmod-posix-vfs"
      || lib.hasPrefix "crates/tidefs-kmod-posix-vfs/" rel;
  };

  nativeBuildInputs = kernel.moduleBuildDependencies ++ [
    bindgen
    pkgs.kmod
    pkgs.python3
    pkgs.llvmPackages_19.lld
    pkgs.llvmPackages_19.llvm
    rustToolchain
  ];

  disallowedReferences = [ src kernel.dev ];

  # Nixpkgs splits Clang 19's builtin headers out of the compiler binary's
  # output. Use the same compiler's lib output, not host or libc headers.
  TIDEFS_AVX2_INCLUDE = "${lib.getLib clang}/lib/clang/${lib.versions.major clang.version}/include";

  dontConfigure = true;
  dontPatchELF = true;
  dontStrip = true;

  buildPhase = ''
    runHook preBuild

    module_out="$TMPDIR/module-out/posix-vfs"
    mkdir -p "$module_out"
    test -f "$TIDEFS_AVX2_INCLUDE/immintrin.h"

    make -j"''${NIX_BUILD_CORES:-8}" \
      -C "$src/crates/tidefs-kmod-posix-vfs" \
      KDIR="${kernelSource}" \
      O="${kernelBuild}" \
      MO="$module_out" \
      LLVM=1 \
      KBUILD_CC="${clang}/bin/clang" \
      KBUILD_RUSTC="${rustToolchain}/bin/rustc" \
      KBUILD_BINDGEN="${bindgen}/bin/bindgen" \
      KBUILD_RUST_LIB_SRC="${rustToolchain}/lib/rustlib/src/rust/library" \
      KBUILD_RUSTC_BOOTSTRAP=1

    test -f "$module_out/tidefs_posix_vfs.ko"
    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall

    python3 ${./remap-diagnostic-paths.py} \
      --path "$src" /usr/src/tidefs /crates/ \
      --path '${kernel.dev}' /usr/src/linux /lib/modules/${kernel.modDirVersion}/source/ \
      "$TMPDIR/module-out/posix-vfs/tidefs_posix_vfs.ko"
    install -Dm444 "$TMPDIR/module-out/posix-vfs/tidefs_posix_vfs.ko" \
      "$out/lib/modules/${kernel.modDirVersion}/extra/tidefs_posix_vfs.ko"
    install -Dm444 "$TMPDIR/module-out/posix-vfs/tidefs_posix_vfs.ko" \
      "$out/tidefs_posix_vfs.ko"
    ${pkgs.kmod}/bin/modinfo "$out/tidefs_posix_vfs.ko" > "$out/tidefs_posix_vfs.modinfo"

    runHook postInstall
  '';

  meta = {
    description = "TideFS POSIX VFS kernel module built against the Nix the pinned stable Linux guest kernel";
    license = lib.licenses.gpl2Only;
    platforms = [ "x86_64-linux" ];
  };
}
