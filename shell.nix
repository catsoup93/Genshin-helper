{
  pkgs ? import <nixpkgs> { },
}:
pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    pkg-config
    clang
  ];
  packages = with pkgs; [
    rustc
    cargo
    clippy
    rustfmt
    rust-analyzer
    cargo-nextest
    ffmpeg
  ];
  buildInputs = with pkgs; [
    pipewire
    dbus
    wayland
    libxkbcommon
  ];
  LIBCLANG_PATH = "${pkgs.libclang.lib}/lib"; # pipewire crate uses bindgen
}
