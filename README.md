# Arct\*Mix

A small, fast replacement for SteelSeries Sonar and Engine, for one headset: the **Arctis Nova Pro Wireless**.
One portable exe under 1 MB, written in Rust. No installer, no driver, no account, and **nothing from SteelSeries needed**.

![Mixer](docs/mixer.png)
![Equalizer](docs/equalizer.png)
![Headset](docs/headset.png)

## What it does

- **Mixer** for Game, Chat, Media, Aux and Mic, with live levels, mute and ChatMix (the dial on the base station works too)
- **Program routing**: every program that makes sound is listed under a channel. Drag it to another channel, or click it to pick one, and the choice is remembered. A full channel keeps the rest behind "more", which you click. New programs are sorted by name: Discord to Chat, browsers and Spotify to Media, everything else to Game
- **Master as a ceiling**: turning it down takes louder channels down with it; turning it up leaves them where they are
- **Lock volume at 100%**: sets the master and all channels to 100%, and volume keys and other programs cannot change it
- **10-point parametric EQ** per channel, plus bass, voice, treble, volume boost and smart volume
- **Headset settings**: noise cancelling and transparency, sidetone, gain, microphone level, mute light, auto power-off, wireless mode, output, screen and Bluetooth options
- **Tray icon** that shows the headset battery percentage, with quick noise cancelling controls. Click it to open the window, and again to hide it
- Starts with Windows, and reconnects after sleep

## What you need

- Windows 10 version 2004 or later, 64-bit
- An Arctis Nova Pro Wireless base station (USB ID `1038:12E0` or `1038:12E5`)
- One other sound output on the PC that you do not use, such as a digital output or a monitor. Programs play into it while it is muted. You can choose it in Settings

SteelSeries GG is not needed and can be uninstalled. If it is installed, it must not run at the same time.

## Use it

1. Download `arctmix.exe` from [Releases](https://github.com/nchaudhury/arctisProDriver/releases) and run it
2. In programs that have their own output setting, such as Discord, choose **Default**
3. In Settings, turn on **Start with Windows**

The exe is not code-signed, so Windows SmartScreen may warn you the first time. Each release lists a SHA-256 checksum. Releases built while this repository is public also have a build attestation, which you can check with `gh attestation verify arctmix.exe --repo nchaudhury/arctisProDriver`.

Settings live in `%APPDATA%\arctmix\config.txt`. To remove the app, first press **Remove plug-in** in Settings if you installed the audio plug-in, because deleting the exe leaves it in Windows. Then turn off **Start with Windows**, quit from the tray, and delete the exe and that folder.

When the app closes, or crashes, your sound goes straight to the headset again.

## Not there yet

- Spatial audio, AI noise cancelling and the other microphone filters
- EQ presets you can name and save, and the headset's built-in hardware EQ
- Stream output levels, live microphone preview, and the streamer mode of Sonar
- Screen reader support. Every control works from the keyboard: Tab, arrows, Space
- Separate Windows devices per channel, as Sonar has. Those need a kernel driver, which Microsoft signs only for registered organisations. Routing by program does the same job without one
- Windows' own notification sounds are not heard while the app runs, because they do not belong to a program that can be recorded

## How it works

The app makes the unused output the Windows default and mutes it. It then records each program separately with Windows' process loopback, the feature OBS uses, applies the channel's EQ at 96 kHz, mixes, limits the peaks and plays the result to the headset. Programs use the headset's microphone directly. For the shortest delay it uses the headset in Windows' exclusive mode with 3 ms buffers, skipping Windows' mixer. Sound reaches the headset about 23 ms after Windows hands it over; Settings shows the measured value. If another program holds the headset, the app shares it instead.

### Without added delay: the audio plug-in

Settings can install an audio plug-in (`apo/`). Windows' audio engine then runs the EQ and volume of each program itself, in place, and programs play straight to the headset. Installing needs admin rights once and restarts Windows' sound services. It changes no Windows protection setting, and *Remove plug-in* puts everything back. If Windows does not run the plug-in, the app mixes the sound itself as described above. Programs that use the headset exclusively or ask for unprocessed sound skip the EQ.

A second, tiny copy of the app waits in the background and only puts the Windows sound settings back if the first one crashes. If the headset is off, the base station keeps playing to its line out.

Only headset commands on a fixed list can be sent, because others on the same interface reset the device or start a firmware update.

## Build

```
cargo test
cargo build --release --manifest-path apo/Cargo.toml   # the plug-in, which goes into the exe
cargo build --release
```

Pushing a tag such as `v0.1.0` builds and publishes a release.

## Credits

The headset protocol was worked out with the help of facts documented by [HeadsetControl](https://github.com/Sapd/HeadsetControl), [Arctis Sound Manager](https://github.com/loteran/Arctis-Sound-Manager), [ggoled](https://github.com/JerwuQu/ggoled) and [AudioMixer](https://github.com/Marleybop/AudioMixer). No code was copied from them.

MIT licensed. Not affiliated with or endorsed by SteelSeries. SteelSeries, Arctis and Sonar are trademarks of their owner.
