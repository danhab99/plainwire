{
  description = "plainwire — storage without an async runtime";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils, ... }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = import nixpkgs { inherit system; };
        inherit (pkgs) lib;

        src = lib.fileset.toSource {
          root = ./.;
          fileset = lib.fileset.unions [
            ./Cargo.toml
            ./Cargo.lock
            ./crates
          ];
        };

        # Every crate Cargo.lock names, fetched by Nix from its checksum.
        cargoVendor = pkgs.rustPlatform.importCargoLock { lockFile = ./Cargo.lock; };
        # cargo, offline, with Nix's folder as its only crate source. Used by
        # the dev shell and the checks; cargo never talks to crates.io.
        cargoHome = pkgs.writeTextDir "config.toml" ''
          [net]
          offline = true

          [source.crates-io]
          replace-with = "nix"

          [source.nix]
          directory = "${cargoVendor}"
        '';

        # Every crate built and tested, on stable Rust: published libraries
        # must not need nightly.
        workspace = pkgs.rustPlatform.buildRustPackage {
          pname = "plainwire";
          version = "0.0.0";
          inherit src;
          cargoLock.lockFile = ./Cargo.lock;
          cargoTestFlags = [ "--workspace" ];
          cargoBuildFlags = [ "--workspace" ];
          # Libraries only: nothing to install, the build and tests are the point.
          installPhase = "touch $out";
        };

        # plainwire's promise, enforced: nothing any crate here depends on
        # (as a normal dependency) is an async runtime or an async network
        # stack, and tokio, if present at all, has none of its runtime
        # features: only its sync types, which run anywhere.
        noRuntime = pkgs.runCommand "plainwire-no-runtime" {
          nativeBuildInputs = [ pkgs.cargo pkgs.rustc ];
          CARGO_HOME = cargoHome;
        } ''
          cp -r ${src} src && chmod -R u+w src && cd src
          cargo tree --workspace --edges normal --prefix none \
            --format '{p} [{f}]' --target all > tree.txt

          banned='^(async-std|async-io|async-global-executor|async-executor|smol|hyper|hyper-util|reqwest|mio|openssh) '
          fail=0
          if grep -E "$banned" tree.txt | sort -u | grep .; then
            echo "^ async runtimes or network stacks in the dependency tree" >&2
            fail=1
          fi
          tokio_features=$(grep -E '^tokio ' tree.txt | sed -E 's/.*\[(.*)\].*/\1/' | tr ',' '\n' | sort -u)
          for f in rt rt-multi-thread net time process fs signal io-std; do
            if printf '%s\n' "$tokio_features" | grep -qx "$f"; then
              echo "tokio is built with its runtime feature \"$f\"" >&2
              fail=1
            fi
          done
          [ $fail = 0 ] || { echo "--- full tree:"; cat tree.txt; exit 1; } >&2
          cp tree.txt $out
        '';
      in
      {
        packages.default = workspace;

        checks = {
          inherit workspace noRuntime;
        };

        devShells.default = pkgs.mkShell {
          buildInputs = with pkgs; [
            cargo
            rustc
            clippy
            rustfmt
            rust-analyzer
          ];
          CARGO_HOME = cargoHome;
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        };
      });
}
