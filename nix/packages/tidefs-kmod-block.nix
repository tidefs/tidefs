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
  pname = "tidefs-block-kmod";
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
      # The canonical block export uses the shared graph and format decoder.
      || rel == "crates/tidefs-canonical-frame"
      || lib.hasPrefix "crates/tidefs-canonical-frame/" rel
      # The existing live pack driver includes its shared ioctl wire source.
      || rel == "crates/tidefs-linux-fsverity"
      || rel == "crates/tidefs-linux-fsverity/src"
      || rel == "crates/tidefs-linux-fsverity/src/pack_move_wire.rs"
      # The raw adapter vetoes both copies of the shared ordinary Pool label.
      || rel == "crates/tidefs-types-pool-label-core"
      || rel == "crates/tidefs-types-pool-label-core/src"
      || rel == "crates/tidefs-types-pool-label-core/src/pool_label_signature.rs"
      || rel == "crates/tidefs-types-pool-label-core/src/label_wire.rs"
      || rel == "crates/tidefs-local-object-store"
      || rel == "crates/tidefs-local-object-store/src"
      || rel == "crates/tidefs-local-object-store/src/store"
      || rel == "crates/tidefs-local-object-store/src/store/raw_member_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/store/raw_receipt_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/store/raw_span_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/store/raw_inventory_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/record_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/pool_keys_wire.rs"
      || rel == "crates/tidefs-local-object-store/src/placement_receipt_wire.rs"
      || rel == "crates/tidefs-placement-planner"
      || rel == "crates/tidefs-placement-planner/src"
      || rel == "crates/tidefs-placement-planner/src/replay_seal_wire.rs"
      || rel == "crates/tidefs-dataset-catalog"
      || rel == "crates/tidefs-dataset-catalog/src"
      || rel == "crates/tidefs-dataset-catalog/src/catalog_wire.rs"
      || rel == "crates/tidefs-pool-runtime"
      || rel == "crates/tidefs-pool-runtime/src"
      || rel == "crates/tidefs-pool-runtime/src/pool_root_wire.rs"
      || rel == "crates/tidefs-pool-runtime/src/snapshot_root_wire.rs"
      || rel == "crates/tidefs-pool-runtime/src/volume_keys_wire.rs"
      || rel == "crates/tidefs-pool-runtime/src/volume_root_wire.rs"
      || rel == "crates/tidefs-pool-runtime/src/volume_map_wire.rs"
      || rel == "crates/tidefs-block-kmod"
      || lib.hasPrefix "crates/tidefs-block-kmod/" rel;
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

    module_out="$TMPDIR/module-out/block-kmod"
    mkdir -p "$module_out"
    test -f "$TIDEFS_AVX2_INCLUDE/immintrin.h"

    make -j"''${NIX_BUILD_CORES:-8}" \
      -C "$src/crates/tidefs-block-kmod" \
      KDIR="${kernelSource}" \
      O="${kernelBuild}" \
      MO="$module_out" \
      LLVM=1 \
      KBUILD_CC="${clang}/bin/clang" \
      KBUILD_RUSTC="${rustToolchain}/bin/rustc" \
      KBUILD_BINDGEN="${bindgen}/bin/bindgen" \
      KBUILD_RUST_LIB_SRC="${rustToolchain}/lib/rustlib/src/rust/library" \
      KBUILD_RUSTC_BOOTSTRAP=1

    test -f "$module_out/tidefs_block_kmod.ko"

    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall

    python3 ${./remap-diagnostic-paths.py} \
      --path "$src" /usr/src/tidefs /crates/ \
      --path '${kernel.dev}' /usr/src/linux /lib/modules/${kernel.modDirVersion}/source/ \
      "$TMPDIR/module-out/block-kmod/tidefs_block_kmod.ko"
    install -Dm444 "$TMPDIR/module-out/block-kmod/tidefs_block_kmod.ko" \
      "$out/lib/modules/${kernel.modDirVersion}/extra/tidefs_block_kmod.ko"
    install -Dm444 "$TMPDIR/module-out/block-kmod/tidefs_block_kmod.ko" \
      "$out/tidefs_block_kmod.ko"
    ${pkgs.kmod}/bin/modinfo "$out/tidefs_block_kmod.ko" > "$out/tidefs_block_kmod.modinfo"

    runHook postInstall
  '';

  meta = {
    description = "TideFS block-volume kernel module built against the Nix the pinned stable Linux guest kernel";
    license = lib.licenses.gpl2Only;
    platforms = [ "x86_64-linux" ];
  };
}
