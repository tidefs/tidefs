{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };
  outputs = { self, nixpkgs, rust-overlay }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; overlays = [ (import rust-overlay) ]; };
      kernel = pkgs.callPackage ./nix/packages/linux-stable-kernel.nix {
        llvmPackages = pkgs.llvmPackages_19;
        bindgen = pkgs.rust-bindgen;
        rustc = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      };
      zfs = opts: (pkgs.callPackage
         (nixpkgs + "/pkgs/os-specific/linux/zfs/generic.nix") opts {
           version = "2.4.5";
           kernelModuleAttribute = "zfs_2_4";
           kernelMinSupportedMajorMinor = "4.18";
           kernelMaxSupportedMajorMinor = "7.3";
           hash = "";
           tests = {};
         }).overrideAttrs (_: { src = ./zfs-2.4.5.tar.gz; });
    in {
      packages.${system} = {
        inherit kernel;
        modules = zfs { inherit kernel; configFile = "kernel"; kernelModuleMakeFlags = [ "LLVM=1" ]; };
        userspace = zfs { configFile = "user"; enablePython = false; };
      };
    };
}
