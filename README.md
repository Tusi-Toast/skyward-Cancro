![Skyward Recovery](assets/hero.jpg)

# Skyward for Xiaomi Mi 4 (cancro)

<p align="center">
  <img src="assets/home.png" width="30%" alt="Home">
  <img src="assets/settings-dark.png" width="30%" alt="Settings in dark mode">
  <img src="assets/time-zone.png" width="30%" alt="Time zone">
</p>

Skyward is a recovery written in Rust, from scratch. This is a port for the Xiaomi Mi 4 (cancro), based on [kirklin/skyward](https://github.com/kirklin/skyward).


## Features

### Expanding system

Grow the system partition to 3 GB from within Skyward. The table is built from
the phone's own GPT at run time, so it works on 16, 32 and 64 GB eMMC sizes; the
old table is saved to `/data/local/tmp/gpt-before-expand.bin` first. Expanding
moves the start of userdata, so everything on the data partition is lost — back
it up first.

### Decryption

Open an encrypted data partition with the screen lock.

![...](slides/en/out/03-decrypt.png)

### Installing

Flash zips and images from internal storage, SD card or a computer; sparse images are expanded as they are written.

![...](slides/en/out/04-install.png)

Install scripts get `7za` and `zstd`, which ROMs with a super image compressed by
zstd use to flash it, and an `unzip` whose `-p` streams the image as it reads it.
They also get `avbctl` and `resetprop`, to turn off verified boot's checks and to
read and set properties.

A partition image is told by what it holds. Images of boot, init_boot,
vendor_boot, recovery, dtbo, vbmeta and of a whole super each go to their own
partition. One that holds an erofs, ext4 or f2fs filesystem goes to any logical
partition the running slot has in super, which is first made as large as the
image, as fastbootd makes it. An image that tells nothing of itself goes to the
partition its file is named after, as `modem.img` goes to modem, where the phone
has that partition in both slots or as a logical one in super. An image in the
sparse format is expanded as it is written. While a system update waits to be
merged, super and the logical partitions in it are not flashed.

### Online updates

Check for and install updates to the system and Skyward over Wi-Fi.

![...](slides/en/out/05-updates.png)

### Backup and restore

Back up and restore the system, apps and data.

![...](slides/en/out/06-backup.png)

### File manager

Browse, copy, rename and delete files on the phone.

![...](slides/en/out/07-files.png)

### Terminal

A root shell right on the phone.

![...](slides/en/out/08-terminal.png)

### Connecting a computer

Move files over USB and flash partitions from the computer. adb in Skyward is a root shell that needs no authorization on the phone.

![...](slides/en/out/09-computer.png)

### Wiping data

Every choice says what it wipes.

![...](slides/en/out/10-wipe.png)

### Replacing the stock recovery

Skyward does what the system asks.

![...](slides/en/out/11-requests.png)

### Search

Type a few letters to find a feature.

![...](slides/en/out/12-search.png)

### Advanced

When something breaks, fix it here first.

![...](slides/en/out/13-tools.png)

### About phone

Check battery health and charge cycles.

![...](slides/en/out/14-specs.png)

### Other features

- Reboot to system, recovery, fastboot, bootloader or EDL, and switch slots
- Light and dark themes
- 15 languages: 简体中文, 繁體中文, English, Türkçe, Русский, Українська, Español,
  Português (Brasil), Bahasa Indonesia, Tiếng Việt, Deutsch, Français, Italiano,
  Polski and 日本語. Skyward starts in the system's language where it speaks it,
  and in English otherwise

### Without a system

Skyward starts even when there is no bootable system installed.

![...](slides/en/out/15-no-system.png)

## Known issues

- The **Install Magisk** one-click row is removed (2026-11-30, v139). Its
  error path could panic the draw loop and restart Skyward, and its app
  install wrote into the system partition, which corrupted this device's
  no-journal system ext4. Flash a Magisk zip from **Install** instead — boot
  is patched as usual — and install the Magisk app by hand afterwards (the
  APK waits in **Download**, or `adb install Magisk-v30.7.apk`).
- A wipe no longer leaves data as a blank partition: it is made afresh as
  ext4 (2026-11-30, v138). A discarded-whole data had LineageOS 21 stuck at
  the splash, never reaching its own formatting.
- The installed ROM is shown by its own props (`LineageOS 21.0-…`, `MIUI …`,
  `MoKee …`); the specs page no longer hardcodes a name (v138).

## Installing Skyward

Flash the image in fastboot mode:

```sh
fastboot flash recovery skyward-cancro.img
fastboot reboot recovery
```

adb in Skyward is a root shell that needs no authorization on the phone: anyone
with the phone and a cable can reach its storage while it is in recovery.

## Building

This is a fork of [kirklin/skyward](https://github.com/kirklin/skyward); the
`main` branch keeps upstream as-is, and the cancro port lives in `cancro-port`.
Build with the version of Rust that `rust-toolchain.toml` names, targeting
`armv7-linux-androideabi` with the Android NDK r27c:

```sh
cargo +1.100.0-x86_64-pc-windows-gnu build --release --target armv7-linux-androideabi -p skyward
```

The device config is `devices/cancro.toml`.

Each language's texts are one file in `crates/skyward-ui/locales`. `en.toml` is
the reference. The build reads every file and stops on a text that is missing or
that names a value in braces the English text does not.

## License

[GPL-3.0-or-later](LICENSE)
