{
  # Dev shell for virtual-drummer: Rust toolchain plus a C linker. nice-plug is built with
  # default features off (no GUI, no audio backends), so the .clap links only libc/libm/libgcc_s.
  # `cc-dev up --flake .` turns this shell into the devbox image (run from the desktop that has nix).
  description = "virtual-drummer dev shell";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
    in {
      devShells.${system}.default = pkgs.mkShell {
        packages = with pkgs; [
          cargo
          rustc
          clippy
          rustfmt
          gcc
          pkg-config
          patchelf
          # Evaluation harness (eval/): simulator, scoring and plots. Run with
          # `uv run --no-project --python python3 ...` so the nix-provided packages are used.
          uv
          (python3.withPackages (ps: [ ps.numpy ps.matplotlib ps.mido ]))
        ];
      };
    };
}
