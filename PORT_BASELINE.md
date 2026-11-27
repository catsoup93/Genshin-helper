# PORT_BASELINE.md — native Linux baseline before Phase 2

Status: **baseline only. No Rust source, manifest, extension, installer, or script behavior changed.**

- Branch: `linuxport`
- Base commit: `6993b5f` (`nix shell`)
- Toolchain from `shell.nix`:
  - `rustc 1.99.1 (58cf8f9c3 2026-10-13)`
  - `cargo 1.99.0 (5f94df478 2026-08-27)`
- Build cache: `CARGO_TARGET_DIR=/tmp/opencode/gh-target` (kept out of `rust/target`).
- Full logs: `/tmp/opencode/gh-baseline.log`, `/tmp/opencode/gh-check-<crate>.log` (not committed).

## Command

```sh
nix-shell --run 'CARGO_TARGET_DIR=/tmp/opencode/gh-target \
  cargo check --manifest-path rust/Cargo.toml --workspace'
```

Result: **exit 101 — workspace does not compile natively on Linux yet.**

## Per-package result

Each package was also checked separately to attribute the failure:

| Package | Result | Reason |
| --- | --- | --- |
| `gh-core` | **PASS** | Pure shared layer; no Windows dependency. |
| `gh-cv` | **PASS** | Pure Rust CV; no Windows dependency. |
| `gh-net` | **PASS** | `windows` is already target-gated to `cfg(windows)`. |
| `gh-host` | **PASS** (5 warnings) | Does not depend on the `windows` crate. Its Windows launch/elevation code compiles as ordinary process/string code; Unix only reports dead-code warnings such as unused `SCHTASKS_TIMEOUT` and `skip_schtasks`. |
| `gh-win32` | **FAIL** | Fails while compiling the transitive `windows-future 0.3.2`. |
| `gh-hud` | **FAIL** | Same transitive `windows-future 0.3.2` failure. |
| `gh-app` | **FAIL** | Same transitive `windows-future 0.3.2` failure. |
| Workspace | **FAIL** | Same failure; cargo stops before checking the three failing crates' own source. |

## Root cause

The first and only current workspace failure is in a **dependency**, not yet in our crate code:

```text
Checking windows-future v0.3.2
error[E0425]: cannot find type `IMarshal` in module `windows_core::imp`
error[E0425]: cannot find function `marshaler` in module `windows_core::imp`
error[E0425]: cannot find function `submit` in crate `windows_threading`
error: could not compile `windows-future` (lib) due to 16 previous errors
```

Dependency chain:

```text
windows-future v0.3.2
└── windows v0.62.2
    ├── gh-win32
    ├── gh-hud
    └── gh-app
```

`windows` is declared as an unconditional dependency in `gh-win32`, `gh-hud`, and `gh-app`. Cargo therefore tries to build the Windows support crates on Linux, where `windows-core::imp` / `windows_threading` do not provide the Win32 marshaling symbols used by `windows-future`.

This means the baseline has **not yet reached** the expected source-level failures from:

- `gh-win32`: GDI/WGC/DXGI/user32/registry/WinRT imports.
- `gh-hud`: `WS_EX_LAYERED`, `UpdateLayeredWindow`, Win32 message-loop code.
- `gh-app`: direct `windows::Win32` calls in startup/updater/diagnostics/logging.

Those source errors will become visible after the `windows` dependency is target-gated and/or the Windows modules are placed behind `#[cfg(windows)]` in Phase 2/3.

## Expected vs actual

Expected at Phase 1:

- failures in `gh-win32`, `gh-app`, `gh-hud` host, `gh-host`.

Actual:

- `gh-win32`, `gh-hud`, `gh-app` fail, but at the `windows-future` dependency layer before our code.
- `gh-host` **passes** because it uses `std::process::Command` and string arguments rather than the `windows` crate. Its `schtasks`/`.exe` behavior is still Windows-only and must be gated for Phase 3.

## Implication for Phase 2/3

1. Phase 2 trait boundaries can proceed, but a native build will remain red until the unconditional `windows` dependencies are made target-specific.
2. `gh-core`, `gh-cv`, `gh-net`, and `gh-host` are valid green baselines for refactoring.
3. Phase 3 must:
   - move `windows` to `[target.'cfg(windows)'.dependencies]` (or otherwise exclude it on Unix);
   - place Windows modules/imports behind `#[cfg(windows)]`;
   - add Unix stubs for capture/hotkeys/overlay and gate elevation/registry/scheduled-task code.
