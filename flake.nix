{
  # harness-host: the session host shared by the harnesses. A standalone Cargo workspace (crates/): `nix develop` gives
  # its toolchain and tools, `nix flake check` is its gate: fmt, clippy (pedantic, -D warnings), doc, tests, ast-grep
  # rules, taplo, cargo-deny and the names check.
  description = "harness-host: durable, multi-client agent sessions shared by the harnesses";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # the RustSec advisory database for `checks.deny` (offline in the sandbox); `nix flake update advisory-db`
    advisory-db = {
      url = "github:rustsec/advisory-db";
      flake = false;
    };
  };

  outputs = { self, nixpkgs, rust-overlay, advisory-db }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system:
        f (import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; }));
      toolchainFor = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
    in
    {
      checks = forAllSystems (pkgs:
        import ./nix/checks.nix { inherit pkgs advisory-db; name = "harness-host"; toolchain = toolchainFor pkgs; });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [ (toolchainFor pkgs) pkgs.cargo-deny pkgs.cargo-watch pkgs.taplo pkgs.ast-grep ];
        };
      });
    };
}
