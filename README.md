# Skyward for Xiaomi Mi 4 (cancro)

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

### Installing

Flash zips and images from internal storage, SD card or a computer; sparse images are expanded as they are written.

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

### Backup and restore

Back up and restore the system, apps and data.

### File manager

Browse, copy, rename and delete files on the phone.

### Terminal

A root shell right on the phone.

### Connecting a computer

Move files over USB and flash partitions from the computer. adb in Skyward is a root shell that needs no authorization on the phone.

### Wiping data

Every choice says what it wipes.

### Replacing the stock recovery

Skyward does what the system asks.

### Search

Type a few letters to find a feature.

### Advanced

When something breaks, fix it here first.

### About phone

Check battery health and charge cycles.

### Other features

- Reboot to system, recovery, fastboot, bootloader or EDL, and switch slots
- Light and dark themes
- 15 languages: 简体中文, 繁體中文, English, Türkçe, Русский, Українська, Español,
  Português (Brasil), Bahasa Indonesia, Tiếng Việt, Deutsch, Français, Italiano,
  Polski and 日本語. Skyward starts in the system's language where it speaks it,
  and in English otherwise

### Without a system

Skyward starts even when there is no bootable system installed.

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
