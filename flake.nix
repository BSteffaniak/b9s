{
  description = "b9s - a terminal client for Kubernetes";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    cargoMacheteSrc = {
      url = "github:BSteffaniak/cargo-machete/ignored-dirs";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      rust-overlay,
      cargoMacheteSrc,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs {
          inherit system overlays;
        };

        rustToolchain = pkgs.rust-bin.stable.latest.default.override {
          extensions = [
            "rust-src"
            "rust-analyzer"
            "clippy"
            "rustfmt"
          ];
          # Cross targets so `cargo check --target ...` can type-check every platform backend.
          targets = [
            "aarch64-apple-darwin"
            "x86_64-apple-darwin"
            "x86_64-unknown-linux-gnu"
            "aarch64-unknown-linux-gnu"
            "x86_64-pc-windows-msvc"
            # The embedded Bcode links bmux_mermaid_render, whose build script
            # compiles a wasm guest (as in bdag).
            "wasm32-unknown-unknown"
          ];
        };

        cargoMachete = pkgs.rustPlatform.buildRustPackage {
          pname = "cargo-machete";
          version = "ignored-dirs";
          src = cargoMacheteSrc;
          cargoLock = {
            lockFile = "${cargoMacheteSrc}/Cargo.lock";
          };
          doCheck = false;
        };

        # Build dependencies
        buildInputs = with pkgs; [
          rustToolchain
          pkg-config
          libiconv
        ];

        # The package builds with the dev shell's pinned toolchain.
        rustPlatform = pkgs.makeRustPlatform {
          cargo = rustToolchain;
          rustc = rustToolchain;
        };

        cargoLock = {
          lockFile = ./Cargo.lock;
          # One hash per git revision in Cargo.lock, keyed by any one crate
          # ("name-version") from that repository. After `cargo update` moves
          # an upstream crate, set its hash to `pkgs.lib.fakeHash` and paste
          # the hash `nix build` reports.
          outputHashes = {
            "bcode_config_layers-0.0.1-alpha.1" = "sha256-7lBUl6ZUfWJtCc/fa0Tmlcn30UTr5Hl1gTqqyFO7zAI=";
            "bmux_arrange-0.0.1-alpha.5" = "sha256-t2F59/lC6SaecgIX14tR6O3Um/2zp7zwtb+et9vnYNk=";
            "sshenv_vault-0.0.1-alpha.7" = "sha256-6RGhXemmPqJAJXc47H1L9wINLizg+z6mv9cuyUWXwhI=";
            "switchy_async-0.6.0" = "sha256-/Fp9lmyi7o22Q9TvIBOabyD95iEMC+i+rAS9bVkB9fg=";
          };
        };

        lockToml = builtins.fromTOML (builtins.readFile ./Cargo.lock);

        lockedVersion =
          name:
          (pkgs.lib.findFirst (p: p.name == name) (throw "${name} is not in Cargo.lock") lockToml.package)
          .version;

        # Cargo.lock records [patch] entries nothing uses; importCargoLock does
        # not vendor them, so the offline build would fail looking for them.
        unusedPatches = map (p: p.name) (lockToml.patch.unused or [ ]);

        cargoDeps = rustPlatform.importCargoLock cargoLock;

        # Git crates read files elsewhere in their repository (build scripts
        # and include_str! reach "../.."), which vendoring each crate on its own
        # drops. Keep every git crate inside a copy of its repository instead:
        # the same checkouts importCargoLock fetched, with each crate's vendored
        # Cargo.toml and checksum laid over it. `crates` maps vendored names to
        # their place in the trees.
        gitPackages = builtins.filter (p: pkgs.lib.hasPrefix "git+" (p.source or "")) lockToml.package;

        gitTrees =
          let
            sources = pkgs.lib.unique (map (p: p.source) gitPackages);
            checkout =
              source:
              let
                parts = builtins.match "git\\+([^?#]+)(\\?[^#]*)?#(.+)" source;
                url = builtins.elemAt parts 0;
                rev = builtins.elemAt parts 2;
                hashes = map (p: cargoLock.outputHashes."${p.name}-${p.version}" or null) (
                  builtins.filter (p: p.source == source) gitPackages
                );
              in
              {
                dir = "${baseNameOf url}-${builtins.substring 0 7 rev}";
                tree = pkgs.fetchgit {
                  inherit url rev;
                  sha256 = pkgs.lib.findFirst (h: h != null) (throw "no outputHash for ${source}") hashes;
                };
              };
          in
          pkgs.runCommand "cargo-git-trees"
            {
              nativeBuildInputs = [
                rustToolchain
                pkgs.jq
              ];
            }
            ''
              export CARGO_HOME=$TMPDIR/cargo
              mkdir $out
              ${pkgs.lib.concatMapStrings (
                source:
                let
                  c = checkout source;
                in
                ''
                  cp -r ${c.tree} $out/${c.dir}
                  chmod -R u+w $out/${c.dir}
                  cargo metadata --offline --format-version 1 --no-deps \
                    --manifest-path $out/${c.dir}/Cargo.toml \
                    | jq -r '.packages[] | "\(.name)-\(.version) \(.manifest_path)"' >> manifests
                ''
              ) sources}
              for crate in ${pkgs.lib.concatMapStringsSep " " (p: "${p.name}-${p.version}") gitPackages}; do
                manifest=$(awk -v crate="$crate" '$1 == crate { print $2; exit }' manifests)
                if [ -z "$manifest" ]; then
                  echo "cannot find $crate in its repository" >&2
                  exit 1
                fi
                dir=$(dirname "$manifest")
                cp ${cargoDeps}/$crate/Cargo.toml ${cargoDeps}/$crate/.cargo-checksum.json "$dir/"
                echo "$crate ''${dir#$out/}" >> $out/crates
              done
            '';

        # bmux_mermaid_render's build script compiles a wasm guest with a nested
        # Cargo build that needs the network. As its packaging notes describe,
        # build the guest separately from the vendored crate sources and hand
        # the module to the main build through BMUX_MERMAID_WASM_PATH (as in bdag).
        mermaidGuest =
          let
            render = "${cargoDeps}/bmux_mermaid_render-${lockedVersion "bmux_mermaid_render"}";
            fonts = "${cargoDeps}/bmux_fonts-${lockedVersion "bmux_fonts"}";
          in
          rustPlatform.buildRustPackage {
            pname = "bmux-mermaid-guest";
            version = lockedVersion "bmux_mermaid_render";
            src = pkgs.runCommand "bmux-mermaid-guest-src" { } ''
              mkdir -p $out/src
              cp ${render}/guest/Cargo.toml.in $out/Cargo.toml
              cp ${render}/guest/Cargo.lock.in $out/Cargo.lock
              cp ${render}/guest/src/lib.rs $out/src/lib.rs
              cp ${fonts}/assets/diagram/BmuxDiagram-Regular.ttf $out/
            '';
            # Changes only when bmux changes the guest's Cargo.lock.in.
            cargoHash = "sha256-xphvAMwUKgPyR343JVzDCEBwS3JocedYzLwHSACMvt4=";
            buildPhase = ''
              runHook preBuild
              cargo build --frozen --release --target wasm32-unknown-unknown
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              install -Dm644 target/wasm32-unknown-unknown/release/bmux_mermaid_guest.wasm \
                $out/bmux_mermaid_guest.wasm
              runHook postInstall
            '';
            doCheck = false;
          };

        b9s = rustPlatform.buildRustPackage {
          pname = "b9s";
          version = lockedVersion "b9s";
          # Only what Cargo reads, so docs and CI edits do not rebuild.
          src = pkgs.lib.fileset.toSource {
            root = ./.;
            fileset = pkgs.lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./packages
            ];
          };
          inherit cargoDeps;
          postPatch = pkgs.lib.optionalString (unusedPatches != [ ]) ''
            sed -i -E '/^\[patch\.crates-io\]/,/^\[/{/^(${pkgs.lib.concatStringsSep "|" unusedPatches})[[:space:]]*=/d;}' Cargo.toml
          '';
          # Point each vendored git crate at its place in gitTrees.
          preBuild = ''
            vendor="$NIX_BUILD_TOP/$(stripHash "$cargoDeps")"
            while read -r crate dir; do
              rm -rf "''${vendor:?}/$crate"
              ln -s "${gitTrees}/$dir" "$vendor/$crate"
            done < ${gitTrees}/crates
          '';
          cargoBuildFlags = [
            "--package"
            "b9s"
          ];
          nativeBuildInputs = [ pkgs.pkg-config ];
          # nixpkgs' cargo setup hook makes the -sys crates link these system
          # libraries instead of building their vendored copies.
          buildInputs = with pkgs; [
            aws-lc
            libgit2
            libiconv
            oniguruma
            sqlite
            zlib
            zstd
          ];
          env.BMUX_MERMAID_WASM_PATH = "${mermaidGuest}/bmux_mermaid_guest.wasm";
          # CI runs the workspace tests in the dev shell.
          doCheck = false;
          meta = {
            description = "A terminal client for Kubernetes";
            homepage = "https://github.com/BSteffaniak/b9s";
            license = pkgs.lib.licenses.mpl20;
            mainProgram = "b9s";
          };
        };

      in
      {
        packages = {
          inherit b9s;
          default = b9s;
        };

        apps.default = flake-utils.lib.mkApp { drv = b9s; } // {
          inherit (b9s) meta;
        };

        # The release workflow builds with plain rustup at this version.
        rustVersion = rustToolchain.version;

        devShells.default = pkgs.mkShell {
          inherit buildInputs;

          packages = with pkgs; [
            cargo-deny
            cargo-nextest
            cargoMachete
            taplo
            # A local cluster for trying writes; never point tests at a shared one.
            kind
            kubectl
            # scripts/check-workspace-dependencies.sh needs tomllib (3.11+).
            python3
            fish
          ];

          shellHook = ''
            echo "b9s Development Environment"
            echo "Rust: $(rustc --version)"
            echo "  - cargo-deny ($(cargo deny --version))"
            echo "  - cargo-machete ($(cargo machete --version))"
            echo "  - cargo-nextest ($(cargo nextest --version))"
            echo "  - taplo ($(taplo --version))"
            echo ""
            echo "Build with: cargo build --release"
            echo "Install with: cargo install --path packages/b9s"

            # Only exec fish if we're in an interactive shell (not running a command)
            if [ -z "$IN_NIX_SHELL_FISH" ] && [ -z "$BASH_EXECUTION_STRING" ]; then
              case "$-" in
                *i*) export IN_NIX_SHELL_FISH=1; exec fish ;;
              esac
            fi
          '';
        };
      }
    );
}
