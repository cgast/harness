{
  description = "Harness — Personal, sovereign, local-first LLM agent runtime in Rust";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "harness";
          version = "0.2.0";
          src = self;

          cargoLock = {
            lockFile = ./Cargo.lock;
          };

          # Zero external OpenSSL/SQLite system dependencies (uses rustls + bundled sqlite3)
          meta = with pkgs.lib; {
            description = "Personal, sovereign, local-first LLM agent runtime";
            homepage = "https://github.com/cgast/harness";
            license = licenses.mit;
            mainProgram = "harness";
          };
        };
      });

      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = "${self.packages.${pkgs.system}.default}/bin/harness";
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            rustc
            cargo
            rustfmt
            clippy
            rust-analyzer
          ];
          RUST_LOG = "info";
        };
      });
    };
}
