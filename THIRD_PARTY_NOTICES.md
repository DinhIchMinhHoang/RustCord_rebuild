# Third-party notices

## Serein

Parts of RustCord are adapted from [Serein](https://github.com/ViceVerse-cz/Serein)
(commit a0e72cc), used under its MIT license (Serein is MIT OR Apache-2.0):

| RustCord file | Adapted from |
| --- | --- |
| `crates/discord/src/fingerprint.rs` | `crates/client-core/src/fingerprint.rs` |
| `crates/discord/src/settings_proto.rs` | `crates/discord-protocol/src/guild_folders.rs`, `activity_sharing.rs` |
| `apps/rustcord/src/login_view.rs` | `crates/platform/src/lib.rs` (`LoginView`) |
| `apps/rustcord/src/login-handoff.js` | `crates/platform/src/login-handoff.js` |
| `crates/voice/` (voice calls, Go Live) | `crates/discord-voice/`, `crates/client-core/src/screen.rs`, `crates/platform/src/audio.rs`, `apps/desktop/src/voice.rs` (Linux screen sharing from the later commit 5835bac); file-by-file list, changes and the licences of its dependencies (davey, openmls, hpke-rs under MPL-2.0, libopus, cpal, OpenH264, windows-capture, the GStreamer bindings…) in [`crates/voice/NOTICE.md`](crates/voice/NOTICE.md) |

Design measurements for the profile card, upload tiles and dividers also follow Serein's UI.

```
MIT License

Copyright (c) 2026 Serein contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

Emoji images are [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0), loaded from jsDelivr.

## emojibase

`apps/rustcord/src/emoji_data.rs` (the emoji picker's list: Unicode's emoji in
order, by category, with the JoyPixels shortcode names Discord uses) is
generated from [emojibase-data](https://github.com/milesj/emojibase) 17.0.0
(MIT, Copyright (c) 2017-2019 Miles Johnson).

## emoji-data

`apps/rustcord/src/shortcodes.rs` (emoji shortcode names) is generated from
[iamcal/emoji-data](https://github.com/iamcal/emoji-data):

```
The MIT License (MIT)

Copyright (c) 2013 Cal Henderson

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## nnnoiseless (RNNoise)

Voice & Video's "Voice Isolation" (noise suppression in `crates/voice/src/settings.rs`)
uses [nnnoiseless](https://github.com/jneem/nnnoiseless) 0.5.2, a Rust port of Xiph's
[RNNoise](https://gitlab.xiph.org/xiph/rnnoise), including its trained model:

```
Copyright (c) 2020, Joe Neeman
Copyright (c) 2017, Mozilla
Copyright (c) 2007-2017, Jean-Marc Valin
Copyright (c) 2005-2017, Xiph.Org Foundation
Copyright (c) 2003-2004, Mark Borgerding

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

- Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

- Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

- Neither the name of the Xiph.Org Foundation nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE FOUNDATION
OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

Its FFT dependencies (easyfft, rustfft, realfft and their helpers) are MIT OR Apache-2.0
or MIT; see [`crates/voice/NOTICE.md`](crates/voice/NOTICE.md).

## DeepFilterNet

Voice & Video's "Enhanced noise suppression" is `crates/deepfilternet`, Serein's Rust port
of the real-time path of DeepFilterNet3, copied from
[Serein](https://github.com/ViceVerse-cz/Serein) commit ee0c4b7 (MIT OR Apache-2.0; only
its `Cargo.toml` is changed). Its framing, feature and gain code follows `libDF` from
[DeepFilterNetPlus](https://github.com/ismailivanov/DeepFilterNetPlus) commit 2dc5273d, a
fork of [DeepFilterNet](https://github.com/Rikorose/DeepFilterNet) (MIT OR Apache-2.0,
Copyright (c) 2021 Hendrik Schröter and contributors). The embedded weights
(`src/dfn3.weights`) are that project's DeepFilterNet3 model at commit d375b2d8, reordered
by Serein. The upstream license texts, to ship with binary distributions, are
[`LICENSE-MIT`](crates/deepfilternet/LICENSE-MIT) and
[`LICENSE-APACHE`](crates/deepfilternet/LICENSE-APACHE).

## Nearfield

Voice & Video's "Crowded-room voice isolation" is `crates/nearfield`: the Nearfield v2.3.1
network by [Ground State Foundry](https://github.com/Ground-State-Foundry/nearfield)
(Apache-2.0). Its weights were converted into that crate (see
[`PROVENANCE.md`](crates/nearfield/PROVENANCE.md)); the network code was rewritten in Rust
for RustCord. The license text and notice to ship with binary distributions are
[`LICENSE-APACHE`](crates/nearfield/LICENSE-APACHE) and [`NOTICE`](crates/nearfield/NOTICE).

## sonora (WebRTC echo cancellation)

Voice & Video's "Echo Cancellation" (`crates/voice/src/echo.rs`) is WebRTC's AEC3, through
[sonora](https://github.com/dignifiedquire/sonora) 0.3.0, a pure-Rust port of WebRTC's audio
processing module (the crates sonora, sonora-aec3, sonora-agc2, sonora-ns,
sonora-common-audio, sonora-fft and sonora-simd):

```
Copyright (c) 2011, The WebRTC Project Authors. All rights reserved.
Copyright (c) 2016, Arun Raghavan and contributors. All rights reserved.
Copyright (c) 2026, dignifiedquire. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

  * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.

  * Redistributions in binary form must reproduce the above copyright
    notice, this list of conditions and the following disclaimer in
    the documentation and/or other materials provided with the
    distribution.

  * Neither the name of Google nor the names of its contributors may
    be used to endorse or promote products derived from this software
    without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

Its other dependencies are listed in [`crates/voice/NOTICE.md`](crates/voice/NOTICE.md).

## OpenH264

Go Live (screen sharing, `crates/voice`) decodes watched streams, and encodes when no
hardware encoder is available, with Cisco's [OpenH264](https://github.com/cisco/openh264),
compiled from source by the [openh264](https://github.com/ralfbiedert/openh264-rs) 0.9.8
crate (BSD-2-Clause, Ralf Biedert):

```
Copyright (c) 2013, Cisco Systems
All rights reserved.

Redistribution and use in source and binary forms, with or without modification,
are permitted provided that the following conditions are met:

* Redistributions of source code must retain the above copyright notice, this
  list of conditions and the following disclaimer.

* Redistributions in binary form must reproduce the above copyright notice, this
  list of conditions and the following disclaimer in the documentation and/or
  other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

The copyright licence does not cover H.264 patents. Cisco pays the MPEG LA royalties only
for its own prebuilt OpenH264 binaries; a build from source, as here, carries no such
licence. Screen capture uses [windows-capture](https://github.com/NiiightmareXD/windows-capture)
2.0.1 (MIT); the hardware encoder is Windows' own Media Foundation.

## BoringSSL

RustCord's connection to Discord (`crates/discord`: the API and the gateway) is made with
[BoringSSL](https://boringssl.googlesource.com/boringssl), Google's TLS library, the one Chrome
uses, so that the connection looks like the browser RustCord names. It is compiled from source by
the [btls-sys](https://github.com/0x676e67/btls) crate, taken from its own repository (commit
129887582a53), and used through [wreq](https://github.com/0x676e67/wreq) 0.16.5 and wreq-util 0.2.1
(all Apache-2.0). `crates/vendor/wreq` is wreq 0.16.5 (its licence text is in the folder) without its
examples and tests and with two changes: it can put a random value in front of the signature
algorithms (`src/tls.rs`), and it spells the WebSocket's `Connection: Upgrade` as Chrome does.
BoringSSL is under the [Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0); its
`third_party/fiat` code (fiat-crypto) is MIT OR Apache-2.0 OR BSD-1-Clause.

## Firefox Translations (the Translate plugin)

The Translate plugin translates on your PC with [fxtranslate](https://github.com/gregtatum/translations)
0.5.1, Greg Tatum's Rust reimplementation of the Firefox Translations engine (Bergamot/Marian),
used unchanged under the [Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/); its source is
at that address and on [crates.io](https://crates.io/crates/fxtranslate). The models it runs are
Mozilla's [Firefox Translations models](https://github.com/mozilla/translations), also MPL-2.0. They
are not in RustCord's download: `apps/rustcord/assets/translate/models.tsv` lists them (names, sizes
and SHA-256s, from Mozilla's Remote Settings), and each is fetched the first time it's needed.
Which language a message is in is told, as Firefox Translations tells it, by fastText's language
identification model `lid.176.ftz` ([fastText](https://fasttext.cc/docs/en/language-identification.html),
Meta, [CC BY-SA 3.0](https://creativecommons.org/licenses/by-sa/3.0/)), fetched the same way from
Mozilla's Remote Settings and run by RustCord's own reader (`apps/rustcord/src/translate/langid.rs`);
when it can't be downloaded, by [whatlang](https://github.com/greyblake/whatlang-rs) 0.18 (MIT).

## Unicode CLDR (dates and language names)

`apps/rustcord/src/dates/cldr.rs` (month and weekday names, AM/PM words and date patterns for
Discord's 32 languages) is generated by `cldr.mjs` from the [Unicode CLDR](https://cldr.unicode.org)
48 data in ICU 78.3, read through Node's `Intl`, and so are the Translate plugin's language names in
`apps/rustcord/i18n/`. Unicode License v3:
Copyright © 1991-2025 Unicode, Inc. Unicode and the Unicode Logo are registered trademarks of
Unicode, Inc. in the United States and other countries.

## Moment.js locales (dates)

The relative day words in `apps/rustcord/src/dates.rs` ("Today at", "gestern um", "ayer a las"…,
which Discord web takes from moment.js) are copied from [Moment.js](https://momentjs.com)'s locale
files, MIT licensed: Copyright (c) JS Foundation and other contributors.

## Simple Icons

The platform logos directly in `apps/rustcord/assets/connections/` (the `.svg` files shown
beside profile connections and in "Member Since") are from [Simple Icons](https://simpleicons.org)
13.21.0, released under [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/).
(Its `add/` and `tile/` folders are covered under "Discord's artwork and fonts" below.)
The logos themselves remain trademarks of their owners; RustCord only uses them
to say which service an account is on, as Discord does.

## eframe, egui, egui_glow, egui-winit and epaint

`crates/vendor/eframe`, `crates/vendor/egui`, `crates/vendor/egui_glow`, `crates/vendor/egui-winit` and
`crates/vendor/epaint` are [eframe, egui, egui_glow, egui-winit and epaint](https://github.com/emilk/egui)
0.29.1 (MIT OR Apache-2.0, Copyright (c) 2018-2021 Emil Ernerfeldt; their licence texts are in
each folder). They are changed so text looks as it does in Chrome and so the window costs less CPU:

- eframe (`src/native/glow_integration.rs`): a frame that would look the same as the one on
  screen is not tessellated, drawn or presented again (and the next frame waits for the
  display's refresh), raw mouse motion no longer wakes a frame, and windows other than the main
  one swap without waiting for vsync.
- egui (`src/containers/scroll_area.rs`, `src/context.rs`): rubber-band overscroll, and one
  pass counter shared by all windows.
- egui_glow (`src/painter.rs`, `src/shader/fragment.glsl`): the font atlas's coverage gamma
  (0.45 in the atlas, 0.40 applied in the shader), LCD subpixel text through dual-source
  blending (GLSL 3.30), a mipmap bias for downscaled images, and a frame's meshes uploaded
  in one buffer, without repeating texture, clip and uniform calls that change nothing.
- egui-winit (`src/lib.rs`): text typed with AltGr stays Ctrl + Alt on Windows, a paste with
  no text on the clipboard is an empty paste off Windows, and raw mouse motion between
  frames is added up.
- epaint (`src/text`, `src/emoji.rs`, `src/text/hinted.rs`): font sizes and glyph advances are
  not rounded to whole pixels, GPOS kerning, TrueType hinting (through skrifa), colour
  emoji glyphs, shaping for Arabic and other joining scripts (through rustybuzz) and
  right-to-left text (through unicode-bidi); it gained the skrifa, ttf-parser, rustybuzz and
  unicode-bidi dependencies for this. rustybuzz (a Rust port of HarfBuzz) and unicode-bidi are
  MIT licensed (unicode-bidi: MIT OR Apache-2.0) and come from crates.io.

## cpal

`crates/vendor/cpal` is [cpal](https://github.com/RustAudio/cpal) 0.18.2 (Apache-2.0,
Copyright the RustAudio contributors; its licence text is in the folder). It is changed for
microphone capture on Windows (formats converted and sound effects skipped, and a blocked
microphone told apart from a missing one); see [`crates/voice/NOTICE.md`](crates/voice/NOTICE.md).

## Discord's artwork and fonts

RustCord reproduces Discord's interface, and these files are Discord's (or its licensors')
own work. They are **not** covered by RustCord's licence and no licence to them
is granted here:

- `apps/rustcord/fonts/discord-icons.ttf` and `fonts/discord-icons-src/discord_icons.json`:
  Discord's interface icons (SVG paths read from its web client).
- `apps/rustcord/assets/add-server/`, `assets/boosts/`, `assets/group-dm/`,
  `assets/server-tag/`, and `assets/connections/add/` and `tile/`: Discord's artwork and its
  platform icons (the logos are trademarks of their owners).
- `apps/rustcord/assets/call/`, `keyboard-combos/`, `sensitive/` and `standing/`: Discord's
  interface icons and artwork.
- `apps/rustcord/fonts/dns/`: Discord's display-name fonts. Most are renamed builds of fonts
  under the SIL Open Font License 1.1 (their name tables credit the original designers);
  `dns17-Pricedown.otf` is a commercial Typodermic font.

RustCord's own logo (`apps/rustcord/assets/rustcord.*`, `icon-256.png`) is under RustCord's
licence. Emoji images and Discord's notification sounds are not in the repository: they are
loaded from jsDelivr and discord.com when needed.
