{
  lib,
  rustPlatform,
}:
rustPlatform.buildRustPackage {
  pname = "zen-mcp";
  version = "0.1.0";

  src = ../.;

  cargoLock.lockFile = ../Cargo.lock;

  cargoBuildFlags = ["--bin" "zen-mcp" "--bin" "zen-mcp-broker"];

  doCheck = false;

  meta = {
    description = "Zen browser bridge CLI and broker (safe Rust port of zen-mcp)";
    mainProgram = "zen-mcp";
    platforms = lib.platforms.linux;
  };
}
