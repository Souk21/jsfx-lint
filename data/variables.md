<!--
Builtin variables of JSFX, and their documentation. The linter and the language server are generated from this file.

Each `# ` heading declares a variable, and the Markdown under it is its documentation, which is required. Headings
that directly follow each other, without an empty line, share the same documentation.

    # name [rw] "section1", "section2"

- `[rw]`: readable and/or writable
- `"section1"`: only available in these sections. Everywhere if there is none.
- `-"init"`: available everywhere except in `@init` (only implemented for `@init`)

`splN`, `sliderN` and `regN` declare all the numbered variables, see `build.rs`.
`$e`, `$pi` and `$phi` are not variables, they are parsed as numbers (see `eel2.l`).

Written from https://www.reaper.fm/sdk/js/js.php, and from the source code (https://github.com/justinfrankel/jsfx) for
what isn't in the reference.
-->

# splN [rw] "sample"
Current sample of a channel. `spl0` and `spl1` are the left and right channels of a stereo track.

0 dB is from -1 to 1, but higher values are allowed. Channels that are not modified are passed through.

# sliderN [rw]
Value of a slider. If it's modified outside of `@slider`, call `sliderchange()` or `slider_automate()` to notify REAPER.

# regN [rw]
Shared by all the instances of all the effects. Same as `_global.regN`. Document its use to avoid conflicts with other effects.

# #dbg_desc [rw]
Replaces the description of the effect in its window. Meant for debugging.

# beat_position [r] -"init"
Playback position of the project at the start of the block, in beats (quarter notes in `/4` time signatures).

# ext_gr_meter [rw] "init", "block"
Gain reduction to show in REAPER, in dB. Set it to 0 in `@init`, then to negative values in `@block`. 10000 disables the meter.

*REAPER 7.0+*

# ext_midi_bus [rw] "init"
Set it to 1 in `@init` to support MIDI buses, see `midi_bus`. By default, only bus 0 is received, and the others are passed through.

*REAPER 4.16+*

# ext_nodenorm [rw] "init"
Set it to 1 in `@init` to disable the noise that is added to the input to avoid denormals.

# ext_noinit [rw] "init"
Set it to 1 in `@init` to prevent `@init` from being called, and variables and memory from being cleared, each time the playback starts.

`srate` may then be incorrect in `@init`, so check if it changed in `@block` or `@slider`.

# ext_tail_size [rw] "init", "slider"
Set it if the effect outputs silence when its input is silent, so REAPER can stop processing it.

- Positive: number of samples to process after silence
- -1: automatically detect when the output is silent
- -2: no tail, and no state that depends on previous samples

*REAPER 6.71+*

# gfx_a [rw]
Opacity used by drawing functions, 0 to 1.

# gfx_a2 [rw]
Alpha value written to the destination image, 1 by default. Only useful to draw images that will be blitted later.

# gfx_b [rw]
Blue component of the drawing color, 0 to 1.

# gfx_clear [rw]
Color used to clear the framebuffer before each `@gfx`: `red + green * 256 + blue * 65536`, with components from 0 to 255. Black by default. Set it to -1 to not clear it.

# gfx_dest [rw] "gfx"
Destination of drawing functions: 0 to 127 for an image, or -1 (the default) for the main framebuffer.

*REAPER 4.59+*

# gfx_ext_flags [rw] "gfx", "init"
Bitmask about the state of the UI. Set by REAPER:

- 1: the UI is embedded in the TCP or MCP (*REAPER 6.30+*)
- 2: the effect is idle, which requires `options:gfx_idle` or `options:gfx_idle_only` (*REAPER 6.44+*)

Can be set by the effect:

- 256: no decoration around the embedded UI. Set it in `@init` (*REAPER 7.45+*).
- 512: clicks on the embedded UI open the effect. Can be changed in `@gfx`, e.g. depending on the position of the mouse (*REAPER 7.45+*).
- 1024: no tooltip. Set it in `@gfx` (*REAPER 7.79+*).

# gfx_ext_retina [rw] "gfx", "init"
Set it to 1 in `@init` to support HiDPI/Retina. It's then set to more than 1 (e.g. 2) if the display is HiDPI.

On macOS, `gfx_w` and `gfx_h` are doubled. On other systems they stay the same, and this is only a scaling hint.

# gfx_g [rw]
Green component of the drawing color, 0 to 1.

# gfx_h [r] -"init"
Height of the framebuffer, in pixels.

# gfx_mode [rw]
Options of drawing functions, which can be added:

- 1: additive blending. Subtractive if `gfx_a` is negative.
- 2: ignore the alpha of the source in `gfx_blit()`
- 4: disable filtering in `gfx_blit()`

# gfx_r [rw]
Red component of the drawing color, 0 to 1.

# gfx_texth [r] -"init"
Height of a line of text in the current font, in pixels.

# gfx_w [r] -"init"
Width of the framebuffer, in pixels.

# gfx_x [rw]
Horizontal position used and updated by many drawing functions.

# gfx_y [rw]
Vertical position used and updated by many drawing functions.

# gmem [rw]
Memory shared by all the instances of all the effects: `gmem[index]`. It has about 1 million items.

Effects that have the same `options:gmem=name` line share a separate memory of 8 million items instead (*REAPER 4.6+*).

# midi_bus [rw]
MIDI bus (0 to 15) of the last event received by `midirecv()`, and of the next ones that are sent. Set `ext_midi_bus` to 1 to use it.

*REAPER 4.16+*

# mouse_cap [r] "gfx"
Bitmask of the mouse buttons and modifier keys that are down:

- 1: left button
- 2: right button
- 4: Control (Command on macOS)
- 8: Shift
- 16: Alt (Option on macOS)
- 32: Windows (Control on macOS) (*REAPER 4.60+*)
- 64: middle button (*REAPER 4.60+*)

Call `gfx_getchar()` at least once to get the modifiers when the mouse is not captured.

# mouse_hwheel [rw] -"init"
Movement of the horizontal mouse wheel, usually in multiples of 120. Set it to 0 after reading it.

*REAPER 4.60+*

# mouse_wheel [rw] -"init"
Movement of the mouse wheel, usually in multiples of 120. Set it to 0 after reading it.

*REAPER 4.60+*

# mouse_x [r] -"init"
Horizontal position of the mouse in the graphics area, in pixels.

# mouse_y [r] -"init"
Vertical position of the mouse in the graphics area, in pixels.

# num_ch [r]
Number of channels, usually 2. The other `splN` variables can be used, but they are ignored.

Set the number of channels of the effect with `in_pin:` and `out_pin:` lines.

# pdc_bot_ch [rw] "block", "slider"
First channel that is delayed by `pdc_delay`, starting from 0.

```jsfx
pdc_bot_ch = 0; pdc_top_ch = 2; // spl0 and spl1
```

# pdc_delay [rw] "block", "slider"
Delay added by the effect, in samples, that REAPER should compensate. Also set `pdc_bot_ch` and `pdc_top_ch` to the channels that are delayed. Avoid changing it often.

# pdc_midi [rw] "block", "slider"
Set it to 1 to also compensate the delay of MIDI.

# pdc_top_ch [rw] "block", "slider"
Last channel that is delayed by `pdc_delay`, plus 1.

```jsfx
pdc_bot_ch = 0; pdc_top_ch = 2; // spl0 and spl1
```

# play_position [r] -"init"
Playback position of the project at the start of the block, in seconds.

# play_state [r] -"init"
0: stopped, 1: playing, 2: paused, 5: recording, 6: recording is paused. Negative on error.

# samplesblock [r]
Number of samples in the current block. May be invalid outside of `@block`.

# srate [r]
Sample rate, usually 44100 to 192000. `@init` is called when it changes.

# tempo [r] -"init"
Tempo of the project, in beats per minute.

# trigger [rw] "sample", "block"
Bitmask of the 10 trigger buttons, which are only shown if the effect uses this variable. They can also be pressed with the number keys.

```jsfx
is_triggered = trigger & (2 ^ 5);
trigger |= 2 ^ 5; // set
```

Recommended in `@block` rather than `@sample`.

# ts_denom [r] -"init"
Denominator of the time signature, e.g. 4 for 3/4.

# ts_num [r] -"init"
Numerator of the time signature, e.g. 3 for 3/4.
