# Arctis

A small, fast replacement for SteelSeries Sonar and Engine, for one headset: the **Arctis Nova Pro Wireless**.
One portable exe under 1 MB, written in Rust. No installer, no account, no background services.

![Mixer](docs/mixer.png)
![Equalizer](docs/equalizer.png)
![Headset](docs/headset.png)

## What it does

- **Mixer** for Game, Chat, Media, Aux and Mic, with live levels, mute and ChatMix (the dial on the base station works too)
- **Move apps** between channels from the list under each fader
- **Lock volume at 100%**, which undoes changes from volume keys and other programs
- **10-point parametric EQ** per channel, plus bass, voice, treble, volume boost and smart volume
- **Headset settings**: noise cancelling and transparency, sidetone, gain, microphone level, mute light, auto power-off, wireless mode, output, screen and Bluetooth options
- **Tray icon** that fills with the headset battery, with quick noise cancelling controls
- Starts with Windows, and reconnects after sleep

## What you need

- Windows 10 21H2 or later, 64-bit
- An Arctis Nova Pro Wireless base station (USB ID `1038:12E0` or `1038:12E5`)
- **The Sonar virtual audio devices**, which are installed by SteelSeries GG. This app uses the devices already on your PC and does not contain or download any SteelSeries file. GG itself must not run at the same time

## Use it

1. Download `arctis.exe` from [Releases](https://github.com/nchaudhury/arctisProDriver/releases) and run it
2. If GG is running, press **Close GG**
3. In Settings, turn on **Start with Windows** and **Replace SteelSeries GG**

The exe is not code-signed, so Windows SmartScreen may warn you the first time. Each release lists a SHA-256 checksum and has a build attestation you can check with `gh attestation verify arctis.exe --repo nchaudhury/arctisProDriver`.

Settings live in `%APPDATA%\arctis\config.txt`. To remove the app, turn off **Start with Windows**, quit from the tray, then delete the exe and that folder.

If the app is ever killed instead of closed, the Sonar devices stay silent until you start it, or GG, again.

## Not there yet

- Spatial audio, AI noise cancelling and the other microphone filters
- EQ presets you can name and save, and the headset's built-in hardware EQ
- Stream output levels, live microphone preview, and the streamer mode of Sonar
- Screen reader support. Every control works from the keyboard: Tab, arrows, Space
- A virtual audio driver of its own. That needs a paid certificate and a Microsoft hardware developer account

## How it works

Programs play into the virtual devices. The app captures each one, applies the EQ at 96 kHz, mixes, limits the peaks and plays the result to the headset. While it runs it switches off the output of the audio plug-in that ships with those devices, and switches it back on when it quits. The real microphone is opened only while a program is recording.

Only headset commands on a fixed list can be sent, because others on the same interface reset the device or start a firmware update.

## Build

```
cargo test
cargo build --release
```

Pushing a tag such as `v0.1.0` builds and publishes a release.

## Credits

The headset protocol was worked out with the help of facts documented by [HeadsetControl](https://github.com/Sapd/HeadsetControl), [Arctis Sound Manager](https://github.com/loteran/Arctis-Sound-Manager), [ggoled](https://github.com/JerwuQu/ggoled) and [AudioMixer](https://github.com/Marleybop/AudioMixer). No code was copied from them.

MIT licensed. Not affiliated with or endorsed by SteelSeries. SteelSeries, Arctis and Sonar are trademarks of their owner.
