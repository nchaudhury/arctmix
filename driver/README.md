# Arctis virtual audio driver (design, not built yet)

Goal: separate Windows devices for Game, Chat, Media and Aux, with less delay than recording programs through Windows.

## Why a driver is faster

Measured on one PC, from Windows handing over a sound to the headset taking it:

| Path | Delay |
|---|---|
| App, shared output | 43 ms |
| App, exclusive 3 ms output (current) | 23 ms |
| Driver with a direct path, exclusive output | about 9 ms (estimate) |

About 14 ms of the current delay is waiting on Windows' fixed 10 ms recording packets. Ordinary WASAPI loopback is no way around that: it delivered nothing when a virtual device ran at a 2 ms period. The driver therefore has to hand its audio to the app itself.

## Shape

- Based on Microsoft's `simpleaudiosample` (MS-PL, keep its licence with the derived files)
- Four render endpoints, 48 kHz stereo and 7.1, periods down to 2 ms
- One read-only shared buffer per endpoint plus an event, opened by the app through a private interface. The driver never reads memory supplied by a program
- No signal processing in the kernel: EQ and mixing stay in the app
- With the app closed the endpoints simply discard sound, so the app must move the default device back, as it does now

## Steps

1. [x] Build on `windows-2022`, load test-signed on `windows-2025`, endpoints appear
2. [ ] Four named endpoints, no microphone, no file or tone code
3. [ ] Shared buffer and event, with a user-mode test that checks every sample
4. [ ] Driver Verifier, surprise removal, sleep and format-change tests in CI
5. [ ] App uses the driver when present, and process recording when not
6. [ ] Signing, then a first install on a real PC with a restore point
