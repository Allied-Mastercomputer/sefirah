# The gate (`nix flake check`): fmt, clippy (pedantic, -D warnings), doc (rustdoc -D warnings), tests (with the
# snapshots), the ast-grep rules, taplo (TOML format), cargo-deny (licences, advisories, bans, sources) and the names
# check, each a sandboxed derivation over the repo's files. Dependencies are vendored from Cargo.lock (git ones at
# the commit the lock pins); the advisory database is the flake input `advisory-db`, so every check runs offline.
{ pkgs, toolchain, advisory-db, name }:
let
  inherit (pkgs) lib;
  rustPlatform = pkgs.makeRustPlatform { cargo = toolchain; rustc = toolchain; };
  root = ../.;
  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../rustfmt.toml
      ../clippy.toml
      ../deny.toml
      ../taplo.toml
      ../rust-toolchain.toml
      ../crates
    ];
  };
  cargoDeps = rustPlatform.importCargoLock { lockFile = ../Cargo.lock; allowBuiltinFetchGit = true; };
  check = what: extra: script: pkgs.stdenv.mkDerivation {
    name = "${name}-check-${what}";
    inherit src cargoDeps;
    nativeBuildInputs = [ toolchain rustPlatform.cargoSetupHook ] ++ (extra.inputs or [ ]);
    dontConfigure = true;
    buildPhase = ''
      runHook preBuild
      set -o pipefail
      export HOME=$TMPDIR CARGO_TARGET_DIR=$TMPDIR/target
      ${script}
      runHook postBuild
    '';
    installPhase = "mkdir -p $out";
  };
in
{
  fmt = check "fmt" { } "cargo fmt --all --check";

  clippy = check "clippy" { } "cargo clippy --offline --workspace --all-targets -- -D warnings";

  doc = check "doc" { } ''
    RUSTDOCFLAGS="-D warnings" cargo doc --offline --no-deps --workspace
  '';

  test = check "test" { } "cargo test --offline --workspace";

  # the rules of lint/ast-grep (sgconfig.yml) over crates/, after their own tests
  astgrep = pkgs.runCommand "${name}-check-astgrep"
    {
      nativeBuildInputs = [ pkgs.ast-grep ];
      src = lib.fileset.toSource {
        inherit root;
        fileset = lib.fileset.unions [ ../sgconfig.yml ../lint ../crates ];
      };
    } ''
    cd $src
    ast-grep test --skip-snapshot-tests
    ast-grep scan
    touch $out
  '';


  taplo = pkgs.runCommand "${name}-check-taplo" { nativeBuildInputs = [ pkgs.taplo ]; } ''
    cd ${src}
    taplo fmt --check
    touch $out
  '';

  # a shared crate names no application: no NYXORA crate, command or variable in code or tests, and no book (a
  # session works in a workspace)
  names = pkgs.runCommand "${name}-check-names" { } ''
    if grep -rnIiE 'nyxora|\bnyx\b|NYX_|\bbooks?\b' ${../crates}; then
      echo "a shared crate names an application (above)"
      exit 1
    fi
    touch $out
  '';

  # cargo-deny reads its database from $CARGO_HOME/advisory-dbs/<name derived from the db URL> and wants a git repo
  # there (it reads HEAD's date): the flake input becomes a one-commit repo dated by its lastModified
  deny = check "deny" { inputs = [ pkgs.cargo-deny pkgs.git ]; } ''
    export CARGO_HOME=$TMPDIR/cargo-home
    db=$CARGO_HOME/advisory-dbs/advisory-db-3157b0e258782691
    mkdir -p "$db"
    cp -r ${advisory-db}/. "$db"
    chmod -R u+w "$db"
    export GIT_AUTHOR_DATE=@${toString advisory-db.lastModified} GIT_COMMITTER_DATE=@${toString advisory-db.lastModified}
    git -C "$db" init -q
    git -C "$db" add -A
    git -C "$db" -c user.name=nix -c user.email=nix@localhost commit -q -m "advisory-db ${advisory-db.shortRev or "pinned"}"
    cargo deny --offline check
  '';
}
