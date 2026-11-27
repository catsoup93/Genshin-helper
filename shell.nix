{
  pkgs ? import <nixpkgs> { },
}:
pkgs.mkShell {
  nativeBuildInputs = with pkgs; [
    pkg-config
    clang
  ];
  packages = with pkgs; [
    rustup
    cargo-nextest
    cargo-xwin
    ffmpeg
    llvm
    fontconfig
    dejavu_fonts
  ];
  buildInputs = with pkgs; [
    pipewire
    dbus
    wayland
    libxkbcommon
  ];
  LIBCLANG_PATH = "${pkgs.libclang.lib}/lib"; # pipewire crate uses bindgen
}
