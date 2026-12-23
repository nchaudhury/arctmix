# ArctMix: a SteelSeries Sonar and GG alternative for the Arctis Nova Pro Wireless

**Arct\*Mix** is a free, open-source Windows app that replaces SteelSeries GG (Sonar and Engine) for the **Arctis Nova Pro Wireless**.
It is one exe of about 1 MB, with no kernel driver, no account and **no measurable added audio delay**.

**[Download](https://github.com/nchaudhury/arctmix/releases/latest)** · **[Wiki](https://github.com/nchaudhury/arctmix/wiki)** · **[Report a problem](https://github.com/nchaudhury/arctmix/issues)**

![ArctMix mixer with Game, Chat, Media, Aux and Mic channels and ChatMix for the Arctis Nova Pro Wireless](docs/mixer.png)
![10-band parametric equalizer with live spectrum](docs/equalizer.png)
![Headset settings: noise cancelling, transparency, sidetone, gain and base station options](docs/headset.png)

## What it does

- **Mixer**: Game, Chat, Media, Aux and Mic, with ChatMix. Drag a program to a channel and the app remembers
- **Parametric EQ**: 10 points per channel, with a live spectrum, presets, and copy and paste
- **Microphone EQ**: the same for your voice, off until you turn it on
- **Headset settings**: noise cancelling, transparency, sidetone, gain, auto power-off and more
- **Tray icon**: battery level and quick noise cancelling controls
- **Automatic updates**, which you can turn off

## Get started

You need 64-bit Windows 10 (version 2004) or later, and admin rights to install the audio plug-in.

1. Close SteelSeries GG if it is running. ArctMix does not need it, so you can uninstall it
2. Download [`arctmix.exe`](https://github.com/nchaudhury/arctmix/releases/latest) and run it. It is not code-signed, so Windows may [warn you](https://github.com/nchaudhury/arctmix/wiki/Install#the-smartscreen-warning)
3. In **Settings**, press **Install plug-in**. The mixer and EQ need it
4. In programs with their own output setting, such as Discord, choose **Default**

**To remove it**, press **Remove plug-in** in Settings before you delete the exe. [All steps](https://github.com/nchaudhury/arctmix/wiki/Install#remove)

## Not there yet

- Spatial audio, AI noise cancelling and other microphone filters
- The headset's built-in hardware EQ
- Sonar's streamer mode, stream output levels and microphone preview
- A separate Windows device per channel, which needs a kernel driver
- Screen reader support. Every control does work from the keyboard

Programs that use the headset exclusively, or ask Windows for unprocessed sound, skip the mixer and EQ. Protected (DRM) sound and anti-cheat software are untested.

## How it works

A small audio plug-in on the headset's output applies each program's EQ and volume inside Windows' own audio engine. When the app is closed, sound plays on without them. The wiki has [what it changes in Windows, and the latency figures](https://github.com/nchaudhury/arctmix/wiki/Audio-plug-in-and-latency).

## Build

```
cargo test
cargo build --release --manifest-path apo/Cargo.toml   # the plug-in, which goes into the exe
cargo build --release
```

Pushing a tag such as `v0.1.0` builds and publishes a release.

## Credits

Thanks to [HeadsetControl](https://github.com/Sapd/HeadsetControl), [Arctis Sound Manager](https://github.com/loteran/Arctis-Sound-Manager), [ggoled](https://github.com/JerwuQu/ggoled) and [AudioMixer](https://github.com/Marleybop/AudioMixer) for documenting the headset protocol. No code was copied from them.

MIT licensed. Not affiliated with or endorsed by SteelSeries. SteelSeries, Arctis and Sonar are trademarks of their owner.
