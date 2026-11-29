{ pkgs, lib, inputs, ... }:
{
  packages = with pkgs; [ terraform ];

  languages.python = {
    enable = true;
    uv.enable = true;
  };

  languages.rust = {
    enable = true;
    # The version CI uses too. Not `toolchainFile`, which ignores the rustfmt override below.
    channel = "stable";
    version = (builtins.fromTOML (builtins.readFile ./rust-toolchain.toml)).toolchain.channel;
    components = [ "rustc" "cargo" "clippy" "rustfmt" "rust-analyzer" "rust-src" ];
    # rustfmt.toml uses nightly options. Keep the date in sync with the format job in .github/workflows/ci.yaml.
    toolchain.rustfmt = (inputs.rust-overlay.lib.mkRustBin { } pkgs).nightly."2026-11-30".rustfmt;
  };

  git-hooks = {
    # Hooks run from the Git root, rather than the service directory.
    hooks = {
      rustfmt.enable = true;
      clippy = {
        enable = true;
      };
    };
  };

}
