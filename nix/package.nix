{
  lib,
  rustPlatform,
}:
rustPlatform.buildRustPackage {
  pname = "zen-cli";
  version = "0.1.0";

  src = ../.;

  cargoLock.lockFile = ../Cargo.lock;

  cargoBuildFlags = ["--bin" "zen-cli" "--bin" "zen-cli-broker"];

  doCheck = false;

  meta = {
    description = "Zen browser CLI and broker (safe Rust port of zen-mcp)";
    mainProgram = "zen-cli";
    platforms = lib.platforms.linux;
  };
}
