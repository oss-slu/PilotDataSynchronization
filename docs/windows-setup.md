# Windows developer setup

How to set up a Windows PC to build the X-Plane plugin and baton. You only need this if you change the plugin or baton. A lab PC that only runs the plugin and the relay downloads the built files instead; see [Download the built files](../README.md#download-the-built-files) in the README.

These steps are what we worked out on the lab PC on 2026-10-29. Every command is for **cmd** (Command Prompt) unless a step says otherwise. After each step there is a check; do not go on until it passes.

## 1. Install MSYS2

MSYS2 supplies the mingw-w64 compiler that the plugin build needs. Rust's `x86_64-pc-windows-gnu` target needs the same toolchain.
```
winget install MSYS2.MSYS2
```

**Check:** this lists a file and does not say "File Not Found".
```
dir C:\msys64\mingw64.exe
```

## 2. Install the compiler

`pacman` is MSYS2's package manager. It is **not** recognised in cmd or PowerShell, so this step is the one exception: use MSYS2's own shell.

1. Press the Windows key, type `MSYS2 MINGW64`, and open **MSYS2 MINGW64**. Do not open "MSYS2 MSYS" or "MSYS2 UCRT64".
2. In that window, run:
```
   pacman -S --needed mingw-w64-x86_64-gcc
```

   Answer `Y` when it asks to proceed.

We chose the MINGW64 package over UCRT64 because Rust's `x86_64-pc-windows-gnu` target uses the same `msvcrt` runtime. That reasoning has not been tested against UCRT64.

**Check:** in the same MSYS2 MINGW64 window, this prints a version.
```
gcc --version
```

## 3. Put the compiler on the PATH

Add `C:\msys64\mingw64\bin` to your **user** Path.

1. Press the Windows key, type `Edit environment variables for your account`, and open it.
2. Under **User variables**, select **Path** and click **Edit**.
3. Click **New**, type `C:\msys64\mingw64\bin`, and click **OK** on every window.
4. **Open a new cmd window.** Windows that were open before the change do not see it.

Do not add `C:\msys64\usr\bin` instead. It would put MSYS2's own Python ahead of the real one.

**Check:** in the new cmd window, the first line printed by each command is under `C:\msys64\mingw64\bin`, and the last command prints a Python that is **not** under `C:\msys64`.
```
where gcc
gcc --version
g++ --version
where python
```

## 4. Install Meson and Ninja
```
python -m pip install "meson>=1.7.0" ninja
```

**Check:**
```
meson --version
ninja --version
```

If either says `'meson' is not recognized` (or `'ninja'`), pip installed it into Python's `Scripts` folder, which is often not on the PATH. Find that folder:
```
python -m pip show -f meson
```

The `Location:` line is the Python packages folder. The list below it shows `Scripts\meson.exe` relative to that location's parent folder. Add the full path of that `Scripts` folder to your user Path, as in step 3, open a new cmd window, and run the check again.

## 5. Add the Rust target

Install [rustup](https://rustup.rs) first if you do not have it.
```
rustup target add x86_64-pc-windows-gnu
```

**Check:** the list includes `x86_64-pc-windows-gnu`.
```
rustup target list --installed
```

The repository pins its Rust toolchain in `rust-toolchain.toml`, so the first `cargo` command inside a fresh clone downloads that toolchain too.

## 6. Make Meson use gcc

Set `CC` and `CXX` **before the first `meson setup`**, so that Meson cannot pick MSVC. They last only for the cmd window you set them in, so set them again in each new window.

In cmd:
```
set CC=gcc
set CXX=g++
```

**Check:**
```
echo %CC% %CXX%
```

This prints `gcc g++`.

In PowerShell the syntax is different (`$env:CC="gcc"` and `$env:CXX="g++"`). Typing the PowerShell form into cmd fails with `The filename, directory name, or volume label syntax is incorrect.`

If you already ran `meson setup build` without these set, Meson remembers the compiler it found. Delete the build folder and run it again:
```
cd xplane_plugin
rmdir /s /q build
```

## 7. Build the plugin

From the repository root:
```
cd xplane_plugin
meson setup build
meson compile -C build
meson test -C build
```

The first `meson setup` downloads the X-Plane SDK and GoogleTest, so it needs a network connection. `meson compile` also builds baton and takes about 30 seconds even when nothing changed.

**Check:** the plugin file exists.
```
dir build\PilotDataSync.xpl
```

## 8. Build the relay and run baton's tests

From the repository root:
```
cd relay
cargo build
cd ..\xplane_plugin\subprojects\baton
cargo test
```

**Check:** each `cargo` command ends without an `error:` line. `cargo test` reports `test result: ok`.

## 9. Install a rebuilt plugin

**Close X-Plane first.** X-Plane locks the `.xpl` file while it is running, so the copy fails otherwise.

From the repository root, replace the path with your X-Plane folder:
```
copy /Y xplane_plugin\build\PilotDataSync.xpl "C:\X-Plane 12\Resources\plugins\PilotDataSync\win_x64\PilotDataSync.xpl"
```

The folder layout is described in the README under [1. X-Plane plugin](../README.md#1-x-plane-plugin).

**Check:** start X-Plane, then open **Plugins > Plugin Admin**. The X-Plane 12 menu bar stays hidden until the mouse reaches the top edge of the window. PilotDataSync is listed and ticked.

## When it does not connect

Look in these places, in this order:

1. **`%TEMP%\baton_debug.log`**: baton's own log. Every connection attempt and error is written here.
```
   notepad %TEMP%\baton_debug.log
```

2. **`Log.txt` in the X-Plane folder**: the plugin's lines start with `[PDS PLUGIN]`.
```
   findstr /L /C:"[PDS PLUGIN]" "C:\X-Plane 12\Log.txt"
```

3. **Plugins > Plugin Admin**: untick PilotDataSync and tick it again to restart the plugin.

The README's [Troubleshooting](../README.md#troubleshooting) table lists the other symptoms.
