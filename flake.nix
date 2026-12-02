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

        # The OpenDAL fork plainwire builds on (see Cargo.toml): one hash
        # covers all its crates.
        opendalFork = {
          url = "https://github.com/danhab99/opendal";
          rev = "642e69d4a0b726a2a3f95ea9fc1f18c199dff4ff";
          hash = "sha256-t4lGzC0+02qxAEdE2p3i4xCII1pEalEIeeD7PaOwHME=";
        };
        cargoLock = {
          lockFile = ./Cargo.lock;
          outputHashes."opendal-core-0.59.5" = opendalFork.hash;
        };

        # Every crate Cargo.lock names, fetched by Nix from its checksum.
        cargoVendor = pkgs.rustPlatform.importCargoLock cargoLock;
        # cargo, offline, with Nix's folder as its only crate source. Used by
        # the dev shell and the checks; cargo never talks to crates.io.
        cargoHome = pkgs.writeTextDir "config.toml" ''
          [net]
          offline = true

          [source.crates-io]
          replace-with = "nix"

          [source.nix]
          directory = "${cargoVendor}"

          [source."git+${opendalFork.url}?rev=${opendalFork.rev}"]
          git = "${opendalFork.url}"
          rev = "${opendalFork.rev}"
          replace-with = "nix"
        '';

        # Every crate built and tested, on stable Rust: published libraries
        # must not need nightly.
        workspace = pkgs.rustPlatform.buildRustPackage {
          pname = "plainwire";
          version = "0.0.0";
          inherit src cargoLock;
          cargoTestFlags = [ "--workspace" ];
          # The integration tests talk to real servers: rclone serving S3
          # and FTP, and OpenSSH's sftp-server.
          PLAINWIRE_RCLONE = "${pkgs.rclone}/bin/rclone";
          PLAINWIRE_SFTP_SERVER = "${pkgs.openssh}/libexec/sftp-server";
          cargoBuildFlags = [ "--workspace" ];
          # Libraries only: nothing to install, the build and tests are the point.
          installPhase = "touch $out";
        };

        # plainwire's promise, enforced: on the platforms Rust programs ship
        # for, nothing any crate here depends on (as a normal dependency) is
        # an async runtime or an async network stack, and tokio, if present
        # at all, has none of its runtime features: only its sync types,
        # which run anywhere. (OpenDAL's wasm32-only timer isn't counted.)
        noRuntime = pkgs.runCommand "plainwire-no-runtime" {
          nativeBuildInputs = [ pkgs.cargo pkgs.rustc ];
          CARGO_HOME = cargoHome;
        } ''
          cp -r ${src} src && chmod -R u+w src && cd src
          cargo tree --workspace --edges normal --prefix none \
            --format '{p} [{f}]' \
            --target x86_64-unknown-linux-gnu --target x86_64-unknown-linux-musl \
            --target aarch64-unknown-linux-gnu --target x86_64-pc-windows-gnu \
            --target x86_64-apple-darwin --target aarch64-apple-darwin > tree.txt

          banned='^(async-std|async-io|async-global-executor|async-executor|smol|glommio|monoio|tokio-uring|compio|hyper|hyper-util|reqwest|mio|openssh) '
          fail=0
          if grep -E "$banned" tree.txt | sort -u | grep .; then
            echo "^ async runtimes or network stacks in the dependency tree" >&2
            fail=1
          fi
          tokio_features=$( { grep -E '^tokio ' tree.txt || true; } | sed -E 's/.*\[(.*)\].*/\1/' | tr ',' '\n' | sort -u)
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
