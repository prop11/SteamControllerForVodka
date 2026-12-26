# Steam Controller for VODKA

A plugin that makes VODKA detect the Steam Controller (2026) as an Xbox (XInput) pad, without Steam Input.
Unofficial: not affiliated with VODKA or Valve. Contains no game files.

## Install

1. Copy `dist/steam-controller-2.dll` into the `mods` folder beside `vodka.exe`. Create the folder if it is missing.
2. Start the game as usual. VODKA loads the plugin at every launch.

To remove it, delete the DLL. `steam-controller-2.log`, written beside the DLL, shows what was detected.

## What works

- Face buttons, d-pad, sticks, stick clicks, bumpers, analog triggers, View and Menu
- Rumble
- Other XInput pads keep working; the Steam Controller takes the first free slot

The back buttons, trackpads, gyro and Steam button are not mapped, because XInput has no equivalent.

## Status

Written for VODKA 0.9.2 and tested on Windows 11 with the wireless puck (28DE:1304): VODKA loads the plugin, and the
controller connects and streams input in a test program. Button layout is covered by unit tests. Not yet tested:
in-game play, wired (1302), Bluetooth (1303), the 1305 puck, and launching through Steam.

## Troubleshooting

- **Double input:** Steam's desktop layout can also send mouse and keyboard input. Close Steam or turn that layout off.
- **Not detected with SDL3 installed:** VODKA may then read controllers through SDL and bypass this plugin.

## Build

Needs Rust with the MSVC toolchain. There are no other dependencies.

```
cargo test --release --lib
cargo build --release
```

The result is `target/release/steam_controller_2.dll`.

## How it works

The plugin reads the controller's HID reports and redirects VODKA's `XInputGetState` and `XInputSetState` imports in
memory. No files are modified.

## Credits

The report layout, button map and settings commands follow SDL's
[`SDL_hidapi_steam_triton.c`](https://github.com/libsdl-org/SDL/blob/main/src/joystick/hidapi/SDL_hidapi_steam_triton.c),
Copyright (C) 1997-2026 Sam Lantinga, zlib licence. This is a separate implementation in Rust, not the original software.
