# ArctMix: a SteelSeries Sonar and GG alternative for the Arctis Nova Pro Wireless

**Arct\*Mix** is a free, open-source Windows app that replaces SteelSeries GG (Sonar and Engine) for one headset, the **Arctis Nova Pro Wireless**: per-program mixer, ChatMix, parametric EQ, noise cancelling, sidetone and battery level.
One portable exe of about 1 MB, written in Rust. No kernel driver, no account, **no measurable added audio delay**, and nothing from SteelSeries needed.

**[Download](https://github.com/nchaudhury/arctmix/releases/latest)** · **[Wiki](https://github.com/nchaudhury/arctmix/wiki)** · **[Report a problem](https://github.com/nchaudhury/arctmix/issues)**

![ArctMix mixer with Game, Chat, Media, Aux and Mic channels and ChatMix for the Arctis Nova Pro Wireless](docs/mixer.png)
![10-band parametric equalizer with live spectrum](docs/equalizer.png)
![Headset settings: noise cancelling, transparency, sidetone, gain and base station options](docs/headset.png)

## What it does

- **Mixer** for Game, Chat, Media, Aux and Mic, with live levels, mute and ChatMix (the dial on the base station works too)
- **Program routing**: every program that makes sound is listed under a channel. Drag it to another channel, or click it to pick one, and the choice is remembered. A full channel keeps the rest behind "more", which you click. New programs are sorted by name: Discord to Chat, browsers and Spotify to Media, everything else to Game
- **Master as a ceiling**: turning it down takes louder channels down with it; turning it up leaves them where they are
- **Lock volume at 100%**: sets the master and all channels to 100%, and volume keys and other programs cannot change it
- **10-point parametric EQ** per channel, plus bass, voice, treble, preamp and smart volume. While the plug-in runs and sound plays, the live spectrum moves behind the curve. It shows the whole mix after the EQ, not just the channel you are editing. On the Mic tab it shows your voice
- **Microphone EQ**, off until you turn it on: the same 10 points for your voice, in every program that uses the headset's microphone. It works after Windows' own noise removal and echo cancelling, which stay on
- **EQ presets**: save, name and load your own, or start from the four [AutoEq](https://github.com/jaakkopasanen/AutoEq) curves for this headset. Presets are plain text files in `%APPDATA%\arctmix\presets`
- **Copy and paste an EQ** with Ctrl+C and Ctrl+V on the Equalizer page: to another channel, to a friend, or from AutoEq and Equalizer APO (parametric filters, up to 10, with a Q)
- **Type any value**: click the number next to a slider, or move to the slider with Tab and type
- **Undo and redo** with Ctrl+Z and Ctrl+Y, for everything except the master and microphone mute, start with Windows, the plug-in and turning the microphone EQ on or off
- **Headset settings**: noise cancelling and transparency, sidetone, gain, microphone level, mute light, auto power-off, wireless mode, output, screen and Bluetooth options. The ANC status at the top right of every page is a button too: it switches between off, transparency and on
- **Tray icon** that shows the headset battery percentage, with quick noise cancelling controls. Click it to open the window, and again to hide it
- Starts with Windows, and reconnects after sleep
- **Updates itself** from GitHub, unless you turn that off in Settings

## What you need

- Windows 10 version 2004 or later, 64-bit
- An Arctis Nova Pro Wireless base station (USB ID `1038:12E0` or `1038:12E5`)
- Admin rights to install the audio plug-in, and to turn the microphone EQ on or off

SteelSeries GG is not needed and can be uninstalled. If it is installed, it must not run at the same time.

## Use it

1. Download `arctmix.exe` from [Releases](https://github.com/nchaudhury/arctmix/releases/latest) and run it
2. In Settings, press **Install plug-in**. Without it, sound plays as usual but the mixer and EQ do nothing
3. In programs that have their own output setting, such as Discord, choose **Default**
4. In Settings, turn on **Start with Windows**

The exe is not code-signed, so Windows SmartScreen may warn you the first time. Each release lists a SHA-256 checksum. Releases after v0.3.0 also have a build attestation, which you can check with `gh attestation verify arctmix.exe --repo nchaudhury/arctmix`.

Since version 0.5.0 the app looks for a new release on GitHub at startup and once a day. That is the app's only internet access, and it sends nothing about you or your PC beyond what any download does. A new version is checked against its SHA-256 checksum and takes the place of the exe. It runs from the next start on, or at once with **Restart now** in Settings. The previous version stays next to it as `arctmix.old.exe`. To go back, turn off **Update automatically**, quit, and give the old file its name back. A release that needs a newer audio plug-in asks you to press **Update plug-in**, with admin rights.

Settings live in `%APPDATA%\arctmix\config.txt`. To remove the app, first press **Remove plug-in** in Settings, because deleting the exe leaves it in Windows. Then turn off **Start with Windows**, quit from the tray, and delete the exe, `arctmix.old.exe` if there is one, and that folder.

When the app closes, or crashes, your sound plays on without the EQ. No other output on the PC is used or changed.

## Not there yet

- Spatial audio, AI noise cancelling and the other microphone filters
- The headset's built-in hardware EQ
- Stream output levels, live microphone preview, and the streamer mode of Sonar
- Screen reader support. Every control works from the keyboard: Tab, arrows, Space
- Separate Windows devices per channel, as Sonar has. Those need a kernel driver, which Microsoft signs only for registered organisations. Routing by program does the same job without one
- Programs that ask Windows for the unprocessed microphone skip the microphone EQ
- Programs that use the headset exclusively or ask Windows for unprocessed sound skip the mixer and EQ. Protected (DRM) sound is untested

## How it works

The app installs an audio plug-in (`apo/`) on the headset's own output. Windows' audio engine runs one copy of it for every program that plays to the headset, and it applies that program's EQ and volume in place, before Windows mixes the programs. The app makes the headset the Windows default, tells the plug-in which program belongs to which channel, and sends it the settings.

### Why it asks for admin rights

Only installing, updating and removing the plug-in need them, and turning the microphone EQ on or off; the app itself runs without. Windows' audio engine loads the plug-in, so it has to be in `Program Files`, where ordinary programs cannot swap it, and be registered for the whole PC. The installer then restarts Windows' sound services. It also turns on *Audio enhancements* for the headset, because Windows runs no plug-in without it. Windows drops its own voice effects from a microphone that gets another effect, so the microphone EQ registers them again next to itself. The app changes no Windows protection setting, and *Remove plug-in* puts everything back. [The full list of changes](https://github.com/nchaudhury/arctmix/wiki/Audio-plug-in-and-latency) is in the wiki.

### What it costs in latency

Nothing that could be measured. Median time from a program handing over sound until it is in Windows' mix, 20 streams per row, on one PC:

| | Delay |
|---|---|
| Without the plug-in | 31.33 ms |
| Plug-in installed, app closed | 31.33 ms |
| Plug-in with the EQ running | 31.31 ms |

About 20 ms of each figure is the test's own buffer. USB, the wireless link and the headset come on top, and are the same with and without the plug-in.

If the headset is off, the base station keeps playing to its line out.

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
